# R24 — Eventos: `#[derive(Event)]`, listeners na transação e em fila, e o pedaço por aba

Status: pronta em 20/12/2026, saiu na 0.1.0-alpha.26; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada em 20/12/2026. Depende do R04 (morph), do R19 (jobs) e do R23
(canais), prontos na 0.1.0-alpha.25.

Levantamentos em `~/trabalho/rwfw/r24/`: `pesquisa-codigo.md`, `levantamento-apps.md` e `pesquisa-referencias.md`.
Revisões em `revisao-fatos.md`, `revisao-codigo.md` e `revisao-falhas.md`, e como cada achado foi resolvido em
`resolucoes.md`. As escolhas do Bruno estão em `escolhas.md`.

## Em uma página

Um evento é uma struct com `#[derive(Event)]`. O app o dispara depois da escrita, na mesma conexão:

```rust
use rwfw_core::events::Event;

#[derive(Event, Serialize, Deserialize)]
#[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board", id = order_id)]
pub struct OrderShipped {
    pub order_id: i64,
    pub carrier: String,
}

state.dispatch(&db, OrderShipped { order_id, carrier }).await?;
```

O `dispatch` faz três coisas, nesta ordem:

1. roda os listeners **na transação** (`#[listener]`), um depois do outro, num savepoint. O erro de um desfaz o que
   os anteriores fizeram e volta ao handler. Com o `ScopedDb` do Postgres, a escrita do handler também volta.
2. enfileira os listeners **em fila** (`#[listener(queued)]`). Cada um vira um job do R19, que só existe se o commit
   acontecer.
3. publica no barramento uma mensagem por `broadcast`. A página que ouve o canal faz o refresh por morph, como no
   R23.

O `rwfw-refresh` passa a dizer quais canais mudaram. Com isso a página pode limitar um `<x-stream>` a um pedaço:
`<x-stream :channel="channel('blog.posts')" block="posts" />` faz a aba buscar só o bloco `posts` do template, com a
própria sessão, e aplicá-lo por morph.

Ficam fora:

- o turbo-stream renderizado no servidor e mandado a todos (escolha 1);
- a trilha de eventos gravada pelo framework (escolha 3);
- o pulo do refresh na aba que fez a mudança (escolha 4).

## Escolhas do Bruno (20/12/2026)

1. **O que a página recebe:** refresh por morph por padrão. A página pode limitar um `<x-stream>` a um pedaço, que a
   aba busca com a própria sessão e aplica por morph. O barramento não leva HTML. Isso muda a decisão da rodada 4 do
   ROADMAP ("quando quiser, o evento manda turbo-streams específicos").
2. **Listeners:** na transação e em fila.
3. **Trilha de eventos gravada pelo framework:** fora do R24.
4. **Aba autora** (segunda entrevista, depois da revisão): fora do R24. O desenho do rascunho tinha dois problemas.
   Primeiro, o request-id do Turbo ia no `origin`, e quem ouve o canal podia reusá-lo para calar a aba de outra
   pessoa. Segundo, a aba pulava o refresh mesmo quando a resposta do pedido não trazia a mudança. O desenho seguro
   vai para "Ainda não discutido" (ver "Fora do R24"). A aba que fez a mudança continua com o GET a mais de hoje,
   aplicado por morph; se a página declarar o pedaço, só o do bloco.

## O que acontece hoje

### No rwfw

- **O stream descarta as mensagens.** O laço da página (`streams/machine.rs:466-473`) arma o `due_at` na primeira
  mensagem e descarta as seguintes. O `rwfw-refresh` sai com `data: 1` (`refresh_event`, `:56`), e o `stream.js`
  ignora o `data` (`refreshEvent`, `stream.js:352`).
- **O refresh busca a página inteira.** O `stream.js` faz `fetch(location.href)` e aplica com
  `Turbo.visit(.., {action: "replace", response})` (`:515-535`).
  - Ele espera a visita em curso (`visiting`).
  - Não espera um formulário em curso. Um refresh nesse momento aborta o redirect do formulário (hotwired/turbo#1590,
    corrigido depois do 8.0.13 vendorado).
  - Não confere se a resposta de um refresh que já tinha saído é mais velha que a página que chegou nesse meio tempo.
- **Não existe listener, observer nem `after_commit`.** O efeito depois da escrita é código no handler.
- **O `enqueue_in` enfileira na conexão dada** (`jobs/enqueue.rs:286`): o job só existe se o commit acontecer. O
  `JobConnection` aceita, num trait selado:
  - o `ScopedDb` da requisição;
  - uma `ScopedTransaction`;
  - uma `DatabaseTransaction`;
  - o pool;
  - referências a esses.

  O escopo do R17 vai junto no `ScopedDb` e na `ScopedTransaction`. Na `DatabaseTransaction` e no pool, o escopo é
  vazio.
- **No SQLite o `ScopedDb` não abre transação** (`scope/request.rs`, `Scoping::pool`): cada comando vale sozinho. O
  `db.scope().begin(&state.db)` (`scope/mod.rs:171`) abre uma `ScopedTransaction`, que guarda o escopo.
- **O R03 responde a `Turbo-Frame: x` só com o bloco `x`** (`renderer.rs:443-515`) se três coisas valem:
  - o bloco contém `<turbo-frame id="x">`;
  - o bloco aparece igual na página renderizada;
  - a página não pede recarga com `turbo-visit-control`.

  Se uma falha, a resposta é a página inteira. Toda resposta do `View` tem `Vary: Turbo-Frame` (`extractor.rs:89`).
- **O `channel!` e o `channel()` registram onde são usados** (`ChannelUse { pattern, file, line }`, em
  `streams/uses.rs:75-79`). O boot recusa um padrão que nenhum `channels.rs` declara, com o texto fixo
  `arquivo:linha: channel!("…")` (`streams/template.rs:224-233`).
- **Os macros do R19 e do R22 exigem nome fixo.** `#[job]` exige `name = "módulo.job"`, o nome gravado em cada linha
  (`rwfw-macros/src/job.rs:165`). O `MailJob<M>` é o molde de um job genérico com nome dado
  (`mail/job.rs:13-42`).

### Nos apps (levantamento de 20/12)

- **Nenhum emite `<turbo-stream>`.**
- **Dois têm HTML que muda por papel no mesmo pedaço:**
  - no vizzita, o botão de ack aparece só para o admin;
  - no clia, o "Executar no dev" aparece só para quem gerencia.
- **Coffrebox, neodrive e a lista de devices do clia mandam dados, não HTML.**
- **Em quatro apps, o efeito depois da escrita está espalhado nos handlers:**
  - coffrebox: auditoria em cerca de 35 pontos;
  - clia: `record_event` em cerca de 19 pontos, e o broadcast copiado em duas rotas (uma rota nova que esqueça fica
    muda);
  - lettrebox: e-mail e jobs por `kind`.
- **A fila do lettrebox já é um listener em fila sem o nome** (`kind`, payload, tentativas).
- **Nenhum tem sininho, notificação no banco ou webhook de saída.** O R26 vai criar.

## Quem usa

| App | O que ganha |
|---|---|
| lettrebox | `MailboxProvisioned`, `DomainVerified` e `InvoicePaid` como eventos. Os jobs por `kind` viram listeners em fila. A lista de caixas pode ser um pedaço. |
| clia | `record_event` vira um listener na transação, e o broadcast sai do evento, sem cópia por rota. O `task.updated` do WebSocket fica como está até o R25. |
| coffrebox | A auditoria vira listener na transação. Uma rota nova que dispara o evento não esquece a auditoria. |
| vizzita api-broker | Os alertas de saldo e o ack como evento. Os formulários com `data-turbo="false"` recarregam a página inteira e não usam o stream. |
| neodrive | Nada no servidor por ora. |

## O que muda

### 1. O evento: `#[derive(Event)]`

```rust
use rwfw_core::events::Event;
use serde::{Deserialize, Serialize};

#[derive(Event, Serialize, Deserialize)]
#[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board", id = order_id)]
pub struct OrderShipped {
    pub order_id: i64,
    pub carrier: String,
}
```

**Atributos de `#[event(...)]`:**

- **`broadcast = "padrão"`**, repetível, até 8.
  - Cada `{param}` tem de ser um campo da struct. O derive confere na compilação com o `pattern_params` do `channel!`
    (`rwfw-macros/src/channel.rs:54`), e o erro sai no span do literal.
  - O valor do campo vai codificado como no `channel!` (`streams::__channel`) e precisa ser `Display`. Se não for, o
    erro aponta o campo (`quote_spanned!`).
- **`id = campo`** (opcional): o `id` da mensagem. A página o ignora; o `streams::Data` o repassa ao cliente (a
  revisão do coffrebox, por exemplo). Sem ele, o `id` vai vazio.
- **`name = "shop.order_shipped"`** (opcional): o nome nos logs e nas falhas dos testes. Sem ele, o nome é o caminho
  do tipo (`concat!(module_path!(), "::", "OrderShipped")`). O nome do evento não é gravado em lugar nenhum.

Um evento sem `broadcast` só roda listeners.

**Onde o derive se aplica:** a struct de campos nomeados e a unit struct sem parâmetros. Enum, tupla e genéricos dão
erro de compilação.

**O trait.** O derive implementa
`Event: Send + Sync + 'static`, com `const NAME` e `fn broadcasts(&self) -> Result<Vec<Message>, ChannelError>`.
Escrito à mão, o trait funciona igual, mas o boot não confere os canais.

**O boot confere o canal.** O derive registra um `ChannelUse` por `inventory`, como o `channel!`. O `ChannelUse`
ganha `owner: Option<&'static str>`, com o tipo do evento, e o `check` do boot passa a escrever
`event shop::events::OrderShipped broadcasts on "…"`. É uma mudança pequena no core.

`Serialize` e `Deserialize` só são exigidos quando o evento tem listener em fila: quem põe o limite é o código que o
`#[listener(queued)]` gera.

**Onde mora:** `src/events.rs` do módulo. O `rwfw new module` passa a gerar esse arquivo e a declará-lo no `lib.rs`
(item 11).

### 2. Disparar: `state.dispatch(&db, evento)`

```rust
state.dispatch(&db, OrderShipped { order_id, carrier: carrier.clone() }).await?;
```

- **`dispatch` é um método do `AppState`.** É ele que entrega o estado aos listeners. Um `Events` que guardasse o
  estado dentro do próprio estado formaria um ciclo de `Arc`, e o `TestApp` vazaria pool e barramento.
- **`db` aceita o mesmo leque do `enqueue_in`** (o `JobConnection` do R19). O trait ganha métodos ocultos e o `Sealed`
  passa a `pub(crate)`.

**Os passos:**

1. **Prepara.** Calcula as mensagens dos `broadcast` e confere cada uma com o `Message::check`, que passa a
   `pub(crate)`. Serializa o evento uma vez para os listeners em fila e confere o tamanho contra
   `jobs.max_args_bytes` (64 KB). Um listener em fila cujo job está desligado (`when`) é pulado, com log em debug.
   Qualquer erro aqui para antes de qualquer efeito.
2. **Listeners e fila**, só se o evento tem listener:
   - abre `begin()` na conexão: um savepoint se ela já está numa transação; uma transação própria se não está (o pool,
     ou o `ScopedDb` do SQLite);
   - embrulha a transação num `EventDb`, que guarda o escopo da conexão de origem, a profundidade e a saída das
     mensagens;
   - roda os listeners na transação em ordem de nome, um de cada vez;
   - enfileira os listeners em fila no `EventDb`;
   - fecha o savepoint ou faz o commit da transação própria;
   - se um listener falha, o `dispatch` desfaz o savepoint ou a transação e devolve o erro.
3. **Publica** as mensagens e as dos eventos disparados de dentro dos listeners. Usa `publish_in` na conexão de
   origem, depois do passo 2.

**O que cada conexão garante:**

- **Postgres, com o `ScopedDb` da requisição ou uma transação:** tudo ou nada. Os listeners rodam num savepoint da
  transação, e o job e o NOTIFY saem no commit dela. Quando o handler devolve erro (um `AppError` ou um 5xx), tudo
  volta, inclusive a escrita do handler. Se o handler engole o erro do `dispatch`, o savepoint já desfez os
  listeners, e a escrita do handler fica.
- **Postgres com o pool, ou SQLite:** listeners e fila são atômicos entre si, na transação própria do `dispatch`, e a
  publicação sai depois do commit dela. A escrita do handler, feita antes, não entra. Para entrar, a escrita e o
  `dispatch` vão numa `db.scope().begin(&state.db)`.
  - No SQLite, dentro dessa transação, o listener usa só `ctx.db()`. O pool tem uma conexão só, e um
    `state.db` lá dentro espera para sempre.
  - O barramento de memória entrega na hora, mesmo dentro de uma transação. É a exceção do R18 e do R23, que continua.
- **Repositórios que guardam um `DatabaseConnection`** (o molde do `rwfw new`) escrevem pelo pool e não entram na
  transação do listener. O listener usa `ctx.db()` com `sql!` ou com as entities.

**O listener que engole um erro SQL.** No Postgres, o erro deixa a transação abortada, e o `COMMIT` dela viraria
`ROLLBACK` sem aviso. O fim do savepoint falha nesse estado. O `dispatch` então volta ao ponto de antes dos
listeners e devolve `EventError::Aborted` com os nomes dos que rodaram.

**Disparar de dentro de um listener:**

- Use `ctx.dispatch(outro)` ou `state.dispatch(ctx.db(), outro)`. O `dispatch` reconhece o `EventDb`: abre um savepoint
  dentro do de fora e põe as mensagens na saída do de fora, que só publica no fim.
- **A profundidade** sobe a cada `dispatch` aninhado e vai nos args do job de um listener em fila. Acima de 8, o
  `dispatch` devolve `EventError::Depth` com a cadeia de eventos. Isso pega o ciclo, inclusive o que passa pela fila.

**O erro: `EventError`.**

| Variante | O que é | Como chega ao `AppError` |
|---|---|---|
| `Channel` | o canal de um `broadcast` não se monta | `Internal`, 500 |
| `Payload` | o evento não serializa ou passa do limite | `Internal`, 500 |
| `Listener { name, error }` | um listener devolveu erro | o `AppError` do listener, como está: um `Forbidden` vira 403 |
| `Aborted { listeners }` | um listener deixou a transação abortada | `Internal`, 500 |
| `Queue` | a fila recusou o job | pelo `From` que já existe (o 503 do `QueueError` continua) |
| `Bus` | o barramento recusou a mensagem | pelo `From` que já existe (o 404 de RLS continua) |
| `Depth { chain }` | o aninhamento passou de 8 | `Internal`, 500 |

**Rastro:** um span por listener, com o nome e a duração. Acima de 1 s, um `warn`: o listener na transação segura
as travas e a conexão enquanto roda. O log leva o nome do evento, nunca o conteúdo.

**GET não dispara evento com `broadcast`.** É a regra do R23 para `publish`: o refresh de cada aba refaria o GET e
publicaria de novo. O disjuntor do `stream.js` segura o laço, e o aviso dele passa a citar o evento.

### 3. Listeners na transação: `#[listener]`

```rust
use rwfw_core::events::EventContext;
use rwfw_core::listener;

#[listener(name = "shop.record_shipment")]
async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let order_id = event.order_id;
    sql!("INSERT INTO shop_audit (order_id, action) VALUES ({order_id}, 'shipped')")
        .execute(ctx.db())
        .await?;
    Ok(())
}
```

- **Descoberta:** por `inventory`, como o `#[job]`, em qualquer módulo linkado. O registro guarda o evento por um
  ponteiro de função para o `TypeId`, e o listener recebe `&dyn Any` com `downcast_ref`.
- **Onde mora:** `src/listeners.rs`. O `lib.rs` do módulo tem de declarar esse arquivo, ou o listener nem compila. O
  `rwfw new module` passa a gerar os dois arquivos e as linhas do `lib.rs` (item 11).
- **O nome é obrigatório**, como no `#[job]`:
  - regra `[a-z0-9_.:-]`, até 91 bytes, para caber o prefixo `listener:` do job em fila;
  - conferido pelo macro no literal;
  - o boot recusa dois listeners com o mesmo nome.
- **A ordem entre listeners do mesmo evento é a dos nomes.** Quem precisa de outra ordem chama um do outro.
- **O `EventContext`:**
  - `db()` devolve o `EventDb`, que implementa `ConnectionTrait`, `TransactionTrait` e `JobConnection`. O `sql!`, as
    entities, `enqueue_in` e `mail.send_in` aceitam o `EventDb`;
  - `state()` devolve `&AppState`;
  - `scope()` devolve `Option<&Scope>`: vazio na `DatabaseTransaction` e no pool;
  - `dispatch(evento)`.
- **O listener na transação não faz HTTP nem e-mail.** Para isso existe o listener em fila.

### 4. Listeners em fila: `#[listener(queued)]`

```rust
#[listener(queued, name = "shop.email_customer", queue = "mail", attempts = 5)]
async fn email_customer(event: OrderShipped, ctx: JobContext) -> Result<(), JobError> {
    // roda no worker, depois do commit, com retry
    Ok(())
}
```

**Como funciona:**

- O core ganha `ListenerJob<L>` e `JobRegistration::listener::<L>`, no molde do `MailJob<M>`. O macro gera uma unit
  struct que implementa `QueuedListener`: o evento, o nome, as opções e o `run`.
- O nome do job é `listener:<nome>`. O prefixo `listener:` fica reservado: o `#[job]` e o registro o recusam, como
  já recusam `mail:`.
- Os args do job são `{"event": …, "depth": n}`. O job abre a profundidade num task-local enquanto o listener roda.
- **As opções** são as do `#[job]`: `queue`, `attempts`, `backoff`, `timeout`, `unique`, `sensitive` e `when`.
- **O escopo** é o da conexão do `dispatch`, que o `enqueue_in` leva. Um tenant do R17 segue até o worker.
- O painel e os comandos de jobs mostram esses jobs como os outros.

**O que o guia diz:**

- O listener roda pelo menos uma vez, às vezes duas. A chave de idempotência é `ctx.idempotency_key()`.
- Se o registro do evento sumiu, o listener devolve `Ok`.
- O evento só ganha campos, sempre com `#[serde(default)]`. Uma linha velha que não decodifica vira `undecodable`
  (R19).
- Renomear o listener muda o nome do job. As linhas que já estão na fila viram `unknown_kind`.
- O evento leva ids, não dados pessoais: ele fica na tabela de jobs e no painel.
- `on_dead` não existe para listener no R24.

Um app que ganha o primeiro listener em fila passa a ter jobs registrados. Se o `main.rs` usa `build()`, o boot
recusa subir sem worker (`refuse_without_worker`, `app.rs:836-848`). Isso entra no UPGRADING.

### 5. O lote no stream e o `rwfw-refresh` com os canais

O laço da página (`machine.rs`) passa a guardar o lote que o `due_at` acumula. Hoje a mensagem que chega com o
`due_at` já armado é descartada; agora o canal dela entra no lote.

- **O lote é o conjunto dos nomes dos canais**, como a conexão os assinou.
- **O lote é "tudo"** quando o refresh vem de:
  - uma lacuna (`Delivery::Gap`);
  - o "mudou desde" da abertura (`Live.due`);
  - o `finish` antes de uma parada;
  - uma recusa com refresh (`refusal`).

  "Tudo" absorve o resto. Acima de 32 canais, o lote também vira "tudo".

O `rwfw-refresh` leva o lote no `data`:

```text
event: rwfw-refresh
id: 1797785388252
data: {"c":["shop.board","shop.orders.42"]}
```

- **"Tudo" continua `data: 1`.**
  - Um `stream.js` velho ignora o `data`.
  - O novo lê `1`, e qualquer `data` que não entende, como "tudo".
  - O protocolo continua 1.
- O lote some quando o refresh sai.
- O modo `Data` não muda.

### 6. O pedaço por aba: `<x-stream block="…">` no servidor

```html
{% block posts %}
<div id="posts" class="space-y-4">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
  {% if posts | length == 0 %}<p class="text-gray-500">No posts yet.</p>{% endif %}
</div>
{% endblock %}

<x-stream :channel="channel('blog.posts')" block="posts" />
```

- **O bloco é um elemento só, cujo `id` é o nome do bloco.** O nome segue a regra dos blocos do MiniJinja
  (`[A-Za-z_][A-Za-z0-9_]*`, `is_block_name`).
- O `<x-stream>` repassa o `block` ao `<rwfw-stream>` por `__attrs`; o componente não muda.
- **Quem escolhe o pedaço é a página.** Duas páginas que ouvem o mesmo canal escolhem cada uma o seu pedaço, ou a
  página inteira.

**O pedido** é `GET location.href` com `X-Rwfw-Refresh: 1` e `X-Rwfw-Block: a b`: os nomes sem repetição, até 8. Um
cabeçalho com nome inválido ou com mais de 8 nomes é ignorado, e a resposta é a página inteira, sem render a mais.

**No `View::render_status`:** quando há `X-Rwfw-Block`, sem `fragment` explícito e sem `Turbo-Frame`, e o status é
200, o `View` renderiza a página uma vez (`render_captured`) e cada bloco (`render_block`). Cada bloco tem de passar
em quatro conferências:

1. o primeiro elemento do bloco, sem os espaços das pontas, tem `id` igual ao nome;
2. a página renderizada tem um só elemento com esse `id` (o `getElementById` do cliente pega o primeiro);
3. o bloco aparece igual na página renderizada. Um bloco num `if` falso, num `for`, ou que muda a cada render (uma
   hora, um id aleatório, um `loop.index`) não sai sozinho;
4. a página não pede recarga com `turbo-visit-control`.

**A resposta:**

- Se todos os blocos passam: cada bloco num `<template data-rwfw-block="nome">`, com o cabeçalho `X-Rwfw-Block: a b`.
- Se um falha: a página inteira, sem esse cabeçalho. O motivo vai ao log em `info` na primeira vez por template e
  bloco, e em `debug` nas seguintes.
- Toda resposta do `View` passa a ter `Vary: Turbo-Frame, X-Rwfw-Block`.
- A resposta a um pedido com `X-Rwfw-Refresh` ou `X-Rwfw-Block` leva `Cache-Control: private, no-store`, mesmo que o
  app tenha posto outro. Um CDN que ignora o `Vary` não guarda um pedaço no lugar da página.
- `View::fragment` explícito e handlers sem `View` ignoram o cabeçalho e respondem como hoje. O cliente trata isso
  como página inteira.

**O custo:** o handler roda inteiro, e o servidor renderiza a página e depois os blocos. Ele gasta **mais** CPU, não
menos. O ganho fica no cliente:

- um HTML menor;
- um morph menor;
- o resto da página intocado: um `<details>` aberto, o scroll de uma lista, o estado de um controller fora do
  bloco.

**Por que não o `Turbo-Frame` do R03:** o bloco teria de ser um `<turbo-frame>`, e os links dentro de um frame
navegam dentro dele. O cabeçalho próprio usa a mesma conferência sem mudar a navegação.

### 7. O `stream.js`

**O devido vira um lote.** Cada `rwfw-refresh` soma os canais ao refresh devido; "tudo" absorve. O `owed`, o id que
a marca d'água adota quando o refresh é aplicado, continua como hoje.

**Página inteira ou blocos.** Quando o refresh sai:

- Se o lote tem canais, o script olha os `<rwfw-stream>` desses canais (o nome sai do token, `parseToken`).
- Se todos têm `block`, se a página tem um elemento com cada um desses `id`, e se são até 8 nomes, o script busca só
  os blocos.
- Em qualquer outro caso, busca a página inteira, como hoje. Isso inclui:
  - o "tudo";
  - um canal sem `block`;
  - a reabertura `back`;
  - o `keyReload`;
  - a parada com refresh.

**Aplicar os blocos.**

- **Sem o cabeçalho `X-Rwfw-Block`** (a página inteira, um redirect para o login, um 4xx com página), o script aplica
  como o refresh de hoje.
- **Com o cabeçalho, para cada `<template data-rwfw-block>`:**
  - o conteúdo tem de ter um só elemento, além de espaços, com o `id` do nome. Se não tiver, o script faz um refresh da
    página inteira e avisa em dev;
  - os `<script>` do pedaço são tirados: o `<turbo-stream>` ativaria scripts que o morph da página deixa inertes;
  - o `<turbo-stream action="replace" method="morph" target="nome">` é montado por DOM (`createElement`,
    `template.content.append`), nunca por texto. O nome é conferido no cliente com a regra do bloco;
  - um ouvinte de `turbo:before-stream-render` posto no próprio elemento (`once`) embrulha o `detail.render`. Assim o
    script sabe quando o morph acabou, sem tocar nos turbo-streams do app;
  - o `applying` fica verdadeiro só durante esse render. Por isso a proteção do campo com foco e do campo alterado
    vale: o morph do `replace` dispara o mesmo `turbo:before-morph-element` (`turbo.min.js:3362`);
  - um teto de 5 s zera o `applying` se o render não terminar (cancelado por outro ouvinte, alvo sumido).
- **Depois de aplicar:** se outro refresh ficou devido no meio, ele sai agora. Não há `turbo:load` que o solte.

**Os tokens depois de um bloco.** O bloco troca só o pedaço, e os tokens de fora ficam com o `t` de quando a página
abriu. Sem cuidado, a próxima conferência leria "a página veio do cache" e reabriria com um refresh inteiro.

- O gerente passa a guardar `fresh`: até quando a página inteira sabe tudo. Depois de um bloco aplicado,
  `fresh = owed`.
- A conferência do cache usa `max(token mais velho, fresh)`.
- `fresh` zera em toda visita do Turbo.

**A guarda do formulário.**

- O script guarda num `Set` os formulários em curso, de `turbo:submit-start` a `turbo:submit-end`, e o refresh espera
  enquanto houver algum.
- O `Set` zera em `turbo:load` e em `pagehide`, e um formulário com mais de 30 s sai dele.
- O `submit-end` solta o refresh devido. É o caso do 422 sem visita e do formulário dentro de frame.

**A geração.**

- Um contador sobe em `turbo:visit` e em `turbo:submit-start`.
- O refresh guarda a geração quando sai. Se ela mudou quando a resposta chega, a resposta é descartada e o refresh
  continua devido.
- Isso fecha o caso em que a resposta de um refresh antigo cai por cima da página que o redirect de um formulário
  acabou de trazer.

**O que não muda:** o disjuntor (5 em 10 s), que agora conta também os pedidos de bloco; o backoff; a marca d'água; a
reabertura.

### 8. Os testes do app

**`app.events()`** grava cada `dispatch` do app de teste, com o evento tipado. O `dispatch` move o evento para o
gravador depois de usá-lo, então não exige `Clone`.

- **O registro tem desfecho.** Ele fica **desfeito** quando:
  - os listeners falham;
  - o `ScopedDb` da requisição que o disparou volta, porque o `scope_middleware` marca os registros da requisição no
    rollback.

  Num `dispatch` sobre uma transação aberta pelo teste, ou pelo app à mão, o desfecho é o do `dispatch`.
- **As asserções:**
  - `assert_dispatched::<E>()`, `assert_dispatched_where::<E>(|e| ..)`, `assert_dispatched_times::<E>(n)`,
    `assert_not_dispatched::<E>()` e `assert_nothing_dispatched()` ignoram os desfeitos;
  - `assert_dispatched_undone::<E>()` vê os desfeitos, para testar o caminho do erro;
  - `assert_listener_queued("shop.email_customer")` lê a fila pelo nome do listener (variante por nome no
    `TestJobs`).
- Sem o router do `RwfwApp::build`, `app.events()` entra em pânico com o texto do `app.bus()`.
- **Os listeners rodam de verdade.** Os listeners na transação rodam no `dispatch`; os em fila, com
  `app.jobs().drain()`. Não há fake que corte listeners: o `Event::fake` do Laravel corta o listener e o broadcast
  junto, e o gravador basta.
- Para "o que chegou às páginas", o teste usa `app.bus()`, que no Postgres só vê o que comitou.

**O stream:** `StreamEvent::channels() -> Option<Vec<String>>` lê o `data` do `rwfw-refresh`. `None` quer dizer
"tudo".

**O pedaço:**

- `TestRequest::blocks(&["posts"])` manda `X-Rwfw-Refresh` e `X-Rwfw-Block`;
- `TestResponse::block("posts")` devolve o HTML do pedaço, lendo o `<template data-rwfw-block>` do corpo;
- `assert_full_page()` confere que veio a página inteira.

**O aviso do R23 vale para eventos.** O `TESTING.md` repete: um evento com `broadcast` num binário de teste obriga o
app daquele binário a declarar o canal (`inventory`).

### 9. Boot e erros

**Boot:**

- canal de `broadcast` não declarado: o boot para, com o tipo do evento e a sugestão do canal mais parecido;
- dois listeners com o mesmo nome: o boot para, com os dois caminhos.

**Compilação:**

- `#[listener]` sem `name`, com nome fora da regra ou com mais de 91 bytes;
- assinatura errada, com o erro apontando o argumento;
- `#[job(name = "listener:…")]`;
- `#[event]` com parâmetro que não é campo, mais de 8 `broadcast`, `id` de campo que não existe, ou num enum, tupla
  ou genérico.

Não há config nova.

### 10. O blog, o demo e o e2e

**Blog:**

- **Os eventos:** `PostCreated`, `PostUpdated` e `PostDeleted`, todos com `id = post_id`, no `src/events.rs`.
  - `PostCreated` e `PostDeleted` publicam em `blog.posts`.
  - `PostUpdated` publica em `blog.posts` e em `blog.posts.{post_id}`. Esse canal é novo, regra `anyone`, e mostra o
    `broadcast` repetido com parâmetro.
- **O que muda nos handlers:** hoje só a criação publica; a edição e a exclusão passam a disparar o evento também.
  Os handlers escrevem pelo pool, pelos repositórios. O `dispatch` desses eventos, sem listeners, só publica, e o erro
  vai ao log como hoje: o post já está gravado. O comentário diz por quê.
- **As páginas:**
  - a lista vai num `{% block posts %}` de raiz única, e o `<x-stream>` ganha `block="posts"`;
  - a página do post ouve `blog.posts.{id}`.

**Demo:**

- O job de exportação termina com `state.dispatch(ctx.db(), ExportFinished { id, rows, notify })`, com
  `broadcast = "demo.exports.{id}"`. O `ctx.db()` do job está na transação do job no Postgres. No SQLite, o
  `dispatch` abre a própria transação.
- `#[listener(name = "demo.mark_finished")]`, na transação, grava `finished_at`. A coluna vem numa migração nova,
  `202612200002_add_finished_at`, com as variantes `.sqlite.sql` e `.down.sql`.
- `#[listener(queued, name = "demo.export_ready_mail")]` manda o e-mail "a exportação está pronta" pelo R22, que hoje
  sai do corpo do job. O teste o vê com `app.jobs().drain()` e `app.mail()`.
- O progresso continua por `publish`: é dica, não fato.

**e2e (Chromium):**

- duas abas na lista do blog. A aba A cria um post; a aba B faz só o GET do bloco e mostra o post novo;
- um campo digitado na aba B fora do bloco continua intacto;
- um refresh que chega durante o envio de um formulário na aba B espera o fim do envio.

### 11. Documentação, CLI e exports

**Os guias:**

- **`docs/EVENTS.md`**, novo, servido por `rwfw docs events`. Cobre:
  - o evento e o `dispatch`, e o que cada conexão garante;
  - os dois tipos de listener e o que o guia do listener em fila diz;
  - o pedaço;
  - os testes;
  - os limites.
  Leva o symlink `crates/rwfw-core/docs/EVENTS.md` e entra na lista de `rwfw-cli/src/commands/docs.rs`.
- **`docs/STREAMS.md`:** o `block`, o `rwfw-refresh` com os canais, as guardas e a geração. A aba autora continua
  recarregando, e o guia diz por quê.
- **`docs/JOBS.md`:** os jobs `listener:*` e o prefixo reservado.
- **`docs/MODULES.md`:** `src/events.rs` e `src/listeners.rs`, declarados no `lib.rs`.
- **`docs/TESTING.md`:** `app.events()` e os ajudantes do stream e do pedaço.

**CLI:**

- `rwfw new module` gera `events.rs` e `listeners.rs` com um comentário e as linhas `pub mod` no `lib.rs`.
- **Skills:**
  - `rwfw-events` é nova, com entrada no `SKILLS` de `agents.rs` e a pasta em `agent-files/skills/`;
  - `rwfw-streams`, `rwfw-module` e `rwfw-testing` são atualizadas;
  - o `block.md` ganha a regra "o que outro código faz depois de uma escrita é listener de um evento, não uma chamada
    copiada nos handlers", sem número de versão.

**Exports:** `rwfw_core::events` com o derive e o trait `Event`, `EventContext`, `EventDb` e `EventError`, mais
`rwfw_core::listener`. O prelude não muda, e os exemplos mostram os `use`.

**Registros:**

- **CHANGELOG** e **UPGRADING** da 0.1.0-alpha.26.
- **ROADMAP:**
  - a linha do R24;
  - a decisão "Eventos (R24)" da rodada 4;
  - três itens em "Ainda não discutido", cada um com a condição que o traz de volta: a aba autora, o turbo-stream
    renderizado no servidor e a trilha de eventos.

## Mensagens

| Onde | Texto |
|---|---|
| boot, canal não declarado | `event shop::events::OrderShipped broadcasts on "shop.orders.{order_id}", which no channels.rs declares; did you mean "shop.order.{id}"?` |
| boot, nome repetido | `two listeners are named "shop.notify": shop::listeners::notify and shop::admin::notify; rename one` |
| compilação, parâmetro | `"{order}" is not a field of OrderShipped; the fields are order_id, carrier` |
| compilação, sem nome | `#[listener] needs name = "module.listener": the stable name in logs, in tests and, when queued, in each job row` |
| dispatch, transação abortada | `the listeners of OrderShipped (shop.audit, shop.stock) left the transaction aborted: one of them swallowed an SQL error` |
| dispatch, profundidade | `events dispatched from listeners went 8 deep (OrderShipped → StockLow → …): a listener dispatches an event that leads back to it` |
| log info, pedaço recusado | `full page for X-Rwfw-Block: block "posts" of blog/posts/index is not one element with id="posts" in the rendered page` |
| dev, `stream.js` | `[rwfw-stream] block="posts" is not one element with id="posts": the refresh takes the whole page` |

## Onde o código mora

| O quê | Onde |
|---|---|
| trait `Event`, `state.dispatch`, `EventDb`, `EventContext`, `EventError`, registro dos listeners, gravador | `crates/rwfw-core/src/events/` (novo) |
| `ListenerJob<L>`, `JobRegistration::listener`, prefixo `listener:` | `crates/rwfw-core/src/jobs/registry.rs`, `events/queued.rs` |
| métodos ocultos do `JobConnection`, `Sealed` visível no crate | `crates/rwfw-core/src/jobs/enqueue.rs` |
| `ChannelUse.owner` e o texto do boot | `crates/rwfw-core/src/streams/uses.rs`, `streams/template.rs` |
| derive `Event` | `crates/rwfw-macros/src/event.rs` (novo), reusa `channel::pattern_params` |
| `#[listener]` | `crates/rwfw-macros/src/listener.rs` (novo); `job.rs` recusa `listener:` |
| o lote e o `data` do refresh | `crates/rwfw-core/src/streams/machine.rs` |
| `X-Rwfw-Block` | `crates/rwfw-core/src/view/extractor.rs`, `view/renderer.rs` (`render_for_blocks`) |
| `stream.js` | `crates/rwfw-core/static/stream.js` |
| marca dos registros na volta da requisição | `crates/rwfw-core/src/scope/request.rs` |
| testes | `crates/rwfw-core/src/testing/events.rs` (novo), `testing/stream.rs`, `testing/request.rs`, `testing/response.rs`, `testing/jobs.rs` |
| módulo novo | `crates/rwfw-cli/src/commands/new_module.rs` |

## O que a implementação mudou

- **O `Vary`** sai em dois cabeçalhos, `Vary: Turbo-Frame` e `Vary: X-Rwfw-Block`, e não num só com vírgula. Um
  `headers.get("vary")` continua vendo `Turbo-Frame`, e o `frames.rs` do dogfood não mudou.
- **O `EventError`** ganhou `Database`, para o savepoint ou a transação dos listeners que não abre ou não fecha.
  Ele chega ao `AppError` pelo `From` do `DbErr`. A tabela da spec não o tinha.
- **O `#[event(..)]`** aceita os `broadcast` repetidos num atributo só ou em vários; o blog usa dois atributos no
  `PostUpdated`.
- **O `TestJobs` ganhou `assert_enqueued_named(nome)`.** É a variante por nome que o `assert_listener_queued`
  usa, e serve para qualquer job cujo tipo o teste não alcança.
- **Os textos de log e de aviso** ficaram diferentes da tabela "Mensagens":
  - o log do bloco recusado é `a live page's block answers with the whole page (docs/STREAMS.md, "Blocks")`, no
    alvo `rwfw::streams`, com `template`, `block` e `reason` como campos;
  - o aviso do `stream.js` não nomeia o bloco: `the blocks of a refresh are not one element each with the block's
    name as id; the page refreshes whole`.
- **O aviso do disjuntor não cita o evento.** O `stream.js` não sabe qual evento publicou; o `EVENTS.md` repete a
  regra do GET.
- **A conferência do bloco** exige um elemento só na raiz, com a tag de fim explícita (`single_root`), e não só o
  primeiro elemento com o `id`. Um `<div id="a"/>` e dois irmãos na raiz voltam com a página inteira.
- **O `fresh` só se nota com dois blocos seguidos.** No primeiro bloco, a conferência do cache roda durante o morph,
  antes de a marca d'água subir. O e2e do `fresh` aplica dois blocos depois de a página passar da folga de 2 s, e
  falha sem o `fresh`.
- **O blog:** a nota de lista vazia entrou no bloco `posts`, para o bloco ter raiz única com e sem posts.
- **O demo:** o listener em fila `demo.export_ready_mail` é `sensitive`, porque o evento leva o endereço.
- **O `rwfw new module`** monta o `listeners.rs` com `replace`, e não com `format!`: o exemplo tem SQL, e o
  `sql_guard` recusa um `format!` com SQL que interpola.
- **O gate:** o `check-sqlite-only` continua vermelho em `tests/sql.rs:241` e `tests/schedule.rs:1413`, que o R24 não
  tocou; o mesmo do R23.

## Alternativas descartadas

- **Turbo-stream renderizado uma vez e mandado a todos** (o "quando quiser" da rodada 4). O HTML sairia com o contexto
  de quem dispara; no worker, sem usuário, sem permissões e sem `_csrf`. Vazaria o que o papel de um ouvinte não
  deixa ver, e dois apps têm HTML por papel no mesmo pedaço. Também não cabe nos 8 KB do NOTIFY: precisaria de tabela
  de saída, de ordem entre mensagens e de cuidado com `<script>` no `<template>`. Nenhum app emite turbo-stream hoje
  (escolha 1).
- **Renderizar por audiência**, uma vez por papel. Dividiria o canal por papel e obrigaria a reconferir a troca de
  papel. O Phoenix documenta o custo de "codificar N vezes".
- **Poupar a aba autora pelo request-id do Turbo**, como o turbo-rails, com o `origin` no barramento e o pulo pelo
  `Turbo.session.recentRequests`.
  - Quem ouve o canal vê o id e pode reusá-lo num pedido seu para fazer a aba de outra pessoa pular uma mudança.
  - A aba pula também quando a resposta não trouxe a mudança: 204, turbo-stream, formulário em frame, POST abortado,
    rede caída depois do commit.
  - E não poupa o caso comum: o redirect para outra página que ouve o canal abre o stream com o "mudou desde", sem id.
  - O desenho seguro existe, mas custa cerca de 400 linhas em cinco camadas, e um erro nele deixa a página velha
    (escolha 4). Ver "Fora do R24".
- **Poupar a aba por um id de aba** (`X-Rwfw-Tab` em todo pedido, como o `X-Socket-ID` do Laravel). Pouparia também
  o que a aba não viu, e pediria um cabeçalho novo em todo pedido.
- **Listeners "depois do commit" em memória**, o padrão do Laravel for Rust. O rwfw não tem gancho de commit fora do
  `ScopedDb`, e o que roda em memória se perde no crash. O listener em fila faz o mesmo papel, com retry.
- **Um enum sobre as quatro conexões no `EventContext`.** O `begin()` de todas devolve um `DatabaseTransaction`, e
  embrulhá-lo é mais simples. Um `&dyn ConnectionTrait` compila, mas não entra em `&impl ConnectionTrait`.
- **`Events` com o estado dentro, ou `state.events.dispatch(&state, ..)`.** O primeiro forma um ciclo de `Arc`; o
  segundo é fácil de errar.
- **Nome padrão do listener pelo `module_path!()`.** Mover o arquivo renomearia o job em silêncio, e trocar `::` por
  `.` em `const` pede uma função à mão. O `#[job]` já exige o nome.
- **Fake de eventos que corta os listeners.** Esconde o efeito e o broadcast. O rwfw testa com a fila real, e o
  gravador basta.
- **Debounce no servidor** (os 0,5 s do turbo-rails). Já há três coisas que juntam:
  - o NOTIFY do Postgres junta as mensagens iguais de uma transação;
  - o laço do stream junta o lote;
  - o `stream.js` tem o disjuntor.

  Além disso, o debounce trailing do turbo-rails segura o refresh durante uma rajada contínua (#623).
- **O pedaço pelo `Turbo-Frame` do R03.** Os links dentro do frame navegariam dentro dele.
- **Um GET por bloco.** Um pedido só serve todos os blocos de um refresh, com uma renderização da página.
- **Bloco com vários elementos na raiz.** O morph do `replace` insere a cada refresh o que não casa com o alvo, e o
  DOM cresce sem fim.
- **Trilha de eventos gravada pelo framework** (escolha 3).

## Fora do R24

**Vão para "Ainda não discutido" do ROADMAP:**

- **A aba autora poupada** (escolha 4). O desenho seguro fica registrado:
  - o request-id é selado por HMAC com a chave dos streams;
  - a página guarda, em cada `<rwfw-stream>`, o selo do pedido que a renderizou (o GET do redirect leva o mesmo
    `X-Turbo-Request-Id`);
  - o `rwfw-refresh` leva o selo só quando todas as mensagens do lote vieram do mesmo pedido;
  - a memória do barramento guarda a origem dos avisos da janela de 2 s, para o refresh da abertura;
  - o `stream.js` pula só quando o selo é o da página.

  Volta quando um app medir o refresh duplo como problema.
- **O turbo-stream renderizado no servidor e mandado pelo barramento.** Volta quando um app precisar mandar a mesma
  mudança a milhares de abas e o GET por aba pesar.
- **A trilha de eventos (`rwfw_events`).** Volta quando dois apps quiserem a mesma auditoria pronta.

**Ficam fora, sem item no ROADMAP:**

- listener curinga (todos os eventos) e ordem configurável;
- `on_dead` de listener em fila;
- `broadcast_when`: o app decide antes de disparar;
- o `origin` no `streams::Data`.

**Ficam para outros itens:** WebSocket (R25) e notificações (R26, que usa os eventos).

## O que fica aberto

- **O `detail.render` embrulhado por um ouvinte no próprio `<turbo-stream>`.** A leitura do Turbo 8.0.13 diz que
  funciona (`turbo.min.js:6963-6972`, `:7084-7088`). Conferir na etapa 4, com o e2e.
- **O savepoint que falha numa transação abortada.** O `commit()` aninhado do SeaORM consome a transação. Conferir que
  o `dispatch` consegue o `ROLLBACK TO SAVEPOINT` depois disso, e se não, conferir antes com um `SELECT 1`. Isso vai
  num teste do Postgres na etapa 1.
- **A marca dos registros na volta da requisição:** como o `dispatch` reconhece o `ScopedDb` da requisição. O
  `RequestSlot` é o candidato. Conferir na etapa 2.
- **A conferência "um só elemento com esse `id`" sem um leitor de HTML:** conta as duas formas de aspas. Se não
  bastar, um leitor pequeno de tags.

## Release

0.1.0-alpha.26. O que pode mudar para quem já usa:

- O `Vary` das páginas passa a `Turbo-Frame, X-Rwfw-Block`. Um teste que compara o cabeçalho quebra; no rwfw são
  `rwfw-app/tests/frames.rs` e os testes do `extractor.rs`.
- O `rwfw-refresh` pode levar `{"c":[…]}` no `data`. Quem lia o `data` à mão (ninguém, no levantamento) vê o formato
  novo.
- A resposta ao refresh (`X-Rwfw-Refresh`) sai com `Cache-Control: private, no-store`.
- `#[job(name = "listener:…")]` passa a ser recusado.
- Um app que ganha o primeiro listener em fila precisa de worker (`refuse_without_worker`).

## Testes

- **Macros** (`rwfw-core/tests/ui`, `trybuild`):
  - o derive: parâmetro que não é campo, mais de 8 `broadcast`, `id` de campo que não existe, enum, tupla e genérico;
  - o listener: sem nome, assinatura errada;
  - `#[job(name = "listener:x")]`.

  O limite do nome é testado no `valid_job_name`.
- **Dispatch:**
  - a ordem (listeners, fila, publicação);
  - o erro de um listener desfaz os anteriores, não enfileira e não publica;
  - o handler que engole o erro do `dispatch` mantém a escrita sem os efeitos dos listeners;
  - o rollback do `ScopedDb` no Postgres desfaz listener, job e mensagem;
  - o mesmo no SQLite, com `db.scope().begin(&state.db)`;
  - o pool e o `ScopedDb` do SQLite publicam depois do commit da transação própria;
  - o listener que engole `unique_violation` no Postgres dá `Aborted`, e a transação volta a servir;
  - a profundidade 8, na transação e pela fila;
  - o `AppError` do listener chega igual à resposta;
  - o tamanho do evento é recusado antes de qualquer efeito;
  - o listener com job desligado é pulado.
- **Fila:**
  - o listener em fila vira job com o escopo e a profundidade;
  - o `drain` o roda;
  - o `listener:` reservado no registro;
  - dois listeners com o mesmo nome param o boot.
- **Gravador:**
  - os desfechos (feito, desfeito pelo listener, desfeito pela requisição);
  - `assert_dispatched_undone`;
  - `assert_listener_queued`.
- **Lote:**
  - dois canais num refresh;
  - a lacuna, a abertura e o `finish` dão `data: 1`;
  - 33 canais dão "tudo".
- **Pedaço:**
  - bloco de raiz única com `id`;
  - bloco num `if` falso;
  - bloco com dois elementos na raiz;
  - `id` repetido na página;
  - bloco que muda a cada render;
  - dois blocos num pedido;
  - cabeçalho inválido;
  - `turbo-visit-control`;
  - status 422;
  - `View::fragment`;
  - o `Vary` e o `Cache-Control`.
- **`stream.js`**, no e2e do Chromium (`crates/rwfw-app/tests/e2e.rs`, `chromiumoxide`), com um módulo de teste
  como o `LivePages` do R23:
  - o `data` `1` e o JSON;
  - o devido em lote;
  - a escolha entre página e blocos;
  - o `fresh` depois de um bloco;
  - a guarda do formulário presa e solta;
  - a geração descartando a resposta velha.
- **e2e (Chromium):** os três casos do item 10.
- **Dogfood:** os testes do blog e do demo com `app.events()`, `app.bus()`, `app.jobs().drain()` e `app.mail()`.

## Pronto quando

- O blog dispara `PostCreated`, `PostUpdated` e `PostDeleted`. A outra aba recarrega só a lista, no Chromium.
- O demo termina a exportação com um evento, um listener na transação e um em fila, com teste.
- O listener que engole um erro SQL é pego no Postgres.
- `rwfw docs events` serve o guia, e a skill `rwfw-events` vai no `agents sync`.
- O gate passa inteiro:
  - fmt e clippy;
  - testes em SQLite e em Postgres;
  - e2e;
  - vendor e smoke.

## Etapas

1. **O evento e os listeners na transação.** O derive, o trait, o `ChannelUse.owner`, `state.dispatch`, o `EventDb`,
   o savepoint, o `Aborted`, a profundidade, o `#[listener]` e o boot. Testes em SQLite e em Postgres.
2. **Os listeners em fila e o `app.events()`.** O `ListenerJob`, o prefixo reservado, o gravador com desfecho e a marca
   no `scope_middleware`. Testes.
3. **O lote no stream e as guardas do `stream.js`.** O `data` com canais, o devido em lote, a guarda do formulário e a
   geração. Testes.
4. **O pedaço.** O `X-Rwfw-Block` no `View`, a aplicação no `stream.js` e o `fresh`. Testes.
5. **O blog, o demo e o e2e.**
6. **A documentação**, as skills, o `rwfw new module`, o CHANGELOG, o UPGRADING e o ROADMAP.
