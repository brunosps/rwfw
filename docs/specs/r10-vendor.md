# R10 — `rwfw vendor add`, `remove` e `verify`

Status: ✅ pronto em 07/12/2026 na branch `feat/r10-vendor`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec aprovada
no mesmo dia. A implementação seguiu a spec, com os ajustes que estão em "Achados na implementação".

Item R10 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 3: `rwfw vendor add <pacote>@<versão>` baixa
o ESM do jsdelivr e grava o SRI no `vendor.lock`, e `rwfw vendor verify` roda no CI. A import map que deixa
escrever `import "chart.js"` é o R11.

## O que acontece hoje

Lido no código do rwfw e dos apps, e no jsdelivr, em 07/12/2026.

1. **O `vendor.lock` cita comandos que não existem.** O cabeçalho diz "Managed by `rwfw add component`;
   verify in CI with `rwfw vendor verify`". O `rwfw` não tem `add` nem `vendor`. O guia de frontend antigo
   (`FRONTEND_NPM_FREE.md`, §8) ensina a vendorizar um date picker com `curl … > web/vendor/cally.js`.
2. **Subir o Turbo dá quatro passos à mão em cada app:**
   - baixar o arquivo;
   - calcular o SHA-384;
   - trocar `version`, `source` e `integrity` no `vendor.lock`;
   - trocar o `integrity` do `modulepreload` no layout.

   O rwfw só confere a coerência entre o lock, o arquivo e o layout no próprio repositório, num teste do
   `rwfw new`. Num app, um `integrity` velho no layout só aparece no console do navegador.
3. **Fora o Turbo e o Stimulus, nenhum app vendoriza JS de terceiros.** O motivo provável é que não há
   ferramenta. O ESM de quase toda biblioteca importa as dependências pelo nome (o `dist/chart.js` faz
   `import … from '@kurkle/color'`), e o navegador não resolve nome sem import map.
4. **O jsdelivr tem dois tipos de URL:**
   - **Arquivo do pacote:** `/npm/<pacote>@<versão>/<caminho>` devolve o arquivo do npm byte a byte. O Turbo
     e o Stimulus do rwfw vêm assim, e o SHA-384 das cópias bate com o lock.
   - **Build ESM:** `/npm/<pacote>@<versão>/+esm` monta o pacote com Rollup e esbuild. As dependências
     viram imports com versão exata, por exemplo `/npm/@kurkle/color@0.3.4/+esm` ou, com subcaminho,
     `/npm/lit-html@3.2.0/is-server.js/+esm`. O arquivo termina com `//# sourceMappingURL=/sm/<hash>.map`.
     O cabeçalho avisa: "Do NOT use SRI with dynamically generated files!". Ele cita as versões das
     ferramentas (Rollup v4.62.2, esbuild v0.28.1), e um rebuild do jsdelivr muda os bytes.

   Exemplos medidos:

   | Pacote | Dependências |
   |---|---|
   | `chart.js@4.4.7` | uma |
   | `tom-select@2.4.3` | duas, sendo uma transitiva |
   | `lit@3.2.1` | quatro, duas por subcaminho |
   | `cally@0.8.0` | nenhuma |

   A API `data.jsdelivr.com/v1/packages/npm/<pacote>/resolved?specifier=4.4` resolve uma faixa para a versão
   exata, aqui `4.4.9`. Um pacote que não existe dá 404.
5. **O `rwfw-cli` não tem cliente HTTP.** O `rwfw-core` já traz o `reqwest` com rustls, para o OIDC, então o
   CLI não acrescenta crate nova à árvore. O `toml` também já está no `Cargo.lock`.

## Quem usa

- **Vizzita api-broker resolveu na mão.** O `scripts/materialize_web_vendor.py`, com 184 linhas e testes,
  baixa o Turbo e o Stimulus no build a partir do `vendor.lock`. Ele confere o SHA-384, guarda um cache por
  hash para build offline, e os arquivos saíram do Git. O script só aceita entradas `@hotwired/*` com
  arquivo `vendor/<nome>.min.js`, e lê o lock com `tomllib`, então o lock precisa continuar TOML válido.
  Com o R10, ele passa a ter o `verify` para o CI e o `add` para subir de versão. Baixar no build fica fora
  do R10 (ver "Fora do R10").
- **lettrebox e clia portal** têm o mesmo lock do rwfw (Turbo 8.0.13, Stimulus 3.2.2). Ganham o upgrade em
  um comando e o `verify` no CI.
- **Coffrebox** vendoriza só o Stimulus. A pasta `web/vendor/coffrebox/` guarda o build WASM do próprio app,
  e não é de terceiros. O `verify` não pode falhar por causa dela. O `extensao/vendor.lock` da extensão tem
  outro formato, para um arquivo que não é JS, e fica como está.
- **Qualquer app** que queira um gráfico, um editor ou um date picker: hoje não tem caminho.

## O que muda

### 1. Os comandos

```bash
rwfw vendor add chart.js            # a última versão
rwfw vendor add chart.js@4.4        # a última 4.4.x
rwfw vendor add @hotwired/turbo@8.0.20
rwfw vendor add flatpickr@4.6.13 --file dist/flatpickr.min.css
rwfw vendor remove chart.js
rwfw vendor verify [--remote]
```

Todos trabalham na pasta `web/` do app:

- `crates/app/web` no app gerado;
- `crates/rwfw-app/web` no repositório do rwfw;
- outra pasta com `--web <pasta>`.

### 2. `add` de um pacote novo: o build ESM com as dependências

1. Uma versão que não é exata é resolvida pela API do jsdelivr, e a saída diz qual ficou.
2. O CLI baixa `https://cdn.jsdelivr.net/npm/chart.js@4.4.9/+esm` e cada `"/npm/…/+esm"` que aparece nele,
   até o fim do grafo.
3. Cada import passa a apontar para a cópia local, e a linha `sourceMappingURL` sai. O cabeçalho do
   jsdelivr fica.
4. O caminho local espelha a URL, com a versão:

   | URL no jsdelivr | Arquivo local |
   |---|---|
   | `/npm/chart.js@4.4.9/+esm` | `web/vendor/chart.js@4.4.9.js` |
   | `/npm/@kurkle/color@0.3.4/+esm` | `web/vendor/@kurkle/color@0.3.4.js` |
   | `/npm/lit-html@3.2.0/is-server.js/+esm` | `web/vendor/lit-html@3.2.0/is-server.js` |

   Um subcaminho que não termina em `.js` ou `.mjs` ganha `.js`.
5. Cada arquivo vira uma entrada do `vendor.lock`, com o SHA-384 da cópia local.
6. Nada é escrito até tudo baixar e passar nas checagens. Uma falha no meio não deixa arquivo pela metade.

Saída:

```text
chart.js 4.4.9 → web/vendor/chart.js@4.4.9.js
  @kurkle/color 0.3.4 → web/vendor/@kurkle/color@0.3.4.js

Import it as:
  import { Chart } from "/vendor/chart.js@4.4.9.js"
```

Até a import map do R11, o código do app importa esse caminho, com a versão. A versão no nome deixa duas
versões da mesma dependência conviverem. Quando isso acontece, a saída avisa, porque significa duas cópias
da biblioteca na página (`lit-html loads twice: 3.2.0 and 3.3.0`).

O SHA-384 é o da cópia local, nunca o da URL. O próprio jsdelivr diz que o build `+esm` pode mudar, então a
referência é o arquivo no repositório, e os arquivos de build ESM precisam ir para o Git.

### 3. `add --file`: um arquivo do pacote, byte a byte

Para o que já vem pronto no pacote: CSS, um ESM sem dependências, ou o Turbo e o Stimulus. O CLI baixa
`https://cdn.jsdelivr.net/npm/flatpickr@4.6.13/dist/flatpickr.min.css` sem mexer em nada e grava em
`web/vendor/flatpickr@4.6.13/dist/flatpickr.min.css`.

Num `.js`, o CLI procura `import` de nome solto (`from "x"`) ou de caminho relativo (`from "./x.js"`). Se
achar, avisa que o arquivo não vai carregar sozinho e sugere o build ESM.

### 4. `add` de um pacote que já está no lock: o upgrade

O CLI acha a entrada pelo pacote da URL `source` e usa o mesmo tipo de antes: build ESM ou arquivo do pacote,
com o mesmo caminho dentro do pacote.

- **Arquivo de nome fixo (o Turbo e o Stimulus):**
  - `rwfw vendor add @hotwired/turbo@8.0.20` baixa `@8.0.20/dist/turbo.es2017-esm.js` e grava por cima de
    `vendor/turbo.min.js`, porque o `boot.js` e os controllers importam esse nome;
  - a entrada `[turbo]` muda `version`, `source` e `integrity`;
  - o `integrity` antigo é trocado pelo novo nos templates.
- **Arquivo com versão no nome (build ESM ou `--file` novo):**
  - os arquivos novos entram com o nome da versão nova;
  - os da versão velha saem, menos os que outro pacote ainda usa;
  - o caminho velho (`/vendor/chart.js@4.4.9.js`) e o `integrity` velho são trocados pelos novos nos
    templates e no JS de `web/assets`.
- A troca é de texto exato e só nas pastas do app: `web/templates` e `web/assets` da pasta `web`, e
  as mesmas pastas em `crates/modules/*/web`. A saída lista os arquivos mudados, para revisar no `git diff`.

O mesmo pacote na mesma versão não muda nada (`chart.js 4.4.9 is already vendored`).

### 5. `remove`

`rwfw vendor remove chart.js` tira as entradas que o app pediu desse pacote. Depois tira as dependências que
nenhum outro pacote usa, e apaga os arquivos. Se algum template ou JS ainda cita um arquivo apagado, a saída
mostra onde.

### 6. `verify`

Sem rede. Falha (código de saída 1) quando:

- uma entrada do lock está incompleta, tem `source` fora de `https://cdn.jsdelivr.net/npm/` ou um `file`
  fora de `vendor/`;
- o arquivo não existe, ou o SHA-384 dele não bate com o `integrity`;
- um `requires` cita uma entrada que não existe;
- um `<link>` ou `<script>` dos templates aponta para `/vendor/<arquivo>` com `integrity`, e o valor não é o
  do lock, ou o arquivo não está no lock.

```text
vendor check failed: 2 problems to fix
  web/vendor/turbo.min.js
      its sha384 is sha384-AAAA…, vendor.lock says sha384-NI8C…
  web/templates/layouts/base.html.j2:71  /vendor/stimulus.min.js
      integrity sha384-old…, vendor.lock says sha384-Z9IS…
```

Um arquivo em `web/vendor` que não está no lock sai como nota e não falha a checagem. É o caso do build WASM
do Coffrebox.

`--remote` baixa de novo cada entrada de arquivo do pacote e compara com o lock. Isso confere que o
repositório tem o que o `source` diz. As entradas de build ESM são puladas com uma nota: o jsdelivr monta
esses arquivos na hora, e a cópia do repositório é a referência.

### 7. O `vendor.lock`

Continua TOML, com os mesmos quatro campos. Entram dois campos opcionais:

- `requires`: as entradas que o arquivo importa;
- `dependency = true`: a entrada veio por outra, e não foi pedida pelo app.

```toml
# Vendored frontend files — pinned, with the SHA-384 of the copy in this repository (no npm).
# Managed by `rwfw vendor add` and `rwfw vendor remove`; check it in CI with `rwfw vendor verify`.

[turbo]
version = "8.0.13"
file = "vendor/turbo.min.js"
source = "https://cdn.jsdelivr.net/npm/@hotwired/turbo@8.0.13/dist/turbo.es2017-esm.js"
integrity = "sha384-NI8CHsRkv24yLcjakziHOUy0OgIw7LgwYbPOqGKuor2vpEPx5JrJOBoVjXzDrubd"

["chart.js"]
version = "4.4.9"
file = "vendor/chart.js@4.4.9.js"
source = "https://cdn.jsdelivr.net/npm/chart.js@4.4.9/+esm"
integrity = "sha384-…"
requires = ["@kurkle/color@0.3.4"]

["@kurkle/color@0.3.4"]
version = "0.3.4"
file = "vendor/@kurkle/color@0.3.4.js"
source = "https://cdn.jsdelivr.net/npm/@kurkle/color@0.3.4/+esm"
integrity = "sha384-…"
dependency = true
```

As chaves das entradas:

- pacote pedido por build ESM: o nome do pacote;
- dependência: `<pacote>@<versão>`, mais o subcaminho quando há;
- `--file`: `<pacote>/<caminho>`;
- as entradas que já existem (`turbo`, `stimulus`) não mudam.

O CLI reescreve o arquivo inteiro numa ordem fixa: primeiro as entradas pedidas, depois as dependências. As
entradas antigas saem iguais. Muda só o cabeçalho, que deixa de citar `rwfw add component`.

### 8. Rede

- Só HTTPS, e só `cdn.jsdelivr.net` (arquivos) e `data.jsdelivr.com` (versões). Um redirecionamento para
  outro host é erro.
- Limites: 10 MB por arquivo, 100 arquivos por `add`, 30 s por pedido.
- O `User-Agent` é `rwfw-cli/<versão>`, sem nada do app.
- O nome do pacote, a versão e o subcaminho são conferidos antes de virar caminho de arquivo:
  - sem `..`;
  - nome no formato do npm;
  - versão com dígitos, letras, `.`, `+` e `-`.

### 9. Onde o código mora

- **`crates/rwfw-cli/src/commands/vendor/`:**
  - `mod.rs`: os três comandos;
  - `lock.rs`: ler e escrever o lock;
  - `jsdelivr.rs`: resolver a versão, baixar e montar o grafo;
  - `refs.rs`: achar e trocar referências nos templates e no JS;
  - `verify.rs`.
- **Dependências do `rwfw-cli`:** `reqwest` (rustls, já na árvore), `toml`, e `sha2` e `base64`, que saem
  de dev-dependency.
- **Variáveis só para os testes:** `RWFW_VENDOR_CDN` e `RWFW_VENDOR_API` apontam o CLI para um servidor
  local. Não entram no guia.

### 10. Guia, skill, CI e app gerado

- **`docs/FRONTEND.md`, "Assets & the shell":** uma parte "Third-party JavaScript" com os três comandos, o
  caminho com versão para importar, por que o build ESM e por que a cópia local é a referência.
- **Skill `rwfw-frontend` e `agent-files/block.md`:** JS de terceiros entra por `rwfw vendor add`, nunca por
  `curl` ou CDN no HTML; `rwfw vendor verify` antes do commit.
- **`vendor.lock` do `rwfw-app` e do `rwfw new app`:** o cabeçalho novo.
- **CI do rwfw (`smoke-template.yml`):** roda `rwfw vendor verify --web crates/rwfw-app/web`.
- **`scripts/smoke-template.sh`:** roda `rwfw vendor verify` no app gerado.

## Alternativas descartadas

- **Só o arquivo do pacote, sem build ESM.** É o que o Turbo usa e é estável byte a byte, mas a maioria das
  bibliotecas importa as dependências pelo nome, e o navegador não resolve nome sem import map. Fica como
  `--file`, para o que já vem pronto.
- **Deixar os imports `/npm/…` como estão e resolver pela import map.** Depende do R11, que vem depois, e a
  página quebraria até lá. Reescrever para o caminho local funciona sem a import map e não atrapalha o R11.
- **Nome sem versão (`vendor/chart.js.js`, como o importmap-rails).** Duas versões da mesma dependência
  disputariam o mesmo arquivo, e trocar de versão sobrescreveria um arquivo que outro pacote ainda usa. Com
  a versão no nome, cada URL tem um conteúdo só, o que também deixa o R11 cachear o `/vendor` como imutável.
- **Unificar dependências sozinho, apontando todo `chart.js@x` para a versão pedida.** Muda o que a
  biblioteca usava quando foi montada. A saída avisa quando há duas versões, e o app decide.
- **Baixar o tarball do npm e empacotar localmente.** Exige um bundler (esbuild) ou um parser de JS no CLI,
  contra o princípio de não ter build de front.
- **Baixar no build a partir do lock, como o api-broker.** O build `+esm` não volta igual depois de um
  rebuild do jsdelivr, então esses arquivos precisam estar no Git. Para os arquivos do pacote funcionaria;
  fica em "Fora do R10".
- **O manifesto curado de componentes (`rwfw add component cally`)** que o cabeçalho do lock prometia. Um
  catálogo mantido pelo rwfw é trabalho contínuo, e o `add` de qualquer pacote cobre o caso.

## Fora do R10

- Import map, `import "chart.js"` e cache imutável do `/vendor`: R11.
- `rwfw vendor fetch`, que baixaria no build os arquivos do lock com cache offline, como o script do
  api-broker. Volta quando um segundo app pedir.
- Baixar fontes e imagens citadas por `url()` no CSS de uma biblioteca.
- Gerar um controller Stimulus de ponte para a biblioteca.
- Outros CDNs.
- O `vendor.lock` da extensão do Coffrebox.

## Release

Não quebra API, e o lock antigo continua válido.

`CHANGELOG.md`:

- **Added:**
  - `rwfw vendor add`, `rwfw vendor remove` e `rwfw vendor verify`;
  - os campos `requires` e `dependency` no `vendor.lock`.
- **Changed:** o cabeçalho do `vendor.lock` gerado.

`UPGRADING.md`, opcional:

- `rwfw vendor verify` no CI;
- subir o Turbo e o Stimulus com `rwfw vendor add`, que também troca o `integrity` no layout;
- o api-broker pode manter o script, porque o lock continua TOML com os mesmos campos.

O aviso aos apps sai junto com o da release.

## Testes

- **Unidade (`rwfw-cli`, vendor):**
  - ler e escrever o lock: o do `rwfw-app` sai igual, menos o cabeçalho; as chaves com `.`, `@` e `/` saem
    entre aspas;
  - conferir nome, versão e subcaminho: recusa `..`, URL e nome fora do formato do npm;
  - mapear URL do jsdelivr para caminho local, com escopo, subcaminho e `.js`;
  - reescrever imports com aspas duplas e simples, `import()` dinâmico, `export … from`, e tirar o
    `sourceMappingURL`;
  - as dependências que ficam e as que saem no upgrade e no `remove`;
  - o aviso de duas versões;
  - achar `integrity` em `<link>` e `<script>`, com `?v=` e com a tag em várias linhas, e trocar as
    referências.
- **Integração (`rwfw-cli`), com um servidor local que imita o jsdelivr:**
  - `add` de um pacote com dependência transitiva e subcaminho: os arquivos, o lock e a saída;
  - `add` repetido não muda nada;
  - upgrade ESM tira os arquivos velhos e troca as referências;
  - upgrade do Turbo grava por cima de `vendor/turbo.min.js` e troca o `integrity` no layout;
  - `remove` tira as dependências órfãs e avisa das referências que ficaram;
  - falha no meio (404, redirecionamento para outro host, arquivo grande demais) não escreve nada;
  - `verify` passa, e falha com arquivo editado, `integrity` velho no template e `requires` quebrado;
  - `verify --remote` confere o arquivo do pacote e pula o build ESM.
- **Rede de verdade, opcional (`RWFW_VENDOR_NETWORK=1`):**
  - `add chart.js@4.4.7` e `add lit@3.2.1` numa pasta temporária, seguidos de `verify`;
  - `verify --remote` no lock do `rwfw-app`: o Turbo e o Stimulus batem com o `source`.
- **No navegador, no gate:**
  - no app gerado, `rwfw vendor add chart.js` e `rwfw vendor add lit`, com um controller que importa os
    dois;
  - a página carrega sob a CSP estrita, sem erro no console;
  - o resultado fica em "Achados".
- **Geradores e CI:**
  - o `vendor.lock` do app novo tem o cabeçalho novo, e o `rwfw vendor verify` passa no smoke;
  - o CI roda o `verify` no `rwfw-app`.

## Pronto quando

- As partes 1 a 10 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R10 está ✅ no roadmap.

## Achados na implementação

1. **Duas cópias de uma dependência são a regra no Lit, e o app não tem como evitar.** O jsdelivr resolve as
   faixas de dependência de cada build na hora em que monta aquele build. Pacotes montados em datas diferentes
   importam versões diferentes da mesma dependência:
   - `lit@3.2.1` traz o `lit-html` 3.2.0 e 3.3.3;
   - o `lit@3.3.3`, o mais novo, traz o `lit-html` 3.3.1 e 3.3.2, e o `@lit/reactive-element` 2.1.1 e 2.1.2.

   O aviso dizia para fixar a versão que os outros importam. Isso não muda nada, porque o import está dentro
   do build do jsdelivr. O texto agora diz a causa: `lit-html loads twice, 3.3.1 and 3.3.2: jsDelivr built
   the packages that import it against different versions, so the page downloads both`. No navegador o Lit
   funciona com as duas cópias. O guia explica o caso e avisa que uma biblioteca com estado no módulo pode
   quebrar. ~~A import map do R11 resolve isso: ela pode apontar a URL de uma versão para a outra, e o
   navegador carrega uma só.~~ Corrigido na spec do R11: o mapa consegue apontar uma versão para a outra,
   mas só é seguro quando a faixa de versão de quem importa aceita a escolhida, e o mapa não sabe as
   faixas. Ficou para o [R11a](r11a-vendor-dedupe.md), que lê o `package.json` de quem importa.
2. **`add` e `remove` lidam com um pacote que já é dependência.**
   - `rwfw vendor add @kurkle/color` quando o `chart.js` já trouxe a mesma versão não baixa nada. A entrada
     deixa de ser `dependency` e passa a ser pedida pelo app, e a saída diz `(it was already here, imported
     by another package)`.
   - `rwfw vendor remove chart.js` quando outro pacote importa o `chart.js` mantém o arquivo como dependência
     e diz `Kept chart.js (imported by …)`.
   - `remove` de algo que só existe como dependência falha com `X is not vendored on its own: Y imports
     it`.
3. **A saída do `add` mudou um pouco em relação à spec.** O upgrade mostra as duas versões
   (`chart.js 4.4.7 → 4.4.9 → crates/app/web/vendor/chart.js@4.4.9.js`), e os arquivos de templates e
   assets trocados saem como `Updated <arquivo>`. No fim vem `Import it from "/vendor/chart.js@4.4.7.js".`,
   ou `Link it as "…"` para um arquivo que não é JS. A spec mostrava um `import { Chart } from …` inteiro, e
   o CLI não sabe o que o pacote exporta.
4. **Rede.** Um redirecionamento só é seguido no mesmo host. Com base `https`, o cliente recusa `http`. Os
   testes trocam a origem com `RWFW_VENDOR_CDN` e `RWFW_VENDOR_API`, e o `source` gravado no lock é sempre a
   URL do `https://cdn.jsdelivr.net`.
5. **Reescrita do lock.** Campos que o rwfw não conhece são mantidos na entrada. Comentários além do
   cabeçalho se perdem na primeira reescrita, e o `UPGRADING.md` avisa.
6. **Visto no R11a.** O upgrade de uma dependência que outro pacote importa apagava o arquivo que ele
   importava, ao contrário do que a parte 4 desta spec pedia, e o `verify` não via. O R11a corrige os
   dois, antes de o R10 sair numa alpha.

Verificado também:

- **No navegador.** No app gerado, com `chart.js@4.4.7` e `lit@3.2.1` vendorizados, um módulo de
  `web/assets` importa os dois pelo caminho com versão e roda sob a CSP estrita (`script-src 'self'`):
  - o Chart.js desenha o gráfico;
  - o `<hello-lit>` renderiza `lit ok` na shadow root, mesmo com o `lit-html` em duas versões;
  - o console só mostra a linha que o próprio script escreve. A captura do console funciona, então a
    ausência de erro vale.
- **Contra o jsdelivr de verdade** (`RWFW_VENDOR_NETWORK=1`):
  - `add chart.js@4.4.7` e `add lit@3.2.1` seguidos de `verify`;
  - `verify --remote` no lock do `rwfw-app`: o Turbo e o Stimulus batem com o `source`.
- **Upgrade numa pasta de app.**
  - `chart.js` 4.4.7 → 4.4.9 trocou o import em `web/assets`, apagou o arquivo velho e manteve o
    `@kurkle/color`, que não mudou.
  - O `remove` seguinte avisou do import que ficou citando o arquivo apagado.
- **O `vendor.lock` do `rwfw-app`** passa no `verify` (2 arquivos) e sai igual na reescrita, menos o
  cabeçalho.
