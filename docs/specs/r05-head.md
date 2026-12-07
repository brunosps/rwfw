# R05 — Metadados de head: título, description e Open Graph por página

Status: 🟨 spec em revisão (06/12/2026).

Item R05 do [ROADMAP](../ROADMAP.md), onda 1. O roadmap previa `v.head()` (título, description, Open Graph)
com padrão no layout; a rodada 2 pediu "título, description e Open Graph por página, com merge sobre o
layout". Esta spec propõe fazer isso por blocos de template em vez de `v.head()`; o motivo está em
"Alternativas descartadas".

## O que acontece hoje

Lido no código do rwfw e dos apps em 06/12/2026; o comportamento do MiniJinja 2.24 foi testado num projeto
à parte.

1. **O título não leva o nome do app.** O `base.html.j2` tem
   `<title>{% block title %}{{ app_title }}{% endblock %}</title>`. A página que define o bloco troca o
   título inteiro: as do rwfw aparecem na aba como "Posts" e "Sign In". Os apps repetem o sufixo à mão: o
   clia portal escreve "· clia.dev" em 17 templates, o api-broker "{{ title }} · Broker", e o lettrebox
   fica sem ("Plan", "Members").
2. **Não há description nem Open Graph.** Um link do app colado no Slack, WhatsApp ou LinkedIn sai sem
   descrição nem imagem. O Coffrebox criou um `{% block meta %}` no próprio layout para a description das
   páginas de documentação.
3. **Não há URL pública na config.** Open Graph exige URL absoluta para `og:image` e `og:url`, e cada app
   inventou a sua chave: `mail.public_base_url` no clia portal, `auth.oidc.redirect_base_url` no auth.
4. **O Turbo já troca o head a cada visita.** No 8.0.13 (`mergeProvisionalElements`), o `<title>` e toda
   meta e link que não seja script nem CSS saem e entram conforme a página nova. Metadados por página
   funcionam com Turbo Drive sem nada a mais. Quem gera o preview de um link não roda JS: lê o HTML do
   servidor.
5. **O que o MiniJinja permite:**
   - um bloco pode ser capturado num `{% set %}` do layout: `{% set t %}{% block title %}{% endblock %}{% endset %}`;
   - isso funciona com herança em dois níveis (página → `app.html.j2` → `base.html.j2`) e com `super()`;
   - o `render_block` do R03 segue funcionando;
   - texto literal do template não passa pelo escape: `{% block description %}O "melhor"{% endblock %}`
     posto num `content="…"` fecha o atributo no meio;
   - não há `striptags` nem `truncate`, que o Jinja2 tem.

## Quem usa

| App | Título por página | Sufixo do app | Description | Página pública |
|---|---|---|---|---|
| clia portal | sim | à mão, "· clia.dev" | não | blog |
| lettrebox | sim | não | não | cadastro |
| Coffrebox | sim, com i18n (`t.*`) | não | `{% block meta %}` próprio | documentação |
| Vizzita api-broker | sim | à mão, "· Broker" | não | não |
| neodrive `server/` | não | — | não | não |

O layout é do app: as mudanças valem para apps novos, e os existentes copiam o trecho do `UPGRADING.md`.

## O que muda

### 1. Blocos de head no `base.html.j2`

A página declara o que tem; o layout monta as tags:

```jinja
{% extends "layouts/app.html.j2" %}
{% block title %}{{ post.title }}{% endblock %}
{% block description %}{{ post.body | striptags | truncate(160) }}{% endblock %}
{% block image %}{{ post.cover_url }}{% endblock %}
{% block og_type %}article{% endblock %}
```

| Bloco | Padrão no layout | Vira |
|---|---|---|
| `title` | vazio | `<title>Título · App</title>`, ou só `App` quando vazio; `og:title` |
| `description` | vazio | `<meta name="description">` e `og:description`, só quando não vazio |
| `image` | vazio | `og:image`, absoluta (parte 3); `twitter:card` passa a `summary_large_image` |
| `og_type` | `website` | `og:type` |
| `canonical` | vazio | `<link rel="canonical">` e `og:url`, absolutos |
| `robots` | vazio | `<meta name="robots">`, por exemplo `noindex` |

Saem sempre `og:site_name` (o `app_title`), `og:title` e `twitter:card` (`summary` sem imagem). O X lê os
`og:*`, então não há `twitter:title` nem `twitter:description`.

**Padrão por app:** o app escreve no próprio `base.html.j2` o conteúdo padrão do bloco, por exemplo uma
description e uma imagem para todas as páginas. A página que define o bloco troca o padrão; com
`{{ super() }}` ela o completa. É o "merge sobre o layout" da rodada 2, por herança de bloco.

**Formato do título:** fica numa linha do layout (`{{ page_title }} · {{ app_title }}`); o app que quiser
outro separador ou outra ordem muda ali.

O layout captura cada bloco num `{% set %}` e passa o texto por `striptags` antes de pôr em `<title>` ou
num atributo. As páginas do rwfw que já têm `{% block title %}` continuam iguais; o título delas ganha o
sufixo.

### 2. Filtros `striptags` e `truncate`

Registrados pelo rwfw no ambiente do MiniJinja, com a semântica do Jinja2:

- `striptags`: tira as tags, decodifica as entidades HTML e junta os espaços em branco. Devolve texto
  puro, que o autoescape escapa de novo na saída: aspas, `&` e `<` viram entidades dentro do atributo, sem
  escape duplo.
- `truncate(length=255, killwords=false, end="...", leeway=5)`: corta o texto na última palavra inteira
  que cabe em `length` e põe `end`. O `leeway` é a folga do Jinja2: um texto até `length + leeway` não é
  cortado.

Os dois ficam disponíveis para qualquer template, não só para o layout.

### 3. URL pública: `app.url`

`app.url` na config (`RWFW__APP__URL` no ambiente) vira o shared prop `app_url`, sem a barra final. O layout
põe `app_url` na frente de `image` e `canonical` que começam com `/`. Sem `app.url`, eles saem como
escritos, e o guia avisa que o preview de link precisa de URL absoluta. O app gerado ganha
`app.url: "http://localhost:3000"` em `config/development.yaml`.

O `canonical` não é preenchido sozinho com a URL do pedido: em lista com paginação ou filtro na query
string, cada variação apontaria para si mesma, e sem `app.url` a única fonte seria o header `Host`, que vem
do cliente.

### 4. Páginas do rwfw

- `blog/posts/show`: `title`, `description` (o começo do corpo) e `og_type` `article`.
- `home/index`: tira o `{% block title %}{{ title }}{% endblock %}`; a aba mostra só o nome do app, em vez
  de "Welcome to RWFW · RWFW".
- As demais mantêm o bloco `title` e passam a ter o sufixo.

### 5. Guia, skill e app gerado

- `docs/FRONTEND.md`, seção nova "Page metadata": os blocos, o padrão no layout, `app.url`, os filtros, e
  que o Turbo troca o head a cada visita.
- Skill `rwfw-frontend`: um item para página pública declarar `title`, `description` e `image`.
- O app gerado já recebe o layout novo por `template-assets`; a config gerada ganha `app.url`.

## Alternativas descartadas

- **`v.head(Head::new().title(..))` no handler, como previa o roadmap.** Os cinco apps já põem o título
  no template, o Coffrebox com textos de i18n que só existem no template, e o que vai na description e na
  imagem já chega ao template pelas props. Uma API no handler seria um segundo caminho para as mesmas tags,
  com uma regra de quem ganha quando os dois aparecem. Se surgir um caso que o template não resolve, ela
  entra depois, alimentando os mesmos blocos.
- **`{% set head = {"title": ..} %}` no topo da página.** Funciona no MiniJinja, mas um dicionário troca o
  outro inteiro: não há padrão por chave, e uma chave escrita errado passa calada. Blocos têm herança por
  chave e `super()`.
- **Componente `<x-head title=".." />`.** Um componente renderiza onde é chamado, no `<body>`.
- **Formato do título na config** (`app.title_format`). O layout é do app; uma linha nele basta.
- **`twitter:title`, `twitter:description` e `twitter:image`.** O X usa os `og:*` quando eles faltam.

## Fora do R05

- Dados estruturados (JSON-LD), `sitemap.xml` e `robots.txt`.
- Favicon e manifest.
- O `lang="pt-br"` fixo no `<html>` do `base.html.j2`, que deveria seguir o idioma do app.
- `auth.oidc.redirect_base_url` usar `app.url` quando não estiver definido.

## Release

Não quebra API. `CHANGELOG.md`, em Added: os blocos de head, `striptags`, `truncate`, `app.url`/`app_url`.
Em Changed: o título das páginas do rwfw ganha o nome do app.

`UPGRADING.md`, sem ação obrigatória:

- o trecho de `<head>` do `base.html.j2` para copiar;
- tirar o sufixo escrito à mão (clia portal, api-broker), senão ele sai duas vezes;
- Coffrebox: trocar o `{% block meta %}` por `{% block description %}`;
- definir `app.url` em produção.

O aviso aos apps sai com a release.

## Testes

- **Unidade (`rwfw-core`):**
  - `striptags`: tags, entidades, espaços, texto já escapado sem escape duplo;
  - `truncate`: palavra inteira, `killwords`, `end`, `leeway`, texto curto intacto, acentos (corte por
    caractere, não por byte).
- **Layout** (os layouts reais do `rwfw-app`, renderizados com páginas de teste):
  - título com e sem bloco;
  - description presente e ausente;
  - aspas literais no bloco escapadas no atributo;
  - `image` e `canonical` relativos viram absolutos com `app_url` e ficam como estão sem ele;
  - `og:type` padrão e trocado;
  - `twitter:card` conforme a imagem;
  - `robots`;
  - o padrão do layout com `super()`.
- **Integração (reqwest):**
  - `/blog/posts/{id}` tem `og:title` com o título do post, a description com o começo do corpo e
    `og:type` `article`;
  - `/auth/login` tem `<title>Sign In · RWFW</title>`;
  - `/home` tem `<title>RWFW</title>`.
- **R03:** o pedido de frame continua recebendo só o bloco numa página com blocos de head (os testes do R03
  cobrem).
- **e2e (chromiumoxide, CSP estrita):** uma visita do Turbo da lista de posts para um post troca o
  `document.title` e põe a `meta[name=description]`; a volta para a lista tira a description.
- `scripts/smoke-template.sh` passando.

## Pronto quando

- As cinco partes acima estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R05 está ✅ no roadmap.
