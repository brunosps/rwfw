# R23 — Canais: `<x-stream>` assinado, `channels.rs` por módulo, endpoint SSE único

Status: pronta em 20/12/2026, saiu na 0.1.0-alpha.25; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada em 19/12/2026 (segunda versão). Saiu de três levantamentos
(`~/trabalho/rwfw/r23/pesquisa-codigo.md`, `levantamento-apps.md`, `pesquisa-referencias.md`), da entrevista com sete
escolhas (`escolhas.md`), da revisão adversarial em três lentes (`revisao-codigo.md`, `revisao-fatos.md`,
`revisao-falhas.md`: 12 graves, 42 médios, 42 menores) com a resolução de cada achado (`decisoes-revisao.md`) e de
uma segunda entrevista com duas perguntas.

As sete escolhas:

1. **Uma conexão por aba.** Um JS do rwfw junta todos os `<x-stream>` da página num `EventSource` só, para
   `/__rwfw/stream`. Ele reabre quando o conjunto de canais muda (navegação, morph, frame) e cuida da própria
   reconexão, com espera crescente, depois de qualquer erro, inclusive uma resposta que não seja 200, como um 502 no
   deploy.
2. **A aba oculta fecha a conexão e confere na volta.** A conexão fecha pouco depois de a aba sumir. Na volta, se
   algum canal da página mudou nesse meio-tempo, a página faz o refresh na hora.
3. **Corta e reautoriza.** O logout comum passa a publicar um aviso, e as conexões daquela pessoa reconferem a
   sessão na hora. Toda conexão também reconfere a sessão e as regras de tempos em tempos e tem vida máxima. Quem
   perdeu o acesso recebe um refresh e cai no login ou no 403 da página. Isso troca o "checado ao conectar" do
   roadmap.
4. **Fora do navegador, uma função para a rota do app.** O protocolo vira uma peça de biblioteca, usada pelo
   endpoint único e por qualquer rota do app que tenha autenticação própria (token de dispositivo, Bearer, JWT M2M)
   e escolha os canais. Nessa rota o evento sai como dado, `{channel, id}`.
5. **Uma mensagem vira refresh por morph.** As que chegam juntas viram um refresh só. Quem aplica o refresh é o
   `stream.js`, com `fetch` e `Turbo.visit`, e não um `<turbo-stream>` entregue ao Turbo (item 4). Os turbo-streams
   específicos e o `request-id` que poupa a aba que fez a mudança ficam para o R24.
6. **O canal se escreve com a função `channel()`**, no molde do `route()`:
   `<x-stream :channel="channel('orders.{id}', id=order.id)" />`. O boot confere o padrão contra o `channels.rs`.
7. **O `<x-stream>` e o `stream.js` vêm do framework**, sem cópia para o app. O app pode sobrescrever com arquivo
   próprio.

Da segunda entrevista:

- **O usuário pendente** (e-mail não confirmado com `auth.email_confirmation: required`) ouve só o que a regra
  liberar: para as regras ele continua sendo ninguém, e um `Listen::signed_in()` deixa uma regra liberar um canal
  dele (item 1).
- **O demo ganha uma tabela de progresso** (item 18).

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
- **O refresh do Turbo se perde durante uma visita.** O `session.refresh` descarta, sem adiar, o refresh que chega
  com uma visita em curso (`turbo.min.js:5760-5766`). Uma segunda mudança que chega enquanto a página do primeiro
  refresh ainda carrega fica de fora até a próxima mensagem.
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
  lê os templates do framework, que hoje ficam todos sob `rwfw/` (`view/framework.rs:1-2`).
- **O atributo de uma tag `<x-…>` não interpola `{{ }}`** (`view/tags.rs:404-409`; já registrado no
  `docs/specs/r07-rotas.md:182-184`). O `channel="orders.{{ order.id }}"` do roadmap não funciona.
- **O template vê o usuário antes do `admit`.** O shared props põe nas extensões o `CurrentUser` admitido ou o
  `PendingUser` (`view/shared.rs:111-124`), mas passa ao contexto o usuário cru (`:156`, `:280-295`). Não há variável
  do template com o usuário admitido nem com o instante do request.

### Nos apps

Nenhum dos cinco usa o SSE nem o barramento do rwfw. O que cada um faz, com detalhe em `levantamento-apps.md`:

| App | Hoje | O que pede |
|---|---|---|
| coffrebox | SDKs fazem polling com ETag (5 min, mínimo 30 s); sem Turbo; tirou o livereload porque as seis conexões se esgotavam | evento de dados, Bearer, corte na revogação |
| lettrebox | nada; a caixa `provisioning` só muda no reload; o layout não tem `turbo-refresh-method` | refresh por morph, publicar do worker e dos webhooks, conta fora da URL, página "confirme seu e-mail" ao vivo |
| neodrive | desktops fazem push e pull por cursor a cada 30 s com `x-device-token` | evento "puxe de novo" num canal da credencial |
| vizzita | o `worker-cloud` do produto NestJS faz polling no broker a cada 10 s; o produto tem SSE com reautorização a cada 30 s e corte no logout | keep-alive abaixo de 120 s, `X-Accel-Buffering: no`, JWT M2M |
| clia | WebSocket próprio, sem reconexão | presença e bidirecional (fora do R23) |

## Quem usa

- **O app com páginas em Turbo:** uma lista, um painel ou uma página de status que mostra o que outras pessoas ou o
  worker mudaram. Exemplos: a caixa do lettrebox saindo de `provisioning`, os alertas do NOC do broker, o progresso
  do `demo.export`.
- **O app com clientes fora do navegador:** o desktop do neodrive, o SDK do coffrebox e o `worker-cloud` do vizzita,
  que consome o broker. Hoje fazem polling; com a função de dados do item 12, ouvem "o índice mudou" e buscam na
  hora.
- **O dogfood:** o blog troca a rota própria pelo `<x-stream>`, e o `demo.export` ganha uma página de progresso.

## O que muda

### 1. Declarar canais: `channels.rs`

Cada módulo declara os padrões de canal que uma página pode ouvir e a regra de cada um, num `channels.rs` no molde
do `schedule.rs` e do `limits.rs`:

```rust
// crates/modules/shop/src/channels.rs
use rwfw_core::error::AppError;
use rwfw_core::streams::{Channels, Listen, rules};

pub fn declare(c: &mut Channels) {
    c.channel("shop.products", rules::anyone);
    c.channel("shop.dashboard", rules::can("shop.orders.view"));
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
  mensagens (`app.rs:403-408`). O `rwfw new module` gera um `channels.rs` com `pub fn declare` vazio e o liga no
  `impl Module`.
- **O padrão:** segmentos separados por `.`. Cada segmento é literal, nos caracteres do barramento menos o ponto
  (`[A-Za-z0-9_:-]`), ou um parâmetro inteiro, `{nome}`, com `nome` em `[a-z_][a-z0-9_]*`. Não existe parâmetro no
  meio de um segmento (`orders-{id}`). O nome concreto segue o limite de 200 bytes do barramento.
- **O valor de um parâmetro** é codificado de forma reversível: todo byte fora de `[A-Za-z0-9_-]` vira `:XX`, em hex
  maiúsculo. `acme.com.br` vira `acme:2Ecom:2Ebr`, e `joão` vira `jo:C3:A3o`. O `channel()` do template e o
  `channel!` do Rust codificam do mesmo jeito, e o `Listen::param` decodifica. Assim, um domínio, um e-mail ou um
  nome acentuado não derrubam a página. Só são erro o valor vazio e o que passa de 100 bytes depois de codificado,
  em todo ambiente, como o `route()` com parâmetro faltando.
- **O boot recusa**, numa mensagem só com todos os problemas:
  - padrão inválido;
  - nome de parâmetro repetido no mesmo padrão;
  - o prefixo `rwfw.`, que é do framework;
  - o mesmo padrão declarado duas vezes;
  - **dois padrões ambíguos**, que casam o mesmo nome concreto (`shop.orders.{id}` e `shop.orders.recent`). Os
    dois têm o mesmo número de segmentos, e em cada posição um dos lados é parâmetro ou os dois literais são
    iguais. Como não há ambiguidade, o nome concreto acha o padrão sozinho, e o token não precisa levá-lo (item 2).
- **A regra** é `async fn(Listen) -> Result<bool, AppError>`, com três saídas: `Ok(true)` deixa ouvir, `Ok(false)`
  recusa, e `Err` é "não se sabe agora" (banco fora, prazo estourado). Exceção: um `Err` de pedido (`NotFound`,
  `Unauthorized`, `Forbidden`, `BadRequest`, `Validation`) é recusa, porque é o que `l.param::<i64>("id")?` dá
  com um valor que não lê e o que a regra devolve com `?` sobre a busca de um registro que não existe. Qualquer
  outro `Err` nunca vira recusa: na abertura, a conexão fecha e o JS tenta de novo; na reconferência, a conexão
  fica e a regra roda de novo em 30 s (item 8). As prontas ficam em `rwfw_core::streams::rules`:
  - `anyone`: qualquer um, com ou sem sessão, pendente incluído;
  - `authenticated`: quem tem sessão admitida;
  - `can("permissão")`: quem tem a permissão (o papel `admin` tem todas);
  - `nobody`: ninguém. É um valor que o boot reconhece, não uma função qualquer: serve ao canal que só a função de
    dados do item 12 ouve e que se declara para o `channel!` conferir quem publica. O boot recusa um `channel('…')`
    de template que aponte para padrão `nobody`.

  O módulo se chama `rules`, como o `input::rules`, e as funções têm os mesmos nomes com outra assinatura. O guia
  usa o caminho `rules::anyone`, que não colide.
- **O `Listen`** é dono do que carrega (clone barato), para a regra ser um `async fn` comum:
  - `user()`: o `CurrentUser` admitido, carregado agora. O pendente é `None`, como em todo o rwfw;
  - `signed_in()`: o usuário da sessão, pendente ou não, como o extractor `SignedIn`. Serve à regra de um canal
    próprio da pessoa, como a página "confirme seu e-mail" do lettrebox;
  - `can(perm)`;
  - `param::<T: FromStr>(nome)`: o valor decodificado e convertido. Um valor que não converte é recusa;
  - `channel()`: o nome concreto;
  - `state()`: o `AppState`.

  Para ler linhas de um tenant, a regra abre o escopo como qualquer trabalho fora de um request:
  `Scope::new().tenant(t).user(u).begin(&l.state().db)` (`docs/TENANCY.md:299-313`).
- **O tenant vai no nome do canal** quando importa (`accounts.{account}.mailboxes`), e **a regra confere que o
  usuário pertence a ele**. O `EventSource` não manda cabeçalho próprio, e o endpoint único não tem parâmetro de
  rota: os resolvedores `from_path` e `from_header` não acham tenant ali. O `docs/BUS.md:587-589` já recomenda o
  tenant no nome. O guia mostra o erro que a regra fraca abre: com `authenticated` em `accounts.{account}.…`, um
  handler que aceite `?account=7` dá a qualquer pessoa logada um token para a conta 7. Não há `warn` de boot para
  regra fraca, porque o `anyone` de um post público é legítimo.

### 2. O nome assinado e a função `channel()`

```jinja
<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />
```

- **`channel(padrão, **params)`** é uma função de template no molde do `route()` (`routes/template.rs:30-60`):
  - o padrão tem de estar declarado e não pode ser `nobody`;
  - cada parâmetro tem de vir, e não pode sobrar nenhum;
  - o valor sai como texto (`order.id` vira `"42"`) e é codificado como diz o item 1;
  - só funciona num render de página (abaixo). Fora dele, dá erro: `channel() needs a page request`.

  O resultado é o **token** do canal: um texto seguro em atributo e em URL.
- **De onde vêm o usuário e o instante.** Uma camada externa, a mesma do `client_ip` (`app.rs:717-719`), carimba a
  chegada do request numa extensão. O `View` grava numa variável escondida, no molde de `__rwfw_base_url`
  (`view/absolute.rs:7-8`), esse instante e o id do usuário da sessão, lido das extensões (`CurrentUser` ou
  `PendingUser`), nunca de `auth.user`. O `channel()` lê a variável. Um componente reativo, um e-mail ou um job
  renderizam sem ela, e por isso dão erro em vez de assinar um usuário errado.
- **O token** é um texto em cinco campos separados por ponto:

  ```
  1.<t>.<u>.<c>.<mac>
  ```

  - `1`: a versão;
  - `t`: o instante em que o request da página chegou, em milissegundos do relógio do sistema, em base 36;
  - `u`: os primeiros 8 bytes de `HMAC(subchave, "u:" + id do usuário da sessão)`, em base64url (11 caracteres),
    ou `-` sem sessão. O pendente entra com o id dele;
  - `c`: o nome concreto, que pode ter pontos;
  - `mac`: os primeiros 16 bytes de `HMAC-SHA256(subchave, tudo antes do último ponto)`, em base64url, conferidos
    em tempo constante.

  O leitor separa os três primeiros campos e o último; o que sobra é o `c`. Um token de `shop.orders.12345` tem 63
  caracteres, e 50 deles cabem em uns 3,3 KB de URL. A subchave está no item 15, separada da chave reativa e da dos
  limites: um token reativo não passa como token de canal, e vice-versa.
- **O que o token prova:** que esta página, renderizada para esta sessão, pediu este canal. Quem decide se a pessoa
  pode ouvir é a regra, rodada a cada conexão e reconferida depois. O nome não serve de autorização. A regra sai do
  padrão que o `c` casa, nunca de um parâmetro do cliente, o que fecha o buraco da issue #493 do turbo-rails
  (`pesquisa-referencias.md` §1.2, §10.1).
- **Sem prazo.** A URL de um `EventSource` é fixa, e uma reconexão reusa o mesmo pedido. Um token com prazo venceria
  dentro da conexão. O `u` e a regra a cada conexão fazem o papel do prazo.
- **O `t`** é o instante da chegada do request, antes de qualquer extractor ler o banco. O item 7 usa esse instante
  para saber se a página está velha. O relógio é o do sistema, não o `Clock` do app: um teste que congela o `Clock`
  não mexe nos streams.
- **O que aparece no log.** O nome do canal vai no HTML e na URL do stream, portanto no log de acesso, e vaza o mesmo
  que `/orders/42` na URL: um parâmetro de canal não leva segredo. O id do usuário não aparece, porque o `u` é um
  hash com a subchave.
- **Cache HTTP.** Quando um `channel()` roda, o `View` marca a resposta com `Cache-Control: private`, se o handler
  não pôs outro. Um HTML guardado numa CDN levaria o `u` e o `t` de quem renderizou primeiro.
- **No boot**, a varredura que confere `route('…')` (`routes/scan.rs`, com `scan::scan_template(source,
  "channel")`) confere também `channel('…')` com padrão literal: o padrão tem de estar declarado, não pode ser
  `nobody`, e os nomes dos parâmetros têm de bater. Ela já lê os `:attr` dos componentes. Um `channel(...)` com
  padrão que não é literal fica para o render.
- **Uma variável `channel` na página** (um `{% for channel in channels %}`) esconde a função. O guia diz isso numa
  linha.

### 3. O componente `<x-stream>` e o `stream.js`

- **O componente** é do framework: `components/stream/index.html.j2` entra nos templates do framework
  (`view/framework.rs`), como exceção ao prefixo `rwfw/`, registrada no `framework.rs` e no `docs/MODULES.md`. A
  varredura de componentes passa a ler os templates do framework **primeiro**, como a camada mais baixa, e um
  `components/stream/index.html.j2` do app ganha, como em qualquer template. O componente rende:

  ```html
  <rwfw-stream channel="1.mjc0x2kq.Xk3…" hidden></rwfw-stream>
  <script type="module" src="/__rwfw/assets/stream.js?v=3f9c…"></script>
  ```

- **O JS do framework.** A função de template `rwfw_asset('stream.js')` dá `/__rwfw/assets/stream.js?v=<hash>`,
  com o hash do conteúdo embutido (`include_str!`). A rota `/__rwfw/assets/{file}` serve os arquivos do framework,
  com `Cache-Control: immutable` quando o `v` bate. A CSP estrita passa: o `script-src 'self'` cobre o arquivo, e o
  `EventSource` para a mesma origem cai no `default-src 'self'`. O `<script>` se repete a cada `<x-stream>`, e o
  navegador avalia um módulo uma vez por URL. A página sem `<x-stream>` não carrega o JS. Para sobrescrever, o app
  põe o próprio componente apontando para um `asset('stream.js')` dele.
- **Versões que convivem.** Depois de um deploy, uma aba que segue navegando pelo Turbo Drive recebe o
  `stream.js?v=<novo>`, que é outro módulo. O JS confere `customElements.get("rwfw-stream")` antes do `define` e
  guarda o gerente num singleton em `window`: o primeiro que carregou fica. O `rwfw-open` leva a versão do protocolo
  (item 6); se ela não for a do JS carregado, o gerente faz um reload completo, uma vez por aba (marcado em
  `sessionStorage`).
- **O Turbo.** O `stream.js` usa o `window.Turbo`, sem importar: importar ligaria o Turbo Drive num app que o tirou.
  Sem Turbo, avisa no console e não faz nada; um app sem Turbo usa a função de dados do item 12 com o próprio JS.
- **O gerente**, único por documento:
  - **Junta.** Cada `<rwfw-stream>` que entra no DOM se registra no `connectedCallback`, e cada um que sai se
    desregistra. O construtor não tem efeito colateral, porque roda nos clones do snapshot do Turbo. O gerente
    espera um microtask (`queueMicrotask`) para juntar as mudanças do mesmo morph ou da mesma navegação. Enquanto o
    `<html>` tiver `data-turbo-preview` (a prévia de uma página em cache), os registros ficam guardados e só contam
    no `turbo:load`.
  - **Nomes e tokens.** O gerente lê o `u`, o `t` e o `c` do token, sem conferir o MAC. Entre elementos de mesmo
    nome, vale o token de `t` mais novo.
  - **Reabre** quando o conjunto de nomes muda; quando um elemento se registra com `t` anterior à marca d'água da
    conexão menos a folga de 2 s (uma página restaurada do cache do Turbo, item 7); e, depois de um `rwfw-stop`,
    quando o motivo pede (item 10). Um refresh por morph rende tokens com outro `t`, mas os mesmos nomes, e a
    conexão fica.
  - **A URL:** `GET /__rwfw/stream?c=<token>&c=<token>&since=<ms>&r=<back|retry>`, com os tokens em ordem de nome.
    O `r` diz por que a conexão abre: `back` na volta da aba ou do bfcache e na página restaurada do cache; `retry`
    em qualquer outra reabertura dos mesmos tokens (erro, vida máxima, parada com espera); ausente na primeira
    abertura. Se a URL passar de 6 KB, os últimos tokens ficam de fora, com aviso no console.
  - **A troca de conexão.** Em `https:` (HTTP/2 no caso comum), a nova abre antes de a velha fechar; a velha fecha
    no `rwfw-open` da nova ou depois de 10 s. Se o conjunto mudar de novo antes disso, a "nova" pendente é trocada
    pela mais nova, e a velha continua até uma abrir. Em `http:` (dev, Tauri, HTTP/1.1, seis conexões por servidor),
    a velha fecha primeiro.
  - **Reconecta ele mesmo.** No `error`, o gerente fecha o `EventSource`, para o navegador não reconectar sozinho
    com um `Last-Event-ID` que o gerente não controla, e reabre com `r=retry` depois de uma espera que começa em 1 s,
    dobra até 30 s e varia ±30%. A espera só volta a 1 s depois de 60 s conectado.
  - **Proxy que segura o stream.** Se o `rwfw-open` não chegar em 10 s depois do `open`, o gerente fecha, avisa no
    console, põe o atributo `stalled` nos elementos e tenta de novo com a mesma espera.
  - **A aba oculta** fecha a conexão depois de `streams.hidden_close_secs` (item 11).
  - **Estado visível:** o atributo `connected` fica nos `<rwfw-stream>` enquanto a conexão ouve. O morph não o tira
    (`turbo:before-morph-attribute`), e o gerente o tira no `turbo:before-cache`, para a página restaurada não dizer
    "ao vivo" antes de conectar. Como o elemento é `hidden`, o CSS do app mostra o estado por um irmão ou por
    `:has()`; o guia dá o exemplo.
  - **Iframes:** cada documento tem o seu gerente e a sua conexão.

### 4. O refresh aplicado pelo `stream.js`

O gerente aplica o refresh ele mesmo, em vez de entregar um `<turbo-stream action="refresh">` ao Turbo. O Turbo
8.0.13 descarta o refresh que chega com visita em curso, renderiza um 500 por cima da página e sincroniza o valor dos
campos no morph, apagando o que a pessoa digita. Cada `rwfw-refresh` faz:

1. **Espera a visita em curso.** Entre o `turbo:visit` e o `turbo:load` de uma visita, o refresh fica devido e sai
   depois do `turbo:load`. Refreshes devidos se juntam num só.
2. **Busca a página:** `fetch(location.href)` com `Accept: text/html, application/xhtml+xml` e
   `X-Rwfw-Refresh: 1`. O shared props trata esse cabeçalho como trata o prefetch (`flash.rs:130`): não consome o
   flash, que pode ser da resposta de um formulário noutra aba.
3. **Aplica** quando a resposta é 2xx, redirect seguido ou 4xx:
   `Turbo.visit(url, {action: "replace", shouldCacheSnapshot: false, response: {statusCode, redirected,
   responseHTML}})`, que o 8.0.13 aceita (`turbo.min.js:3914-3926`, `:3952-3970`). O `url` é o `response.url`, para
   que um redirect ao login troque a página e o histórico. Com a página na mesma rota e as metas do layout, a visita
   é um morph que guarda a rolagem.
4. **Guarda a página** quando a resposta é 5xx ou a rede falha: nada muda na tela, e o refresh continua devido, com
   nova tentativa depois de 1 s, dobrando até 30 s. Um `rwfw-refresh` novo se junta ao devido.
5. **Poupa o que a pessoa digita.** Durante o morph de um refresh do stream, o gerente cancela o
   `turbo:before-morph-element` do campo com foco e dos campos alterados: valor diferente do `defaultValue`,
   `checked` diferente do `defaultChecked`, ou `select` com outra opção marcada. O resto da página se atualiza.
6. **Trava contra laço.** Mais de 5 refreshes do stream em 10 s param os refreshes por 30 s, com um `console.warn`
   dizendo que algum GET publica num canal que a própria página ouve. O guia diz que GET não publica.

Pré-requisitos e avisos:

- **As metas do layout.** O refresh é um morph com rolagem guardada só com `<meta name="turbo-refresh-method"
  content="morph">` e `<meta name="turbo-refresh-scroll" content="preserve">`, que o layout gerado tem
  (`base.html.j2:57-58`). Sem elas, cada mensagem troca o `<body>` e volta ao topo. O lettrebox, o api-broker e o
  portal do clia não as têm. O UPGRADING e o guia as põem como pré-requisito do `<x-stream>`.
- **Em dev**, o console avisa quando falta a meta do morph e quando há `<turbo-frame>` com `src` sem
  `refresh="morph"` (esse frame voltaria ao conteúdo do HTML inteiro, por exemplo à página 1 de uma lista
  paginada).
- **O que o JS controla** (um menu aberto, uma aba de componente) volta ao HTML do servidor num morph. O guia ensina
  `data-turbo-permanent` para isso.

### 5. O endpoint `/__rwfw/stream`

- `GET /__rwfw/stream`, montado pelo framework quando há pelo menos um canal com regra diferente de `nobody`. Sem
  nenhum, responde 404.
- Como o endpoint reativo (`reactive/endpoint.rs:67-77`), ele mora em `/__rwfw/`, onde o shared props não roda: não
  consome o flash. As três queries do usuário rodam uma vez por conexão, no próprio endpoint.
- **Em ordem, do barato ao caro:**
  1. **Origem** (abaixo). Recusa sem regra e sem vaga.
  2. **Forma:** pelo menos um token; o `since` numérico, se vier; o `r` em `back` ou `retry`, se vier. De cada
     token: o formato, a versão, o MAC e um padrão declarado que case o `c`. Repetidos se juntam. Acima de
     `streams.max_channels` (50), os primeiros valem e o resto fica de fora, com `warn` agregado.
  3. **Sessão:** lê o cookie e carrega o usuário uma vez (`find_current_user`), pendente incluído, e confere o `u`
     de cada token contra o hash do id dele, ou `-` contra nenhuma sessão.
  4. **Taxa:** cada usuário, ou cada IP sem sessão, abre até 60 conexões por minuto, com rajada de 20.
  5. **Vaga**, reservada de forma atômica e solta em qualquer recusa adiante (item 14).
  6. **Regras**, em série, com prazo total de 5 s. O resultado fica num cache de 30 s por (hash da sessão, canal),
     na instância, limpo pelos avisos daquele usuário (item 8).
  7. **Assina** os canais no barramento, numa `Subscription` só.
  8. **Decide** o refresh de abertura (item 7) e devolve o stream.
- **A origem.** O rwfw não tinha checagem de `Origin`. A regra:
  - `Sec-Fetch-Mode: navigate` (alguém abriu a URL do stream numa aba ou num link de outro site): 403, porque não
    é um `EventSource`;
  - `Sec-Fetch-Site` presente e diferente de `same-origin`: recusa;
  - sem `Sec-Fetch-Site` (navegador antigo ou cliente sem navegador): sem `Origin`, aceita; `Origin: null`, recusa;
    com `Origin`, aceita se o host e a porta forem os do `Host` do pedido, os do `X-Forwarded-Host` de um proxy
    confiável (`server.trusted_proxies`) ou os de `app.url`. O esquema não entra, porque atrás de proxy com TLS o
    app vê `http`.

  O `EventSource` da mesma origem, sem `withCredentials`, não manda `Origin` no Chromium nem no Firefox, e manda
  `Sec-Fetch-Site: same-origin`. O WebKit não foi conferido: o gate confere no WebKitGTK, o motor do Tauri no Linux.
  A recusa sai como 200 + `rwfw-stop invalid`, com `warn` agregado dizendo a origem vista e a esperada.
- **Cada recusa** sai como o item 10 manda: 200 com eventos de controle, porque uma resposta que não seja 200 mata o
  `EventSource`. A exceção é o `navigate` (403).
- **Cabeçalhos:** `Content-Type: text/event-stream`, `Cache-Control: no-cache, no-transform` (o `no-transform`
  impede a compressão nos proxies que respeitam o cabeçalho) e `X-Accel-Buffering: no`, que desliga o buffer do
  nginx por resposta. O corpo começa com um comentário de 2 KB, que atravessa os buffers pequenos de antivírus e
  proxies de empresa.

### 6. O que o stream manda

Todo evento leva `data`: o Firefox descarta a mensagem sem `data` com o `id` junto, e o WebKit perde o `id` na
reconexão (`revisao-fatos.md`, "Conferido e certo").

| Evento | Nome SSE | `data` | `id` | Quando |
|---|---|---|---|---|
| abertura | `rwfw-open` | `{"v":1,"hide":30}` (versão do protocolo e `hidden_close_secs`) | se em dia | primeiro evento, logo depois de assinar; leva também `retry:` sorteado de 1 a 10 s |
| refresh | `rwfw-refresh` | `1` | o instante do envio | mensagem, lacuna, abertura que pede, reabertura recusada |
| sinal de vida | `rwfw-tick` | `0` | se em dia | a cada `streams.tick_secs` (15) sem outro evento |
| parada | `rwfw-stop` | `{"reason":"…"}`, com `"retry"` em ms quando o motivo pede espera | não | recusa, vida máxima, desligamento (item 10) |

- **O `id` é a marca d'água:** "até este instante, a página sabe de tudo". Só leva `id` o evento que sai com a
  conexão **em dia**, ou seja, com o barramento na fase `Listening` e nenhum refresh devido a ela. Fora disso, o
  tick sai sem a linha `id:`. O refresh leva o instante do envio, porque o GET dele lê depois disso. O gerente só
  adota o `id` de um refresh quando o aplica com sucesso; enquanto o refresh estiver devido, a marca d'água dele
  fica onde estava. É essa marca que vai no `since` da próxima abertura.
- **Mensagem:** cada `Delivery::Message` de um canal da conexão deixa um refresh devido. O primeiro sai depois de
  uma espera sorteada em `[0, min(5 s, 2 ms × assinantes locais do canal)]`: dez assinantes esperam até 20 ms, e
  2 500 se espalham em até 5 s, em vez de 2 500 GETs no mesmo instante. Os seguintes respeitam `streams.refresh_min_ms`
  (1000) por conexão, e o que chega dentro da janela vira um refresh só, no fim dela.
- **Lacuna:** um `Delivery::Gap` deixa um refresh devido, com a espera de "não se sabe" do item 7.
- **O tick** mantém viva a conexão em proxies com corte de ociosidade (nginx e ALB em 60 s, o nginx do broker em
  120 s, a Cloudflare em 125 s). O teto de `tick_secs` é 50, para o tick nunca sair na borda do corte.
- **Os eventos sem nome** não existem no modo página. Na função de dados, o evento sem nome é a mensagem (item 12).

### 7. "Mudou desde": a memória do barramento

A pergunta "a página está velha?" aparece em quatro lugares, e todos se respondem com a mesma regra:

- o intervalo entre a chegada do request da página e a assinatura, que hoje o `?total=` do blog cobre;
- a página restaurada do cache do Turbo ou do bfcache;
- a volta da aba oculta;
- a reconexão depois de uma queda.

**A memória:** o registro do barramento passa a guardar, para cada canal, o instante (relógio do sistema) da última
mensagem que esta instância recebeu, `last(c)`. Ele grava ao despachar, haja ou não assinante, sob o mesmo lock do
`dispatch` (`bus/registry.rs:233-272`). No Postgres, o listener recebe todo `NOTIFY` do app; no Memory, todo publish
passa pelo registro. A memória guarda só a janela de `bus.history_secs` (600) e no máximo `bus.history_max` (100 000)
canais. O mais velho sai primeiro.

**A borda do que se sabe**, `known_since`:

- fora da fase `Listening` (barramento abrindo, fora, fechado), é **agora**: nada se sabe;
- na fase `Listening`, é o maior entre o início da escuta (no Postgres, a primeira assinatura, porque o listener abre
  sob demanda), agora menos a janela, o fim da última lacuna `Resumed` (`bus/registry.rs:136-159`) e o instante mais
  novo que a memória já descartou por excesso.

O `/health` mostra o `known_since` efetivo.

**A regra:** o `since` da conexão é o maior entre o `Last-Event-ID` e o `?since=`, limitado a agora. Com uma folga de
2 s para a diferença de relógio entre instâncias e o atraso de entrega:

| Situação, em ordem | Resultado |
|---|---|
| algum canal com `last(c) ≥ since − folga` | **mudou** |
| `since < known_since + folga` | **não se sabe** |
| fora disso | **em dia** |

Na abertura:

- **mudou:** o refresh sai na hora;
- **não se sabe, com `r=back` ou com `since` mais velho que a janela:** o refresh sai na hora. É uma pessoa voltando,
  não uma onda;
- **não se sabe porque a borda é da instância** (subida, lacuna, descarte por excesso): o refresh sai depois de uma
  espera sorteada em `[0, J]`, com `J = max(bus.refresh_jitter_ms, aberturas da instância no último minuto ÷ 200 por
  segundo)`. É o caso de todo mundo que reconecta numa instância recém-subida depois de um deploy: 5 000 abas
  espalham os GETs em 25 s, não em 5;
- **em dia:** nada.

O erro dessa regra fica do lado do refresh a mais, que custa um GET com morph, com duas exceções conhecidas:

- o relógio de duas instâncias divergir mais que a folga;
- no barramento em memória (SQLite, Tauri), o `publish_in` despacha antes do commit (`bus/mod.rs:367-389`). Uma
  transação que termina mais de 2 s depois do publish pode deixar a página velha. O guia manda publicar no fim da
  transação.

Uma conexão sem `since` não confere nada: é a de um cliente de dados que não passou cursor.

### 8. Revogação, reconferência e vida máxima

- **O registro de conexões da instância** (`state.streams`) guarda cada stream aberto com o usuário, o hash do
  cookie de sessão (nunca o cookie), os canais, o balde da vaga e um sinal para "reconfira agora". Ele serve à vaga
  (item 14), à revogação e ao desligamento (item 16).
- **Os avisos.** Uma tarefa por instância assina três canais, que levam o id do usuário no `id` da mensagem:
  - `auth.sessions_revoked`, que o mod-auth já publica nos fluxos do R22a (credenciais mudaram);
  - `auth.signed_out`, novo: o logout comum publica com o id de quem saiu. Não reaproveita o `auth.sessions_revoked`,
    que o `docs/AUTH.md:334-336` manda tratar como "feche tudo que a pessoa tem aberto": sair no celular não deve
    derrubar o WebSocket do desktop num app que segue a doc;
  - `rwfw.streams.recheck`, com um id de usuário, `*` (todos) ou `key:<chave>` (item 12).

  O aviso **reconfere**, não corta: as conexões de outras sessões da mesma pessoa passam. Os avisos do mesmo
  usuário se juntam numa reconferência, com espera sorteada de 0 a 2 s, no máximo uma por conexão a cada 2 s. O id
  é lido com tolerância: qualquer papel com `CONNECT` no banco consegue mandar `NOTIFY` (`docs/BUS.md:580-582`), e
  o que não for id válido é ignorado em `debug`. Uma lacuna na assinatura da tarefa reconfere todas as conexões,
  espalhadas em 30 s. A tarefa nasce com o primeiro stream registrado, só em papel que serve HTTP, e termina com o
  fim do barramento.
- **O logout.** `delete_session` passa a devolver o id do usuário (`DELETE … RETURNING user_id`, no Postgres e no
  SQLite 3.35 ou mais novo). O logout publica `auth.signed_out` antes dos dois `return`, o do OIDC incluído
  (`logout.rs:36-69`). Um erro do barramento vai para o `warn` e não falha o logout.
- **Quem muda acesso avisa.** `rwfw_core::streams::recheck_user(&state.bus, &db, user_id)` e
  `recheck_all(&state.bus, &db)` publicam `rwfw.streams.recheck` no mesmo `ConnectionTrait` em que a mudança foi
  gravada. O `recheck_all` serve à permissão tirada de um papel, que muda o acesso de todos os que o têm
  (`grant_permission_to_role`, `auth.rs:874-897`; `load_permissions`, `auth.rs:1124-1137`). O core não chama
  sozinho nas funções de papel, porque elas não recebem o barramento; o guia manda o app chamar. Uma mudança feita
  pela CLI (`rwfw rbac`) espera a reconferência periódica, e o guia diz isso.
- **A reconferência** é por sessão: a cada rodada, uma carga do usuário por hash de sessão
  (`auth::find_current_user_by_hash`, nova), dividida entre as conexões daquela sessão. Ela:
  1. compara o usuário com o `u` dos tokens;
  2. roda de novo a regra de cada canal. As regras prontas decidem pelo usuário recarregado, sem query.

  Ela acontece no aviso e a cada `streams.recheck_secs` (300). A primeira de cada conexão é sorteada em
  `[0, recheck_secs]`, e as seguintes variam ±10%, para as conexões abertas juntas num deploy não se reconferirem
  juntas para sempre. Uma sessão que sumiu ou uma regra que agora diz não manda refresh + `rwfw-stop` (item 10). Um
  `Err` mantém a conexão, vai para o log e tenta de novo em 30 s: um soluço do banco não corta todo mundo.
- **O relógio.** O corpo do stream roda dentro de `state.clock.clone().scope(..)` para tudo que é sessão, regra e
  banco, como o handler; assim um teste com `app.travel(..)` expira a sessão na reconferência. O `t`, os `id` e a
  memória do barramento leem o `SystemTime` diretamente.
- **Vida máxima:** depois de `streams.max_lifetime_secs` (3600, com ±10%), o stream manda o refresh devido, se
  houver, e termina com `rwfw-stop` `renew` e uma espera sorteada de 0 a 2 s. A conexão nova passa pelo item 5
  inteiro, e o item 7 dá "em dia" se nada mudou. A vida máxima é a rede de proteção para o que a reconferência não
  pegar, e espalha as conexões pelas instâncias.
- **Custo:** uma carga de usuário (três queries) por sessão a cada `recheck_secs`, mais as regras próprias do app.
  Com 10 000 conexões de 3 000 sessões, dá cerca de 30 queries por segundo na instância, mais as regras que
  consultam o banco. O padrão acompanha o Mercure do Laravel (cerca de 4 min); o produto vizzita usa 30 s.

### 9. Quem perdeu o acesso: o refresh na reabertura

Uma recusa na **primeira abertura** manda só o `rwfw-stop`: a página acabou de ser renderizada com aquele canal, e
refazê-la renderizaria o mesmo `<x-stream>`. Uma recusa numa **reabertura** (`r=back` ou `r=retry`) manda refresh +
`rwfw-stop`: a pessoa voltou à aba depois de perder o acesso, e a página precisa ir ao GET, que redireciona ao login
ou mostra o 403. As duas travas do item 10 impedem laço.

### 10. Paradas

Uma resposta que não seja 200 encerra o `EventSource` para sempre (spec e WPT; `pesquisa-referencias.md` §7). Por
isso toda recusa, menos o `navigate`, sai como 200 com eventos, e cada motivo diz ao gerente quando tentar de novo:

| Motivo | Quando | Na reconferência | O que o gerente faz |
|---|---|---|---|
| `invalid` (forma) | token malformado, versão desconhecida, padrão desconhecido, origem recusada | — | para até os tokens mudarem; `console.error` |
| `invalid` com `"key":true` | token bem formado com MAC errado (chave trocada, restart sem secreta) | — | um refresh, no máximo um por aba a cada 10 min (`sessionStorage`), e reabre com os tokens novos |
| `signed_out` | o `u` não bate com a sessão (logout, expiração, troca de conta) | refresh + stop | reabre quando o `u` de algum token muda |
| `denied` | a regra diz não | refresh + stop | reabre quando os tokens mudam por uma navegação da pessoa, não pelo refresh do stream |
| `full` | vaga ou taxa (item 14) | — | tenta de novo depois do `retry` (60 a 300 s, sorteado) ou na volta da aba |
| `renew` | vida máxima, desligamento, regra com `Err` na abertura | — | reabre com `r=retry` depois do `retry` |

As duas travas contra laço: o `signed_out` só reabre se o `u` mudou (o pendente não entra em laço, porque o `u` dele
é o da sessão, e o endpoint compara com a sessão), e, entre elementos de mesmo nome, vale o token de `t` mais novo
(um token preso num `data-turbo-permanent` não vence). Em dev, o `stream.js` escreve no console todo `rwfw-stop`.

### 11. A aba oculta, o cache do Turbo e o bfcache

- **Aba oculta:** o `visibilitychange` para `hidden` arma o fechamento em `streams.hidden_close_secs` (30; 5 em dev,
  quando não configurado); a volta antes disso desarma. Ao fechar, o gerente guarda a marca d'água. Na volta,
  reabre com `r=back`, e o item 7 decide se a página precisa de refresh. Com as ocultas fechadas, o limite de seis
  do HTTP/1.1 conta só as janelas visíveis. Em dev são duas conexões por janela visível (livereload e stream), e o
  guia diz isso.
- **Cache do Turbo:** a visita de restauração mostra o snapshot sem request (`turbo.min.js:4140-4148`). Os
  `<rwfw-stream>` do snapshot voltam com o `t` da renderização original. Com os mesmos nomes, a conexão não mudaria,
  e por isso o elemento com `t` velho faz o gerente reabrir com `r=back` e `since` igual a esse `t` (item 3). Custa
  uma reabertura por volta a uma página em cache.
- **bfcache:** no `pagehide`, o gerente fecha a conexão de fato. No `pageshow` com `persisted`, reabre com `r=back`.
  Os motores diferem: o Firefox não guarda a página com `EventSource` aberto, o Chrome guarda e despeja depois de
  60 s com o pedido aberto, e o Safari cancela o stream e reconecta sozinho com a URL velha
  (`revisao-fatos.md` item 27). Fechar no `pagehide` acerta os três.
- **O livereload de dev** também fecha com a aba oculta, depois de 5 s, e reabre na volta. Para não recarregar a
  página a cada volta, o `/__rwfw/livereload` manda no `id` uma geração: o instante de subida do processo mais o
  número de recargas. Ao reabrir, o `dev-livereload.js` recarrega só se a geração mudou. O arquivo é do app; o
  `rwfw new app` e o dogfood levam a versão nova, e o UPGRADING dá a cópia opcional. O livereload não entra na
  conexão do stream.

### 12. Fora do navegador: a função de dados

O protocolo dos itens 5 a 10 é uma peça de biblioteca que o endpoint único usa e que uma rota do app pode usar com a
autenticação dela:

```rust
use rwfw_core::{channel, streams};

/// GET /sync/events: o desktop ouve "o índice deste usuário mudou".
async fn events(
    data: streams::Data,          // lê Last-Event-ID, ?since=, o IP e confere a origem
    device: DeviceAuth,           // o extractor do app: x-device-token
) -> Result<Response, AppError> {
    let name = channel!("sync.users.{user}", user = device.user_id)?;
    let device_id = device.id;    // Copy; um String seria clonado antes do async move
    Ok(data
        .channels([name])
        .user(device.user_id)                     // recebe o aviso de recheck_user e o logout
        .key(format!("device:{device_id}"))       // recebe recheck_key(.., "device:7")
        .recheck(move |state| async move {        // a cada streams.recheck_secs e nos avisos
            DeviceRepository::new(state.db.clone()).is_active(device_id).await
        })
        .response())
}
```

- **`streams::Data`** é um extractor: lê o `Last-Event-ID`, o `?since=` e o `ClientIp` do request e faz a mesma
  checagem de origem do item 5. Um cliente sem navegador não manda `Origin` nem `Sec-Fetch-*` e passa.
- **Os canais** são `ChannelName`, feitos pelo `channel!` (item 13). Uma rota que leia o nome do cliente
  (`?channel=`) deixaria ouvir `auth.sessions_revoked` ou o canal de outro tenant; por isso o texto solto só entra
  por `ChannelName::unchecked`, que o guia desaconselha. O boot exige que o padrão esteja declarado; `rules::nobody`
  serve.
- **A reconferência é obrigatória.** `.response()` só existe depois de `.recheck(f)` ou de `.no_recheck()` (tipo por
  estado). O fecho é `Fn(AppState) -> impl Future<Output = Result<bool, AppError>> + Send + Sync + 'static`, com as
  três saídas do item 1. Ele roda a cada `streams.recheck_secs` e nos avisos de `.user(id)` (`auth.signed_out`,
  `auth.sessions_revoked`, `recheck_user`) e de `.key(k)` (`recheck_key(&bus, &db, k)`). Quando diz não, sai
  `rwfw-stop` `denied` e o fim.
- **Os eventos** são os do item 6, com duas diferenças:
  - cada mensagem vira um evento sem nome, sem juntar e sem espera, com `{"channel":"sync.users.42","id":"9001"}`
    e `id:` do instante da chegada;
  - no lugar do refresh sai `rwfw-resync`, que diz "busque de novo pelo seu cursor": um `Overflow`, uma lacuna ou uma
    abertura que dê "mudou" ou "não se sabe".
- **O registro de conexões** conta o stream de dados como os outros, pelo usuário de `.user(id)` ou pelo IP, e o
  desligamento o fecha.
- **O cliente:**
  - o `EventSource` serve a um app sem Turbo e com cookie;
  - um cliente com cabeçalho próprio usa um leitor de SSE por `fetch` (o mobile do vizzita já faz assim) ou o da
    linguagem dele;
  - o `since` vem sempre do servidor, nunca do relógio do cliente (um desktop com o relógio adiantado perderia
    mudanças): o `id` do último evento, ou o `streams::now_ms()` que a rota de busca do app devolve junto dos dados;
  - para não perder nada entre a primeira busca e a assinatura, o cliente abre o stream, espera o `rwfw-open` e só
    então busca, ou passa como `since` o instante que a busca devolveu;
  - depois de um `rwfw-resync` ou de uma reconexão, o cliente soma uma espera própria, sorteada, antes de buscar,
    para um deploy não virar uma onda de buscas pesadas (o pull do neodrive, o snapshot do coffrebox).

  O guia dá os roteiros.
- **O endpoint único usa a mesma máquina**, no modo página.

### 13. Publicar: `channel!`

```rust
state.bus
    .publish_in(&txn, Message::new(channel!("shop.orders.{id}", id = order.id)?, order.id))
    .await?;
```

- `rwfw_core::channel!(padrão, params…)` é um proc-macro do `rwfw-macros`, reexportado em `rwfw_core` como o `sql`
  (`lib.rs:46-48`). Ele confere **na compilação** que os nomes dos parâmetros batem com o padrão, como o `route!`
  (`crates/rwfw-macros/src/route.rs:96-140`), e registra o uso por `inventory`. O boot confere que o padrão está
  declarado (`routes/mod.rs:315-340`, `:457-465`).
- Ele codifica cada valor como o item 1 e devolve `Result<ChannelName, ChannelError>`, com `From` para `AppError` e
  `BusError`. Só o valor vazio ou longo demais dá erro; sem o `channel!`, um `1.2` iria para `shop.orders.1.2`, que
  nenhuma página ouve.
- `Message::new("…")` com texto livre continua funcionando. O `channel!` é o caminho que o guia ensina.
- Um `channel!` num binário de teste obriga todo app daquele binário a declarar o canal, porque o `inventory`
  registra cada uso linkado. Os testes de stream do core ficam num `[[test]] streams` próprio, com
  `required-features = ["testing"]`, e o `docs/TESTING.md` explica por quê.
- O `#[derive(Event)]` do R24 usa a mesma conferência.

### 14. Vagas, taxa e proxies

- **Vagas por instância**, reservadas antes das regras e soltas em qualquer recusa:
  - por usuário, `streams.max_per_user` (30);
  - sem sessão, por IP, `streams.max_per_ip` (200), contado pelo prefixo IPv6 que os limites já usam
    (`limits.ipv6_prefix`). O número maior serve ao escritório, à escola e à CGNAT de celular;
  - cliente de IP desconhecido (`ClientIp::key()` é `None`, por exemplo um proxy confiável que não mandou o
    cabeçalho): uma vaga coletiva de 30 × `max_per_ip`, com `warn` uma vez por processo, como os limites fazem com a
    chave `?` (`docs/LIMITS.md:158-162`).

  Com o balde cheio, a conexão **mais velha** do balde sai com `rwfw-stop full`, e a nova entra. Uma conexão morta
  (notebook fechado, NAT que esqueceu o fluxo) não segura a vaga de quem volta, e não é preciso mexer no TCP do
  socket aceito.
- **Teto da instância:** `streams.max_total`, por padrão 80% do limite de arquivos abertos. No boot, com canal
  declarado, o rwfw sobe o limite brando de `RLIMIT_NOFILE` até o rígido (Unix). Com o teto cheio, a nova recebe
  `full`. O `docs/DISTRIBUTION.md` fala do `LimitNOFILE` do systemd.
- **Taxa de aberturas:** 60 por minuto por usuário ou IP, com rajada de 20; acima, `full` com `retry`. Uma abertura
  roda o usuário e as regras, e sem taxa um script em laço esgotaria o pool. O 429 não serve, porque mataria o
  `EventSource`.
- **Canais por conexão:** `streams.max_channels` (50), e a URL de até 6 KB no JS (item 3). O nginx recusa com 414 a
  linha de pedido acima de um buffer de `large_client_header_buffers` (padrão `4 8k`); o `DISTRIBUTION.md` cita o
  número.
- **Proxies:** os cabeçalhos e o comentário de 2 KB do item 5, o `rwfw-tick` e o `stalled` do JS. O
  `docs/DISTRIBUTION.md` ganha o trecho de nginx: `proxy_buffering off` no local do stream, `proxy_read_timeout`
  acima de 15 s, `proxy_set_header Host` (o trecho de hoje manda `127.0.0.1:3000`, o que quebraria a checagem de
  origem), `large_client_header_buffers` e `http2 on`. E a nota de que o Traefik e a Cloudflare passam com o tick.
- **HTTP/2:** em produção atrás de proxy com TLS e HTTP/2 ligado, o limite de seis não vale. O nginx só fala HTTP/2
  com `http2 on;`, e o nginx de produção do broker hoje escuta `ssl` sem ele. O dev e o Tauri ficam no HTTP/1.1, e
  por isso existem a conexão por aba e o fechamento da aba oculta.
- **Saúde:** o `/health` ganha o número de streams abertos, os refreshes por segundo e o `known_since`.
- **Logs:** cada recusa sai em `debug`. O `warn` sai agregado por (padrão, motivo), uma vez por minuto, com a
  contagem: um canal de admin no layout recusa todo mundo que não é admin, e um `warn` por página vista afogaria o
  log.

### 15. A chave

A subchave é sempre `HMAC(chave base, "rwfw.streams:" + env)`. Com o `env` dentro, uma secreta copiada de staging
para produção não faz o token de um valer no outro.

| Situação | Chave base |
|---|---|
| `secret_key` / `RWFW_SECRET_KEY` presente | a secreta |
| sem secreta, `env` declarado `development` ou `test` | `SHA-256("rwfw-streams:" + diretório)`, com rótulo próprio, diferente da reativa |
| sem secreta, `env` não declarado | aleatória por processo, com `warn`: cada restart faz as páginas abertas recarregarem uma vez (item 10), e com mais de uma instância é preciso a secreta |
| `rwfw-tauri` | uma chave de streams própria, aleatória por execução, passada por override interno; sem `warn` |
| sem secreta, `production` ou qualquer outro `env` declarado (staging), com canal de regra diferente de `nobody` e papel que serve HTTP | o boot para |

- O caso "não declarado" usa o `is_development_declared` do R22.
- O `rwfw-tauri` não gera um `secret_key`: o `secret_key` também alimenta o `keyed_hash` do mod-auth, a subchave dos
  limites e a chave reativa, e passaria a conferência de produção do mod-auth sem querer.
- **Troca de chave.** Uma lista de chaves anteriores fica fora do R23: o `invalid` por MAC faz cada aba recarregar uma
  vez e pegar tokens novos (item 10).
- **Troca de formato.** O token é a versão `1`. Uma versão futura aceita a anterior por uma release; o guia registra
  a regra.

### 16. Desligamento

- O registro observa a fase do barramento. Quando ela vira `Closed` (o `process::serve`, o `TestApp`, o
  `stop_jobs` do Tauri ou um `main` próprio com `into_parts`), cada stream manda o refresh devido, se houver, e
  `rwfw-stop` `renew` com espera sorteada de 1 a 10 s, e termina. Os temporizadores (tick, reconferência, janela do
  refresh, vida máxima, esperas) ficam num `select` com o fim: nenhum segura o dreno.
- A espera sorteada espalha a reconexão de um deploy, e o item 7 espalha os refreshes de "não se sabe".
- O `shutdown` do `rwfw-tauri` ganha prazo no `join` (8 s, como `jobs.shutdown_secs`): o caminho só com router não
  fecha o barramento (`crates/rwfw-tauri/src/lib.rs:118-128`) e esperaria o stream para sempre.

### 17. A config

```yaml
streams:
  tick_secs: 15            # 5 a 50
  recheck_secs: 300        # 30 a 3600
  max_lifetime_secs: 3600  # 300 a 86400, com ±10%
  hidden_close_secs: 30    # 0 a 3600; 5 em dev quando não configurado
  refresh_min_ms: 1000     # 0 a 10000
  max_per_user: 30         # 1 a 1000, por instância
  max_per_ip: 200          # 1 a 100000, sem sessão, por instância
  max_total: auto          # auto (80% do limite de arquivos abertos) ou um número
  max_channels: 50         # 1 a 200
bus:
  history_secs: 600        # 60 a 86400
  history_max: 100000      # 1000 a 1000000
```

- Um valor fora da faixa ou uma chave desconhecida para o boot com a chave na mensagem, na forma do código
  ("must be from 30 to 3600"), como nas seções do R21 e do R22.
- O harness de teste (`is_test_harness`) aceita valores abaixo da faixa, para testar a vida máxima e a
  reconferência em segundos, e põe `refresh_min_ms: 0`, como já põe `bus.refresh_jitter_ms: 0`.
- Com SQLite, canais declarados e `role` diferente de `all`, o boot dá `warn`: o barramento em memória é do processo
  (`docs/BUS.md:792-793`), e o que o worker publicar num processo separado não chega às páginas.

### 18. O blog, o demo e o dogfood

- **O blog:**
  - a rota `routes/posts/stream.rs` sai;
  - o `channels.rs` do blog declara `c.channel("blog.posts", rules::anyone)`;
  - a lista troca o `<turbo-stream-source …?total=…>` por `<x-stream :channel="channel('blog.posts')" />`;
  - o `POST /blog/posts` publica com `channel!("blog.posts")?`;
  - o card inserido vira refresh por morph. O post novo aparece no topo porque a lista é a mais nova primeiro
    (`post_repo.rs:38`); as metas do layout fazem o refresh por morph, sem perder a rolagem.
- **O demo**, com a tabela de progresso da segunda entrevista:
  - o mod-demo ganha a migração `demo_exports`: `id` (o id do job), `rows`, `percent` (0 a 100), `updated_at`;
  - o `POST /demo/export` enfileira o job e grava a linha na mesma transação, e redireciona com 303 para
    `GET /demo/exports/{id}`, em vez do 202 com JSON;
  - o job, a cada quarto: grava o percentual pelo `state.db` (que comita na hora) e **depois** publica em
    `channel!("demo.exports.{id}", id = job_id)?`. No fim, publica com `publish_in(ctx.db(), ..)`, que sai junto da
    conclusão do job (`docs/BUS.md:802-803`). É o padrão "grava e depois publica" que o guia ensina;
  - a página mostra a barra com o `percent` da linha e o estado do job (`jobs.status_in`: na fila, rodando, pronto,
    morto), com `<x-stream :channel="channel('demo.exports.{id}', id=export.id)" />`;
  - o canal `demo.exports.{id}` tem a regra `rules::anyone`, a mesma visibilidade da página, que é pública no
    demo. O guia diz que num app a regra confere o dono;
  - o canal `demo.export` antigo sai; o `docs/BUS.md:802-803` e o `docs/JOBS.md` passam a citar o novo.
- **O livereload** do dogfood e do template ganha a geração do item 11.

### 19. CLI e desktop

- `rwfw new module` gera `channels.rs` com `pub fn declare(c: &mut Channels) {}` e o liga no `impl Module`
  (`crates/rwfw-cli/src/commands/new_module.rs`, como o `schedule.rs` e o `limits.rs`).
- `rwfw new app` não muda além do livereload: o componente e o JS vêm do framework.
- `rwfw new app --tauri`: nada novo; a chave sai do item 15.
- As skills: a `rwfw-frontend` troca os cinco passos à mão pelo `<x-stream>`; a `rwfw-module` ganha o
  `channels.rs`; a `rwfw-testing`, os ajudantes do item 20; a `rwfw-upgrade`, a alpha.25. Uma skill nova,
  `rwfw-streams`, entra na lista de `crates/rwfw-cli/src/commands/agents.rs`, como cada recurso grande ganhou a sua.
  O `crates/rwfw-cli/agent-files/block.md` ganha a regra: "página ao vivo é `<x-stream>` (`rwfw docs streams`),
  nunca rota SSE à mão".

### 20. Os testes do app

- `rwfw_core::testing` ganha o cliente de SSE, que hoje é local ao teste do blog
  (`crates/rwfw-app/tests/blog.rs:299-349`):
  - `app.stream(&[&token]).since(ms).back().open().await` abre contra um `serve()` único do app, com o cookie de
    sessão do jar (`app.sign_in(id)`, `testing/mod.rs:436-464`). O `serve()` não usa o jar hoje, e o ajudante
    resolve isso;
  - `stream.next_event()`, `wait_for("rwfw-refresh")`, `assert_refresh()`, `assert_stopped("denied")`;
  - `app.channel_token("shop.orders.{id}", &[("id", "42")], Some(user.id))` faz o token que a página faria.
- O `TestApp` em memória lê o corpo inteiro (`testing/request.rs:193-195`) e não serve para stream; o guia manda
  usar o `serve()`.

### 21. A documentação

- **Guia novo `docs/STREAMS.md`** ("Live pages"): o `channels.rs` e as regras (com o erro da regra fraca), o
  `<x-stream>` e as metas do layout, o refresh e o que ele poupa, o protocolo, o "mudou desde", a revogação, a
  função de dados com os roteiros de cliente, as vagas, os proxies, a chave, os testes, e "GET não publica". O link
  `crates/rwfw-core/docs/STREAMS.md` e o nome `"streams"` no teste `rwfw_core_ships_its_guides`
  (`crates/rwfw-cli/src/commands/docs.rs:453-475`) o põem no `rwfw docs streams`.
- **`docs/BUS.md`:** a seção "Live pages over SSE" encolhe para "o `<x-stream>` faz isto; veja STREAMS". Ganham
  lugar a memória do barramento (`history_*`), o canal novo do demo e o aviso de publicar no fim da transação no
  barramento em memória.
- **`docs/FRONTEND.md`:** a seção do `<turbo-stream-source>` (perto da linha 975) passa a ensinar o `<x-stream>`.
- **`docs/MODULES.md`:** o `channels.rs`, o gancho `channels` e o componente do framework fora de `rwfw/`.
- **`docs/AUTH.md`:** o `auth.signed_out`, o `recheck_user` e o `recheck_all` para quem muda acesso, o
  `Listen::signed_in()` do pendente.
- **`docs/JOBS.md`**, **`docs/TESTING.md`**, **`docs/DISTRIBUTION.md`** (nginx, `LimitNOFILE`), **`CHANGELOG.md`**,
  **`UPGRADING.md`** e o **`ROADMAP.md`** (status, e a decisão "checado ao conectar" atualizada pela escolha 3).

## Mensagens

Erros de boot, em inglês como o resto, todos numa mensagem só:

- ``module `shop`: channel pattern "shop.orders-{id}": a parameter is a whole segment: {id}``
- ``channel patterns "shop.orders.{id}" (module `shop`) and "shop.orders.recent" (module `shop`) match the same names``
- ``module `shop`: channel pattern "rwfw.x": the prefix rwfw. belongs to the framework``
- `template shop/orders/show.html.j2:12: channel('shop.order.{id}'): no such channel; did you mean "shop.orders.{id}"?`
- `template shop/orders/show.html.j2:12: channel('shop.orders.{id}'): missing parameter "id"`
- `template shop/jobs.html.j2:4: channel('shop.jobs'): the rule is nobody, so no page can listen to it`
- `src/routes/orders.rs:40: channel!("shop.order.{id}"): no such channel`
- ``streams: RWFW_SECRET_KEY is required when env is production and module `shop` declares channels``
- `streams.recheck_secs must be from 30 to 3600`

Na compilação: `channel!("shop.orders.{id}", order = …)`: `unknown parameter "order"; the pattern has {id}`.

No render: `channel() needs a page request`; `channel('shop.orders.{id}'): parameter "id" is empty`.

Logs:

- `debug` por recusa, com `reason`, `pattern`, `module` e o id do usuário, sem o token;
- `warn` agregado por (padrão, motivo), uma vez por minuto, com a contagem;
- `warn` da origem recusada, agregado, com a origem vista e a esperada;
- `warn` quando uma regra dá `Err`, com o padrão;
- `debug` na abertura e no fim, com o número de canais e a duração;
- `warn` do SQLite com `role` separado e do cliente de IP desconhecido, uma vez por processo.

## Onde o código mora

| Peça | Lugar |
|---|---|
| `Channels`, padrões, ambiguidade, codificação de valores, `Listen`, `rules` | `crates/rwfw-core/src/streams/channels.rs` |
| token, subchave, `u` em hash | `crates/rwfw-core/src/streams/token.rs` |
| a máquina do stream (modos página e dados), eventos, marca d'água, janela, fan-out, temporizadores | `crates/rwfw-core/src/streams/machine.rs` |
| endpoint, origem, forma, taxa, vagas | `crates/rwfw-core/src/streams/endpoint.rs` |
| `streams::Data` e `ChannelName` | `crates/rwfw-core/src/streams/data.rs` |
| registro (`state.streams`), tarefa dos avisos, reconferência, `recheck_*`, fim com o barramento | `crates/rwfw-core/src/streams/registry.rs` |
| `channel()`, `rwfw_asset()`, a variável escondida | `crates/rwfw-core/src/streams/template.rs`; registro em `view/renderer.rs` (`layered_for_app`, `build`, ou um `set_*` como o `set_app_url`) |
| varredura de `channel('…')` | `crates/rwfw-core/src/routes/scan.rs` (a função genérica) e `streams/template.rs` |
| `channel!` | `crates/rwfw-macros/src/channel.rs` e `lib.rs`; reexport em `crates/rwfw-core/src/lib.rs`; usos em `streams/uses.rs` |
| memória do barramento, `known_since` | `crates/rwfw-core/src/bus/registry.rs`, `bus/mod.rs` |
| componente | `crates/rwfw-core/templates/components/stream/index.html.j2`; `view/framework.rs` |
| `stream.js` e a rota `/__rwfw/assets/{file}` | `crates/rwfw-core/static/stream.js`; `app.rs` (`framework_routes`, `:841-858`) |
| varredura de componentes com o framework primeiro | `crates/rwfw-core/src/view/tags.rs` |
| instante de chegada | `crates/rwfw-core/src/client_ip.rs` (a camada) |
| variável escondida e `Cache-Control: private` | `crates/rwfw-core/src/view/extractor.rs` (`View::merge`) |
| `X-Rwfw-Refresh` sem consumir o flash | `crates/rwfw-core/src/flash.rs`, `view/shared.rs` |
| config `streams` e `bus.history_*` | `crates/rwfw-core/src/config.rs` |
| gancho, campo `streams` do `AppState`, `RwfwApp::channels`, `pub mod streams` | `module.rs`, `app.rs`, `lib.rs` |
| `delete_session` com o id, `find_current_user_by_hash` | `crates/rwfw-core/src/auth.rs` |
| logout publica `auth.signed_out` | `crates/modules/auth/src/routes/logout.rs` |
| `RLIMIT_NOFILE`, `/health` | `crates/rwfw-core/src/process.rs`, `health.rs` |
| livereload com geração | `crates/rwfw-core/src/app.rs`, `dev_reload.rs`, `crates/rwfw-app/web/assets/dev-livereload.js` e a cópia do template |
| chave do desktop, prazo do `shutdown` | `crates/rwfw-tauri/src/lib.rs` |
| ajudantes de teste | `crates/rwfw-core/src/testing/stream.rs`, `testing/mod.rs` |
| testes do core | `crates/rwfw-core/tests/streams.rs`, `[[test]] streams` em `crates/rwfw-core/Cargo.toml` |
| CLI | `crates/rwfw-cli/src/commands/new_module.rs`, `docs.rs`, `agents.rs`, `agent-files/block.md` |
| blog | sai `crates/modules/blog/src/routes/posts/stream.rs`; `lib.rs`, `channels.rs`, o template da lista, o `POST` |
| demo | `crates/modules/demo/src/export.rs`, `channels.rs`, `migrations/`, `lib.rs`, `web/templates/exports/show.html.j2` |

## O que a implementação mudou

- **A regra que devolve `Err`** de pedido (4xx: `NotFound`, `Forbidden`, `Unauthorized`, `BadRequest`, `Validation`)
  conta como "não"; só os outros erros são "não sei agora" (item 1).
- **`recheck_all`** espalha as reconferências em max(2 s, 1 ms por conexão), até 30 s. O cache do usuário na
  reconferência vale min(30 s, `recheck_secs`/2), e os avisos o limpam.
- **Uma lacuna injetada por teste** (`TestBus::gap`) também move a borda da memória do barramento, como a real.
  O `TestApp::sign_out` publica o `auth.signed_out`, como o logout.
- **O `X-Rwfw-Refresh`** vale pela presença do cabeçalho, com qualquer valor.
- **Em https, a conexão nova que falha** tenta de novo enquanto a velha segue ouvindo; a velha só fecha quando a
  nova abre (ou em 10 s).
- **A função de dados:** o `rwfw-open` leva só `{"v":1}`, sem `hide`; o `rwfw-resync` da abertura vai no mesmo
  pedaço do `rwfw-open`, sem espera (a espera sorteada é do cliente), e leva `id` quando a instância está ouvindo;
  o `rwfw-open` não leva `id` quando há resync devido. Sem `.recheck`, o stream não acorda para reconferir. Um nome
  que nenhum padrão casa (`ChannelName::unchecked`) recusa com `invalid` na abertura.
- **O demo:** a coluna é `row_count`, e não `rows` (palavra-chave no SQLite). O job grava e publica a cada quarto
  pelo `state.db` e, no fim, publica `"done"` com `publish_in(ctx.db(), ..)`. O e-mail `demo.export_ready` aponta
  para `/demo/exports/{id}` (antes `/demo/poll?export=`), e a página de poll ganhou o botão "Start a live export".
- **A chave do desktop** vai na config, por `AppConfig::with_random_streams_key()` (escondida da doc), e o
  `resolve_key` a lê; o `RwfwApp::streams_key` da primeira etapa saiu.
- **O livereload** manda o evento `generation` na abertura (o id e o dado são `<início em ms>-<mudanças>`) e um
  `id` em cada mudança. O JS antigo continua funcionando, porque ignora o evento com nome.
- **Os avisos do `stream.js`** sobre as metas do layout e os `<turbo-frame src>` saem em `localhost`, que é como o
  script reconhece o desenvolvimento.
- **O e2e** roda num módulo de teste (`LivePages`, em `crates/rwfw-app/tests/e2e.rs`) com quadros por chave,
  página lenta e refresh com 500. O "servidor reiniciado" é um proxy TCP que corta as conexões sem evento de
  parada; a vida máxima (`renew`) tem o seu próprio teste.
- **A skill `rwfw-upgrade` não muda:** desde o R19 ela não nomeia versão, e o passo que manda aplicar cada seção do
  `rwfw docs upgrading` já cobre a alpha.25. As outras skills (`rwfw-frontend`, `rwfw-module`, `rwfw-testing` e a
  nova `rwfw-streams`) e o `block.md` mudaram como o item 19 pede.
- **O gate do WebKitGTK** rodou em 20/12/2026 no MiniBrowser do WebKitGTK 2.52.6, num Xvfb, atrás de um proxy TCP
  que registra os pedidos (`~/trabalho/rwfw/r23/webkit-gate.patch`). O `EventSource` manda
  `Sec-Fetch-Site: same-origin` e a origem passa; a mensagem vira o GET com `X-Rwfw-Refresh`; a conexão cortada
  reabre com `r=retry`. O nginx não está instalado nesta máquina: a parte "atrás do nginx do `DISTRIBUTION.md`" fica
  para quem publicar com ele.

## Alternativas descartadas

- **Um `<turbo-stream-source>` por `<x-stream>`:** sem JS novo, mas são N conexões, o morph não reconecta e um 502
  deixa a aba surda (escolha 1).
- **Entregar o refresh ao Turbo** (`connectStreamSource` e um `<turbo-stream action="refresh">`): o Turbo 8.0.13
  descarta o refresh durante uma visita, pinta um 500 por cima da página e apaga o campo que a pessoa digita
  (item 4).
- **Uma conexão para todas as abas** (aba líder por Web Locks, repasse por BroadcastChannel): resolve o limite de
  seis de vez, mas traz muito mais JS e casos de erro. O SharedWorker ainda não é Baseline widely.
- **Mudar o conjunto de canais sem reconectar** (um POST que acrescenta canal à conexão): teria de achar a
  instância que segura a conexão pelo barramento. Nenhum framework lido faz isso por SSE. O Echo/Mercure reabre,
  como o item 3 faz.
- **Token com prazo:** venceria dentro da conexão, porque a URL é fixa. O DHH recusou o prazo no turbo-rails (#61)
  e preferiu autorizar na conexão, que é o que a regra do `channels.rs` faz a cada conexão.
- **Token no cookie** (como o Mercure): o cookie é um por origem, e as abas com páginas diferentes brigariam por
  ele. O nome assinado não autentica, quem autentica é o cookie de sessão, e por isso ele pode ir na URL.
- **Token em JSON com o padrão dentro:** passava de 8 KB com 50 canais e punha o id do usuário em todo log de
  acesso (item 2).
- **Repor as mensagens perdidas** (outbox com `seq`, como o produto vizzita): o barramento não guarda histórico,
  e o refresh por morph recupera a página inteira. A função de dados manda `rwfw-resync`, e o cliente com cursor
  busca pelo cursor dele.
- **Reautorizar a cada 30 s**, como o produto vizzita: custa dez vezes mais queries, e com o refresh o stream só
  diz "mudou". O aviso imediato cobre o logout.
- **Responder 401/403/429 nas recusas:** matam o `EventSource` sem aviso (item 10).
- **Cifrar o token** (como o `Phoenix.Token.encrypt`): o nome vaza o mesmo que a URL da página, e o `u` já vai em
  hash.
- **`TCP_USER_TIMEOUT` no socket aceito** para achar conexões mortas: mataria um download lento direto. A vaga que
  despeja a conexão mais velha resolve o mesmo problema (item 14).
- **O livereload dentro da conexão do stream:** economizaria uma conexão por janela em dev, mas mistura uma peça de
  dev com a de produção. Fica para se o limite apertar de fato.
- **`warn` de boot para regra fraca em padrão com parâmetro:** o `anyone` de um post público é legítimo, e o aviso
  viraria ruído. O guia mostra o erro.

## Fora do R23

- `#[derive(Event)]`, turbo-streams específicos, o `request-id` que poupa a aba autora: R24.
- WebSocket: R25. Presença: fora desta leva (o clia pede).
- Tokens de API do framework com escopo: R35. Até lá, o app autentica o cliente na própria rota (item 12).
- Papel por tenant e o "principal": R33. Um ajudante `Listen::tenant(param)` que rode o `TenantCheck` do app pode
  vir com ele.
- Repor mensagens a partir de uma tabela (outbox): não está no roadmap.
- Uma conexão compartilhada entre abas.
- Lista de chaves anteriores para trocar a secreta sem recarregar as abas.

## O que fica aberto

- A chave reativa derivada do diretório num servidor sem `RWFW_ENV` (`config.rs:903-929`): é do componente
  reativo, não do R23. Vai como aviso no CHANGELOG e item para depois.
- O `rwfw.jobs` não é reservado no código (`jobs/mod.rs:67-68`). O `channels.rs` já recusa `rwfw.`; reservar no
  barramento é outro passo.
- O envio de `Origin` pelo `EventSource` da mesma origem no WebKit: o gate confere no WebKitGTK; se o WebKit mandar
  `Origin` com o host certo, a regra do item 5 já aceita.

## Release

- 0.1.0-alpha.25, depois do merge, como as anteriores.
- **UPGRADING:**
  - o gancho `channels` (opcional);
  - as duas metas do layout como pré-requisito do `<x-stream>`;
  - quem tinha stream à mão pode trocar pelo `<x-stream>` (o exemplo é o do blog);
  - o logout passa a publicar `auth.signed_out` (canal novo; o `auth.sessions_revoked` não muda de sentido);
  - `delete_session` devolve o id do usuário (quebra quem chamava esperando `()`);
  - a secreta em produção quando houver canal;
  - o `dev-livereload.js` novo (opcional);
  - o nginx (`proxy_set_header Host`, `large_client_header_buffers`, `http2`) e o `LimitNOFILE`;
  - um app que já tenha `components/stream/index.html.j2` passa a sobrescrever o do framework;
  - o `POST /demo/export` responde 303 e o canal `demo.export` virou `demo.exports.{id}`, para quem copiou o
    exemplo.
- **Avisos aos apps:** o lettrebox e o broker adotam o `<x-stream>` (com as metas); o neodrive e o coffrebox, a função
  de dados; o clia espera a presença e o R25.

## Testes

- **Unidade:**
  - padrões: parse, casamento, ambiguidade, `nobody` reconhecido;
  - codificação de valores: ida e volta, ponto, acento, vazio, longo demais;
  - token: formato, MAC, versão desconhecida, adulterado, `u` em hash, subchave separada da reativa e com o `env`;
  - a regra do "mudou desde" com a memória, a janela, o excesso, a lacuna e as fases do barramento;
  - a marca d'água: o tick sem `id` com refresh devido e fora de `Listening`;
  - a janela do refresh e a espera do fan-out;
  - a origem: `navigate`, `Sec-Fetch-Site`, `Origin` com host certo e errado, `null`, `X-Forwarded-Host` de proxy
    confiável e não confiável, `app.url`.
- **Integração (`serve()` e o cliente novo), nos dois bancos:**
  - abertura com o `rwfw-open`, a versão e o `retry:`;
  - mensagem vira `rwfw-refresh`, e a janela junta as próximas;
  - publicar entre a chegada do request e a conexão dá refresh na abertura, inclusive com um extractor que lê o
    banco antes do `View`;
  - `since` velho demais com `r=back` dá refresh na hora; borda da instância dá refresh com espera;
  - lacuna dá refresh; o tick depois dela, antes do refresh, sai sem `id`;
  - vida máxima com refresh devido manda o refresh antes do `renew`;
  - token adulterado dá `invalid`; MAC de outra chave dá `invalid` com `"key":true`;
  - regra que recusa na abertura dá `denied` sem refresh; com `r=retry`, com refresh;
  - regra com `Err` na abertura dá `renew`; na reconferência, a conexão fica;
  - `u` diferente dá `signed_out`; pendente num canal `anyone` ouve sem `signed_out`; pendente num canal com regra
    que lê `signed_in()` ouve;
  - o logout de outra sessão do mesmo usuário não mexe neste stream; o logout desta sessão dá refresh e
    `signed_out`; o logout pelo OIDC também publica;
  - `recheck_user` com a permissão tirada dá refresh e `denied`; `recheck_all` alcança todos;
  - avisos em rajada viram uma reconferência; id inválido no aviso é ignorado;
  - a reconferência periódica com `recheck_secs` curto, e `app.travel(..)` expirando a sessão;
  - origem recusada dá `invalid` sem rodar regra; `navigate` dá 403;
  - balde cheio despeja a conexão mais velha; teto da instância dá `full`; a taxa dá `full` com `retry`;
  - mais tokens que `max_channels`: os primeiros valem;
  - `X-Rwfw-Refresh: 1` não consome o flash;
  - `channel()` num render reativo dá erro; `Cache-Control: private` na página com `channel()`;
  - função de dados: evento com JSON, `rwfw-resync`, `.recheck` que diz não, `.user` e `.key` recebendo os avisos,
    origem;
  - o fechamento do barramento termina o stream com temporizadores armados e manda o `renew`;
  - no Postgres, publicar na instância A e ouvir na B (`another_instance`).
- **Boot:**
  - padrão inválido, ambíguo, repetido ou com `rwfw.`;
  - `channel('…')` desconhecido, com parâmetro errado ou para padrão `nobody`;
  - `channel!` com padrão não declarado;
  - produção e staging sem secreta com canal; só canais `nobody` sem secreta passa;
  - `streams.*` fora da faixa; o harness aceitando abaixo dela;
  - SQLite com `role` separado dá `warn`.
- **E2E (Chromium, CSP estrita):**
  - a página com `<x-stream>` faz o refresh por morph quando outro cliente publica;
  - duas publicações em sequência numa página que demora (um `sleep` no handler de teste): a página mostra o
    segundo estado;
  - o campo com foco e o texto digitado sobrevivem a um refresh;
  - um 500 no refresh deixa a página como está, e o refresh seguinte a atualiza;
  - duas `<x-stream>` abrem uma conexão só, contada no registro;
  - a navegação para uma página com outro canal reabre; voltar a uma página em cache reabre e confere;
  - o servidor reiniciado (fim do corpo) reconecta e não perde o refresh;
  - o logout em outra aba leva esta ao login;
  - o `stream.js` com outro hash na mesma aba não quebra o `define`.
- **Gate manual:** o WebKitGTK (Epiphany) abre o stream sem recusa de origem, atrás do nginx do `DISTRIBUTION.md`.
- **Smoke:** o app novo e o módulo novo compilam com o `channels.rs`; o `rwfw new module` gera o arquivo.

## Pronto quando

- O blog e o demo rodam no `<x-stream>`, a rota de stream do blog saiu e o demo mostra a barra de progresso.
- Os testes acima passam no SQLite e no Postgres, o e2e passa, o gate manual do WebKit passou e o smoke passa.
- O `docs/STREAMS.md` existe e está no `rwfw docs`, e as outras docs, as skills e o `block.md` estão atualizados.
- O UPGRADING e o CHANGELOG cobrem a alpha.25, e o ROADMAP marca o R23.
