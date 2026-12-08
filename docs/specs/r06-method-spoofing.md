# R06 — Method spoofing: `_method` para PUT, PATCH e DELETE em formulários

Status: ✅ pronto em 07/12/2026 na branch `feat/r06-method`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec aprovada
no mesmo dia. A implementação restringiu o `_method` às rotas que o CSRF verifica e achou a cópia dos
templates do scaffold nos apps; estão em "Achados na implementação".

Item R06 do [ROADMAP](../ROADMAP.md), onda 1: "`<input name="_method" value="put">`. Hoje o edit faz POST na
rota de edição." O R07 (rotas nomeadas) e o R12 (`#[rwfw::input]`) dependem dele: os dois partem de rotas com
o método de verdade.

## O que acontece hoje

Lido no código do rwfw, no axum 0.8.9 e no Turbo 8.0.13 vendorizado em 07/12/2026.

1. **HTML só envia GET e POST.** Um `<form method="put">` vira GET no navegador: os campos vão para a query
   string da URL de destino.
2. **O Turbo manda o método escrito no formulário.** Com o Turbo, `<form method="put">` sai como `PUT` pelo
   `fetch`, e um link com `data-turbo-method="delete"` vira um formulário com `method="delete"` e sai como
   `DELETE`. O corpo vai como `application/x-www-form-urlencoded`. Sem o Turbo (JavaScript falhou, ainda não
   carregou, ou `data-turbo="false"`), o mesmo formulário vira GET e o link vira uma navegação comum. O Turbo
   não conhece `_method`.
3. **O rwfw faz o update em POST na rota de edição.** No blog, `GET /blog/posts/{id}/edit` mostra o
   formulário e `POST /blog/posts/{id}/edit` salva ("HTML forms can't issue PUT", diz o comentário). O
   delete é um link com `data-turbo-method="delete"` para `DELETE /blog/posts/{id}`, que só funciona com o
   Turbo. O mesmo par sai do `rwfw generate scaffold` e dos exemplos `blog` e `shop` do `rwfw new`.
4. **Um middleware em `Router::layer` não muda a escolha do handler.** No axum 0.8.9, `Router::layer` chega a
   cada rota como `MethodRouter::layer`, que embrulha o handler de cada método separadamente
   (`routing/method_routing.rs:967`). Quando o middleware roda, o handler de POST (ou o 405) já foi
   escolhido. Para que o `_method` escolha o handler, a troca tem de acontecer antes do roteamento, por fora
   do `Router`. Hoje CSRF, shared props e headers de segurança são `Router::layer` dentro do
   `RwfwApp::build()`.
5. **O CSRF já lê o corpo do formulário.** Desde o R04, sem o header `X-CSRF-Token`, o middleware lê o
   `_csrf` de um corpo urlencoded de até 2 MiB e devolve os mesmos bytes ao handler. PUT, PATCH e DELETE já
   são métodos verificados.

## Quem usa

| App | Update e delete hoje | `_method` | Depois do `build()` |
|---|---|---|---|
| clia portal | POST em rota de ação; 1 link `data-turbo-method` | não | `.route("/")`, `.route("/home")` |
| lettrebox | POST em rota de ação (`/members/{id}/remove`, `/teams/{id}/delete`) | não | `.route("/")` |
| Coffrebox | API JSON com PUT, PATCH e DELETE; formulários por Stimulus | não | `.merge(..)` sem fallback, `.route(..)`, `.layer(..)` |
| Vizzita api-broker | POST em rota de ação (`/cache/{id}/invalidar`) | não | 4 × `.merge(..)` sem fallback, `.route(..)`, `.layer(..)` |
| neodrive `server/` | sem formulários | não | nada |

Nenhum app tem formulário `multipart/form-data`, nem chama `.fallback(..)` no router do `build()`. Nada muda
para eles sem que adotem: rota de ação em POST continua valendo.

## O que muda

### 1. Middleware `method_override`, antes do roteamento

Num `POST` com corpo `application/x-www-form-urlencoded`, o campo `_method` troca o método do pedido antes de
o router escolher o handler:

```html
<form method="post" action="/blog/posts/{{ post.id }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <input type="hidden" name="_method" value="put">
  …
</form>
```

- Valores aceitos: `put`, `patch` e `delete`, sem diferença de maiúsculas. Qualquer outro valor (`get`,
  `post`, `head`, um erro de digitação) deixa o pedido como POST: ele cai no handler de POST da rota ou no
  405. Nunca vira GET, que pularia o CSRF.
- Só POST. GET, PUT, DELETE etc. passam sem leitura do corpo.
- O corpo é lido até 2 MiB, como no CSRF, e devolvido inteiro ao handler, com o `_method` dentro (o
  `Form<T>` do serde ignora campo que a struct não tem, como já faz com `_csrf`). Corpo urlencoded maior que
  isso recebe `413 Payload Too Large`.
- JSON, multipart e corpo vazio passam sem mudança.
- O CSRF continua valendo: ele roda depois e vê o método novo, que é verificado como o POST.

Com o Turbo, o mesmo formulário sai como POST pelo `fetch` com `_method=put` no corpo, e o servidor faz a
mesma troca. Um formulário serve com e sem o Turbo, e com `data-turbo="false"`.

### 2. Onde o middleware fica: em volta do app inteiro

`RwfwApp::build()` monta o router como hoje e o devolve dentro de um router de fora, como `fallback_service`
envolvido pelo `method_override`:

```rust
let app = router.with_state(state);
Ok(Router::new().fallback_service(method_override_layer.layer(app)))
```

O que o app faz depois do `build()` continua funcionando: `.route(..)`, `.merge(..)` de router sem fallback e
`.layer(..)`. Um `.layer(..)` passa a rodar antes do roteamento das rotas do app; só um middleware que lesse a
rota casada (`MatchedPath`) notaria, e nenhum app lê. O `_method` vale para as rotas montadas pelo `RwfwApp` (módulos, auth, rotas do rwfw); uma
rota que o app junta depois do `build()` fica de fora, como já fica do CSRF e dos shared props.

O preço: **o router do `build()` passa a ter fallback** (o próprio app).

- `.fallback(handler)` depois do `build()` troca o app inteiro pelo handler: toda página vira 404. O axum não
  avisa.
- `.merge(r)` de um router que tenha fallback para no boot com "Cannot merge two `Router`s that both have a
  fallback".

Nenhum app faz isso hoje. Para a página 404 do app entra `RwfwApp::fallback(handler)`, que põe o handler
dentro do app, antes dos layers: a página 404 recebe CSRF, shared props e headers de segurança, o que um
`.fallback(..)` depois do `build()` não recebe hoje.

### 3. Páginas e geradores do rwfw

Update vira `PUT /<recurso>/{id}`, e delete vira formulário com `_method=delete` (o `button_to` do Rails):

```html
<form method="post" action="/blog/posts/{{ post.id }}" data-turbo-confirm="Delete this post?">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <input type="hidden" name="_method" value="delete">
  <button type="submit" class="…">Delete</button>
</form>
```

- `mod-blog`: o handler de update sai de `posts/[id]/edit.rs` (POST) para `posts/[id].rs` (`.put(..)`); o
  formulário de edição aponta para `/blog/posts/{id}`; o link de delete vira o formulário acima.
  `POST /blog/posts/{id}/edit` deixa de existir (405).
- `rwfw generate scaffold` e os exemplos `blog` e `shop` do `rwfw new`: o mesmo par (rota `.put(..)` no
  `[id].rs`, formulário com `_method=put`, delete por formulário). O que já foi gerado num app é do app e não
  muda.

O delete por formulário funciona sem JavaScript; sem o Turbo não há a confirmação, como no `button_to`.

### 4. Guia e skill

- `docs/FRONTEND.md`, "Forms & validation": parágrafo "PUT, PATCH and DELETE from a form", com o
  `_method`, o motivo de não usar `<form method="put">`, o delete por formulário e o limite (urlencoded, até
  2 MiB, só POST).
- `docs/ARCHITECTURE.md`: a ordem dos middlewares (`method_override` por fora do router; depois headers de
  segurança, rate limit, CSRF e shared props), e o aviso sobre `.fallback(..)` com o `RwfwApp::fallback`.
- Skill `rwfw-frontend`: um item: update e delete por formulário com `method="post"` e `_method`, nunca
  `<form method="put">`.

## Achados na implementação

- **O `_method` só vale onde o CSRF verifica.** O CSRF isenta `/api/*` (onde ficam as `api_routes()` dos
  módulos) e os caminhos de SSO. Sem a restrição, um formulário de outro site, que já podia fazer POST
  num `/api/*`, passaria a fazer DELETE ou PUT nele. O middleware deixa esses caminhos com o método que
  chegou; assim toda troca de método passa pela checagem do token. Teste
  `a_path_exempt_from_csrf_keeps_its_method`.
- **A premissa do axum, provada.** Com o `method_override` em `Router::layer` no lugar do router de fora,
  dois testes de unidade falham (`it_happens_before_routing` e
  `the_field_picks_the_handler_and_the_body_arrives_whole`): o POST cai no 405.
- **Os apps têm cópia dos templates do scaffold.** O `rwfw new` escreve os templates em `.rwfw/templates`,
  e o `rwfw generate` prefere a cópia. Clia portal, Coffrebox e lettrebox têm os seis templates que
  mudaram idênticos aos antigos, sem edição. O `UPGRADING.md` manda apagar esses seis para o gerador usar
  os novos; o `TEMPLATE_CONTRACT.md` descreve o `method` do formulário e as rotas novas.
- **O formulário do scaffold recebe `method`.** O `_form` é o mesmo para criar e editar; ele põe o
  `_method` quando a página define `method`, e a página de edição define `put`. O mesmo vale para os
  exemplos `blog` e `shop`.
- **`RwfwApp::fallback` roda dentro dos layers.** O teste confere que a página 404 do app recebe os
  headers de segurança e o cookie de CSRF.

## Alternativas descartadas

- **`method_override` em `Router::layer`, junto do CSRF.** Roda depois que o `MethodRouter` escolheu o
  handler (item 4 de "O que acontece hoje"): o POST continuaria no handler de POST ou no 405.
- **Envolver o router no `axum::serve` de cada app.** Cada `main.rs`, o `TestApp` dos testes e o shell Tauri
  teriam de lembrar; quem esquecesse teria 405 em todo update, e os testes podiam passar onde a produção
  falha.
- **`nest_service` por módulo.** Põe o `_method` só nas rotas dos módulos sem ocupar o fallback, mas muda o
  `nest` de todos os módulos: `/blog/` com barra passa a casar, e a página 404 do app deixa de valer dentro do
  prefixo do módulo.
- **`<form method="put">` contando com o Turbo.** Sem o Turbo vira GET com os campos na URL; num delete, um
  GET para a URL do recurso.
- **`?_method=put` na query string e o header `X-HTTP-Method-Override`.** Seriam outras duas formas de dizer o
  mesmo; o Turbo e os clientes de API já mandam o método de verdade.
- **Função de template `method_field("put")` ou componente `<x-form method="put">`.** A linha do `<input>` é
  curta e fica visível no template. Um `<x-form>` que gere `_csrf` e `_method` combina com o R12, que mexe nos
  formulários.

## Fora do R06

- `_method` em formulário `multipart/form-data`: ler o campo exige ler o upload inteiro. Formulário com
  arquivo continua numa rota POST. Nenhum app tem formulário assim.
- Trocar as rotas de ação dos apps (`/members/{id}/remove`) por DELETE: opcional, app por app.
- `<x-form>` (R12).

## Release

Não quebra API. `CHANGELOG.md`:

- Added: `method_override` (`_method` em POST urlencoded), `RwfwApp::fallback`.
- Changed: o router do `build()` tem fallback; `mod-blog`, scaffold e exemplos usam PUT e DELETE por
  formulário (`POST /blog/posts/{id}/edit` sai).

`UPGRADING.md`, sem ação obrigatória:

- não chamar `.fallback(..)` no router do `build()`; usar `RwfwApp::fallback`;
- um campo `_method` com `put`, `patch` ou `delete` num POST urlencoded passa a mudar o método;
- como adotar: rota `.put(..)`/`.delete(..)` e o `<input name="_method">`.

O aviso aos apps sai com a release.

## Testes

- **Unidade (`rwfw-core`), com um router de teste:**
  - POST com `_method=put`, `PATCH` e `delete` chega ao handler desse método, com o corpo inteiro;
  - rota só com `.put(..)` recebe o POST com `_method=put` (prova que a troca vem antes do roteamento);
  - rota com `.post(..)` e `.delete(..)`: `_method=delete` vai ao delete, sem `_method` vai ao post;
  - `_method=get`, `post`, `head` e lixo: continua POST;
  - GET com `_method` na query: continua GET;
  - JSON e multipart com `_method`: sem mudança;
  - corpo urlencoded acima de 2 MiB: 413;
  - `RwfwApp::fallback`: a página 404 do app responde, com os headers de segurança;
  - `.route(..)`, `.merge(..)` e `.layer(..)` depois do `build()` continuam funcionando.
- **Integração (reqwest), `mod-blog`:**
  - update por POST + `_method=put` + `_csrf` (sem o header do Turbo): 303 e o post mudou;
  - o mesmo sem `_csrf`: 403;
  - validação: 422 com o formulário de edição;
  - `POST /blog/posts/{id}/edit`: 405;
  - delete por POST + `_method=delete`: 303 para a lista e o post sumiu.
- **e2e (chromiumoxide, CSP estrita):**
  - editar um post pelo formulário com o Turbo: a página do post mostra o título novo;
  - o mesmo com o Turbo desligado (`Turbo.session.drive = false`): envio nativo, mesmo resultado;
  - apagar pelo botão, aceitando a confirmação do Turbo: volta à lista sem o post.
- **Geradores:** o scaffold gera `.put(..)`, o `_method` no formulário e o delete por formulário; o
  `scripts/smoke-template.sh` compila os apps gerados.

## Pronto quando

- As partes 1 a 4 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R06 está ✅ no roadmap.
