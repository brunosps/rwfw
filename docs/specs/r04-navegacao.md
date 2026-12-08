# R04 — Política de navegação: morph, prefetch controlado e páginas sensíveis

Status: ✅ pronto em 06/12/2026 na branch `feat/r04-navegacao`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec
aprovada no mesmo dia. A implementação achou um defeito de CSRF que o logout sem Turbo expunha; está em
"Achados na implementação".

Item R04 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 2:

- o layout gerado vem com `turbo-refresh-method=morph` e `turbo-refresh-scroll=preserve`; redirect para a
  mesma URL vira refresh por morph; uma página pode desligar;
- páginas sensíveis: `Cache-Control: no-store` + `turbo-cache-control: no-cache`, e cache do Turbo limpo no
  logout (o papel do history encryption do Inertia);
- prefetch controlado: o prefetch por hover do Turbo 8 hoje está ligado sem critério; o padrão passa a desligar
  em links caros ou com efeito, configurável no layout.

O R03 deixou um item para cá: o `turbo-visit-control` no layout de login.

## O que acontece hoje

Lido no Turbo 8.0.13 vendorizado (`crates/rwfw-app/web/vendor/turbo.min.js`) e no código do rwfw em
06/12/2026.

1. **Sem morph.** O `base.html.j2` não tem nenhuma meta do Turbo. Um formulário que salva e volta para a mesma
   página troca o `<body>` inteiro e volta a rolagem para o topo.
2. **Prefetch em tudo.** O Turbo 8 faz GET de qualquer link do mesmo domínio depois de 100 ms com o mouse em
   cima, com o header `X-Sec-Purpose: prefetch`, e guarda a resposta por 10 s para usar no clique. Ele já deixa
   de fora: link para outro domínio, `target`, `download`, a própria página, `data-turbo="false"`,
   `data-turbo-prefetch="false"` (no link ou num ancestral), `data-turbo-method` diferente de GET,
   `data-turbo-confirm` e `data-turbo-stream`. Desliga tudo com `<meta name="turbo-prefetch"
   content="false">`.
3. **O link do SSO tem efeito e é prefetchado.** "Continue with <provedor>" é um `<a href>` para
   `GET /auth/sso/{provider}/start`, que chama o discovery do IdP e grava uma linha de estado OIDC no banco.
   Passar o mouse já faz isso. O clique faz de novo: o `fetch` do Turbo segue o redirect para o IdP, que é outro
   domínio, e falha, porque o Turbo manda o header próprio `X-Turbo-Request-Id` e o navegador exige preflight
   CORS. O Turbo então recarrega a URL (`reason: "request_failed"`), e a rota roda uma terceira vez.
4. **O logout com SSO fica preso.** O formulário de logout do `app.html.j2` é um POST pelo Turbo. No logout
   local, o Turbo segue o 303 para `/auth/login` e limpa o próprio cache (ele faz isso depois de todo POST que
   volta com HTML). No logout com SSO, o 303 vai para o `end_session_endpoint` do IdP, outro domínio, e o
   `fetch` falha pelo mesmo motivo do item 3. A sessão local já foi apagada, mas a tela continua a de logado e o
   IdP não desloga. Confirmado no e2e, com um segundo servidor local fazendo o papel do IdP: o `fetch` falha
   (`turbo:fetch-request-error`), a tela continua com o botão de sair e o IdP não recebe nada. Com a CSP
   estrita há um segundo motivo: `connect-src` herda o `'self'` do `default-src`.
5. **Frame que cai no login mostra "Content missing".** Um frame cujo pedido é redirecionado para o login
   recebe a página de login, que não tem o frame.
6. **Nenhuma página é marcada como sensível.** O rwfw não manda `Cache-Control` em HTML. O Turbo guarda um
   snapshot de cada página que o usuário deixa e mostra esse snapshot como prévia ao voltar.

## Quem usa

| App | Layout próprio | Logout próprio | Login próprio com SSO | Config `oidc` |
|---|---|---|---|---|
| lettrebox | sim | `layouts/app.html.j2`, POST pelo Turbo | sim | sim |
| clia portal | sim | `layouts/app.html.j2` e dois templates do módulo `app` | sim | sim |
| Vizzita api-broker | — | — | sim (cópia antiga do auth) | — |
| Coffrebox | sim | — | não | sim |
| neodrive `server/` | sim | — | não | — |

O layout é do app: um app gerado copia o `base.html.j2` e o `app.html.j2` na criação. As mudanças de layout
deste item valem para apps novos; os existentes copiam o trecho do `UPGRADING.md`. O que muda dentro do
`mod-auth` (a trava de prefetch no início do SSO) vale para todos ao subir de versão.

## O que muda

### 1. Morph no refresh, com saída por página

`layouts/base.html.j2` ganha, no `<head>`:

```jinja
<meta name="turbo-refresh-method" content="{% block turbo_refresh_method %}morph{% endblock %}">
<meta name="turbo-refresh-scroll" content="{% block turbo_refresh_scroll %}preserve{% endblock %}">
```

O Turbo trata como refresh uma visita `replace` para o mesmo caminho, que é o que ele faz quando um formulário
redireciona para a URL atual. Com as metas, o refresh compara o HTML novo com o atual e troca só o que mudou,
mantendo a rolagem. Uma página desliga sobrescrevendo o bloco:

```jinja
{% block turbo_refresh_method %}replace{% endblock %}
```

Elementos que não podem ser tocados no morph usam `data-turbo-permanent`, como já é no Turbo.

### 2. Prefetch controlado

**Chave no layout.** `base.html.j2` ganha
`<meta name="turbo-prefetch" content="{% block turbo_prefetch %}true{% endblock %}">`. O app desliga tudo
trocando `true` por `false` no próprio layout; uma página desliga sobrescrevendo o bloco. O Turbo só olha o
valor `false`; o `true` fica para deixar a chave à vista.

**Trava no servidor: `rwfw_core::view::no_prefetch`.** Middleware para rota GET cara ou com efeito:

```rust
pub fn route() -> MethodRouter<AppState> {
    routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::no_prefetch))
}
```

Pedido com `X-Sec-Purpose: prefetch` (Turbo) ou `Sec-Purpose: prefetch` (prefetch do próprio navegador) recebe
`204 No Content` com `Cache-Control: no-store`, e o handler não roda. No clique, o Turbo pega essa resposta
guardada, vê que não tem HTML e recarrega a URL (`contentTypeMismatch` → `reload`, lido no 8.0.13): o pedido
real chega sem o header e a página abre por navegação normal, um pouco mais lenta que pelo Turbo. Vale também
para um link que o template esqueceu de marcar.

**No template**, o link caro ou com efeito leva `data-turbo-prefetch="false"`. O guia lista o que o Turbo já
exclui sozinho.

**No `mod-auth`:**

- `GET /auth/sso/{provider}/start` passa a usar `no_prefetch`;
- os links de SSO do `login.html.j2` ganham `data-turbo="false"`: o destino é o IdP, que o Turbo não consegue
  seguir. O clique vira navegação normal: uma ida à rota em vez de três, e sem prefetch.

### 3. Páginas sensíveis: `rwfw_core::view::sensitive`

Middleware para rota ou módulo com dado que não pode sobrar no navegador depois do logout:

```rust
// uma rota
routing::get(get).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
// um módulo inteiro, em Module::routes
Router::new().route(..).layer(axum::middleware::from_fn(rwfw_core::view::sensitive))
```

Ele faz duas coisas:

- toda resposta da rota (HTML, redirect, JSON) leva `Cache-Control: no-store`, e o navegador não guarda a
  página no cache HTTP. No bfcache, `no-store` tirava a página de vez; o Chrome passou a aceitá-la, mas a
  descarta quando os cookies mudam, que é o que o logout faz;
- marca o pedido, e a `View` passa `sensitive: true` ao template; o `base.html.j2` então emite
  `<meta name="turbo-cache-control" content="no-cache">`, e o Turbo não guarda snapshot da página para usar de
  prévia.

Nenhuma página do rwfw fica sensível por padrão: home, blog e demo não têm dado pessoal, e login e cadastro
não mostram nada do usuário (o Turbo já apaga campos de senha do snapshot). Fica para o app decidir.

### 4. Logout por navegação normal

O formulário de logout do `app.html.j2` ganha `data-turbo="false"`. O POST vira navegação normal:

- o redirect para o IdP no logout com SSO funciona (item 4 de "O que acontece hoje");
- a página nova carrega do zero, e os caches do Turbo, que vivem na memória da página, somem junto: o de
  snapshots e o de prefetch;
- a resposta do logout leva `Cache-Control: no-store`.

### 5. Login recarrega a página

`layouts/auth.html.j2` ganha `<meta name="turbo-visit-control" content="reload">`, posta num bloco `head`
vazio que o `base.html.j2` passa a ter no fim do `<head>` (não havia como um layout filho pôr nada ali). Uma
visita do Turbo que
termina no login, vinda de um frame ou de um link, vira carga completa da página: o frame não mostra "Content
missing" e nada do estado anterior sobra. O R03 já devolve a página inteira quando ela tem essa meta.

### 6. Guia, skill e app gerado

- `docs/FRONTEND.md`, seção nova "Navigation policy": morph e como desligar, prefetch (o que o Turbo exclui,
  `data-turbo-prefetch`, `no_prefetch`, a chave do layout), `sensitive`, por que o logout e o SSO usam
  `data-turbo="false"`.
- Skill `rwfw-frontend`: um item nas regras para link com efeito ou caro e para página sensível.
- O app gerado já recebe os layouts novos por `template-assets`.

### 7. Páginas de demonstração

No `mod-demo`:

- `/demo/refresh`: página alta com um contador e um formulário que soma um e redireciona para a própria página;
- `/demo/report`: página "cara" protegida por `no_prefetch`, que mostra quantas vezes o handler rodou;
- link de uma para a outra.

## Achados na implementação

- **CSRF de formulário sem Turbo.** O middleware de CSRF só lia o header `X-CSRF-Token`, que o Turbo põe a
  partir da meta. O campo `_csrf` que todo formulário leva era ignorado: um formulário com
  `data-turbo="false"`, ou enviado antes do Turbo carregar, levava `403 CSRF token missing or invalid`.
  O logout da parte 4 caiu nisso no e2e. Correção: sem o header, num corpo
  `application/x-www-form-urlencoded`, o middleware lê o `_csrf` do corpo (até 2 MiB, o limite padrão do
  axum) e repassa os mesmos bytes ao handler. `multipart/form-data` sem Turbo continua recusado; o rwfw não
  tem formulário assim.
- **Prefetch nos testes de frame.** Depois que o frame troca de página, o ponteiro fica parado sobre um
  link novo e o Turbo faz o prefetch dele. O e2e de frames do R03 passou a contar só os pedidos do próprio
  frame (o alvo do evento é o `<turbo-frame>`; no prefetch é o link).
- **`turbo-visit-control` também cobre o logout local pelo Turbo.** A visita a `/auth/login` já vira carga
  completa por causa da parte 5. Por isso o e2e do logout guarda no `sessionStorage` se houve
  `turbo:submit-start`, e a parte 5 tem um e2e próprio (o `turbo:reload` sai com o motivo
  `turbo_visit_control_is_reload`).

## Alternativas descartadas

- **Prefetch desligado por padrão, com opt-in por área** (`<body data-turbo-prefetch="false">` e
  `data-turbo-prefetch="true"` no menu). Perde o ganho em todos os links baratos para proteger os poucos caros,
  e a decisão foi desligar só nesses.
- **Todas as páginas de usuário logado como sensíveis.** Tira o bfcache e a prévia do Turbo de todo app, para
  proteger o que só alguns apps têm (o Coffrebox, por exemplo). Fica como escolha do app, módulo a módulo.
- **`Clear-Site-Data: "cache"` no logout.** Apaga o cache HTTP do domínio inteiro, assets incluídos, e o
  Chrome já teve demora de segundos nessa limpeza. O `no-store` nas páginas sensíveis mais a carga completa no
  logout cobrem o caso sem esse custo.
- **`View::sensitive()` no handler, além do middleware.** Duas formas de fazer a mesma coisa; o middleware
  cobre rota e módulo e também redirect e JSON.

## Fora do R04

- Head por página (título, description, Open Graph): é o R05.
- Refresh por broadcast (`<turbo-stream action="refresh">`): é o R24.
- `rwfw generate scaffold` marcando rotas como sensíveis.

## Release

Não quebra API. `CHANGELOG.md`: Added (`no_prefetch`, `sensitive`, metas no layout, demos); Changed (logout e
SSO por navegação normal, `turbo-visit-control` no layout de login). `UPGRADING.md`, sem ação obrigatória: o
trecho de `<head>` para copiar no layout do app, `data-turbo="false"` no formulário de logout e nos links de SSO
dos logins próprios (lettrebox, clia portal, api-broker). O aviso aos apps sai com a release e cita esses três.

## Testes

- **Unidade (`rwfw-core`):** `no_prefetch` responde 204 e não chama o handler com cada header de prefetch, e
  deixa passar sem; `sensitive` põe `Cache-Control: no-store` em HTML, redirect e JSON e marca o pedido; a
  `View` passa `sensitive` ao template só com a marca.
- **Integração (reqwest):**
  - `/demo/report` com `X-Sec-Purpose: prefetch` dá 204 e o contador não anda; sem o header, 200 e o contador
    anda;
  - `GET /auth/sso/<provider>/start` com o header de prefetch dá 204 e não grava estado OIDC;
  - layouts: a página tem as metas de refresh e prefetch; o login tem `turbo-visit-control`;
  - logout responde com `Cache-Control: no-store`.
- **e2e (chromiumoxide, CSP estrita):**
  - em `/demo/refresh`, rolar até o formulário e enviar: o contador sobe, o evento `turbo:morph` dispara, a
    rolagem fica onde estava e o `window` é o mesmo;
  - passar o mouse no link para `/demo/report`, esperar e conferir que o handler não rodou; clicar: a página
    abre (por recarga) e o handler rodou uma vez;
  - logout: depois de entrar, "Sign out" leva a `/auth/login` por carga completa (o `window` é novo);
  - redirect para outro domínio num formulário: um segundo servidor local, noutra porta, faz o papel do IdP;
    pelo Turbo o navegador não chega lá, com `data-turbo="false"` chega. É a prova do item 4 de "O que acontece
    hoje";
  - uma visita do Turbo ao login vira carga completa (`turbo:reload` com `turbo_visit_control_is_reload`).
- **Mutação:** sem a meta de morph, sem `no_prefetch` no relatório, com o logout pelo Turbo e sem a meta de
  recarga no login, o e2e correspondente falha.
- `scripts/smoke-template.sh` passando.

## Pronto quando

- As sete partes acima estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R04 está ✅ no roadmap.
