# R24 — Eventos: `#[derive(Event)]`, a aba autora poupada, o pedaço por aba e os listeners

Status: rascunho de 20/12/2026, para revisão. Depende do R04 (morph) e do R23 (canais), prontos na 0.1.0-alpha.25.

Levantamentos em `~/trabalho/rwfw/r24/`: `pesquisa-codigo.md`, `levantamento-apps.md`, `pesquisa-referencias.md`.
Escolhas do Bruno em `escolhas.md`.

## Em uma página

Um evento é uma struct com `#[derive(Event)]`. O app o dispara depois da escrita, na mesma conexão:

```rust
#[derive(Event, Serialize, Deserialize)]
#[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board")]
pub struct OrderShipped {
    pub order_id: i64,
    pub carrier: String,
}

state.events.dispatch(&db, OrderShipped { order_id, carrier }).await?;
```

O `dispatch` faz três coisas, nesta ordem, na conexão que recebeu:

1. roda os listeners **na transação** (`#[listener]`), um depois do outro. O erro de um para tudo, e com o
   `ScopedDb` do Postgres a escrita volta;
2. enfileira os listeners **em fila** (`#[listener(queued)]`), cada um como um job do R19, que só existe se o
   commit acontecer;
3. publica no barramento uma mensagem por canal de `broadcast`. A página que ouve o canal faz o refresh por morph,
   como no R23.

Três coisas mudam no que a página recebe:

- **A aba que fez a mudança não recarrega de novo.** A mensagem leva o request-id do Turbo da requisição que a
  causou, e o `stream.js` pula o refresh quando o id é de um pedido da própria aba.
- **A página pode pedir só um pedaço.** `<x-stream :channel="channel('blog.posts')" block="posts" />` faz a aba
  buscar só o bloco `posts` do template, com a própria sessão, e aplicá-lo por morph.
- **O refresh diz quais canais mudaram.** É o que permite o pedaço e o pulo.

O turbo-stream renderizado no servidor e mandado a todos **não** entra (escolha 1).

## Escolhas da entrevista (20/12/2026)

1. **O que a página recebe:** refresh por morph por padrão; a página pode limitar um `<x-stream>` a um pedaço,
   que a aba busca com a própria sessão e aplica por morph. Sem HTML no barramento. Muda a decisão da rodada 4 do
   ROADMAP ("quando quiser, o evento manda turbo-streams específicos").
2. **Listeners:** na transação e em fila.
3. **Trilha de eventos gravada pelo framework:** fora do R24.

## O que acontece hoje

### No rwfw

- `Message` tem `channel`, `id` e `origin` (`bus/mod.rs:68-106`). O `origin` existe desde o R18 para o request-id
  do Turbo, validado em `[A-Za-z0-9_-]`, de 1 a 64 bytes (`valid_origin`, `:153`), e vai no JSON do NOTIFY como
  `o` (`bus/wire.rs`). **Nada o preenche nem o lê**: o `BUS.md` diz que nada do rwfw o usa ainda.
- O laço do stream (`streams/machine.rs:466-473`) junta as mensagens de um canal num refresh e **as descarta**: o
  `rwfw-refresh` sai com `data: 1` (`refresh_event`, `:56`). O `stream.js` ignora o `data` (`refreshEvent`,
  `stream.js:352`).
- O `stream.js` aplica o refresh com `fetch(location.href)` e `Turbo.visit(.., {action: "replace", response})`
  (`:515-535`). Não passa pelo `Session#refresh` do Turbo, que é onde o Turbo confere o `request-id`.
- O Turbo 8.0.13 vendorado manda `X-Turbo-Request-Id` em todo `fetch` dele (visita, formulário, frame, prefetch) e
  guarda os 20 últimos ids em `Turbo.session.recentRequests` (`turbo.min.js:756-770`, `:5697`). Nenhum middleware do
  rwfw lê o cabeçalho.
- Não existe listener, observer nem `after_commit`. O `enqueue_in` (`jobs/enqueue.rs:286`) enfileira na conexão
  dada: o job só existe se o commit acontecer.
- O R03 responde a um pedido com `Turbo-Frame: x` só com o bloco `x`, se ele contém `<turbo-frame id="x">` e
  aparece igual na página renderizada (`renderer.rs:443-515`). A segunda condição impede que um bloco dentro de um
  `if` falso saia sozinho.
- `TurboStream` (`view/turbo.rs`) existe para respostas HTTP; o HTML entra cru. O R24 não o muda.
- O componente reativo (`reactive/`) responde ao próprio POST com um `replace`; não usa o barramento.

### Nos apps (levantamento de 20/12)

- **Nenhum emite `<turbo-stream>`.** Dois têm HTML que muda por papel no mesmo pedaço: o botão de ack só do admin
  no vizzita, o "Executar no dev" só de quem gerencia no clia. Três não têm HTML do servidor na parte viva.
- **O efeito depois da escrita está espalhado nos handlers em quatro apps**: auditoria em ~35 pontos no coffrebox,
  `record_event` em ~19 no clia, e-mail e jobs por `kind` no lettrebox, o broadcast copiado em duas rotas do clia
  (uma rota nova que esqueça fica muda).
- **A aba autora recarregaria duas vezes em três apps**: redirect e refresh no lettrebox e no vizzita; o
  `task.updated` volta à aba que mandou o `fetch` no clia.
- **A fila do lettrebox já é um listener em fila sem o nome** (`kind`, payload, tentativas).
- Sininho, notificação no banco, webhook de saída: nenhum app tem (o R26 vai criar).

## Quem usa

| App | O que ganha |
|---|---|
| lettrebox | `MailboxProvisioned`, `DomainVerified`, `InvoicePaid` como eventos; os jobs por `kind` viram listeners em fila; a lista de caixas por `block`; a aba que criou a caixa não recarrega duas vezes |
| vizzita api-broker | alertas de saldo e o ack como evento; o ack sem refresh duplo; o worker-cloud recebe o `origin` no `streams::Data` |
| clia | `record_event` vira listener na transação; o `task.updated` com o `origin` (a aba que despachou se reconhece); o broadcast deixa de ser esquecível |
| coffrebox | auditoria como listener na transação; o `origin` no `streams::Data` (os SDKs já comparam a revisão) |
| neodrive | nada no servidor por ora |

## O que muda

### 1. O evento: `#[derive(Event)]`

```rust
use rwfw_core::prelude::*; // Event, listener

#[derive(Event, Serialize, Deserialize)]
#[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board", id = order_id)]
pub struct OrderShipped {
    pub order_id: i64,
    pub carrier: String,
}
```

- **`broadcast = "padrão"`**, repetível. Cada `{param}` é um campo da struct: o derive confere na compilação, com
  as regras do `channel!` (`pattern_params`, `rwfw-macros/src/channel.rs:57`), e erra no span do literal se um
  parâmetro não é campo. O valor de cada campo vai codificado como no `channel!` (`streams::__channel`); o campo
  precisa ser `Display`.
- **O boot confere o canal** como confere o `channel!`: o derive registra o mesmo `ChannelUse` por `inventory`, e o
  padrão que não está declarado num `channels.rs` para o boot com o texto que sugere o mais parecido. Nada muda no
  core para isso.
- **`id = campo`** (opcional): o `id` da mensagem, que a página ignora e o `streams::Data` repassa ao cliente (a
  revisão do coffrebox, por exemplo). Sem ele, o `id` vai vazio.
- **Sem `broadcast`**, o evento só roda listeners.
- **`name = "shop.order_shipped"`** (opcional): o nome nos logs e nos testes. Sem ele, o caminho do tipo
  (`shop::events::OrderShipped`).
- `Serialize + Deserialize` só são exigidos quando o evento tem listener em fila (item 4): o código que o
  `#[listener(queued)]` gera põe o limite.
- O derive implementa o trait `Event` (`NAME`, `broadcasts(&self) -> Result<Vec<Message>, ChannelError>`). Escrito
  à mão, o trait serve igual, sem a conferência do boot.
- **Onde mora:** `src/events.rs` do módulo, por convenção (`docs/MODULES.md`).

### 2. Disparar: `state.events.dispatch(&db, evento)`

```rust
state.events.dispatch(&db, OrderShipped { order_id, carrier: carrier.clone() }).await?;
```

- **`db`** é o mesmo leque do `enqueue_in`: o `ScopedDb` da requisição, uma `ScopedTransaction`, uma
  `DatabaseTransaction` ou o pool (`state.db`). O trait é o `JobConnection` do R19, sem trait novo.
- **A ordem:**
  1. calcula as mensagens dos `broadcast` (um `ChannelError` para tudo antes de rodar qualquer coisa);
  2. roda os listeners na transação, em ordem de nome, um de cada vez; o primeiro erro para e volta;
  3. enfileira os listeners em fila (`enqueue_in` na mesma conexão);
  4. publica as mensagens (`publish_in` na mesma conexão).
  A publicação vem por último: se um listener falha, nada sai, nem no barramento de memória.
- **O que garante cada conexão:**
  - **Postgres, com o `ScopedDb` da requisição ou uma transação:** tudo ou nada. Os listeners rodam na transação,
    o job e o NOTIFY saem no commit, e o rollback (`AppError` ou 5xx) desfaz tudo.
  - **Postgres, com o pool:** cada passo vale sozinho, como o `enqueue_in` e o `publish_in` no pool.
  - **SQLite:** o `ScopedDb` não abre transação (`scope/request.rs`, `Scoping::pool`), então cada comando vale
    sozinho. Para o erro de um listener desfazer a escrita, a escrita e o `dispatch` vão num `db.begin()`. O
    barramento de memória entrega na hora (a exceção do R23 continua).
- **O erro:** `EventError` (`Channel`, `Listener { name, error: AppError }`, `Queue`, `Bus`), com `From` para
  `AppError`. O `AppError` de um listener passa como está (um 409 do listener vira o 409 da resposta); o resto vira
  500.
- **Um evento disparado de dentro de um listener** usa `ctx.dispatch(outro)` (item 3), na mesma conexão. Uma
  profundidade acima de 8 é erro (`EventError::Depth`), para pegar o ciclo.
- **`state.events`** é o `Events` do `AppState`, ao lado de `state.jobs` e `state.bus`.

### 3. Listeners na transação: `#[listener]`

```rust
#[listener]
async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let order_id = event.order_id;
    sql!("INSERT INTO shop_audit (order_id, action) VALUES ({order_id}, 'shipped')")
        .execute(ctx.db())
        .await?;
    Ok(())
}
```

- Descoberto por `inventory`, como o `#[job]`: qualquer módulo linkado. **Onde mora:** `src/listeners.rs`, por
  convenção.
- **O nome** é o caminho da função com `.` (`shop.listeners.record_shipment`), ou `#[listener(name = "…")]`. O
  boot recusa dois listeners com o mesmo nome.
- **`EventContext`:** `db()` (a conexão do dispatch, um tipo fechado que implementa `ConnectionTrait` por
  delegação, porque o `ConnectionTrait` do SeaORM não serve como `dyn`), `state()`, `origin()` (o request-id, se
  houver), `scope()` (o do `ScopedDb` ou da `ScopedTransaction`) e `dispatch(evento)`.
- **A ordem entre listeners** é a do nome. Quem precisa de ordem chama um do outro.
- O guia avisa: o listener na transação segura as travas das linhas enquanto roda. Nada de HTTP nem de e-mail aqui;
  isso é do listener em fila.

### 4. Listeners em fila: `#[listener(queued)]`

```rust
#[listener(queued, queue = "mail", attempts = 5)]
async fn email_customer(event: OrderShipped, ctx: JobContext) -> Result<(), JobError> {
    // roda no worker, depois do commit, com retry
    Ok(())
}
```

- O macro gera um job oculto do R19 que leva o evento serializado. O nome do job é `listener:<nome do listener>`
  (`[a-z0-9_.:-]`, até 100 bytes, conferido na compilação). As opções (`queue`, `attempts`, `backoff`, `timeout`,
  `unique`) são as do `#[job]`.
- **O job herda o escopo** da conexão do dispatch (`enqueue_in` faz isso), então um tenant do R17 segue para o
  worker.
- **Renomear ou mover o listener** muda o nome do job, e as linhas que já estavam na fila com o nome velho viram
  tipo desconhecido. O guia manda fixar `name = "…"` antes de mover.
- O listener em fila **não tem `origin`** no evento que ele mesmo disparar: um job não é requisição. É o que se quer:
  a aba autora não viu esse efeito e deve recarregar.
- O painel e os comandos de jobs mostram esses jobs como os outros.

### 5. A aba autora: o request-id

**No servidor:**

- O middleware da requisição lê `X-Turbo-Request-Id`. Se passa no `valid_origin`, ele fica num task-local da
  requisição, como o relógio (`clock.rs:20`). Um id fora do formato é ignorado.
- **`Bus::publish` e `publish_in` põem esse id na mensagem que não tem `origin`.** Vale para o `dispatch` e para
  quem publica à mão (o blog, os apps que adotaram o R23): é o padrão do turbo-rails, em que todo refresh publicado
  durante a requisição leva o id dela. `Message::with_origin(..)` explícito continua mandando.
- O task-local não atravessa `tokio::spawn` nem chega ao worker: o que roda fora da requisição publica sem id.
- `rwfw_core::streams::request_origin() -> Option<String>` lê o id, para quem precisa (um log, um cliente que o
  devolve).

**No stream (item 6):** o `rwfw-refresh` leva os ids do lote, só quando **todas** as mensagens do lote trouxeram
id.

**No `stream.js`:** antes de buscar, confere cada id em `Turbo.session.recentRequests`. Se todos estão lá, a mudança
foi desta aba, e a resposta do próprio pedido (o redirect, a página) já trouxe a página nova: o script **não busca**,
só avança a marca d'água para o `id` do evento (senão a próxima reabertura acharia a página velha). Sem
`Turbo.session.recentRequests` (outro Turbo), não pula.

**Os limites, que o guia diz:**

- **20 ids.** O Turbo guarda os 20 últimos pedidos dele, de qualquer tipo. Numa página com muitos frames ou prefetch,
  o id do formulário pode sair antes de a mensagem chegar; a aba recarrega uma vez a mais, que é o comportamento de
  hoje.
- **Só o que passa pelo `fetch` do Turbo.** Formulário com `data-turbo="false"`, `fetch` próprio do app e o
  `reactive.js` não mandam o cabeçalho. O `reactive.js` fica assim de propósito: a ação reativa só redesenha o
  componente, e o resto da página que ouve o canal deve recarregar.
- **A resposta tem de trazer a mudança.** Um POST que responde 204, ou um turbo-stream que não mostra tudo, deixa a
  aba autora sem a mudança, porque ela pula o refresh. A regra é a do Turbo: responda com redirect.
- **Duas abas da mesma pessoa:** só a que fez o pedido pula.

**A guarda do formulário em curso.** O `stream.js` adia o refresh enquanto um formulário do Turbo está em curso
(`turbo:submit-start` até `turbo:submit-end`), além da visita em curso que ele já espera. Sem isso, um refresh de
outra pessoa durante o envio aborta o redirect do formulário e o flash dele (o bug que o Turbo corrigiu depois do
8.0.13, hotwired/turbo#1590, PR #1606).

### 6. O lote no stream e o `rwfw-refresh` com dados

O laço da página (`machine.rs`) passa a guardar o lote que o `due_at` acumula:

- **os canais** das mensagens (o nome, como a conexão os assinou);
- **os origins**, enquanto todas as mensagens trouxerem um (até 20 ids distintos; o 21º envenena o lote);
- **"tudo"**, quando o refresh vem de uma lacuna (`Delivery::Gap`), do "mudou desde" da abertura ou de uma
  reconferência.

O `rwfw-refresh` sai com esse lote no `data`:

```text
event: rwfw-refresh
id: 1797785388252
data: {"c":["shop.board","shop.orders.42"],"o":["5f0c…"]}
```

- Sem `c`: tudo mudou (refresh da página inteira). Sem `o`: não pula.
- O `data: 1` de antes continua válido e quer dizer "tudo, não pula". Um `stream.js` velho ignora o `data`; um
  servidor velho manda `1`. O protocolo continua 1.
- O lote some quando o refresh sai, como hoje.
- **No `streams::Data`** (fora do navegador), cada mensagem ganha `"origin"` quando tem: um cliente que manda o
  próprio `X-Turbo-Request-Id` reconhece o eco da própria escrita (o `task.updated` do clia, o push do neodrive).

### 7. O pedaço por aba: `<x-stream block="…">`

```html
{% block posts %}
<div id="posts" class="space-y-4">
  {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
</div>
{% endblock %}

<x-stream :channel="channel('blog.posts')" block="posts" />
```

- **O nome do bloco é também o `id` do elemento** que o pedaço substitui. O nome segue a regra dos blocos do
  MiniJinja (`[A-Za-z_][A-Za-z0-9_]*`, `is_block_name`).
- O `<x-stream>` repassa o `block` ao `<rwfw-stream>` (`__attrs`); o componente não muda.
- **Quem decide é a página, não o evento.** Duas páginas que ouvem o mesmo canal escolhem cada uma o seu pedaço, ou
  a página inteira.

**No `stream.js`:** um refresh com canais `c` olha os `<rwfw-stream>` desses canais.

- Se todos têm `block`, busca só esses blocos: `GET location.href` com `X-Rwfw-Refresh: 1` e
  `X-Rwfw-Block: a b` (os nomes, sem repetição, até 8). **Um pedido só**, para todos os blocos do refresh.
- Se algum não tem `block`, se o `c` falta ou se passa de 8 blocos: a página inteira, como hoje.
- Refreshes devidos se juntam: um bloco e "a página" dão "a página"; dois blocos dão os dois.

**No servidor (`View::render_status`):** com `X-Rwfw-Block` e sem `fragment` explícito nem `Turbo-Frame`, a página é
renderizada uma vez (`render_captured`) e cada bloco é conferido como o `Turbo-Frame` do R03 confere:

1. o bloco contém um elemento com `id` igual ao nome;
2. o bloco aparece igual na página renderizada (um bloco num `if` falso, num `for` ou fora do que esta pessoa vê
   não sai sozinho);
3. a página não pede recarga com `turbo-visit-control`.

Se todos passam, a resposta é cada bloco num `<template data-rwfw-block="nome">`, com o cabeçalho
`X-Rwfw-Block: a b`. Se um falha, a resposta é a página inteira, sem o cabeçalho, e o motivo vai ao log em debug.
Toda resposta do `View` passa a ter `Vary: Turbo-Frame, X-Rwfw-Block`.

O handler roda inteiro (as queries da página são as mesmas); o ganho é o HTML menor, o morph menor e o resto da
página intocado (um `<details>` aberto, o scroll de uma lista, o estado de um controller fora do bloco).

**De volta ao `stream.js`:**

- Com o cabeçalho, aplica cada bloco por morph no elemento do mesmo `id`, pelo `Turbo.renderStreamMessage` com um
  `<turbo-stream action="replace" method="morph" target="nome">` montado com o pedaço que a própria aba buscou. A
  proteção do campo com foco e do campo alterado vale, porque esse morph dispara o mesmo
  `turbo:before-morph-element` (`turbo.min.js:3362`).
- Sem o cabeçalho (a página inteira, um redirect para o login, um 4xx com página), aplica como o refresh de hoje.
- Um `id` que a página não tem dá a página inteira e um aviso em dev.
- O disjuntor (5 em 10 s), o backoff e a marca d'água valem igual.

**Por que não o `Turbo-Frame` do R03:** o bloco teria de ser um `<turbo-frame>`, e os links dentro de um frame
navegam dentro dele. O cabeçalho próprio usa a mesma conferência sem mudar a navegação.

### 8. O blog, o demo e o dogfood

- **Blog:** `PostCreated { post_id }` com `#[event(broadcast = "blog.posts", id = post_id)]` no `src/events.rs`. O
  handler troca o `channel!` + `publish` pelo `dispatch`. A lista vai num `{% block posts %}` e o `<x-stream>` ganha
  `block="posts"`. A aba que criou o post é poupada; as outras recarregam só a lista.
- **Demo:** o job de exportação termina com `ExportFinished { id }` (`broadcast = "demo.exports.{id}"`), disparado
  no `ctx.db()` do job (sem origin). Um listener na transação grava o fim numa coluna, e um em fila manda o e-mail
  "a exportação está pronta" pelo R22 (o teste o vê em `app.mail()`). O progresso continua por `publish`: é dica, não
  fato.
- **e2e (Chromium):** duas abas no blog; a que cria o post não faz o GET de refresh e a outra faz, só do bloco; um
  campo digitado fora do bloco fica intacto.

### 9. Os testes do app

- **`app.events()`** grava todo `dispatch` do app de teste, com o evento tipado (o `dispatch` move o evento para o
  gravador depois de usá-lo, sem exigir `Clone`):
  - `assert_dispatched::<E>()`, `assert_dispatched_where::<E>(|e| ..)`, `assert_dispatched_times::<E>(n)`,
    `assert_not_dispatched::<E>()`, `assert_nothing_dispatched()`;
  - `assert_listener_queued("shop.listeners.email_customer")` lê a fila.
- **Os listeners rodam de verdade**, como os jobs do R19 na tabela real: os na transação rodam na requisição, os em
  fila com `app.jobs().drain()`. Não há fake que corte listeners (o `Event::fake` do Laravel corta e o broadcast
  some junto; o PR #48705 dele mostra o teste que isso engana).
- O gravador grava no `dispatch`, mesmo que a requisição volte depois. Para "o que chegou às páginas", o teste olha
  `app.bus()`, que no Postgres só vê o que comitou.
- **Stream:** `TestRequest::turbo_request_id("abc")` manda o cabeçalho; `StreamEvent::channels()` e `origins()` leem
  o `data` do `rwfw-refresh`; `assert_refresh()` devolve o evento.
- **Pedaço:** `TestRequest::blocks(&["posts"])` manda `X-Rwfw-Refresh` e `X-Rwfw-Block`;
  `TestResponse::block("posts")` devolve o nó do pedaço, e `assert_full_page()` confere que veio a página.
- O `TESTING.md` repete o aviso do R23: um evento com `broadcast` num binário de teste obriga o app daquele binário
  a declarar o canal (`inventory`).

### 10. Boot e erros

- Canal de `broadcast` não declarado: para o boot (o texto do `channel!`, com o tipo do evento no lugar do arquivo).
- Dois listeners com o mesmo nome: para o boot, com os dois caminhos.
- Nome de listener em fila fora de `[a-z0-9_.:-]` ou acima de 100 bytes: erro de compilação.
- `#[listener]` com assinatura errada: erro de compilação apontando o argumento.
- Sem config nova.

### 11. A documentação

- **`docs/EVENTS.md`** novo (`rwfw docs events`): o evento, o `dispatch` e o que cada conexão garante, os dois
  listeners, a aba autora e os limites, o pedaço, os testes.
- **`docs/STREAMS.md`:** o `block`, o `rwfw-refresh` com dados, a aba autora, o `origin` no `streams::Data`.
- **`docs/BUS.md`:** o `origin` passa a ser usado e é posto sozinho durante a requisição.
- **`docs/JOBS.md`:** os jobs `listener:*`.
- **`docs/MODULES.md`:** `src/events.rs` e `src/listeners.rs`.
- **`docs/TESTING.md`:** `app.events()`, os ajudantes do stream e do pedaço.
- **Skills:** `rwfw-events` nova; `rwfw-streams`, `rwfw-module` e `rwfw-testing` atualizadas; o `block.md` ganha a
  regra "o que outro código faz depois de uma escrita é listener de um evento, não uma chamada copiada nos
  handlers".
- **CHANGELOG** e **UPGRADING** da 0.1.0-alpha.26; **ROADMAP**: a linha do R24, a decisão "Eventos (R24)" da rodada
  4, e em "Ainda não discutido" a trilha de eventos e o turbo-stream renderizado no servidor, cada um com a condição
  que o traz de volta.

## Mensagens

| Onde | Texto |
|---|---|
| boot, canal não declarado | `event shop::events::OrderShipped broadcasts on "shop.orders.{order_id}", which no channels.rs declares; did you mean "shop.order.{id}"?` |
| boot, nome repetido | `two listeners are named "shop.listeners.notify": shop::listeners::notify and shop::admin::notify; give one #[listener(name = "…")]` |
| compilação, parâmetro | `"{order}" is not a field of OrderShipped; the fields are order_id, carrier` |
| dispatch, profundidade | `events dispatched from listeners went 8 deep (OrderShipped → …): a listener dispatches an event that leads back to it` |
| log debug, pedaço recusado | `full page for X-Rwfw-Block: block "posts" is not part of the rendered page` |
| dev, `stream.js` | `[rwfw-stream] block="posts" has no element with id="posts" on this page: the refresh takes the whole page` |

## Onde o código mora

| O quê | Onde |
|---|---|
| trait `Event`, `Events`, `dispatch`, `EventContext`, `EventError` | `crates/rwfw-core/src/events/` (novo) |
| derive `Event` | `crates/rwfw-macros/src/event.rs` (novo), reusa `channel::pattern_params` |
| `#[listener]` | `crates/rwfw-macros/src/listener.rs` (novo), no molde do `job.rs` |
| task-local do request-id | `crates/rwfw-core/src/streams/origin.rs` (novo), posto no middleware de escopo |
| `origin` posto no publish | `crates/rwfw-core/src/bus/mod.rs` (`publish_in`) |
| o lote e o `data` do refresh | `crates/rwfw-core/src/streams/machine.rs` |
| `X-Rwfw-Block` | `crates/rwfw-core/src/view/extractor.rs`, `view/renderer.rs` (`render_for_blocks`) |
| `stream.js` | `crates/rwfw-core/static/stream.js` |
| testes | `crates/rwfw-core/src/testing/events.rs` (novo), `testing/stream.rs`, `testing/request.rs`, `testing/response.rs` |

## Alternativas descartadas

- **Turbo-stream renderizado uma vez e mandado a todos** (o "quando quiser" da rodada 4): o HTML sai com o contexto
  de quem dispara, e no worker sem usuário, sem permissões e sem `_csrf`. Vaza o que o papel de um ouvinte não deixa
  ver (dois apps têm HTML por papel no mesmo pedaço). Não cabe nos 8 KB do NOTIFY e precisaria de tabela de saída,
  ordem entre mensagens e cuidado com `<script>` no `<template>`. Nenhum app emite turbo-stream hoje (escolha 1).
- **Renderizar por audiência** (uma vez por papel): divide o canal por papel e reconfere a troca de papel; o Phoenix
  documenta o custo de "codificar N vezes".
- **Poupar a aba por um id de aba** (`X-Rwfw-Tab` em todo pedido, como o `X-Socket-ID` do Laravel): não depende dos
  20 ids do Turbo, mas poupa também o que a aba não viu (o efeito de um listener, um pedido que respondeu 204) e
  pede um cabeçalho novo em todo pedido, inclusive os que não passam pelo Turbo. O request-id é o padrão do Turbo, e
  o `origin` do R18 foi feito para ele.
- **O request-id pelo `ScopedDb`:** não cobre quem escreve pelo `state.db` (o blog). O task-local cobre qualquer
  conexão dentro da requisição.
- **Listeners "depois do commit" em memória** (o padrão do Laravel for Rust): o rwfw não tem gancho de commit fora
  do `ScopedDb`, e o que roda em memória se perde no crash. O listener em fila faz o mesmo papel com retry.
- **Fake de eventos que corta os listeners:** esconde o efeito e o broadcast. O rwfw testa com a fila real; o
  gravador basta.
- **Debounce no servidor** (os 0,5 s do turbo-rails): o NOTIFY do Postgres já junta as mensagens iguais de uma
  transação, o laço do stream junta o lote, e o `stream.js` tem o disjuntor. O debounce trailing do turbo-rails
  segura o refresh durante uma rajada contínua (#623).
- **O pedaço pelo `Turbo-Frame` do R03:** os links dentro do frame navegariam dentro dele.
- **Um GET por bloco:** um pedido só serve todos os blocos de um refresh, com uma renderização da página.
- **Trilha de eventos gravada pelo framework** (escolha 3).

## Fora do R24

- Turbo-stream renderizado no servidor e mandado pelo barramento.
- A trilha de eventos (`rwfw_events`).
- Listener curinga (todos os eventos) e ordem configurável.
- `broadcast_when`: o app decide antes de disparar.
- WebSocket: R25. Notificações: R26, que usa os eventos.

## O que fica aberto

- **Aplicar o pedaço e saber quando acabou.** O Turbo 8.0.13 não exporta o `morphElements`. O caminho previsto é o
  `renderStreamMessage` com `replace`+`morph` e embrulhar o `detail.render` do `turbo:before-stream-render` para
  saber o fim e voltar o `applying` a falso. Conferir na etapa 2.
- **O `EventContext::db()`:** um enum que delega o `ConnectionTrait` às quatro conexões. Conferir que o `sql!` e
  os repositórios aceitam esse tipo sem cópia.
- **O nome padrão do listener em fila** sai do `module_path!()`: conferir o limite de 100 bytes em módulos fundos.
- **A ordem entre os blocos e o refresh inteiro** quando um chega no meio do outro: a regra prevista é "o inteiro
  vence", como o "tudo" do lote.

## Release

0.1.0-alpha.26. O que pode mudar para quem já usa o R23:

- **A aba que fez a mudança deixa de recarregar** quando a mensagem foi publicada durante a requisição dela. Um POST
  que responde 204 ou turbo-stream e contava com o refresh passa a precisar do redirect.
- O `rwfw-refresh` ganha `data` em JSON. Quem lia o `data` à mão (ninguém, no levantamento) vê o formato novo.
- `Vary` das páginas ganha `X-Rwfw-Block`.

## Testes

- **Macros:** parâmetro que não é campo; `broadcast` repetido; `id` de campo que não existe; listener com
  assinatura errada; nome de fila fora da regra (`trybuild`).
- **Dispatch:** a ordem (listeners, fila, publicação); o erro de um listener para os seguintes, não enfileira e não
  publica; o rollback do `ScopedDb` no Postgres desfaz listener, job e mensagem; a profundidade 8; o `AppError` do
  listener chega igual à resposta.
- **Origin:** o cabeçalho válido vira o `origin` das mensagens publicadas na requisição (pelo `dispatch` e pelo
  `publish` à mão); o inválido é ignorado; o job publica sem origin.
- **Lote:** dois canais e dois ids num refresh; uma mensagem sem id envenena; lacuna dá "tudo"; o `data: 1` antigo.
- **Pedaço:** bloco com `id`, bloco num `if` falso (página inteira), bloco sem o `id`, dois blocos num pedido,
  `turbo-visit-control`, o `Vary`.
- **Fila:** o listener em fila vira job com o escopo; o `drain` o roda; o nome com `name =`.
- **e2e (Chromium):** a aba autora não faz o GET; a outra faz só o do bloco; o campo fora do bloco fica; um refresh
  durante o envio de um formulário espera o fim.
- **Dogfood:** os testes do blog e do demo com `app.events()`, `app.jobs().drain()` e `app.mail()`.

## Pronto quando

- O blog cria o post com `dispatch`, a aba autora não recarrega e as outras recarregam só a lista, no Chromium.
- O demo termina a exportação com um evento, um listener na transação e um em fila, com teste.
- `rwfw docs events` serve o guia; a skill `rwfw-events` vai no `agents sync`.
- Gate verde: fmt, clippy, testes em SQLite e Postgres, e2e, vendor e smoke.

## Etapas

1. **A aba autora:** o task-local, o `origin` no publish, o lote no `machine.rs`, o `data` do refresh, o pulo e a
   guarda do formulário no `stream.js`, o `origin` no `streams::Data`; testes.
2. **O pedaço:** `X-Rwfw-Block` no `View` e no renderer, o `block` no `stream.js`; testes.
3. **O evento e os listeners na transação:** o derive, o trait, `state.events.dispatch`, o `EventContext`, o
   `#[listener]`, o boot; testes.
4. **Os listeners em fila e o `app.events()`;** testes.
5. **O blog, o demo e o e2e.**
6. **A documentação, as skills, o CHANGELOG, o UPGRADING e o ROADMAP.**
