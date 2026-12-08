# R07 — Rotas verificadas: `route!` no Rust, `route()` no template, checagem no boot

Status: ✅ pronto em 07/12/2026 na branch `feat/r07-rotas`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec aprovada
no mesmo dia. A implementação achou o `:attr` dos componentes, que a leitura dos templates também cobre, e
converteu os `href` do menu dos módulos; estão em "Achados na implementação".

Item R07 do [ROADMAP](../ROADMAP.md), onda 1: "`route!(blog::posts::show, id)` no Rust e
`route("blog.posts.show", id=..)` no template. Renomear rota quebra o build ou o boot, não o usuário." O R08
(`<x-lazy>`, `<x-poll>`) depende dele.

O roadmap previa nomes (`blog.posts.show`). Esta spec propõe usar como identificador o próprio caminho da
rota, verificado no boot: `route("/blog/posts/{id}", id=post.id)`. O motivo está em "Alternativas
descartadas".

## O que acontece hoje

Lido no código do rwfw, dos apps e do axum 0.8.9 em 07/12/2026.

1. **URL é texto solto.**
   - Os templates escrevem `href="/blog/posts/{{ post.id }}"`, e os handlers
     `Redirect::to(&format!("/blog/posts/{}", id))`.
   - Renomear `posts/[id].rs` ou o módulo muda a URL. Os links antigos continuam compilando e renderizando,
     e quem descobre é o usuário, com um 404.
2. **O rwfw não sabe quais rotas existem.**
   - A macro `rwfw_routes` sabe o caminho de cada arquivo (`posts/[id].rs` → `/posts/{id}`), mas só o passa
     ao `Router::route`.
   - O `build()` monta cada módulo em `/<nome>` com `nest`.
   - O axum 0.8.9 não expõe a lista de rotas de um `Router`.
3. **Valor entra na URL sem codificação.**
   - `{{ … }}` escapa para HTML, não para URL, e `format!` não escapa nada.
   - O `mod-auth` aceita `return_to` com query string. Os links entre login e cadastro montam
     `?return_to={{ return_to }}` à mão e perdem o que vem depois do primeiro `&`:
     `/blog/posts?page=2&q=x` chega ao cadastro como `/blog/posts?page=2`.
4. **Há rotas que o `RwfwApp` não vê.**
   - Os apps acrescentam rotas depois do `build()`: `.route("/")`, `.route("/install.sh")`, `.merge(..)` de
     routers com estado próprio.
   - Coffrebox e api-broker montam a maior parte das rotas à mão, com `.route(..)` dentro de
     `Module::routes()`.

## Quem usa

| App | Rotas por arquivo | `.route(..)` à mão | URLs em template (com valor) | `Redirect::to("/…")` | `format!("/…")` |
|---|---|---|---|---|---|
| clia portal | 50 | 2 | 123 (23) | 47 | 8 |
| lettrebox | 26 | 16 | 40 (14) | 25 | 15 |
| Coffrebox | 3 | 97 (API e páginas de `vaults`) | 51 (7) | 2 | 57 |
| Vizzita api-broker | 5 | 58 | 35 (8) | 8 | 11 |
| neodrive `server/` | 4 | 6 | 0 | 0 | 4 |

- Contagem por grep, sem `/vendor` e `/assets`.
- Há query string montada à mão nos apps: `return_to`, `invite`, `user_code`.
- Nenhum app usa `route` como variável, prop ou macro de template.
- O edge-agent do vizzita-connect cria o `ViewRenderer` direto, com `Layers { .. }` e sem `RwfwApp`, então
  `Layers` não ganha campo.

Nada muda para os apps sem que adotem: URL escrita à mão continua valendo.

## O que muda

### 1. A tabela de rotas

O `RwfwApp::build()` monta a tabela de rotas do app. Cada rota aparece com o caminho completo, no formato do
axum: `/blog/posts/{id}`, `/assets/{*path}`.

- **Rotas por arquivo dos módulos.**
  - A macro `rwfw_routes` passa cada caminho por `rwfw_core::routes::declare(..)`.
  - O `build()` guarda o que foi declarado durante `module.routes()` com o prefixo `/<nome>`, e o que foi
    declarado durante `api_routes()` com o `api_prefix`.
  - O código do módulo não muda.
  - `index.rs` na raiz do módulo vira `/<nome>`, e `posts/index.rs` vira `/<nome>/posts`.
- **Rotas à mão.** `.route(declare("/counter"), get(counter))` entra na tabela. Sem o `declare`, a rota
  funciona como hoje, mas `route()` não a conhece.
- **Rotas do rwfw:** `/health`, `/favicon.ico`, `/components`, `/vendor/{*path}`, `/assets/{*path}` e as
  `/__rwfw/…`.
- **Rotas que o app monta depois do `build()`.** `RwfwApp::declare_route("/install.sh")`, antes do
  `build()`, só põe o caminho na tabela; quem monta a rota continua sendo o app.

### 2. `route()` no template

```html
<a href="{{ route('/blog/posts/{id}', id=post.id) }}">{{ post.title }}</a>
<a href="{{ route('/auth/register', return_to=return_to) }}">Register</a>
```

- **Argumentos.**
  - O primeiro argumento é o caminho como está na tabela.
  - O kwarg com o nome de um parâmetro preenche esse parâmetro. Um `{*path}` recebe `path=` e mantém as
    barras.
  - Os outros kwargs vão para a query string, em ordem alfabética.
- **Codificação.**
  - Um valor no caminho é codificado por inteiro: só `A-Z a-z 0-9 - . _ ~` passam sem `%`.
  - A query sai como `application/x-www-form-urlencoded`.
- **Valor ausente.**
  - Parâmetro do caminho `undefined`, `none` ou vazio é erro de render, com o caminho e o nome do parâmetro.
  - Na query, `undefined` e `none` somem: `return_to=return_to` substitui o
    `{% if return_to %}?return_to=…{% endif %}`.
- **Caminho que não está na tabela** é erro de render. Isso pega um caminho vindo de variável; um caminho
  literal já falhou no boot (parte 4).
- **Saída.** Num `.html.j2` o resultado sai marcado como seguro, com `&` escrito `&amp;`, então o HTML fica
  `href="/blog/posts/42"`. Sem isso, o autoescape do MiniJinja escreveria cada `/` como `&#x2f;`. A
  codificação da URL já deixa de fora aspas, `<` e `>`.
- **Sem tabela.** Num renderer criado fora do `RwfwApp` (o edge-agent), `route()` monta e codifica a URL,
  mas não confere se a rota existe.

### 3. `route!` no Rust

```rust
use rwfw_macros::route;

Redirect::to(&route!("/blog/posts/{id}", id = output.post.id))
Redirect::to(&route!("/auth/login", return_to = target))
```

- **Na compilação**, a macro confere:
  - o caminho é um literal bem formado: começa com `/`, chaves fechadas, e `{*x}` só no fim;
  - todo parâmetro foi passado, como `id = expr` ou na forma curta `id`;
  - nenhum nome aparece duas vezes.
  
  O erro aponta para o argumento.
- **Valores.** Os valores são `impl Display`, codificados como na parte 2. O resultado é uma `String`.
- **Query.** Os nomes que não são parâmetro vão para a query string, em ordem alfabética.
- **Registro.** Cada `route!` se registra pelo `inventory`, com o caminho, o arquivo e a linha, e o boot
  confere esse registro. O `inventory::submit!` dentro do corpo de uma função foi testado: ele coleta até o
  uso que está num ramo que nunca rodou.

### 4. Checagem no boot

Antes de devolver o router, o `build()` confere duas coisas:

- **Cada `route!` do binário:** o caminho está na tabela.
- **Cada `route('…')` com caminho literal nos templates.**
  - Entram todas as camadas: overlay em disco, pastas do app e dos módulos, e o embed. Vale a fonte que vence
    para cada nome, e os componentes estão incluídos.
  - `{# … #}` e `{% raw %}` ficam de fora.
  - Confere duas coisas: que o caminho está na tabela e que todo parâmetro está nos kwargs.

Se algo falha, o `build()` devolve um erro com a lista inteira, arquivo e linha, e uma sugestão quando existe
rota com a mesma forma:

```text
route check failed: 2 links point to no route
  crates/modules/blog/web/templates/posts/show.html.j2:12  route("/blog/post/{id}")
      no such route; did you mean "/blog/posts/{id}"?
  crates/modules/blog/src/routes/posts/index.rs:67  route!("/blog/posts/{post_id}")
      no such route; did you mean "/blog/posts/{id}"?
```

- Vale em todo ambiente. Em produção, um template de overlay com link quebrado impede o servidor de subir.
- A suíte de testes de cada app monta o app, então o `cargo test` também pega.
- Um template editado com o servidor rodando (hot reload em dev) é conferido no render.
- Os módulos que um app rwfw liga são os que ele monta, porque são descobertos pelo `inventory`. Um `route!`
  num crate ligado mas não montado também entra na checagem.

### 5. Páginas e geradores do rwfw

- **`mod-blog`:** templates com `route()`, e redirects com `route!`.
- **`mod-auth`:**
  - os links entre login e cadastro usam `route('/auth/…', return_to=return_to)`, e o `return_to` com `&`
    passa inteiro;
  - os redirects das rotas do próprio módulo usam `route!`.
- **`demo`:** as rotas à mão ganham `declare`, e os templates usam `route()`. É o exemplo de rota à mão e de
  query (`page=`).
- **Layouts e `rwfw-core` não mudam.** Os layouts continuam com URLs fixas (`/`, `/auth/login`,
  `/auth/logout`), e o `rwfw-core` mantém o redirect para `/auth/login`. Os dois dependem de o app montar a
  raiz e o `mod-auth`, o que eles não sabem.
- **`rwfw generate scaffold` e os exemplos `blog` e `shop` do `rwfw new`:** os templates gerados usam
  `route()`, e os handlers usam `route!`. O que já foi gerado num app é do app e não muda.

### 6. Guia e skill

- **`docs/FRONTEND.md`:** seção "Links and redirects" com `route()`, `route!`, a codificação, a query, a
  checagem no boot e o `declare`.
- **`docs/ARCHITECTURE.md`:** a tabela de rotas, a checagem no boot e o `RwfwApp::declare_route` para rotas
  montadas depois do `build()`.
- **`docs/MODULES.md`:** rota à mão com `declare`.
- **`docs/TEMPLATE_CONTRACT.md`:** `route()` entre as funções globais dos templates, e o scaffold usando
  `route()`.
- **Skill `rwfw-frontend`:** link interno com `route()`, e redirect com `route!`.

## Achados na implementação

- **Componente recebe expressão em `:attr`, não em `{{ }}`.** No `<x-button href="{{ … }}">` o compilador de
  tags passa o atributo como texto literal. O jeito de pôr um `route()` num componente é
  `<x-button :href="route('/blog/posts')">`. A leitura do boot também olha os `:attr="…"`.
- **As rotas do rwfw entram por `declare`.** `/health`, `/assets/{*path}` e as outras saíram para uma função
  `framework_routes()` que monta cada uma com `declare(..)`, sob a mesma coleta dos módulos. Assim a lista da
  tabela não diverge do que o router monta.
- **O `route!` de uma função que nunca roda também é conferido.** O teste do `route!` velho fica numa função
  morta, e o boot falha do mesmo jeito: o `inventory` registra o uso na ligação, não na execução.
- **O renderer recebe a tabela por `ViewRenderer::layered_with_routes`.** `Layers` não mudou, porque o
  edge-agent do vizzita-connect monta a struct à mão. `ViewRenderer::routes()` devolve a tabela.
- **Menus.** O `href` dos `NavItem` do `mod-blog`, do `demo` e dos exemplos `blog` e `shop` usa `route!`.
- **Paginação do scaffold.** Ela passa `q=filters.q or none`: o índice manda `q` vazio quando não há busca, e o
  `none` some da query como antes fazia o `{% if filters.q %}`.
- **A query sai em ordem alfabética nos dois lados.** O MiniJinja entrega os kwargs ordenados (sem a feature
  `preserve_order`), e o `route!` segue a mesma regra, então a mesma chamada dá a mesma URL no template e no
  Rust.
- **A mensagem do boot diz "N links to fix".** Ela também lista parâmetro faltando num `route()` literal, não
  só rota inexistente. A sugestão vem de rota com a mesma forma ou, na falta dela, de uma a até três
  caracteres de distância.
- **Os exemplos ganharam codificação de graça.** O redirect do `shop` para `/shop/orders/{number}` e o link
  de SSO do `mod-auth` (`/auth/sso/{provider}/start`) passam a codificar o valor.

## Alternativas descartadas

- **Nomes (`blog.posts.show`), como o roadmap previa.**
  - Rota por arquivo não tem nome. Seria preciso uma convenção (`[id].rs` → `show`, `[id]/edit.rs` →
    `edit`) que não cobre `members/[member_id]/role.rs` nem `sso/[provider]/start.rs`, ou um nome escrito em
    cada arquivo, mais uma coisa a manter igual.
  - O nome esconde a URL de quem lê o template.
  - O Phoenix 1.7 trocou os helpers nomeados (`Routes.post_path(conn, :show, id)`) por rotas verificadas
    (`~p"/posts/#{id}"`). O SvelteKit (`resolve('/blog/[slug]', …)`) e o Next.js (typed routes) fazem o
    mesmo com roteamento por arquivo.
  - O que o nome dava, renomear a rota num lugar só, a checagem no boot troca por uma lista de todos os links
    a corrigir.
- **`route!(blog::posts::show, id)` pelo caminho do módulo Rust.** A macro teria de gerar itens públicos por
  arquivo de rota em cada crate de módulo, com nomes derivados dos arquivos (o mesmo problema). Também não
  saberia o prefixo, porque `Module::name()` é de runtime. O `uri!` do Rocket esbarra no mesmo ponto e pede o
  ponto de montagem como argumento.
- **Conferir a existência na compilação.**
  - A macro só veria as rotas do próprio crate, sem o prefixo do módulo.
  - Links do app para os módulos, os templates e as rotas à mão ficariam de fora.
  - O boot vê tudo, e os testes de cada app passam por ele.
- **Ler as rotas do `Router` do axum.** O axum 0.8.9 não expõe a lista, e testar cada caminho com um pedido
  de verdade executaria os handlers.
- **Filtro `urlencode` nos templates de hoje.** Conserta a codificação, mas não pega link velho.
- **Conferir só no render.** O usuário ainda encontra o erro, agora um 500 no lugar do 404.

## Fora do R07

- **Converter os apps.** É opcional, app por app, e nada quebra sem isso.
- **`rwfw routes` para listar a tabela.** Exige montar o app; fica para depois.
- **`.nest("/admin", sub)` dentro de `Module::routes()`.** O `declare` não sabe do subcaminho e guardaria
  `/posts` no lugar de `/admin/posts`. Nenhum app faz isso.
- **Rotas montadas depois do `build()` ficam fora de CSRF, shared props e headers de segurança.** Isso
  inclui o redirect de `/` do app gerado. Um `RwfwApp::route(..)` que as monte dentro do app resolve; é
  outro item.
- **Lista na query** (`tag=a&tag=b`) e **URL absoluta** (`app.url` + caminho).

## Release

Não quebra API.

`CHANGELOG.md`:

- **Added:**
  - `rwfw_core::routes` (tabela e `declare`);
  - `route()` nos templates;
  - `route!`;
  - `RwfwApp::declare_route`;
  - checagem de rotas no boot.
- **Changed:**
  - `mod-blog`, `mod-auth`, `demo`, o scaffold e os exemplos usam `route()` e `route!`;
  - os links entre login e cadastro codificam o `return_to`.

`UPGRADING.md`, sem ação obrigatória:

- A checagem só vale para `route()` e `route!`; URL escrita à mão continua igual.
- Para adotar:
  - link com `route()` e redirect com `route!`;
  - rota à mão com `declare`;
  - rota montada depois do `build()` com `RwfwApp::declare_route`.
- Os templates do scaffold que montam URL mudaram. Os apps que têm cópia em `.rwfw/templates` apagam esses
  arquivos para o gerador usar os novos. A lista sai no `UPGRADING.md`.

O aviso aos apps sai com a release.

## Testes

- **Unidade (`rwfw-core`, rotas):**
  - montar a URL e codificar `/`, `?`, `#`, `&`, `'`, `"`, `%`, espaço e acentos;
  - `{*path}` mantém as barras e codifica cada segmento;
  - a query codificada, em ordem alfabética, sem `undefined` e `none`;
  - o caminho mal formado;
  - a sugestão de rota com a mesma forma;
  - o `declare` com e sem coleta ativa.
- **Unidade (leitura dos templates):**
  - caminho literal e kwargs;
  - caminho vindo de variável, que fica para o render;
  - `{# … #}` e `{% raw %}` ignorados;
  - `my_route(` e `x.route(` ignorados;
  - o número da linha.
- **Unidade (renderer):**
  - `href="/blog/posts/42"` sem `&#x2f;`;
  - `&` da query como `&amp;`;
  - parâmetro `undefined`, `none` ou vazio dá erro;
  - `none` na query some;
  - caminho fora da tabela dá erro;
  - sem tabela, só monta a URL.
- **Unidade (`rwfw-macros`):** a validação do caminho e dos argumentos (parâmetro faltando, repetido,
  caminho mal formado), testada como função.
- **Integração (`rwfw-app`):**
  - a tabela do app tem as rotas do blog, do auth, do rwfw, as declaradas à mão no demo e as de
    `declare_route`;
  - o boot falha com um template que aponta para rota que não existe: o erro traz arquivo, linha e sugestão;
  - o boot também falha quando falta parâmetro num `route()` literal;
  - o boot falha com um `route!` velho, num binário de teste separado, porque o `inventory` é por binário;
  - as páginas do blog continuam com os mesmos `href`, e os testes atuais seguem verdes;
  - o `return_to` com `&` passa inteiro do login para o cadastro.
- **e2e:** os testes atuais (editar e apagar post, navegação) passam sem mudança.
- **Geradores:** o scaffold gera `route()` e `route!`. O `scripts/smoke-template.sh` compila os apps
  gerados, e o app gerado sobe, o que já passa pela checagem.

## Pronto quando

- As partes 1 a 6 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R07 está ✅ no roadmap.
