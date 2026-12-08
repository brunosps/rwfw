# R11 — Import map gerada do `vendor.lock`

Status: ✅ pronto em 07/12/2026 na branch `feat/r11-importmap`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec
aprovada no mesmo dia. A implementação seguiu a spec, com os ajustes que estão em "Achados na implementação".

Item R11 do [ROADMAP](../ROADMAP.md), onda 1, depois do R10. Decidido na rodada 3: uma import map gerada do
`vendor.lock`, inline e liberada por hash sha256 na CSP, para escrever `import "chart.js"` em vez de caminho. A
mesma import map leva o `?v=` do R09 ao `/vendor` e aos módulos importados por outros.

## O que acontece hoje

Lido no código do rwfw e dos apps, e na documentação dos navegadores, em 07/12/2026.

1. **O código importa por caminho.** Sem import map, o navegador não resolve `import "chart.js"`.
   - O `boot.js` importa `/vendor/turbo.min.js`, `/vendor/stimulus.min.js` e `/assets/reactive.js`.
   - Os controllers importam `/vendor/stimulus.min.js`.
   - Um pacote do `rwfw vendor add` entra como `/vendor/chart.js@4.4.9.js`, e cada upgrade reescreve esse
     caminho no código do app.
2. **O vendor e os módulos importados não têm cache imutável.** Só o CSS e o `boot.js` levam `?v=` (R09). O
   Turbo (200 KB), o Stimulus (89 KB), o `reactive.js`, o `lazy.js` e o `poll.js` saem com `no-cache`. A cada
   carga completa de página, o navegador pergunta de novo por cada um e recebe um `304`.
3. **O `integrity` só cobre o que o layout pré-carrega.** O `modulepreload` do Turbo e do Stimulus leva o SHA-384
   do lock, escrito à mão no layout. O que o `rwfw vendor add` traz, como o `chart.js` e as dependências dele, é
   importado sem `integrity`.
4. **A CSP é um texto fixo.** `security.content_security_policy` vira o mesmo cabeçalho em toda resposta
   (`SetResponseHeaderLayer`, `if_not_present`). Uma `<script type="importmap">` inline:
   - é bloqueada pela CSP estrita do app gerado (`script-src 'self'`);
   - passa pela CSP antiga, que tem `'unsafe-inline'`.

   Pela especificação da CSP, quando o `script-src` tem um hash ou um nonce, o navegador ignora o
   `'unsafe-inline'`.
5. **Três apps escrevem a import map à mão.** lettrebox, api-broker e clia portal ainda têm o layout de antes da
   alpha.7, com a CSP antiga:
   - uma import map inline com `@hotwired/turbo` e `@hotwired/stimulus` (o api-broker também tem
     `rwfw-reactive`), apontando para o caminho sem versão;
   - um `<script type="module">` inline que importa esses nomes e liga o Stimulus;
   - o api-broker tem mais um script inline, o do tema.
6. **Os navegadores:**
   - import map: Chrome 89, Firefox 108, Safari 16.4;
   - o campo `integrity` da import map, que vale para todo módulo importado: Chrome 127, Safari 18, Firefox 138.
     Os anteriores ignoram o campo e carregam o módulo sem checar;
   - a web-platform-tests tem o caso "Importmap should be accepted due to hash" (`import-maps/csp/hash.html`): o
     hash na CSP libera a import map inline.
7. **O Turbo 8 e o `<head>`.** Numa visita, cada `<script>` do `<head>` novo que não existe no atual é
   acrescentado e executado. Uma import map acrescentada depois que um módulo começou a carregar não vale: o
   Chrome anterior ao 133 dá erro, e os novos juntam os mapas sem mudar o que já foi resolvido. Um elemento com
   `data-turbo-track="reload"` que mudou faz o Turbo carregar a página inteira. É o mesmo mecanismo do R09.
8. **O `{% block head %}` do layout vem antes dos scripts.** Um módulo que a página põe ali começa a carregar
   antes do `modulepreload` e do `boot.js`.
9. **Onde os arquivos estão.**
   - O `rwfw-app` leva `web/vendor` e `web/assets` no binário (rust-embed), mas não leva o `vendor.lock`, e o
     embed não lista os arquivos que tem.
   - O app gerado serve `web/` do disco.

## Quem usa

- **`rwfw-app` e o app gerado.** O layout troca os dois `modulepreload` escritos à mão por `{{ importmap() }}`.
  Turbo, Stimulus e os três controllers passam a cache imutável. São cinco pedidos com `304` a menos em cada
  carga completa de página.
- **lettrebox, api-broker e clia portal.** Trocam a import map à mão por `{{ importmap() }}` e mantêm os
  `import "@hotwired/turbo"` e `import "@hotwired/stimulus"`.
  - Com a CSP antiga, a CSP não muda.
  - Passar para a CSP estrita, que é o passo da alpha.7 que eles não deram, continua exigindo tirar os scripts
    inline. A import map deixa de ser um deles, e sobram o boot e, no api-broker, o tema.
  - No api-broker, `rwfw-reactive` não é um pacote, então o import passa a `/assets/reactive.js`.
- **Coffrebox.** Não muda. Tem um esquema próprio de versão (`/v/<versão>/`), não usa Turbo e não vai chamar a
  função.
- **Qualquer app que vendorize uma biblioteca.** Escreve `import { Chart } from "chart.js"`, e o upgrade não mexe
  no código.

## O que muda

### 1. `importmap()` no layout

```jinja
<head>
  …
  {{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}
  {% block head %}{% endblock %}
  <link rel="stylesheet" href="{{ asset('app.css') }}" data-turbo-track="reload">
  <script type="module" src="{{ asset('boot.js') }}" data-turbo-track="reload"></script>
```

Gera:

```html
<script type="importmap" data-turbo-track="reload">
{
  "imports": {
    "/assets/boot.js": "/assets/boot.js?v=…",
    "/assets/lazy.js": "/assets/lazy.js?v=…",
    "/assets/poll.js": "/assets/poll.js?v=…",
    "/assets/reactive.js": "/assets/reactive.js?v=…",
    "/vendor/@kurkle/color@0.3.4.js": "/vendor/@kurkle/color@0.3.4.js?v=…",
    "/vendor/chart.js@4.4.9.js": "/vendor/chart.js@4.4.9.js?v=…",
    "/vendor/stimulus.min.js": "/vendor/stimulus.min.js?v=…",
    "/vendor/turbo.min.js": "/vendor/turbo.min.js?v=…",
    "@hotwired/stimulus": "/vendor/stimulus.min.js?v=…",
    "@hotwired/turbo": "/vendor/turbo.min.js?v=…",
    "chart.js": "/vendor/chart.js@4.4.9.js?v=…"
  },
  "integrity": {
    "/vendor/@kurkle/color@0.3.4.js?v=…": "sha384-…",
    "/vendor/chart.js@4.4.9.js?v=…": "sha384-…",
    "/vendor/stimulus.min.js?v=…": "sha384-Z9ISq680E84zQ7uFT7Pw8g/…",
    "/vendor/turbo.min.js?v=…": "sha384-NI8CHsRkv24yLcjakziHOUy0…"
  }
}
</script>
<link rel="modulepreload" href="/vendor/turbo.min.js?v=…" integrity="sha384-NI8CHsRkv24yLcjakziHOUy0…">
<link rel="modulepreload" href="/vendor/stimulus.min.js?v=…" integrity="sha384-Z9ISq680E84zQ7uFT7Pw8g/…">
```

O que entra em `imports`:

- **Nomes de pacote**, para as entradas JS que o app pediu (sem `dependency = true`):
  - build ESM: o nome do pacote (`chart.js`), ou `<pacote>/<subcaminho>` quando a entrada tem subcaminho;
  - arquivo do pacote (`--file`): `<pacote>/<caminho>` (`flatpickr/dist/esm/index.js`). Quando é o único arquivo
    JS pedido daquele pacote, recebe também o nome do pacote. É isso que dá `@hotwired/turbo` e
    `@hotwired/stimulus` aos locks que já existem, com os mesmos nomes da import map dos apps antigos.
- **Caminhos.** Cada JS do lock (`/vendor/…`) e cada `.js` ou `.mjs` de `web/assets` aponta para a própria URL
  com `?v=`. É assim que a versão chega aos imports por caminho que já existem: o `import "/vendor/turbo.min.js"`
  do `boot.js` resolve para `/vendor/turbo.min.js?v=…` sem mudar o arquivo.

`integrity` tem o SHA-384 do lock para cada JS vendorizado, indexado pela URL com versão. Vale para todo import,
não só para o pré-carregamento.

`preload=[…]` gera um `modulepreload` por nome:

- o `href` é a URL que o import resolve, para o navegador não baixar o arquivo duas vezes;
- um arquivo do vendor leva o `integrity`;
- um nome que não está no mapa é erro do template.

O texto sai sempre igual para os mesmos arquivos: chaves em ordem alfabética e nada que mude por requisição. O
mesmo conteúdo dá o mesmo hash. No JSON, `<`, `>` e `&` saem escapados, para nada fechar o `<script>`.

Regras:

- A import map vem antes de qualquer `<script type="module">` e `modulepreload`, e antes do `{% block head %}`. O
  guia diz isso, e o layout do `rwfw-app` e do app gerado já vêm assim.
- Uma por página.
- Um arquivo de `web/vendor` que não está no lock fica fora do mapa e continua com o caminho sem versão. É o caso
  do build WASM do Coffrebox.
- Um renderer de fora do `RwfwApp` (`ViewRenderer::new`) não tem arquivos, então `importmap()` dá texto vazio,
  como o `asset()` do R09 dá o caminho sem `v`.

### 2. O hash na CSP

Quando algum template chama `importmap()`, toda resposta HTML leva o hash da import map no `script-src`:

```text
script-src 'self' 'sha256-4k2b…'
```

- **O hash é o do texto que a página recebeu.** A página e o cabeçalho usam a mesma import map, montada uma vez
  por requisição. Ela é refeita quando um arquivo muda, e cada pedido confere o tamanho e a data dos arquivos,
  como o `asset()` já faz.
- **O rwfw só acrescenta o hash à CSP configurada:**
  - no `script-src`, e também no `script-src-elem` quando ele existe;
  - sem `script-src`, num `script-src` novo com as fontes do `default-src`;
  - sem nenhum dos dois, não acrescenta nada, porque a CSP não restringe script.
- **Uma CSP que já libera script inline (`'unsafe-inline'`) fica como está.** O hash desligaria o
  `'unsafe-inline'` e bloquearia os scripts inline dos layouts antigos, e a import map já passa sem ele.
- **Sem CSP** (`content_security_policy` vazio, ou `headers_enabled: false`), nada muda.
- **Um handler que monta a própria CSP continua ganhando** (`if_not_present`). Ele precisa pôr o hash, que vem de
  `AssetStore::import_map()` (o guia mostra).
- **Um app que não chama `importmap()`** continua com o cabeçalho fixo de hoje.

### 3. Cache imutável do `/vendor`

`/vendor/<arquivo>?v=<versão atual>` passa a sair com `public, max-age=31536000, immutable`, como o `/assets` desde
o R09. Sem `v`, ou com um `v` velho, continua `no-cache` com `ETag`.

Com a import map, Turbo, Stimulus, controllers e bibliotecas vendorizadas são importados com `?v=` e não geram
pedido nas cargas seguintes. O teste do R09 que confere `no-cache` no `/vendor` muda junto.

### 4. Turbo e deploy

A import map tem `data-turbo-track="reload"`. Quando um deploy muda algum arquivo do mapa, o mapa muda, e a
próxima visita do Turbo carrega a página inteira, com a CSP nova. Sem isso, o Turbo acrescentaria o mapa novo
ao `<head>` depois dos módulos, e ele não valeria (item 7 de "O que acontece hoje").

Em dev, editar um controller muda o mapa, e a visita que o livereload faz vira uma carga completa.

### 5. O layout e os arquivos do `rwfw-app` e do app gerado

- **`layouts/base.html.j2`:** `{{ importmap(preload=["@hotwired/turbo", "@hotwired/stimulus"]) }}` antes do
  `{% block head %}`. Saem os dois `modulepreload` escritos à mão e o comentário sobre atualizar o `integrity`
  junto com o lock.
- **O `boot.js` e os controllers continuam importando por caminho** (`/vendor/stimulus.min.js`). Isso funciona
  com e sem mapa, e o mapa põe a versão do mesmo jeito. O motivo está em "Alternativas descartadas".
- **O embed do `rwfw-app` leva o `vendor.lock` e a lista dos arquivos**, para o binário sem `web/` montar o
  mesmo mapa. O `AssetEmbed` ganha os dois como opcionais, e quem já chama `AssetEmbed::new` não muda.

### 6. Checagem no boot

Quando algum template chama `importmap()`, o `RwfwApp::build()` lê o lock e falha se ele não abre ou se uma
entrada JS aponta para um arquivo que o `/vendor` não serve:

```text
import map check failed: 1 file to fix
  crates/app/web/vendor.lock [chart.js]
      vendor/chart.js@4.4.9.js is not in web/vendor; run `rwfw vendor verify`
```

Sem `vendor.lock`, o mapa sai só com os arquivos de `web/assets`, sem erro.

### 7. `rwfw vendor`

- O `add` termina com `Import it as "chart.js".` quando algum template do app chama `importmap(`. Sem isso,
  continua mostrando o caminho, como hoje.
- A leitura do lock e a interpretação da URL `source` (pacote, subcaminho, build ESM ou arquivo) passam para o
  `rwfw-core`, e o CLI usa o mesmo código. Um lock só, um leitor só.
- O `verify` não muda.

### 8. Guia, skill e agentes

- **`docs/FRONTEND.md`, "Assets & the shell":**
  - o layout com `importmap()`;
  - "Import by path" vira "import by name or by path";
  - a tabela de cache ganha o `/vendor` com `?v=`;
  - sai o parágrafo "What stays without a version";
  - a regra de pôr a import map antes do `{% block head %}`;
  - como um handler com CSP própria pega o hash.
- **"Third-party JavaScript":** importar pelo nome do pacote. O caminho com versão continua funcionando.
- **Skill `rwfw-frontend` e `agent-files/block.md`:** importar uma biblioteca vendorizada pelo nome do pacote.

## Onde o código mora

- `rwfw_core::assets::importmap`: monta o mapa a partir do lock e do `AssetStore` e guarda o último, com o texto e
  o hash. É refeito quando uma versão muda.
- `rwfw_core::assets::lock`: lê o `vendor.lock` e interpreta a URL `source`. Sai do `rwfw-cli`, que passa a
  importar daqui e mantém só a escrita.
- A função `importmap()` fica ao lado do `asset()`.
- A CSP fica no `RwfwApp::build()`: quando algum template usa `importmap()`, a camada da CSP acrescenta o hash. O
  `apply_security_headers` mantém a assinatura.
- O `AssetEmbed` ganha o lock e a lista de arquivos, e o `embed.rs` e o `build.rs` do `rwfw-app` passam a
  fornecê-los.

## Alternativas descartadas

- **Nonce por requisição em vez de hash.** Precisaria de um valor novo em cada resposta, no template e no
  cabeçalho. O hash depende só do conteúdo do mapa, que muda só quando um arquivo muda.
- **Import map num arquivo (`<script type="importmap" src="…">`).** Nenhum navegador aceita.
- **`'unsafe-inline'` no `script-src`.** Libera qualquer script injetado, que é o que a CSP estrita existe para
  impedir.
- **Continuar com a import map escrita à mão, como os três apps.** Fica sem versão e sem `integrity`, e cada
  upgrade mexe no layout.
- **Gravar a import map num arquivo do repositório no `rwfw vendor add`.** Não acompanharia o `?v=` dos arquivos
  de `web/assets`, que mudam a cada edição, nem o overlay de disco.
- **Trocar os imports do `boot.js` e dos controllers por nome (`@hotwired/stimulus`).** Fica mais bonito, mas o
  arquivo copiado para um app que ainda não chama `importmap()` quebraria, e uma página que o handler serve com
  CSP própria, sem o hash, também. Por caminho funciona nos dois casos, e o mapa põe a versão do mesmo jeito.
- **Pré-carregar todo pacote do lock.** O `chart.js` carregaria em toda página, inclusive nas que não têm gráfico.
- **Unificar versões duplicadas pela import map** (apontar `/vendor/lit-html@3.3.1.js` para
  `/vendor/lit-html@3.3.2.js`). O mapa consegue fazer isso, mas só é seguro quando a faixa de versão que cada
  pacote declarou aceita a versão escolhida, e o mapa não sabe as faixas. O R10 já descartou unificar sem
  saber. Ver "Fora do R11".

## Fora do R11

- **Uma cópia só de cada dependência.** O achado 1 do R10 diz que o R11 resolveria isso, e não resolve sozinho:
  falta saber as faixas de versão. O `rwfw vendor add` pode ler o `package.json` de quem importa no jsdelivr e,
  quando todas as faixas aceitam a versão mais nova, apontar todo mundo para ela. É trabalho do CLI, não da
  import map. Entrou no roadmap como R11a, logo depois do R11.
- **CSS vendorizado com `?v=` e `integrity`** (uma função `vendor()` para o `<link>` de um `--file` `.css`). O nome
  do arquivo já tem a versão, então hoje o custo é só a revalidação pelo `ETag`.
- **Nomes próprios do app no mapa**, como o `rwfw-reactive` do api-broker, e os `scopes` da import map.
- **Checar no boot os nomes do `preload`.** Um nome errado já é erro do template em toda página.
- **Polyfill para navegador sem import map.** Todos os navegadores suportados têm.

## Release

Não quebra API. Só os apps que chamam `importmap()` mudam de comportamento.

`CHANGELOG.md`:

- **Added:**
  - a função `importmap()`;
  - o hash da import map na CSP;
  - o cache imutável do `/vendor` com `?v=`;
  - a checagem do lock no boot;
  - `AssetStore::import_map()`.
- **Changed:**
  - o layout do `rwfw-app` e do `rwfw new app` usa `importmap()`;
  - a saída do `rwfw vendor add`.

`UPGRADING.md`, recomendado:

- **Layout da alpha.7 em diante:** trocar os dois `modulepreload` por `{{ importmap(preload=[…]) }}`, antes do
  `{% block head %}`.
- **Import map à mão** (lettrebox, api-broker, clia portal): trocar por `{{ importmap() }}`. Os imports por nome
  continuam, e a CSP antiga não muda. Também mostra o caminho para a CSP estrita.
- **Handler com CSP própria:** pôr o hash.

O aviso aos apps sai junto com o da release.

## Testes

- **Unidade (`rwfw-core`):**
  - o mapa do lock do `rwfw-app` com os arquivos de `web/assets`: nomes, caminhos, `integrity` e ordem. Os mesmos
    arquivos dão o mesmo texto e o mesmo hash;
  - os nomes: build ESM, build ESM com subcaminho, `--file`, o nome do pacote quando o arquivo é o único JS do
    pacote, dependências sem nome e arquivos que não são JS fora do mapa;
  - o JSON escapa `<`, `>` e `&`;
  - a CSP: `script-src`, `script-src-elem`, só `default-src`, nenhum dos dois, `'unsafe-inline'` sem mudança,
    maiúsculas e espaços a mais;
  - `preload`: um `modulepreload` por nome, `integrity` só no vendor, e um nome desconhecido dá erro;
  - `/vendor` com o `v` certo sai `immutable`, e com `v` velho, `no-cache`.
- **Integração (`rwfw-app`):**
  - a página tem o mapa antes do bloco `head`, e o `script-src` da resposta tem o sha256 do texto que está na
    página;
  - uma resposta que não é HTML não ganha o hash;
  - com a CSP antiga, o cabeçalho sai igual ao configurado;
  - uma entrada do lock sem arquivo para o boot com a mensagem;
  - o binário sem `web/` monta o mesmo mapa a partir do embed;
  - um app sem `importmap()` continua com a CSP fixa.
- **e2e (Chromium, CSP estrita):**
  - a página sobe com o mapa, o Turbo e o Stimulus rodam, e o console não tem violação de CSP;
  - um `import("@hotwired/stimulus")` pelo nome resolve para a URL com versão;
  - depois de uma recarga, Turbo, Stimulus e controllers vêm do cache (`transferSize` 0), como no teste do R09;
  - um arquivo do mapa que muda faz a visita seguinte do Turbo carregar a página inteira;
  - um arquivo vendorizado alterado sem atualizar o lock é recusado pelo `integrity` do mapa.
- **À mão, no gate:**
  - no app gerado, `rwfw vendor add chart.js` e um controller com `import { Chart } from "chart.js"`, sob a CSP
    estrita;
  - a mesma página no Firefox, sem interface (`--headless`);
  - o resultado fica em "Achados".
- **Smoke:** o layout do app gerado chama `importmap(`.

## Pronto quando

- As partes 1 a 8 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R11 está ✅ no roadmap.

## Achados na implementação

1. **Um arquivo vendorizado recusado derruba todo o JS da página.** No app gerado, com o `chart.js@4.4.9`
   alterado sem atualizar o lock, o Chromium 156 e o Firefox 159 recusam o arquivo pelo `integrity` do mapa.
   O `boot.js` importa o controller, que importa o `chart.js`, e um import recusado faz o grafo de módulos
   inteiro falhar: nem o Turbo nem o Stimulus sobem. Antes do R11 o import passava sem conferência. É o
   efeito de conferir todo import, e o `rwfw vendor verify` no CI pega o caso antes. O guia avisa. Um
   controller que importa a biblioteca com `import()` limita a falha a ele.
2. **As chaves do mapa usam a codificação do parser de URL, não a do `asset()`.** O `asset()` codifica tudo
   fora de `-._~` num segmento. O mapa precisa da chave que o navegador obtém ao resolver o import escrito
   no arquivo, e os builds do jsdelivr importam `/vendor/@kurkle/color@0.3.4.js` com o `@` literal. As
   chaves seguem o "path percent-encode set" da especificação de URL: espaço, aspas, `#`, `<`, `>`, `?` e
   crase são codificados, e o `@` fica.
3. **O hash vai também na página que desenhou o mapa sem o boot saber.** Em dev, um template editado para
   chamar `importmap()` depois do boot não entra na varredura do boot. A requisição guarda o mapa que a
   página usou, e a camada da CSP põe o hash sempre que ele foi montado. Com a varredura, toda resposta HTML
   leva o hash, como diz a parte 2.
4. **O `View` passa o mapa da requisição para a função do template por uma variável de thread** durante a
   renderização, que é síncrona. Pelo contexto do template, o mapa ficaria visível aos templates e precisaria
   ir para cada `include`.
5. **O `build.rs` do `rwfw-app` não mudou.** O `embed.rs` lê o lock com `include_str!`, que já faz o cargo
   recompilar quando ele muda, e lista os assets pelo próprio `rust-embed`.
6. **Um `--file` tem dois nomes no mapa**, como a regra da parte 1 diz: `@hotwired/turbo` e
   `@hotwired/turbo/dist/turbo.es2017-esm.js`. O exemplo da parte 1 mostrava só o primeiro.
7. **O `dev-livereload.js` entra no mapa**, porque é um `.js` de `web/assets`, embora seja carregado como
   script clássico. Não tem efeito.

Verificado também:

- **Os testes e2e falham sem o que testam.** Tirando o hash da CSP, o teste da CSP estrita acusa
  `script-src-elem inline`; tirando o `integrity` do mapa, o arquivo alterado carrega; tirando o
  `data-turbo-track` do mapa, a visita depois do "deploy" continua sendo do Turbo.
- **No app gerado (SQLite), com o jsdelivr de verdade.**
  - `rwfw vendor add chart.js@4.4` termina com `Import it as "chart.js".`;
  - um controller com `import { Chart, registerables } from "chart.js"` desenha o gráfico sob a CSP
    estrita no Chromium 156 (`--dump-dom`, sem nenhuma linha de console) e no Firefox 159 (captura de
    tela);
  - o cabeçalho sai `script-src 'self' 'sha256-…'`, e `/vendor/turbo.min.js?v=…` sai `immutable`: as duas
    conferências novas do smoke, rodadas à mão, porque o smoke com Docker não roda aqui.
- **Gate:** SQLite e Postgres com 325 testes e 17 e2e cada; smoke do template sem Docker; clippy sem aviso
  novo nos arquivos alterados; `cargo fmt --check`.
