# R23 — Canais: `<x-stream>` assinado, `channels.rs` por módulo, endpoint SSE único

Status: rascunho de 19/12/2026, antes da revisão adversarial. Saiu de três levantamentos
(`~/trabalho/rwfw/r23/pesquisa-codigo.md`, `levantamento-apps.md`, `pesquisa-referencias.md`) e de uma entrevista
com sete escolhas (`escolhas.md`), todas com a recomendação:

1. **Uma conexão por aba.** Um JS do rwfw junta todos os `<x-stream>` da página num `EventSource` só, para
   `/__rwfw/stream`. Ele reabre quando o conjunto de canais muda (navegação, morph, frame) e reconecta com espera
   crescente mesmo depois de uma resposta que não seja 200, como um 502 no deploy.
2. **A aba oculta fecha a conexão e confere na volta.** A conexão fecha pouco depois de a aba sumir. Na volta, se
   algum canal da página mudou nesse meio-tempo, a página faz o refresh na hora.
3. **Corta e reautoriza.** O logout comum passa a publicar o aviso, e as conexões daquela pessoa reconferem a
   sessão na hora. Toda conexão também reconfere a sessão e as regras de tempos em tempos e tem vida máxima. Quem
   perdeu o acesso recebe um refresh e cai no login ou no 403 da página. Isso troca o "checado ao conectar" do
   roadmap.
4. **Fora do navegador, uma função para a rota do app.** O protocolo vira uma função de biblioteca, usada pelo
   endpoint único e por qualquer rota do app que tenha autenticação própria (token de dispositivo, Bearer, JWT
   M2M) e escolha os canais. Nessa rota o evento sai como dado, `{canal, id}`, sem turbo-stream.
5. **Uma mensagem vira refresh por morph.** As que chegam juntas viram um refresh só. Os turbo-streams específicos
   e o `request-id` que poupa a aba que fez a mudança ficam para o R24.
6. **O canal se escreve com a função `channel()`**, no molde do `route()`:
   `<x-stream :channel="channel('orders.{id}', id=order.id)" />`. O boot confere o padrão contra o `channels.rs`.
7. **O `<x-stream>` e o `stream.js` vêm do framework**, sem cópia para o app. O app pode sobrescrever com arquivo
   próprio.

## O que acontece hoje

### No rwfw

- **O padrão de página ao vivo é escrito à mão.** O blog tem a rota `GET /blog/posts/stream`
  (`crates/modules/blog/src/routes/posts/stream.rs`). Ela assina `blog.posts` no barramento antes de devolver o
  `Sse`, manda um evento `rwfw-open` com `id: 0` e manda o refresh numa reconexão (`Last-Event-ID`) e numa lacuna.
  Também compara o `?total=` da página com a contagem atual e transforma cada mensagem no card do post. O
  `docs/BUS.md` ("Live pages over SSE") ensina esses cinco passos. O passo do `?total=` não tem forma genérica.
- **A página abre o stream com um `<turbo-stream-source>`.** Esse elemento do Turbo 8.0.13 abre um `EventSource`
  por elemento e só aplica o evento sem nome (`turbo.min.js:7112-7132`, `:5121-5126`). Ele não reage quando o `src`
  muda num morph, não trata erro e põe no DOM qualquer texto que chegue.
- **Nada declara quem pode ouvir um canal.** A rota do stream decide sozinha; a do blog é pública.
- **A conexão longa não sabe do logout.** Só os fluxos do R22a publicam `auth.sessions_revoked`
  (`crates/modules/auth/src/accounts.rs:315-327`). O logout comum só apaga a sessão (`routes/logout.rs:36-46`), e
  mudar papel ou permissão não publica nada.
- **No desligamento, o stream termina só porque o barramento fecha** (`process.rs:249-253`). Qualquer
  temporizador que o stream segure prende o dreno até `jobs.shutdown_secs`.
- **O `Sse` do axum não manda `X-Accel-Buffering: no`**, então um nginx na frente bufferiza o stream.
- **O livereload de dev abre um `EventSource` próprio em toda aba**, inclusive nas ocultas
  (`crates/rwfw-app/web/assets/dev-livereload.js`). Em HTTP/1.1 o navegador aceita seis conexões por servidor,
  somando todas as abas. O dev em `http://` e o Tauri falam HTTP/1.1.
- **Não há componente `<x-…>` do framework.** `lazy`, `poll`, `flash` e `field` são arquivos do app, que o
  `rwfw new app` copia. A varredura de componentes (`ComponentRegistry::scan_layered`, `view/tags.rs:64-97`) não
  lê os templates do framework.
- **O atributo de uma tag `<x-…>` não interpola `{{ }}`** (`view/tags.rs:404-409`; já registrado no
  `docs/specs/r07-rotas.md:182-184`). O `channel="orders.{{ order.id }}"` do roadmap não funciona.

### Nos apps

Nenhum dos cinco usa o SSE nem o barramento do rwfw. O que cada um faz, com detalhe em `levantamento-apps.md`:

| App | Hoje | O que pede |
|---|---|---|
| coffrebox | SDKs fazem polling com ETag (5 min, mínimo 30 s); sem Turbo; tirou o livereload porque as seis conexões se esgotavam | evento de dados, Bearer, corte na revogação |
| lettrebox | nada; a caixa `provisioning` só muda no reload | refresh por morph, publicar do worker e dos webhooks, conta fora da URL |
| neodrive | desktops fazem push e pull por cursor a cada 30 s com `x-device-token` | evento "puxe de novo" num canal da credencial |
| vizzita | o NOC e o worker fazem polling; o produto NestJS tem SSE com reautorização a cada 30 s e corte no logout | keep-alive abaixo de 120 s, `X-Accel-Buffering: no`, JWT M2M |
| clia | WebSocket próprio, sem reconexão | presença e bidirecional (fora do R23) |

## Quem usa

- **O app com páginas em Turbo:** uma lista, um painel ou uma página de status que mostra o que outras pessoas ou o
  worker mudaram. Exemplos: a caixa do lettrebox saindo de `provisioning`, os alertas do NOC do broker, o progresso
  do `demo.export`.
- **O app com clientes fora do navegador:** o desktop do neodrive, o SDK do coffrebox e o worker do broker. Hoje
  fazem polling; com a função de dados do item 10, ouvem "o índice mudou" e buscam na hora.
- **O dogfood:** o blog troca a rota própria pelo `<x-stream>`, e o `demo.export` ganha uma página de progresso.

## O que muda

### 1. Declarar canais: `channels.rs`

Cada módulo declara os padrões de canal que uma página pode ouvir e a regra de cada um, num `channels.rs` no molde
do `schedule.rs` e do `limits.rs`:

```rust
// crates/modules/shop/src/channels.rs
use rwfw_core::error::AppError;
use rwfw_core::stream::{Channels, Listen, rules::{anyone, can}};

pub fn channels(c: &mut Channels) {
    c.channel("shop.products", anyone);
    c.channel("shop.dashboard", can("shop.orders.view"));
    c.channel("shop.orders.{id}", order_owner);
}

/// Quem pode ouvir o pedido `{id}`: o dono, ou quem vê todos os pedidos.
async fn order_owner(l: Listen) -> Result<bool, AppError> {
    let Some(user) = l.user() else { return Ok(false) };
    if user.can("shop.orders.view") {
        return Ok(true);
    }
    let id: i64 = l.param("id")?;
    Ok(OrderRepository::new(l.state().db.clone()).owner_of(id).await? == Some(user.id))
}
```

- **O gancho:** `Module` ganha `fn channels(&self, c: &mut Channels) {}`, vazio por padrão, e `RwfwApp` ganha
  `.channels(fn)`. O boot chama os dois num laço como o dos limites, com o nome do módulo guardado para as
  mensagens (`app.rs:403-408`). O `rwfw new module` gera um `channels.rs` vazio.
- **O padrão:** segmentos separados por `.`. Cada segmento é literal, nos caracteres de canal do barramento
  (`[A-Za-z0-9_:-]`), ou um parâmetro inteiro, `{nome}`, com `nome` em `[a-z_][a-z0-9_]*`. Não existe parâmetro no
  meio de um segmento (`orders-{id}`). O valor de um parâmetro tem de 1 a 100 bytes em `[A-Za-z0-9_:-]`, sem
  ponto, e o nome inteiro segue o limite de 200 bytes do barramento.
- **O boot recusa:**
  - padrão inválido;
  - nome de parâmetro repetido no mesmo padrão;
  - o prefixo `rwfw.`, que é do framework;
  - o mesmo padrão declarado duas vezes;
  - **dois padrões ambíguos**, que casam o mesmo nome concreto (`shop.orders.{id}` e `shop.orders.recent`). Os
    dois têm o mesmo número de segmentos, e em cada posição um dos lados é parâmetro ou os dois literais são
    iguais. A mensagem dá os dois padrões e os módulos.
- **A regra** é `async fn(Listen) -> Result<bool, AppError>`. Um `Err` conta como recusa e vai para o log. As
  prontas ficam em `rwfw_core::stream::rules`:
  - `anyone`: qualquer um, com ou sem sessão;
  - `authenticated`: quem tem sessão;
  - `can("permissão")`: quem tem a permissão (o papel `admin` tem todas);
  - `nobody`: ninguém, para um canal que só a função de dados do item 10 serve e que se declara para o `channel!`
    do item 11.
- **O `Listen`** é dono do que carrega (clone barato), para a regra ser um `async fn` comum:
  - `user()`: o `CurrentUser` da sessão, carregado agora. Um `PendingUser` (o `auth.email_confirmation:
    required`) é ninguém, como no resto do rwfw;
  - `can(perm)`;
  - `param::<T>(nome)`: o valor do parâmetro, convertido como o `Path` converte. Um valor que não converte é
    recusa;
  - `channel()`: o nome concreto;
  - `state()`: o `AppState`.

  Para ler linhas de um tenant, a regra abre o escopo como qualquer trabalho fora de um request:
  `Scope::new().tenant(t).user(u).begin(&l.state().db)` (`docs/TENANCY.md:285-297`).
- **O tenant vai no nome do canal** quando importa (`accounts.{account}.mailboxes`), e a regra confere que o
  usuário pertence a ele. O `EventSource` não manda cabeçalho, e o endpoint único não tem parâmetro de rota: os
  resolvedores `from_path` e `from_header` não acham tenant ali. O `docs/BUS.md:587-589` já recomenda o tenant no
  nome.

### 2. O nome assinado e a função `channel()`

```jinja
<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />
```

- **`channel(padrão, **params)`** é uma função de template no molde do `route()` (`routes/template.rs:30-60`):
  - o padrão tem de estar declarado;
  - cada parâmetro tem de vir, e não pode sobrar nenhum;
  - o valor sai como texto (`order.id` vira `"42"`) e segue as regras do item 1;
  - sem tabela de canais (um renderer feito fora do `RwfwApp`), dá erro.

  O resultado é o **token** do canal: um texto seguro em atributo.
- **O token** é `base64url(json).base64url(mac)`. O JSON tem cinco campos:
  - `v: 1`;
  - `p`: o padrão;
  - `c`: o nome concreto;
  - `u`: o id do usuário do render, ou `null` sem sessão;
  - `t`: o instante em que o request da página chegou, em milissegundos do relógio do sistema.

  O `mac` é `HMAC-SHA256(subchave, json)`, conferido em tempo constante. A subchave é `HMAC(secret,
  "rwfw.streams")`, separada da chave reativa e da dos limites. Um token reativo não passa como token de canal, e
  vice-versa. A origem da secreta está no item 13.
- **O que o token prova:** que esta página, renderizada para este usuário, pediu este canal. Quem decide se a
  pessoa pode ouvir é a regra, rodada a cada conexão e reconferida depois. O nome não serve de autorização. A
  regra sai do padrão assinado, nunca de um parâmetro do cliente, o que fecha o buraco da issue #493 do
  turbo-rails (`pesquisa-referencias.md` §1.2, §10.1).
- **Sem prazo.** A URL de um `EventSource` é fixa, e a reconexão automática reusa o mesmo pedido. Um token com
  prazo venceria dentro da conexão. O `u` e a regra a cada conexão fazem o papel do prazo.
- **O `t`** é o instante em que o `View` do request nasceu, antes de o handler ler o banco. O item 6 usa esse
  instante para saber se a página está velha. Fora de um request, vale o instante do render. O relógio é o do
  sistema, não o `Clock` do app: um teste que congela o `Clock` não mexe nos streams.
- **O JSON não é cifrado.** O nome do canal e o id do usuário aparecem no HTML e na URL do stream, portanto no log
  de acesso. Vaza o mesmo que `/orders/42` na URL. Um parâmetro de canal não leva segredo.
- **No boot**, a varredura que confere `route('…')` (`routes/scan.rs`) confere também `channel('…')` com padrão
  literal: o padrão tem de estar declarado, e os nomes dos parâmetros têm de bater. Ela já lê os `:attr` dos
  componentes. Um `channel(...)` com padrão que não é literal fica para o render.

### 3. O componente `<x-stream>` e o `stream.js`

- **O componente** é do framework: `components/stream/index.html.j2` entra nos templates do framework
  (`view/framework.rs`). A varredura de componentes passa a ler os templates do framework depois dos do app, e um
  `components/stream/index.html.j2` do app ganha, como em qualquer template. O componente rende:

  ```html
  <rwfw-stream channel="eyJ2IjoxLC…" hidden></rwfw-stream>
  <script type="module" src="/__rwfw/assets/stream.js?v=3f9c…"></script>
  ```

  O `<script>` se repete a cada `<x-stream>`, mas o navegador avalia um módulo uma vez por URL. A página sem
  `<x-stream>` não carrega o JS. O `stream.js` é servido pelo framework em `/__rwfw/assets/stream.js`, com o hash
  do conteúdo no `?v=` e `Cache-Control: immutable`. A CSP estrita passa, porque o `script-src 'self'` cobre e o
  `EventSource` para a mesma origem cai no `default-src 'self'`.
- **O `stream.js`** define o elemento `<rwfw-stream>` e um gerente único por documento:
  - **Junta.** Cada `<rwfw-stream>` que entra no DOM se registra, e cada um que sai se desregistra. O gerente
    espera o fim da tarefa (um microtask) para juntar as mudanças do mesmo morph ou da mesma navegação.
  - **Reabre só quando muda o conjunto de nomes.** O gerente lê o `c` do JSON do token, sem conferir a
    assinatura, para saber o nome. Um refresh por morph rende tokens com outro `t`: o atributo muda, mas o nome
    não, e a conexão fica. Quando um nome entra ou sai, ele abre a conexão nova e só fecha a velha quando a nova
    mandar o `rwfw-open`. Assim nada se perde na troca.
  - **A URL:** `GET /__rwfw/stream?c=<token>&c=<token>&since=<ms>`, com os tokens em ordem e sem nomes repetidos.
  - **O Turbo:** o gerente se registra com `connectStreamSource` (`import` de `/vendor/turbo.min.js`, o mesmo
    caminho do `boot.js`) e repassa ao Turbo só o evento sem nome. Os eventos com nome são de controle (item 5).
  - **Reconecta sempre.** O `EventSource` reconecta sozinho depois de erro de rede. Quando ele vira `CLOSED` (uma
    resposta que não é 200, como o 502 de um deploy), o gerente abre outro com espera de 1 s, dobrando até 30 s,
    com ±30% de variação. Para só com o `rwfw-stop` (item 8), e volta a tentar quando o conjunto de nomes muda.
  - **A aba oculta:** quando a aba fica oculta por mais de `streams.hidden_close_secs` (30 s), o gerente fecha a
    conexão. Na volta, reabre com o `since` do último evento recebido. O item 9 cobre o `pagehide` e o
    `pageshow`.
  - **O `since`** de cada conexão é o menor `since` entre os elementos. O de um elemento novo é o `t` do token
    dele. Enquanto o elemento fica conectado, o `since` dele avança até o `id` do último evento recebido.
  - **Estado visível:** o gerente põe o atributo `connected` nos `<rwfw-stream>` enquanto ouve, para o CSS do app
    mostrar "ao vivo". O morph não tira o atributo (`turbo:before-morph-attribute`), como faz o turbo-rails.
- **Um app sem Turbo** (o coffrebox) não usa o `<x-stream>`, porque ele depende do Turbo para aplicar o refresh.
  Usa a função de dados do item 10 com o próprio JS.

### 4. O endpoint `/__rwfw/stream`

- `GET /__rwfw/stream`, montado pelo framework quando há pelo menos um canal declarado. Sem nenhum, responde 404.
- Como o endpoint reativo (`reactive/endpoint.rs:67-77`), ele mora em `/__rwfw/`, onde o shared props não roda. O
  endpoint lê o cookie de sessão, chama `find_current_user` e `admit`, e guarda o hash do cookie para as
  reconferências. Fica sem consumir o flash e sem as três queries do shared props a cada reconexão.
- **Em ordem:**
  1. **Origin:** um pedido com `Origin` de outra origem que não a do app recebe 403. O `EventSource` da mesma
     origem não manda `Origin`, e outro site não consegue abrir um stream com o cookie da vítima nem gastar as
     vagas dela (`pesquisa-referencias.md` §10.4).
  2. **Forma:** entre 1 e `streams.max_channels` (50) tokens, sem repetir nome, e o `since` numérico, se vier.
  3. **Cada token:**
     - a assinatura confere;
     - o padrão `p` está declarado, e `c` casa com ele;
     - o `u` é o usuário da sessão, ou os dois são ninguém;
     - a regra do padrão diz sim.
  4. **Vaga:** a pessoa (ou o IP, sem sessão) tem menos de `streams.max_per_user` (30) streams abertos nesta
     instância. Um `ConcurrencyLimit` do tower não serve, porque solta a vaga quando os headers saem; a vaga mora
     no registro do item 7, enquanto o corpo existe.
  5. **Assina** os canais no barramento, numa `Subscription` só, antes de devolver a resposta.
  6. **Decide** o refresh de abertura (item 6) e devolve o `Sse`.
- **Cada recusa** sai como o item 8 manda: 200 com eventos de controle. A exceção é a origem estranha (403).
- **Cabeçalhos:** os do `Sse` (`Content-Type: text/event-stream`, `Cache-Control: no-cache`) mais
  `X-Accel-Buffering: no`, que desliga o buffer do nginx por resposta.

### 5. O que o stream manda

Todo evento leva `id: <ms>`, o relógio do sistema no momento do envio, e `data`. O Firefox e o Safari não guardam o
id de um evento sem `data` (`docs/BUS.md`), por isso todo evento leva `data`. O `Last-Event-ID` de uma reconexão
diz até quando a página estava em dia.

| Evento | Nome SSE | `data` | Quando |
|---|---|---|---|
| abertura | `rwfw-open` | `{"hide":30}` (o `streams.hidden_close_secs`) | primeiro evento, logo depois de assinar |
| refresh | (sem nome) | `<turbo-stream action="refresh"></turbo-stream>` | mensagem, lacuna, abertura atrasada, reconferência que recusa |
| sinal de vida | `rwfw-tick` | `0` | a cada `streams.tick_secs` (15) sem outro evento |
| parada | `rwfw-stop` | o motivo, uma palavra (`denied`, `signed_out`, `invalid`, `full`) | recusa; o JS não reconecta |

- **Mensagem:** cada `Delivery::Message` de um canal da conexão vira um refresh, com no máximo um a cada
  `streams.refresh_min_ms` (1000) por conexão. A primeira sai na hora. As que chegam dentro da janela viram um
  refresh só, no fim dela. Mensagem não leva jitter: quem olha espera ver na hora. O R24 decide sobre espalhar o
  refresh de um evento muito ouvido.
- **Lacuna:** um `Delivery::Gap` manda um refresh depois do `state.bus.refresh_delay()`, como o blog faz hoje.
- **`rwfw-tick` no lugar do comentário de keep-alive:** ele mantém viva a conexão em proxies com corte de
  ociosidade (nginx e ALB em 60 s, o nginx do broker em 120 s, a Cloudflare em 125 s). Ele também avança o `id`,
  então uma reconexão depois de uma queda tem um `Last-Event-ID` de no máximo 15 s atrás. O Turbo ignora evento
  com nome.
- **Controle nunca vai sem nome:** o Turbo põe no DOM qualquer texto de um evento sem nome
  (`pesquisa-referencias.md` §0 item 3).

### 6. "Mudou desde": a memória do barramento

A pergunta "a página está velha?" aparece em quatro lugares, e todos se respondem com a mesma regra:

- o intervalo entre o render da página e a assinatura, que hoje o `?total=` do blog cobre;
- a página restaurada do cache do Turbo ou do bfcache;
- a volta da aba oculta;
- a reconexão depois de uma queda.

**A memória:** o registro do barramento passa a guardar, para cada canal, o instante (relógio do sistema) da última
mensagem que esta instância recebeu. Ele grava ao despachar, haja ou não assinante. No Postgres, o listener recebe
todo `NOTIFY` do app; no Memory, todo publish passa pelo registro. A memória guarda só a janela de
`bus.history_secs` (600) e no máximo `bus.history_max` (100 000) canais. O mais velho sai primeiro.

**A borda do que se sabe:** `known_since` é o maior entre:

- o instante em que o barramento começou a ouvir. No Postgres, é a primeira assinatura, porque o listener abre
  sob demanda;
- agora menos a janela;
- o fim da última lacuna `Resumed`, porque as mensagens daquele intervalo podem não ter chegado;
- o instante mais novo que a memória já descartou por excesso.

**A regra:** o `since` da conexão é o maior entre o `Last-Event-ID` e o `?since=`, limitado a agora. Para cada
canal, com uma folga de 2 s de diferença de relógio entre instâncias:

| Situação | Resultado |
|---|---|
| `since` antes de `known_since − folga` | **não se sabe** |
| última mensagem do canal depois de `since − folga` | **mudou** |
| fora disso | **em dia** |

Na abertura:

- se algum canal **mudou**, o refresh sai na hora;
- senão, se algum **não se sabe**, o refresh sai depois do `refresh_delay()`. É o caso de todo mundo que
  reconecta numa instância recém-subida depois de um deploy, e o jitter espalha a onda de GETs, como hoje;
- senão, nada.

O erro dessa regra é sempre para o lado do refresh a mais, que custa um GET com morph. Um refresh a menos só
acontece se o relógio de duas instâncias divergir mais que a folga. Uma conexão sem `since` não confere nada; é a
de um cliente de dados que não passou cursor.

### 7. Revogação, reconferência e vida máxima

- **O registro de conexões da instância** (`state.streams`) guarda cada stream aberto com:
  - o usuário;
  - o hash do cookie de sessão;
  - os canais;
  - um sinal para "reconfira agora".

  Ele serve à vaga por pessoa (item 4), à revogação e ao desligamento (item 14).
- **O aviso:** uma tarefa por instância assina `auth.sessions_revoked` e `rwfw.streams.recheck`, que levam o id
  do usuário, e sinaliza os streams daquele usuário. Os outros não acordam.
  - O mod-auth já publica `auth.sessions_revoked` nos fluxos do R22a. O **logout comum passa a publicar também**,
    com `bus.publish`, depois do `delete_session`.
  - `rwfw_core::stream::recheck_user(&state.bus, &db, user_id)` publica `rwfw.streams.recheck` na transação de
    quem muda papéis, permissões ou a pertença a um tenant. O core não chama sozinho nas funções de papel
    (`auth.rs:874-937`), porque elas não recebem o barramento. O guia manda o app chamar.
- **A reconferência:**
  1. recarrega o usuário pelo hash do cookie;
  2. compara com o `u` dos tokens;
  3. roda de novo a regra de cada canal.

  Ela acontece no aviso, a cada `streams.recheck_secs` (300) e, no stream de dados, pela função que o app passa
  (item 10). Uma sessão que sumiu (logout, expiração, revogação) ou uma regra que agora diz não manda um refresh e
  um `rwfw-stop` e fecha. O refresh leva a página ao GET, que redireciona ao login ou mostra o 403. O `rwfw-stop`
  impede que o JS reconecte antes disso.
- **Vida máxima:** depois de `streams.max_lifetime_secs` (3600, com ±10% de variação) o stream termina sem
  evento. O `EventSource` reconecta sozinho com o `Last-Event-ID`, a conexão nova passa pelo item 4 inteiro, e o
  item 6 dá "em dia" se nada mudou. A vida máxima é a rede de proteção para o que a reconferência não pegar. Ela
  também espalha as conexões pelas instâncias depois de um deploy ou de uma instância nova.
- **Custo:** cada reconferência faz as três queries do usuário mais as regras. Com 10 000 conexões e 300 s, dá
  cerca de 33 reconferências por segundo na instância. O padrão acompanha o Mercure do Laravel (cerca de 4 min);
  o produto vizzita usa 30 s.

### 8. Recusas sem matar o `EventSource`

Uma resposta que não seja 200 encerra o `EventSource` para sempre (spec e WPT; `pesquisa-referencias.md` §7). Por
isso toda recusa do endpoint, menos a da origem estranha, sai como **200 com eventos**:

| Caso | Na abertura | Numa reconferência |
|---|---|---|
| token com assinatura errada, padrão desconhecido, forma inválida | `rwfw-stop` `invalid` | — |
| `u` diferente da sessão (logout em outra aba, troca de conta) | refresh + `rwfw-stop` `signed_out` | refresh + `rwfw-stop` `signed_out` |
| regra diz não ou falha | `rwfw-stop` `denied` | refresh + `rwfw-stop` `denied` |
| sem vaga | `rwfw-stop` `full` | — |

- **Por que a recusa na abertura não manda refresh:** a página acabou de ser renderizada com aquele canal. Se a
  regra recusa agora, refazer a página renderiza o mesmo `<x-stream>`, e o refresh entraria em laço. O mesmo vale
  para o token inválido de duas instâncias com chaves diferentes. Nesses casos a página fica sem tempo real até a
  próxima navegação, e o log diz por quê (`warn` com o padrão, o módulo e o motivo). Em dev, o motivo também sai
  no console do navegador: o `stream.js` escreve o `rwfw-stop`.
- **O `u` diferente manda refresh** porque a página está velha em relação à sessão, e a próxima renderização traz
  tokens do usuário atual. Não há laço.

### 9. A aba oculta, o cache do Turbo e o bfcache

- **Aba oculta:** o `visibilitychange` para `hidden` arma o fechamento em `hidden_close_secs`; a volta antes disso
  desarma. Ao fechar, o gerente guarda o `since`. Na volta, reabre, e o item 6 decide se a página precisa de
  refresh. Com a conexão fechada só nas abas ocultas, o limite de seis do HTTP/1.1 conta só as janelas visíveis.
- **Cache do Turbo:** a visita de restauração mostra o snapshot sem request (`turbo.min.js:4140-4148`). Os
  `<rwfw-stream>` do snapshot entram no DOM com o `t` da renderização original, e o item 6 manda o refresh se algo
  mudou desde então.
- **bfcache:** no `pagehide` o gerente fecha a conexão. Uma página com `EventSource` aberto pode nem entrar no
  bfcache. No `pageshow` com `persisted`, ele reabre com o `since` guardado.
- **O livereload de dev** também passa a fechar com a aba oculta. Para não recarregar a página a cada volta, o
  `/__rwfw/livereload` manda no `id` uma geração: o instante de subida do processo mais o número de recargas.
  Ao reabrir, o `dev-livereload.js` recarrega só se a geração mudou. O arquivo é do app; o `rwfw new app` e o
  dogfood levam a versão nova, e o UPGRADING dá a cópia opcional.

### 10. Fora do navegador: a função de dados

O protocolo dos itens 5 a 8 fica numa função de biblioteca que o endpoint único usa e que uma rota do app pode
usar com a autenticação dela:

```rust
use rwfw_core::stream::Stream;

/// GET /sync/events: o desktop ouve "o índice deste usuário mudou".
async fn events(
    State(state): State<AppState>,
    device: DeviceAuth,           // o extractor do app: x-device-token
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let channel = channel!("sync.users.{user}", user = device.user_id);
    let device_id = device.id;
    Stream::data(&state, [channel])
        .since(&headers)                          // Last-Event-ID, ou ?since=
        .recheck(move |state| async move {        // a cada streams.recheck_secs
            DeviceRepository::new(state.db.clone()).is_active(device_id).await
        })
        .response()
        .await
}
```

- **Os canais** são os que a rota escolhe, com nomes válidos para o barramento. Não precisam de declaração; um
  canal declarado com a regra `nobody` serve para o `channel!` conferir quem publica.
- **Os eventos** são os do item 5, com uma diferença: a mensagem sai como evento sem nome com
  `{"channel":"sync.users.42","id":"9001"}`, e o refresh vira `rwfw-resync`, que diz "busque tudo de novo". O
  `rwfw-resync` é o que o neodrive, o broker e o vizzita chamam de reconciliar depois da queda.
- **A reconferência** é a função que a rota passa, rodada a cada `streams.recheck_secs` e no aviso de
  `rwfw.streams.recheck`, se a rota disser `.user(id)`. Quando ela diz não, sai um `rwfw-stop` `denied` e o fim.
  Sem `.recheck`, a rota vive até a vida máxima.
- **O registro de conexões** conta o stream de dados como os outros, pela chave que a rota der (`.user(id)` ou o
  IP), e o desligamento o fecha.
- **O cliente:**
  - o `EventSource` serve a um app sem Turbo e com cookie;
  - um cliente com cabeçalho próprio usa um leitor de SSE por `fetch` (o mobile do vizzita já faz assim) ou o da
    linguagem dele;
  - para não perder nada entre a primeira busca e a assinatura, o cliente abre o stream, espera o `rwfw-open` e só
    então busca, ou passa o `since` do instante em que buscou.

  O guia dá os dois roteiros.
- **O endpoint único também passa pelo `Stream`.** Ele monta `Stream::page(&state, user, channels)`, a mesma
  máquina no modo turbo-stream.

### 11. Publicar: `channel!`

```rust
state.bus
    .publish_in(&txn, Message::new(channel!("shop.orders.{id}", id = order.id), order.id))
    .await?;
```

- `rwfw_core::channel!(padrão, params…)` monta o nome concreto e registra o uso por `inventory`, como o `route!`
  registra `RouteUse` (`routes/mod.rs:315-340`). O boot recusa um padrão que não esteja declarado ou parâmetros
  que não batam.
- `Message::new("…")` com texto livre continua funcionando. O `channel!` é o caminho que o guia ensina, para que
  um erro de digitação no nome não vire uma página que nunca atualiza.
- O `#[derive(Event)]` do R24 usa a mesma conferência.

### 12. Limites, proxies e o que fica de fora

- **Vaga por pessoa:** `streams.max_per_user` (30) por instância, contada pelo usuário ou, sem sessão, pelo IP de
  `client_ip`. Com uma conexão por aba e as ocultas fechadas, 30 é folga.
- **Canais por conexão:** `streams.max_channels` (50). O Laravel usa 100.
- **Taxa de conexão:** nenhum limite GCRA. As reconexões de um deploy ou de uma lacuna chegam juntas e são
  legítimas, e um 429 mataria o `EventSource`. A vaga por pessoa segura o abuso.
- **Proxies:** `X-Accel-Buffering: no` na resposta e o `rwfw-tick` de 15 s. O `docs/DISTRIBUTION.md` ganha o
  trecho de nginx (`proxy_buffering off` no local do stream, `proxy_read_timeout` acima de 15 s, HTTP/2 no
  navegador) e a nota de que o Traefik e a Cloudflare passam com o tick.
- **HTTP/2:** em produção atrás de proxy com TLS, o navegador fala HTTP/2 com o proxy, e o limite de seis não vale.
  O dev e o Tauri ficam no HTTP/1.1, e por isso existem a conexão por aba e o fechamento da aba oculta.

### 13. A chave

| Situação | Subchave dos streams |
|---|---|
| `secret_key` / `RWFW_SECRET_KEY` presente | `HMAC(secret, "rwfw.streams")` |
| sem secreta, `env` declarado `development` ou `test` | derivada do diretório, como a reativa, com `warn` |
| sem secreta, `env` não declarado | aleatória por processo, com `warn`: "com mais de uma instância, o stream de uma página servida por outra instância para" |
| sem secreta, `production`, com canal declarado | o boot para |

- O caso "não declarado" usa o `is_development_declared` do R22. A chave reativa continua como está; o achado de
  que ela é derivada do diretório num servidor sem `RWFW_ENV` vai para o "O que fica aberto".
- **O desktop:** o `rwfw-tauri` gera uma secreta aleatória por processo quando a config não tem uma. O servidor e
  o webview são o mesmo processo, e um token não precisa sobreviver a ele.

### 14. Desligamento

- O stream termina quando a assinatura termina, ou seja, quando o `process::serve` fecha o barramento. Os
  temporizadores (tick, reconferência, janela do refresh, vida máxima, jitter) ficam num `select` com o fim da
  assinatura: nenhum segura o dreno.
- O stream acaba sem evento final. O `EventSource` reconecta noutra instância, e o item 6 dá "não se sabe" e o
  refresh com jitter.
- O `state.streams` também ganha `close_all()`, que o `process::serve` chama junto do `bus.close()`. Ele cobre
  um stream de dados cuja rota segure outra fonte.

### 15. A config

```yaml
streams:
  tick_secs: 15            # 5 a 60
  recheck_secs: 300        # 30 a 3600
  max_lifetime_secs: 3600  # 300 a 86400, com ±10%
  hidden_close_secs: 30    # 0 a 3600; 0 fecha assim que a aba some
  refresh_min_ms: 1000     # 0 a 60000
  max_per_user: 30         # 1 a 1000, por instância
  max_channels: 50         # 1 a 500
bus:
  history_secs: 600        # 60 a 86400
  history_max: 100000      # 1000 a 10000000
```

Um valor fora da faixa ou uma chave desconhecida para o boot com a chave na mensagem, como nas seções do R21 e do
R22. O harness de teste põe `refresh_min_ms: 0`, como já põe `bus.refresh_jitter_ms: 0`.

### 16. O blog, o demo e o dogfood

- **O blog:**
  - a rota `routes/posts/stream.rs` sai;
  - o `channels.rs` do blog declara `c.channel("blog.posts", anyone)`;
  - a lista troca o `<turbo-stream-source …?total=…>` por `<x-stream :channel="channel('blog.posts')" />`;
  - o `POST /blog/posts` publica com `channel!("blog.posts")`;
  - o card inserido vira refresh por morph. O post novo aparece no topo, porque o layout tem
    `turbo-refresh-method` morph e `turbo-refresh-scroll` preserve.
- **O demo:** o job `demo.export` já publica o progresso em `demo.export` (`crates/modules/demo/src/export.rs:22`,
  `:46`), e nenhuma página assina. Ele ganha a página `GET /demo/exports/{id}` com
  `<x-stream :channel="channel('demo.exports.{id}', id=export.id)" />`, e o job passa a publicar nesse canal. É o
  exemplo de "o worker mudou, a página vê", que o lettrebox quer.
- **O livereload** do dogfood e do template ganha a geração do item 9.

### 17. CLI e desktop

- `rwfw new module` gera `channels.rs` com a função vazia e a liga no `impl Module`.
- `rwfw new app` não muda além do livereload: o componente e o JS vêm do framework.
- `rwfw new app --tauri`: nada novo; a chave sai do item 13.
- A skill `rwfw-frontend` troca os cinco passos à mão pelo `<x-stream>`. A `rwfw-module` ganha o `channels.rs`, e a
  `rwfw-testing` ganha os ajudantes do item 18.

### 18. Os testes do app

- `rwfw_core::testing` ganha o cliente de SSE, que hoje é local ao teste do blog (`crates/rwfw-app/tests/blog.rs:299-349`):
  - `app.stream(&[token]).as_user(&user).since(ms).open().await` abre contra o `app.serve()` com o cookie da
    sessão. O `app.serve()` não usa o jar hoje, e o ajudante resolve isso;
  - `stream.next_event()`, `wait_for(nome)`, `assert_refresh()`, `assert_stopped("denied")`;
  - `app.channel_token("shop.orders.{id}", [("id", "42")], Some(&user))` faz o token que a página faria.
- O `TestApp` em memória lê o corpo inteiro (`testing/request.rs:193-195`) e não serve para stream; o guia manda
  usar o `app.serve()`.

### 19. A documentação

- **Guia novo `docs/STREAMS.md`** ("Live pages"): o `channels.rs`, o `<x-stream>`, o protocolo, o "mudou desde", a
  revogação, a função de dados com os dois roteiros de cliente, os limites, os proxies, os testes. Vira o tópico
  `rwfw docs streams`.
- **`docs/BUS.md`:** a seção "Live pages over SSE" encolhe para "o `<x-stream>` faz isto; veja STREAMS". Ganham
  lugar a memória do barramento (`history_*`) e a regra de que o barramento grava o instante de cada canal.
- **`docs/FRONTEND.md`:** a seção do `<turbo-stream-source>` (perto da linha 975) passa a ensinar o `<x-stream>`.
- **`docs/MODULES.md`:** o `channels.rs` e o gancho `channels`.
- **`docs/AUTH.md`:** o logout publica `auth.sessions_revoked`; o `recheck_user` para quem muda papéis.
- **`docs/TESTING.md`**, **`docs/DISTRIBUTION.md`** (nginx), **`CHANGELOG.md`**, **`UPGRADING.md`** e o
  **`ROADMAP.md`** (status, e a decisão "checado ao conectar" atualizada pela escolha 3).

## Mensagens

Erros de boot (em inglês, como o resto):

- `channel pattern "shop.orders-{id}" (module shop): a parameter is a whole segment: {id}`
- `channel patterns "shop.orders.{id}" (module shop) and "shop.orders.recent" (module shop) match the same names`
- `channel pattern "rwfw.x" (module shop): the prefix rwfw. belongs to the framework`
- `template shop/orders/show.html.j2:12: channel('shop.order.{id}'): no such channel; did you mean "shop.orders.{id}"?`
- `template shop/orders/show.html.j2:12: channel('shop.orders.{id}'): missing parameter "id"`
- `src/routes/orders.rs:40: channel!("shop.orders.{id}"): unknown parameter "order"`
- `streams: RWFW_SECRET_KEY is required in production when a module declares channels (module shop)`
- `streams.recheck_secs: 10 is out of range (30 to 3600)`

Logs:

- `warn` "stream refused" com `reason` (`invalid`, `denied`, `signed_out`, `full`), `pattern`, `module` e o
  usuário (id), sem o token;
- `debug` na abertura e no fim, com o número de canais e a duração;
- `warn` quando uma regra dá `Err`.

## Onde o código mora

| Peça | Lugar |
|---|---|
| `Channels`, padrões, ambiguidade, `Listen`, `rules` | `crates/rwfw-core/src/stream/channels.rs` |
| token, subchave | `crates/rwfw-core/src/stream/token.rs` |
| `Stream` (modo página e modo dados), eventos, throttle, temporizadores | `crates/rwfw-core/src/stream/mod.rs` |
| endpoint `/__rwfw/stream`, Origin, vagas | `crates/rwfw-core/src/stream/endpoint.rs` |
| registro de conexões (`state.streams`), aviso, `recheck_user` | `crates/rwfw-core/src/stream/registry.rs` |
| `channel()` no template, varredura no boot | `crates/rwfw-core/src/stream/template.rs`, `routes/scan.rs` |
| `channel!` | `crates/rwfw-macros` (como o `route!`) e `crates/rwfw-core/src/stream/uses.rs` |
| memória do barramento | `crates/rwfw-core/src/bus/registry.rs` (`seen`), `bus/mod.rs` (`changed_since`) |
| componente e JS | `crates/rwfw-core/templates/components/stream/index.html.j2`, `crates/rwfw-core/assets/stream.js` |
| varredura de componentes com o framework | `crates/rwfw-core/src/view/tags.rs` |
| `View` com o instante do request | `crates/rwfw-core/src/view/extractor.rs` |
| config `streams` e `bus.history_*` | `crates/rwfw-core/src/config.rs` |
| gancho `channels` | `crates/rwfw-core/src/module.rs`, `app.rs` |
| logout publica | `crates/modules/auth/src/routes/logout.rs` |
| livereload com geração | `crates/rwfw-core/src/app.rs`, `dev_reload.rs`, `crates/rwfw-app/web/assets/dev-livereload.js` |
| chave do desktop | `crates/rwfw-tauri/src/lib.rs` |
| ajudantes de teste | `crates/rwfw-core/src/testing/stream.rs` |

## Alternativas descartadas

- **Um `<turbo-stream-source>` por `<x-stream>`:** sem JS novo, mas são N conexões, o morph não reconecta e um 502
  deixa a aba surda (escolha 1).
- **Uma conexão para todas as abas** (aba líder por Web Locks, repasse por BroadcastChannel): resolve o limite de
  seis de vez, mas traz muito mais JS e casos de erro. O SharedWorker ainda não é Baseline widely.
- **Mudar o conjunto de canais sem reconectar** (um POST que acrescenta canal à conexão): teria de achar a
  instância que segura a conexão pelo barramento. Nenhum framework lido faz isso por SSE. O Echo/Mercure reabre,
  como o item 3 faz.
- **Token com prazo:** venceria dentro da conexão, porque a URL é fixa. O DHH defendeu o token sem prazo no
  turbo-rails (#61).
- **Token no cookie** (como o Mercure): o cookie é um por origem, e as abas com páginas diferentes brigariam por
  ele. O nome assinado não autentica, quem autentica é o cookie de sessão, e por isso ele pode ir na URL.
- **Repor as mensagens perdidas** (outbox com `seq`, como o produto vizzita): o barramento não guarda histórico,
  e o refresh por morph recupera a página inteira. A função de dados manda `rwfw-resync`, e o cliente com cursor
  busca pelo cursor dele.
- **Reautorizar a cada 30 s**, como o produto vizzita: custa dez vezes mais queries, e com o refresh o stream só
  diz "mudou". O aviso imediato cobre o logout.
- **Responder 401/403/429 nas recusas:** matam o `EventSource` sem aviso (item 8).
- **Cifrar o token** (como o `Phoenix.Token.encrypt`): o nome vaza o mesmo que a URL da página.

## Fora do R23

- `#[derive(Event)]`, turbo-streams específicos, o `request-id` que poupa a aba autora, o jitter de refresh por
  evento: R24.
- WebSocket: R25. Presença: fora desta leva (o clia pede).
- Tokens de API do framework com escopo: R35. Até lá, o app autentica o cliente na própria rota (item 10).
- Papel por tenant e o "principal": R33.
- Repor mensagens a partir de uma tabela (outbox): não está no roadmap.
- Uma conexão compartilhada entre abas.

## O que fica aberto

- A chave reativa derivada do diretório num servidor sem `RWFW_ENV` (`config.rs:903-929`): é do componente
  reativo, não do R23. Vai como aviso no CHANGELOG e item para depois.
- O `rwfw.jobs` não é reservado no código (`jobs/mod.rs:67-68`). O `channels.rs` já recusa `rwfw.`; reservar no
  barramento é outro passo.
- O caminho do `rwfw-tauri` que recebe só o router não fecha o barramento. No desktop o webview cai junto com a
  janela, então nada fica preso. Fica como está.

## Release

- 0.1.0-alpha.25, depois do merge, como as anteriores.
- **UPGRADING:**
  - o gancho `channels` (opcional);
  - quem tinha stream à mão pode trocar pelo `<x-stream>` (o exemplo é o do blog);
  - o logout passa a publicar `auth.sessions_revoked`, o que importa a quem ouve esse canal;
  - a secreta em produção quando houver canal;
  - o `dev-livereload.js` novo (opcional);
  - o nginx;
  - um app que já tenha `components/stream/index.html.j2` passa a sobrescrever o do framework.
- **Avisos aos apps:** o lettrebox e o broker adotam o `<x-stream>`; o neodrive e o coffrebox, a função de dados;
  o clia espera a presença e o R25.

## Testes

- **Unidade:**
  - padrões: parse, casamento e ambiguidade;
  - token: assina, confere, rejeita adulterado e versão desconhecida, separa a subchave da reativa;
  - a regra do "mudou desde" com a memória, a janela, o excesso e a lacuna;
  - o throttle do refresh.
- **Integração (`app.serve()` e o cliente novo):**
  - abertura com o `rwfw-open`;
  - mensagem vira refresh, e o throttle junta as próximas;
  - publicar entre o render e a conexão dá refresh na abertura;
  - `since` velho demais dá refresh com jitter;
  - lacuna dá refresh;
  - token adulterado dá `rwfw-stop` `invalid`;
  - regra que recusa na abertura dá `rwfw-stop` `denied` sem refresh;
  - `u` diferente dá refresh e `rwfw-stop` `signed_out`;
  - o logout em outra sessão do mesmo usuário não mexe neste stream, e o logout desta sessão dá refresh e
    `rwfw-stop`;
  - `recheck_user` com a permissão tirada dá refresh e `rwfw-stop` `denied`;
  - a reconferência periódica (`recheck_secs` curto no teste);
  - vida máxima;
  - Origin estranho dá 403;
  - vaga cheia dá `rwfw-stop` `full`;
  - limite de canais;
  - `PendingUser` é ninguém;
  - função de dados: evento com JSON, `rwfw-resync`, `.recheck` que diz não;
  - o fechamento do barramento termina o stream com temporizadores armados;
  - SQLite e Postgres; no Postgres, publicar na instância A e ouvir na B (`another_instance`).
- **Boot:**
  - padrão inválido, ambíguo ou com `rwfw.`;
  - `channel('…')` desconhecido ou com parâmetro errado;
  - `channel!` desconhecido;
  - produção sem secreta com canal;
  - `streams.*` fora da faixa.
- **E2E (Chromium, CSP estrita):**
  - a página com `<x-stream>` faz o refresh por morph quando outro cliente publica;
  - duas `<x-stream>` abrem uma conexão só, contada pelo número de streams no registro;
  - a navegação para uma página com outro canal reabre;
  - o servidor reiniciado (fim do corpo) reconecta e não perde o refresh;
  - o logout em outra aba leva esta ao login.
- **Smoke:** o app novo e o módulo novo compilam com o `channels.rs`; o `rwfw new module` gera o arquivo.

## Pronto quando

- O blog e o demo rodam no `<x-stream>`, e a rota de stream do blog saiu.
- Os testes acima passam no SQLite e no Postgres, o e2e passa, e o smoke passa.
- O `docs/STREAMS.md` existe e está no `rwfw docs`, e as outras docs e skills estão atualizadas.
- O UPGRADING e o CHANGELOG cobrem a alpha.25, e o ROADMAP marca o R23.
