# R03 — Fragmentos: só o bloco que o Turbo Frame pediu

Status: ✅ pronto em 06/12/2026 na branch `feat/r03-fragmentos`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec
aprovada no mesmo dia com as duas mudanças sobre o roadmap: `v.fragment("bloco").render(..)` no lugar de
`v.render(..).fragment("bloco")`, e a trava de o bloco ter que aparecer na página.

Item R03 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 2: API explícita para devolver um bloco do
template, como o `fragment()` do Laravel, **e** resposta automática quando o header `Turbo-Frame` bate com um
bloco. O MiniJinja tem `render_block`.

## Por quê

Quando um link ou formulário dentro de `<turbo-frame id="results">` navega, o Turbo manda o header
`Turbo-Frame: results`, recebe a resposta, procura `turbo-frame#results` nela e troca só o frame. Hoje o rwfw
responde com a página inteira: layout, menu lateral, `<head>` e todo o resto viajam para serem jogados fora no
navegador.

Os itens seguintes da onda 1 dependem disso:

- **R08** (`<x-lazy>`, `<x-poll>`): o frame lazy e o polling pedem um pedaço da página repetidas vezes;
- **R13** (validação ao vivo): devolve o erro de um campo sem a página.

## Quem usa

Nenhum app usa `<turbo-frame>` hoje, nem lê o header `Turbo-Frame` (levantamento de 06/12/2026 em Coffrebox,
lettrebox, neodrive `server/`, Vizzita api-broker, clia portal e no próprio rwfw). A resposta automática não
muda nada para eles: só passa a valer quando um template tem um bloco com o mesmo nome do frame. Nada quebra.

## O que muda

### 1. Resposta automática ao `Turbo-Frame`

`v.render(..)` e `v.render_status(..)` passam a olhar o header. Com `Turbo-Frame: X`, o rwfw devolve só o bloco
`X` do template quando **todas** as condições abaixo valem. Se qualquer uma falha, devolve a página inteira, como
hoje, e o Turbo recorta no navegador.

1. `X` é um nome de bloco válido (`[A-Za-z_][A-Za-z0-9_]*`). Um id com hífen, como `post-form`, nunca bate.
2. O template, com a herança, tem o bloco `X`.
3. O HTML do bloco contém um `<turbo-frame>` com `id="X"`. O Turbo procura exatamente isso na resposta. Um
   bloco que fica *dentro* do frame (`<turbo-frame id="x">{% block x %}..{% endblock %}</turbo-frame>`) não
   serve, porque a resposta sairia sem o frame e o Turbo mostraria "Content missing".
4. O HTML do bloco aparece, igual, na página inteira renderizada com os mesmos dados. É a trava de segurança
   (ver abaixo).
5. A página inteira não tem `<meta name="turbo-visit-control" content="reload">`. O Turbo lê essa meta no
   `<head>` da resposta do frame para decidir recarregar a página, e o fragmento não tem `<head>`.

Como fica no template:

```jinja
{% extends "layouts/app.html.j2" %}
{% block content %}
  <h1>Posts</h1>
  {% block results %}
  <turbo-frame id="results">
    {% for post in posts %}{% include "blog/posts/_card.html.j2" %}{% endfor %}
    <a href="?page={{ next_page }}">Next</a>
  </turbo-frame>
  {% endblock %}
{% endblock %}
```

O clique em "Next" chega com `Turbo-Frame: results` e recebe só o `<turbo-frame id="results">..</turbo-frame>`.
O handler não muda.

Implementação: com o header presente, o renderer usa `Template::render_captured` (MiniJinja 2.18+), que
renderiza a página inteira e guarda o estado, e depois `state.render_block("X")` no mesmo estado. Sem o header,
o caminho é o de hoje, sem custo a mais. Um pedido de frame custa uma renderização da página mais a do bloco; os
dados vêm do handler do mesmo jeito.

#### A trava: o bloco tem que estar na página

`render_block` ignora o que está em volta do bloco. Testado no MiniJinja 2.24.0 (06/12/2026):

| Bloco | Sozinho | Na página | Resultado |
|---|---|---|---|
| dentro de `{% if user %}` com `user` vazio | renderiza o conteúdo ("SECRET") | não aparece | vazaria sem a trava |
| dentro de `{% for p in items %}` | renderiza sem `p` (`<li></li>`) | aparece com `p` | sairia errado |
| `title`, `content` (do layout) | renderizam | aparecem | sem `<turbo-frame id=..>`, a condição 3 barra |
| nome que não existe | erro `UnknownBlock` | — | página inteira |

O header é do cliente: qualquer um manda `Turbo-Frame: admin`. Sem a condição 4, um bloco dentro de um `if` que
esconde algo seria devolvido mesmo com o `if` falso. Com ela, a regra é simples de explicar: **o fragmento é
sempre um pedaço literal da página que o mesmo pedido receberia sem o header.** Quando o bloco está num `if`
falso ou num `for`, a resposta é a página inteira, que continua correta.

Falha das condições 2 a 5 gera `tracing::debug!` com o motivo, sem erro: um `if` falso é caso normal.

### 2. Fragmento explícito: `v.fragment("bloco")`

```rust
v.fragment("results").render("blog/posts/index", ctx)            // Response
v.fragment("form").render_status(StatusCode::UNPROCESSABLE_ENTITY, "blog/posts/create", ctx)
let html = v.fragment("results").render_fragment("blog/posts/index", ctx);  // String, p/ turbo-stream
```

`View::fragment(&self, bloco) -> View` devolve uma cópia do `View` que renderiza só aquele bloco. Vale para os
três métodos de render. Com o header `Turbo-Frame` presente, o bloco explícito ganha do automático.

Regras:

- **Os dados são os da página inteira.** O MiniJinja executa a página toda antes de chegar no bloco: no teste,
  pedir o bloco do card com só `post` no contexto quebrou em `posts | length` (`cannot calculate length of
  value of type undefined`). É o mesmo comportamento do `fragment()` do Laravel, que renderiza a view e recorta.
- **Vale a mesma trava da condição 4.** Bloco dentro de `if` falso ou de `for` é erro: em `render` e
  `render_status` vira a página "Template error" com status 500, como um erro de template hoje, com a mensagem
  ``block `x` is not part of the rendered page; is it inside a false `if` or a `for` loop?``; em
  `render_fragment` devolve `""` e loga, como hoje.
- Não exige `<turbo-frame>`: serve para payload de turbo-stream e para qualquer recorte.
- Bloco que não existe é erro, com a mesma saída.

Para um turbo-stream com dados parciais (um card novo na lista, via SSE), o caminho continua sendo um parcial em
arquivo próprio (`blog/posts/_card`) com `render_fragment`, como o `FRONTEND.md` já mostra.

### 3. `v.turbo_frame()`

`View::turbo_frame(&self) -> Option<&str>` devolve o header `Turbo-Frame`, e `rwfw_core::view::TURBO_FRAME`
dá o nome do header. Serve para o handler decidir algo
quando o pedido veio de um frame, por exemplo usar `v.fragment(..)` num frame de id dinâmico
(`post_{{ post.id }}`), que nunca bate com nome de bloco.

### 4. `Vary: Turbo-Frame`

Toda resposta de `render` e `render_status` leva `Vary: Turbo-Frame`. A mesma URL passa a ter duas respostas
(página e fragmento), e um cache HTTP no caminho, ou o do navegador, não pode servir o fragmento para uma
navegação normal. O rwfw não mexe em `Vary` nem comprime respostas hoje. Se um app puser o `CompressionLayer` do
tower-http, ele acrescenta `accept-encoding` ao `Vary` com `append`, sem apagar o nosso (conferido no 0.6.11).

### 5. Guia e skill

- `docs/FRONTEND.md`, seção nova "Turbo Frames and fragments": o bloco com o frame dentro, as condições do modo
  automático, `v.fragment(..)`, `v.turbo_frame()`, e o aviso de que bloco em `if` ou `for` cai na página inteira.
- Skill `rwfw-frontend` (`crates/rwfw-cli/agent-files/`): um item nas regras apontando para a seção.

### 6. Página de demonstração

`mod-demo` ganha `/demo/frames`: uma lista paginada dentro de `<turbo-frame id="results">` e, fora do frame, um
carimbo com a hora da renderização da página. Serve ao teste e2e e de exemplo vivo.

## Alternativas descartadas

- **`v.render(..).fragment("bloco")`, como escrito no roadmap.** `render` devolve `Response`, e cerca de 170
  chamadas retornam isso direto (123 delas nos apps: clia portal 47, lettrebox 47, Coffrebox 21, api-broker 8),
  em funções `-> Response`. Trocar o retorno por um tipo intermediário quebraria todas. `v.fragment("bloco")
  .render(..)` lê quase igual e não quebra nada.
- **Nome com `#`: `v.render("blog/posts/index#results", ..)`.** É o jeito do django-template-partials e também
  não quebra, mas mistura o bloco no nome do template, que hoje é só caminho.
- **Renderizar só o bloco, sem a página.** Mais barato, mas o MiniJinja não expõe isso: `render_block` precisa
  do estado da página avaliada, e avaliar executa a página toda. Extrair o texto do bloco do arquivo perderia
  macros importadas, `set` no topo e `super()`.
- **Embrulhar o bloco num `<turbo-frame>` gerado.** Perderia os atributos do frame (`target`, `src`,
  `refresh`) e criaria duas fontes para o mesmo elemento.
- **Chave de configuração para desligar o modo automático.** Sem bloco com o nome do frame, nada muda; para
  desligar numa página, basta não dar ao bloco o nome do frame.

## Fora do R03

- `<x-lazy>` e `<x-poll>`: são o R08, que usa este item.
- Casar id dinâmico de frame com bloco no modo automático: fica com `v.turbo_frame()` + `v.fragment(..)`.
- Frames no `rwfw generate scaffold`.
- `turbo-visit-control` no layout de login, para um frame que cai no login recarregar a página: é política de
  navegação, fica com o R04.

## Release

Não quebra API. Entra no `CHANGELOG.md` (Added: `View::fragment`, `View::turbo_frame`, resposta automática a
`Turbo-Frame`; Changed: `Vary: Turbo-Frame` nas respostas de `render`). O `UPGRADING.md` ganha uma nota curta,
sem ação obrigatória: um bloco com o nome de um frame passa a ser devolvido sozinho. Sai na próxima alpha junto
com o que estiver pronto; o aviso aos apps vai como novidade, sem quebra.

## Testes

- **Unidade (`rwfw-core`, view):**
  - com o header e o bloco certo, a resposta é só o bloco, sem `<html`;
  - sem o header, a página inteira, idêntica à de hoje;
  - página inteira quando: id com hífen; bloco inexistente; bloco sem `<turbo-frame id="X">`; frame fora do
    bloco; bloco dentro de `if` falso (o conteúdo não pode aparecer na resposta); bloco dentro de `for`; meta
    `turbo-visit-control` reload;
  - `render_status(422, ..)` com o header mantém o 422 no fragmento;
  - `Vary: Turbo-Frame` presente com e sem o header;
  - `v.fragment`: bloco ok em `render`, `render_status` e `render_fragment`; bloco inexistente e bloco em `if`
    falso dão erro; o explícito ganha do automático;
  - `v.turbo_frame()` com e sem o header.
- **Integração (reqwest, `rwfw-app`):** `/demo/frames?page=2` com `Turbo-Frame: results` devolve o fragmento,
  sem o carimbo de fora; sem o header, a página com o carimbo.
- **e2e (chromiumoxide, CSP estrita):** em `/demo/frames`, clicar em "Next" troca o conteúdo do frame, o carimbo
  de fora não muda (não houve navegação da página) e o console não tem "Content missing".
- `scripts/smoke-template.sh` passando.

## Pronto quando

- As seis partes acima estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R03 está ✅ no roadmap, com a decisão da API registrada na seção da rodada 2.
