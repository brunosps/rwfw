# R09 — Fingerprint de assets: `asset("app.css")` e cache imutável

Status: ✅ pronto em 07/12/2026 na branch `feat/r09-assets`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec aprovada
no mesmo dia. A implementação seguiu a spec, com três ajustes pequenos que estão em "Achados na
implementação".

Item R09 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 3: `asset("app.css")` gera URL com hash do
conteúdo, e o servidor manda cache longo e imutável. É o que o Vite dá ao Laravel.

## O que acontece hoje

Lido no código do rwfw e dos apps em 07/12/2026.

1. **Nenhum asset tem cache nem validador.** `/assets/*` e `/vendor/*` saem do `asset_handler` e do
   `vendor_handler` (`crates/rwfw-core/src/app.rs`):
   - em produção vão sem `Cache-Control`, sem `ETag` e sem `Last-Modified`;
   - em dev vão com `no-cache`, também sem validador.

   O navegador não tem como revalidar e baixa tudo de novo a cada carga completa de página. No app gerado são
   cerca de 335 KB: Turbo 200 KB, Stimulus 89 KB, `app.css` 33 KB e os controllers. A navegação pelo Turbo
   Drive não pede os assets de novo, mas toda entrada, recarga ou visita sem Turbo pede.
2. **Depois de um deploy, a aba aberta não sabe que o CSS e o JS mudaram.** O Turbo Drive troca o `<body>`
   pelo HTML novo e mantém o CSS e o JS antigos, porque nenhum elemento do `<head>` tem
   `data-turbo-track="reload"`. Uma classe nova no HTML fica sem estilo até alguém recarregar.
3. **O layout escreve os caminhos à mão:** `href="/assets/app.css"`, `src="/assets/boot.js"`. Um nome errado
   vira um 404 silencioso.
4. **Os módulos importam por caminho absoluto.** O `boot.js` importa `/vendor/turbo.min.js` e
   `/assets/reactive.js`; os controllers importam `/vendor/stimulus.min.js`. Uma versão na URL do `boot.js`
   não chega a esses imports. E o `<link rel="modulepreload">` do layout precisa da mesma URL do `import`,
   senão o navegador baixa o arquivo duas vezes. Se um arquivo importasse `/vendor/turbo.min.js` e outro
   `/vendor/turbo.min.js?v=…`, o navegador criaria duas instâncias do Turbo.
5. **O CSRF e as props compartilhadas já pulam `/assets` e `/vendor`.** Nenhum `Set-Cookie` sai nessas
   respostas, o que permite cache `public` sem entregar o cookie de uma pessoa a outra.

## Quem usa

- **Coffrebox resolveu na mão.** Serve `/v/<versão>/assets/...` e `/v/<versão>/vendor/...` com
  `public, max-age=31536000, immutable`, e o `?v=` no WASM. A versão sai da contagem, do tamanho e da data dos
  arquivos. Os imports e os `url()` do CSS são relativos e herdam o prefixo. O motivo, no código deles: cada
  página baixava de novo 800 KB de WASM, e uma troca de interface de rede no meio deixava a página parada em
  "Abrindo o cofre…" por dezenas de segundos. Eles podem manter o mecanismo próprio; o R09 não mexe nas rotas
  deles. As páginas que usam `/assets/...` direto ganham `ETag` sem mudar nada.
- **lettrebox, Vizzita api-broker e clia portal** escrevem `/assets/app.css` e `/vendor/*.js` à mão no
  layout, sem cache. Ganham a revalidação por `ETag` só subindo de versão; o cache imutável vem quando trocam
  o layout para `asset()`.
- **neodrive `server/`** não serve página com assets.

## O que muda

### 1. `asset()` no template

```jinja
<link rel="stylesheet" href="{{ asset('app.css') }}" data-turbo-track="reload">
<script type="module" src="{{ asset('boot.js') }}" data-turbo-track="reload"></script>
<img src="{{ asset('brand/logo.svg') }}" alt="">
```

`asset('app.css')` dá `/assets/app.css?v=3f2a9c0d1e4b7a68`:

- o `v` são os 16 primeiros dígitos hexadecimais do SHA-256 do conteúdo do arquivo;
- o arquivo é o mesmo que `/assets/app.css` serviria, na mesma ordem: overlay em disco (`<exe>/web/assets`),
  web root do app, embed;
- o caminho é relativo a `web/assets`, sem `/` no começo e sem `..`;
- arquivo que não existe é erro de template, com o caminho pedido.

O hash fica em memória:

- arquivo em disco: até mudar o tamanho ou a data;
- arquivo do embed: até o processo acabar.

Em dev, editar o CSS muda o hash na próxima página, sem reiniciar.

Escolhi `?v=` com hash por arquivo, e não um nome com hash (`app-3f2a….css`) nem um prefixo por versão
(`/v/<versão>/`):

- não precisa mapear nome nem listar os arquivos do embed (o `AssetEmbed` não lista);
- o livereload continua funcionando, porque troca o `?v=` do `<link>`;
- um arquivo que não mudou mantém o cache entre deploys.

As razões completas estão em "Alternativas descartadas".

### 2. O servidor

Em `/assets/*`, toda resposta leva um `ETag` forte com o mesmo hash. Um `If-None-Match` que bate recebe
`304 Not Modified`, sem corpo. O `Cache-Control` depende do pedido:

- `?v=` igual ao hash atual: `public, max-age=31536000, immutable`;
- `?v=` diferente, de uma página antiga ou de um deploy pela metade: o arquivo atual, com `no-cache`, nunca
  um 404;
- sem `?v=`: `no-cache`, que faz o navegador revalidar pelo `ETag`.

Vale igual em dev e em produção. Em dev o hash acompanha o arquivo, então a URL com `?v=` certo sempre tem o
conteúdo certo. O `?v=<hora>` que o livereload põe nunca bate e sai com `no-cache`.

Em `/vendor/*`, `ETag`, `304` e `no-cache`, sem `?v=` nem cache imutável. O `import` do `boot.js` e o
`modulepreload` do layout usam a mesma URL sem versão, e o arquivo é travado pelo `integrity`. O cache
imutável do vendor e dos imports entre módulos fica para a import map do R11, que pode trocar
`/vendor/turbo.min.js` pela URL com versão em todos os imports de uma vez.

Nada muda no CSRF nem nas props compartilhadas, que seguem pulando esses caminhos. Um teste garante que nenhuma
resposta de `/assets` ou `/vendor` leva `Set-Cookie`.

### 3. Checagem no boot

Como o `route()` do R07, o `RwfwApp::build()` lê os templates e confere cada `asset('…')` com caminho
literal. Arquivo que não existe para o boot, com o template, a linha e uma sugestão quando há arquivo com nome
parecido nas pastas em disco:

```
asset check failed: 1 asset to fix
  layouts/base.html.j2:62  asset("app.cs")
      no such file under web/assets; did you mean "app.css"?
```

O leitor do R07 (`routes/scan.rs`) passa a receber o nome da função. Ele continua ignorando `{# #}`,
`{% raw %}`, `x.asset(` e `my_asset(`. A checagem só vê arquivos que existem na hora do boot. Um arquivo que o
Tailwind ainda vai gerar precisa existir antes; o `app.css` já vem no repositório.

### 4. Layouts e app gerado

O `base.html.j2` do `rwfw-app`, que o `rwfw new app` copia:

- `app.css`, `boot.js` e `dev-livereload.js` saem por `asset()`;
- o `<link>` do CSS e o `<script>` do `boot.js` ganham `data-turbo-track="reload"`. Quando um deles muda
  depois de um deploy, a próxima visita do Turbo recarrega a página inteira e pega o CSS e o JS novos, em vez
  de misturar HTML novo com JS velho.

Os imports do `boot.js` e dos controllers não mudam (item 2).

Em dev, editar o CSS muda o `?v=`, e a próxima visita do Turbo depois disso vira uma recarga completa. O
livereload já troca o CSS no lugar, então isso só custa uma recarga.

### 5. Onde o código mora

- **`rwfw_core::assets` (novo):**
  - `AssetStore` acha o arquivo nas três camadas, calcula e guarda o hash e monta a resposta, com `ETag`,
    `304` e o `Cache-Control` do item 2;
  - o `asset_handler` e o `vendor_handler` passam a usá-lo;
  - a função `asset()` do template e a checagem do boot também.
- **`ViewRenderer`:** recebe o `AssetStore` como recebe a tabela de rotas. O `layered_with_routes` do R07
  ainda não saiu em release e vira um construtor que recebe os dois. Sem `AssetStore`, como num
  `ViewRenderer::new(..)` de teste ou no edge-agent do Vizzita, `asset('x')` devolve `/assets/x` sem `?v=`.

### 6. Guia e skill

- **`docs/FRONTEND.md`, "Assets & the shell":** o `asset()`, o cache de cada caminho, o
  `data-turbo-track`, e por que o vendor e os imports ficam sem versão até o R11.
- **Skill `rwfw-frontend`:** arquivo de `web/assets` no template sai por `asset()`, nunca por caminho à mão.

## Alternativas descartadas

- **Prefixo por versão (`/v/<versão>/assets/…`, como no Coffrebox).** Os imports relativos e os `url()` do CSS
  herdariam a versão, o que cobre o grafo inteiro. Mas:
  - o `boot.js` e os controllers do rwfw importam por caminho absoluto, e todos teriam de virar relativos ao
    mesmo tempo, senão o navegador carrega duas instâncias do Turbo ou do Stimulus;
  - um app que esquecer um import quebra de um jeito difícil de achar;
  - a versão precisa listar todos os arquivos, e o embed não lista;
  - qualquer mudança invalida tudo.
- **Nome com hash (`app-3f2a….css`, como Vite e Propshaft).** Cada URL vira o próprio conteúdo, mas o servidor
  precisa mapear o nome de volta. Para o grafo valer, os `url()` do CSS e os imports teriam de ser reescritos,
  o que é um passo de build que o rwfw não tem. Para o arquivo de entrada, dá o mesmo resultado do `?v=`.
- **404 para `?v=` velho, como o Propshaft.** Quebraria a página antiga aberta durante um deploy. Servir o
  arquivo atual sem cache longo é seguro.
- **`Last-Modified` em vez de `ETag`.** O arquivo do embed não tem data, e a data do disco muda num checkout
  sem o conteúdo mudar. O hash já está calculado.
- **Versão no `/vendor` agora.** Exige trocar o `import` de todos os módulos junto com o `modulepreload`; é o
  trabalho da import map (R11).

## Fora do R09

- Cache imutável do vendor e dos módulos importados por outros: R11.
- Compressão (gzip, brotli) e arquivos pré-comprimidos.
- Reescrever `url()` dentro do CSS: fontes e imagens citadas no CSS ficam com revalidação por `ETag`.
- Mudar o mecanismo próprio do Coffrebox.

## Release

Não quebra API. O `layered_with_routes` do R07 muda antes de sair em release.

`CHANGELOG.md`:

- **Added:**
  - `asset()` nos templates;
  - `ETag`, `304` e `Cache-Control` em `/assets` e `/vendor`;
  - checagem de `asset('…')` no boot;
  - `data-turbo-track="reload"` no layout gerado.
- **Changed:** o layout gerado usa `asset()`.

`UPGRADING.md`, sem ação obrigatória:

- `/assets` e `/vendor` passam a responder com `ETag` e `no-cache` sem o app mudar nada.
- Para o cache imutável, o layout troca os caminhos à mão por `asset()` e põe `data-turbo-track="reload"`
  no CSS e no `boot.js`. O trecho sai no `UPGRADING.md`.
- O boot passa a falhar se um `asset('…')` literal apontar para arquivo que não existe.

O aviso aos apps sai junto com o da release.

## Testes

- **Unidade (`rwfw-core`, assets):**
  - o hash de cada camada, e a ordem overlay → web root → embed;
  - o hash muda quando o arquivo em disco muda;
  - caminho com `/` no começo, `..` ou que não existe dá erro;
  - `If-None-Match` com uma lista, com `W/` e com `*`;
  - o `Cache-Control` de cada caso: `?v=` certo, errado e ausente.
- **Unidade (template):**
  - `asset('app.css')` com o `?v=` do conteúdo, sem `&#x2f;`;
  - erro para arquivo que não existe;
  - sem `AssetStore`, o caminho sem `?v=`.
- **Unidade (leitura dos templates):** `asset('…')` literal e a linha; `my_asset(`, `x.asset(`, `{# #}` e
  `{% raw %}` ignorados.
- **Integração (`rwfw-app`):**
  - a página traz `app.css` e `boot.js` com `?v=` e `data-turbo-track`;
  - o `?v=` certo dá `immutable`, o errado `no-cache` com o arquivo atual, e o `If-None-Match` dá `304`;
  - `/vendor/turbo.min.js` com `ETag` e `304`;
  - nenhuma resposta de `/assets` e `/vendor` leva `Set-Cookie`, mesmo sem cookie no pedido;
  - o boot falha com `asset('app.cs')` e sugere `app.css`.
- **e2e (chromiumoxide, CSP estrita):**
  - os testes atuais passam, já com o layout usando `asset()`;
  - um teste novo: a navegação do Turbo para uma página com `app.css` de `?v=` diferente vira uma carga
    completa (`data-turbo-track`).
- **Geradores:**
  - o layout do app novo usa `asset()`;
  - o `scripts/smoke-template.sh` confere isso e sobe o app gerado.

## Pronto quando

- As partes 1 a 6 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R09 está ✅ no roadmap.

## Achados na implementação

1. **O `dev-livereload.js` também ganhou `data-turbo-track`.** A spec marcava só o CSS e o `boot.js`. O Turbo
   compara o `<head>` da página nova com o atual. Um `<script>` sem `data-turbo-track` cuja URL mudou é
   acrescentado ao `<head>` e roda de novo (`copyNewHeadScriptElements`). Com `?v=`, uma mudança no
   `dev-livereload.js` durante a sessão abriria um segundo `EventSource`. Marcado, ele faz o Turbo
   recarregar a página. Isso também mostra por que o `data-turbo-track` do CSS e do `boot.js` é obrigatório
   com `asset()`: sem ele, uma URL nova do CSS ficaria junto com a velha, e um `boot.js` novo rodaria em cima
   do antigo.
2. **A sugestão também acha o arquivo em outra pasta.** Além do nome parecido (`app.cs` → `app.css`), o
   `asset('logo.svg')` sugere `brand/logo.svg` quando só um arquivo tem esse nome. Vale na checagem do boot e
   no erro do template.
3. **O nome do construtor.** O `ViewRenderer::layered_with_routes` do R07 virou
   `ViewRenderer::layered_for_app(layers, routes, assets)`, e o `ViewRenderer::assets()` acompanha o
   `routes()`. O `AppState` ganhou `assets` e manteve `overlay_root`, `app_web_root` e `asset_embed`, que
   são campos públicos.

Verificado também:

- **O e2e prova o cache no navegador.** Depois da recarga causada pelo `data-turbo-track`, o
  `performance.getEntriesByType('resource')` mostra o `app.css?v=…` com `transferSize` 0: veio do cache, sem
  ir ao servidor. Com o `immutable` desligado de propósito, o mesmo teste vê 300 bytes, a revalidação, e
  falha.
- **O app gerado funciona** em dev e em produção (`RWFW_ENV=production`):
  - a URL com versão sai `immutable` e o `/vendor` sai com `no-cache` e `ETag`;
  - o `If-None-Match` dá `304`;
  - nenhuma dessas respostas leva `Set-Cookie`;
  - em dev, editar o `app.css` muda o `?v=` na página seguinte, sem reiniciar;
  - um `asset('app.cs')` no layout para o boot com
    `crates/app/web/templates/layouts/base.html.j2:66  asset("app.cs")` e a sugestão `app.css`.
- **O `304` não lê o arquivo** quando o hash já está guardado para o mesmo tamanho e data. Um arquivo que
  muda durante a leitura recebe o hash do que foi lido, e esse hash não fica guardado.
