# R11a — Uma cópia só de cada módulo vendorizado

Status: ✅ pronto em 08/12/2026 na branch `feat/r11a-vendor-dedupe`; saiu na 0.1.0-alpha.10 (08/12/2026), com o
R10 e o R11. Spec aprovada em 07/12/2026. A implementação seguiu a spec, com os ajustes que estão em "Achados
na implementação".

Item R11a do [ROADMAP](../ROADMAP.md), onda 1, depois do R11. Ele nasceu do achado 1 do R10: pacotes que o
jsdelivr montou em datas diferentes importam versões diferentes da mesma dependência, e o `rwfw vendor add`
vendoriza todas. O R11 mostrou que a import map não resolve isso sozinha. Apontar uma versão para a outra só
é seguro quando a faixa de quem importa aceita a escolhida, e as faixas estão no `package.json` de cada
pacote.

## O que acontece hoje

Lido no código do `rwfw vendor` e medido no jsdelivr e com o CLI da main (`c177987`) em 07/12/2026.

1. **O Lit vem em sete arquivos, e dois deles são cópias.**

   | Arquivo | Importa |
   |---|---|
   | `lit@3.3.3` | `@lit/reactive-element@2.1.2`, `lit-html@3.3.2`, `lit-html@3.3.2/is-server.js`, `lit-element@4.2.2/lit-element.js` |
   | `lit-element@4.2.2/lit-element.js` | `@lit/reactive-element@2.1.1`, `lit-html@3.3.1` |

   O `package.json` do `lit-element@4.2.2` pede `lit-html ^3.3.0` e `@lit/reactive-element ^2.1.0`, e as
   duas versões novas cabem nessas faixas. A página baixa e roda uma cópia a mais de cada uma (15 KB), e
   `window.litHtmlVersions` fica com `["3.3.2", "3.3.1"]`.
2. **Um componente Stimulus do npm traz um segundo Stimulus.**
   - O app tem `vendor/stimulus.min.js`, que é o `dist/stimulus.js` do `@hotwired/stimulus@3.2.2`.
   - O build do `@stimulus-components/clipboard@5.0.0` importa `/npm/@hotwired/stimulus@3.2.2/+esm`, e o
     `rwfw vendor add` grava esse build como `vendor/@hotwired/stimulus@3.2.2.js`.
   - O cabeçalho dele diz `Original file: /npm/@hotwired/stimulus@3.2.2/dist/stimulus.js`. É o mesmo
     arquivo da mesma versão, só que minificado, e a página carrega as duas cópias (46 KB a mais).
   - O controller do pacote estende o `Controller` da segunda cópia, e o app registra esse controller na
     `Application` da primeira.
   - O `stimulus-use` faz o mesmo. Os dois declaram o Stimulus em `peerDependencies` (`^3.0.0` e `>= 3`).
3. **Subir uma dependência que outro pacote importa quebra a página, e o `verify` não vê.** O roteiro:

   ```bash
   rwfw vendor add chart.js@4.4.0          # traz @kurkle/color 0.3.2 como dependência
   rwfw vendor add @kurkle/color@0.3.2     # o app passa a pedir a mesma cópia
   rwfw vendor add @kurkle/color@0.3.4     # upgrade
   ```

   - O upgrade grava `@kurkle/color@0.3.4.js` e apaga o `@0.3.2.js`.
   - O `chart.js@4.4.0.js` continua importando `/vendor/@kurkle/color@0.3.2.js`.
   - O `requires` do `chart.js` cita a chave `@kurkle/color`, que agora é a 0.3.4. Por isso o
     `rwfw vendor verify` passa (`2 files checked`) com o import quebrado.
   - Isso é um bug do R10 (`add.rs`): o upgrade só troca referências nos templates e em `web/assets`, nunca
     dentro de `web/vendor`.
4. **O aviso do R10 diz a causa, mas não o que fazer.** A mensagem
   `lit-html loads twice, 3.3.1 and 3.3.2: jsDelivr built the packages that import it against different
   versions` não deixa o app fazer nada. A única saída é editar o arquivo vendorizado à mão.
5. **As faixas estão no jsdelivr.** `cdn.jsdelivr.net/npm/<pacote>@<versão>/package.json` devolve o arquivo
   do npm byte a byte, do mesmo host de onde o CLI já baixa. O `semver` (1.0.28) já está no `Cargo.lock`,
   mas a gramática dele é a do Cargo. Para ele, `1.2` quer dizer `^1.2`; no npm quer dizer `1.2.x`.

## Quem usa

- **Qualquer app rwfw que vendorize um componente Stimulus do npm**, como os `@stimulus-components/*` e o
  `stimulus-use`. Hoje cada um traz o seu Stimulus.
- **Quem vendoriza Lit, ou qualquer família de pacotes que o jsdelivr montou em datas diferentes.**
- **Quem sobe uma dependência** que outro pacote vendorizado importa (o bug do item 3).
- O R10 e o R11 ainda não saíram numa alpha. Nenhum app tem um `vendor.lock` com essas cópias, então não há
  migração.

## O que muda

### 1. Depois de todo `add`, uma cópia de cada módulo

Antes de gravar qualquer coisa, o `add` olha todos os imports entre arquivos vendorizados: os do pacote que
acabou de baixar e os que já estavam no lock. Para cada import de um pacote P feito por um arquivo do pacote
Q, na versão v:

1. O CLI lê a faixa que o `package.json` de `Q@v` declara para P em `dependencies`, `peerDependencies` e
   `optionalDependencies`. Quando P aparece em mais de um lugar, todas as faixas valem.
2. O import passa a apontar para a cópia **mais nova** do mesmo módulo que a faixa aceita, entre as que
   estão no lock ou acabaram de chegar.
3. O texto do arquivo de Q muda só nesse import (`"/vendor/lit-html@3.3.1.js"` vira
   `"/vendor/lit-html@3.3.2.js"`). O `requires` e o `integrity` dele também mudam no lock.
4. As cópias que ninguém mais importa nem chegam a ser gravadas. As que já estavam saem, como no `remove`.

"Mesmo módulo" quer dizer um destes dois:

- o build ESM de P no mesmo subcaminho: `lit-html@3.3.1/+esm` e `lit-html@3.3.2/+esm`;
- um arquivo de P pedido com `--file` cujo caminho é o arquivo original do build. É o caso do
  `stimulus.min.js`: a entrada `[stimulus]` vem de `@hotwired/stimulus@3.2.2/dist/stimulus.js`, e o build
  que o clipboard importa diz `Original file: …/dist/stimulus.js`. O arquivo também não pode importar nada
  por nome ou por caminho relativo; um arquivo assim já não carregaria sozinho (o aviso do `--file`).

Regras que mantêm isso seguro:

- **Só sobe.** O import vai para uma versão maior que a que o jsdelivr usou, ou para a mesma versão em
  outro arquivo, como no caso do Stimulus. Nunca desce.
- **Faixa desconhecida, nada muda.** O import fica onde está quando:
  - o `package.json` não cita P;
  - a faixa é um endereço git, um `npm:`, um `workspace:`, uma tag;
  - a faixa tem qualquer forma que o CLI não lê.

  Ler errado uma faixa só pode deixar uma cópia a mais, como hoje. Nunca troca uma versão que a faixa
  recusa.
- **A rede só é usada quando há escolha.** O CLI só baixa o `package.json` de quem importa um módulo que tem
  mais de uma cópia. Ele usa o mesmo host, os mesmos limites e falha da mesma forma: nada é gravado.
- **Um arquivo que não bate com o lock não é reescrito.** Os imports dele ficam como estão, e a saída manda
  rodar `rwfw vendor verify`.

Por que isso é seguro: é o que o npm faz no `node_modules`. Ele instala uma cópia que atende a todas as
faixas e só repete o pacote quando as faixas não se cruzam. Um app que instala o Lit pelo npm e empacota
já roda o `lit-element@4.2.2` com o `lit-html` mais novo da faixa.

A faixa segue a gramática do npm:

- `1.2.3`, `=1.2.3` e `v1.2.3`;
- `^`, `~`, `>`, `>=`, `<`, `<=`, com ou sem espaço depois do operador (`>= 3`);
- versões parciais e curingas: `1`, `1.2`, `1.x`, `1.2.*`, `*` e a faixa vazia;
- faixas com hífen (`1.2 - 2.3.4`), comparadores separados por espaço (interseção) e `||` (união);
- pré-releases como no npm: só entram quando algum comparador cita a mesma versão base com pré-release.

O CLI lê a faixa por conta própria e usa o `semver::Version` (já na árvore) só para comparar versões.

### 2. Upgrade de uma cópia que outro pacote importa

Por exemplo, `rwfw vendor add @kurkle/color@0.3.4` quando o `chart.js` importa a cópia 0.3.2:

- Quem importa a cópia e aceita a versão nova pela faixa passa a importar a nova. O arquivo dele é
  reescrito, como no item 1.
- Quem não aceita fica com a versão velha:
  - Num arquivo com a versão no nome, a cópia velha continua lá como dependência (`@kurkle/color@0.3.2`).
  - Num arquivo de nome fixo (`turbo.min.js`, `stimulus.min.js`), a versão nova grava por cima da velha, que
    não tem como ficar. O `add` falha sem gravar nada e diz quem importa e com que faixa:

    ```text
    @stimulus-components/clipboard 5.0.0 imports vendor/stimulus.min.js and asks for
    @hotwired/stimulus ^3.0.0, which 4.0.0 is outside of; nothing was changed
    ```

Isso corrige o bug do item 3 de "O que acontece hoje".

### 3. Saída

O `add` do Lit numa pasta vazia:

```text
lit 3.3.3 → crates/app/web/vendor/lit@3.3.3.js
  @lit/reactive-element 2.1.2 → crates/app/web/vendor/@lit/reactive-element@2.1.2.js
  lit-element 4.2.2 → crates/app/web/vendor/lit-element@4.2.2/lit-element.js
  lit-html 3.3.2 → crates/app/web/vendor/lit-html@3.3.2.js
  lit-html 3.3.2 → crates/app/web/vendor/lit-html@3.3.2/is-server.js
One copy of each module:
  lit-element 4.2.2 imports @lit/reactive-element 2.1.2, not 2.1.1 (it asks for ^2.1.0)
  lit-element 4.2.2 imports lit-html 3.3.2, not 3.3.1 (it asks for ^3.3.0)
```

O do clipboard num app rwfw:

```text
@stimulus-components/clipboard 5.0.0 → crates/app/web/vendor/@stimulus-components/clipboard@5.0.0.js
One copy of each module:
  @stimulus-components/clipboard 5.0.0 imports @hotwired/stimulus 3.2.2 from vendor/stimulus.min.js
  (it asks for ^3.0.0)
```

As cópias descartadas não aparecem na lista de arquivos, porque não foram gravadas.

Quando duas cópias continuam, o aviso diz por quê:

- `lit-html loads twice, 2.8.0 and 3.3.2: lit-element 3.3.3 asks for ^2.8.0`;
- `x loads twice, 1.0.0 and 1.1.0: y 2.0.0 does not say which versions of x it accepts`;
- `lit-html loads twice, 3.3.1 and 3.3.2: the app asked for 3.3.1; run rwfw vendor add lit-html to follow
  the others`.

### 4. `verify`

Uma checagem nova, sem rede. Cada import `"/vendor/…"` dentro de um arquivo vendorizado precisa citar um
`file` do lock. Se não cita, o `verify` falha:

```text
  web/vendor/chart.js@4.4.0.js
      imports /vendor/@kurkle/color@0.3.2.js, which is not in vendor.lock
```

Ela pega o bug do item 3 e qualquer edição à mão que deixe um import apontando para um arquivo apagado.

### 5. O `vendor.lock`

O formato não muda. O `requires` de quem importa acompanha a troca. O `source` continua sendo a URL do
jsdelivr. A cópia local já diferia dela nos imports desde o R10, porque cada import vira o caminho em
`/vendor`, e agora também pode diferir na versão. A cópia local continua sendo a referência, como no R10.

### 6. Guia, skill e CHANGELOG

- **`docs/FRONTEND.md`, "Third-party JavaScript":**
  - troca o parágrafo das duas cópias por "uma cópia de cada módulo";
  - explica a faixa do `package.json`, o caso do Stimulus e o upgrade de nome fixo que falha;
  - o aviso de duas cópias passa a ser exceção, com a causa.
- **Skill `rwfw-frontend`:** uma linha. Um componente Stimulus do npm usa o Stimulus do app, então não é
  preciso fazer nada.
- **`CHANGELOG.md`, Unreleased:**
  - Changed: o `add` deixa uma cópia de cada módulo;
  - Fixed: o upgrade de uma dependência que outro pacote importa;
  - o `verify` confere os imports dentro de `web/vendor`.

  Não entra no `UPGRADING.md`, porque o R10 ainda não saiu.

## Alternativas descartadas

- **Usar `scopes` na import map do R11 em vez de reescrever o arquivo.**
  - A decisão ficaria escondida no mapa, longe do arquivo que importa.
  - Só funcionaria com `importmap()` no layout.
  - O R10 já reescreve cada import para o caminho local, e reescrever a versão no mesmo lugar é coerente com
    isso.
- **Baixar a versão mais nova que atende a todas as faixas, como o `npm install`.**
  - Traria versões que nenhum build importa e que o app não pediu, mais arquivos e mais imports para
    seguir.
  - Escolher entre as cópias que já estão deixa o `add` previsível.
  - Para seguir uma versão mais nova, o app pede o pacote (`rwfw vendor add lit-html`), e os outros vão
    atrás pela faixa.
- **Unificar pela versão mais nova sem olhar a faixa.** O R10 já recusou isso. Um pacote que pede `^2` não
  pode receber a 3.
- **Um comando `rwfw vendor dedupe` à parte.** O `add` sempre deixa o lock sem cópias evitáveis, e nenhum
  app tem lock do R10, então não sobraria nada para o comando fazer.
- **Uma opção para desligar.** O npm faz a mesma coisa sem perguntar. Volta se um pacote quebrar a promessa
  da própria faixa.
- **Usar o `semver` direto, com a gramática do Cargo.** `1.2` e `1.2.3` querem dizer coisas diferentes no
  Cargo e no npm, e as duas leituras alargariam a faixa. O CLI lê a gramática do npm.
- **Outro CDN com `?deps=`, como o esm.sh.** O rwfw fica no jsdelivr (R10).

## Fora do R11a

- Baixar uma versão que nenhum build importa para fechar uma faixa que não cruza.
- Reescrever um arquivo pedido com `--file` que importa pelo nome. Ele continua precisando do build ESM.
- Comparar as faixas no `verify`. Ele confere que o import existe no lock, não que a versão cabe na faixa.

## Release

Não quebra API e não muda o formato do lock. Sai na mesma alpha do R10 e do R11. Os avisos aos apps já
previstos para o R10 ganham uma linha: um componente Stimulus do npm usa o Stimulus do app.

## Testes

- **Unidade (`rwfw-cli`, vendor):**
  - a faixa do npm:
    - `^`, `~` e `^0.x`;
    - `>=` com espaço;
    - `x`, `*` e parciais (`1.2` é `1.2.x`, não `^1.2`);
    - hífen e `||`;
    - pré-release dentro e fora;
    - o que não é faixa (git, `npm:`, `workspace:`, tag) fica desconhecido;
  - o plano de troca:
    - o grafo do Lit de hoje vira cinco arquivos;
    - duas faixas que não se cruzam ficam com duas cópias;
    - três versões viram duas quando só parte das faixas aceita a mais nova;
    - nunca desce de versão;
    - a faixa desconhecida não mexe;
    - o arquivo pedido com `--file` só entra quando o caminho é o arquivo original do build e ele não
      importa nada;
  - reescrever o import no texto: aspas simples e duplas, `export … from` e `import()`;
  - o aviso de duas cópias com cada causa.
- **Integração (`rwfw-cli`), com o servidor local que imita o jsdelivr, agora servindo `package.json`:**
  - um grafo com uma dependência em duas versões grava só a mais nova, e o arquivo de quem importava a
    velha cita a nova;
  - um pacote que importa o build ESM do Stimulus passa a importar `vendor/stimulus.min.js`;
  - um `add` que traz uma versão nova reescreve os arquivos que já estavam no lock e apaga a cópia velha;
  - o roteiro do item 3: o upgrade reescreve quem aceita, e mantém a cópia velha para quem não aceita;
  - o upgrade de um arquivo de nome fixo fora da faixa de quem importa falha sem gravar nada;
  - o `package.json` que não responde faz o `add` falhar sem gravar nada;
  - um arquivo que não bate com o lock não é reescrito;
  - o `verify` falha com um import para um arquivo que não está no lock.
- **Rede de verdade, opcional (`RWFW_VENDOR_NETWORK=1`):**
  - `add lit@3.3.3` grava cinco arquivos, e o `verify` passa;
  - `add @stimulus-components/clipboard` numa cópia da pasta `web` do `rwfw-app` não grava Stimulus.
- **No navegador, no gate:**
  - no app gerado, `rwfw vendor add lit` e `rwfw vendor add @stimulus-components/clipboard`, com uma página
    que usa os dois sob a CSP estrita;
  - o `<hello-lit>` renderiza;
  - o clipboard copia;
  - só um Stimulus carrega;
  - `window.litHtmlVersions` e `window.reactiveElementVersions` têm uma versão cada;
  - o console fica sem erro.

## Pronto quando

- As partes 1 a 6 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R11a está ✅ no roadmap.

## Achados na implementação

1. **O plano já resolve o caso de o app pedir a versão que outro pacote importa.** Na mesma versão, a cópia
   que o app pediu fica acima da dependência, e quem importa a dependência vai para ela. Mas isso exige o
   `package.json` de quem importa. Por isso o `add` primeiro junta numa entrada só a dependência e a
   entrada pedida que têm o mesmo `source`, sem olhar faixa: é o mesmo arquivo. Um teste cobre o caso de
   quem importa não ter `package.json`.
2. **O motivo das cópias que ficam vem de um segundo plano, feito depois das trocas.** Uma troca que não
   chega à cópia mais nova também se explica. Por exemplo, `a` pede `^1.0.0`, sobe de 1.0.0 para 1.1.0 e
   não vai para a 2.0.0; o aviso diz `a 1.0.0 asks for ^1.0.0`.
3. **O aviso para o app que pediu a versão velha cita a versão.** A spec sugeria
   `run rwfw vendor add lit-html to follow the others`. O texto ficou
   ``the app asked for 4.4.9; `rwfw vendor add chart.js@4.5.0` moves it``, porque a última versão do npm pode
   passar da que os outros importam. Seguir o comando deixa uma entrada só, e há teste disso.
4. **A lista de arquivos do `add` só mostra o que fica.** As cópias descartadas foram baixadas para ler os
   imports e o cabeçalho, mas não aparecem nem são gravadas.
5. **A checagem nova do `verify` olha só os builds ESM.** Um arquivo pedido com `--file` vem byte a byte
   do pacote e pode ter `/vendor/` num texto qualquer, então ele fica de fora.
6. **CHANGELOG.** As três linhas entraram em Added, junto do R10. O R10 ainda não saiu, então o bug do
   upgrade nunca chegou a uma alpha, e não cabe em Fixed.

Verificado também:

- **No navegador.** Um app gerado com `--rwfw-path` vendorizou `lit@3.3.3` e
  `@stimulus-components/clipboard` contra o jsdelivr de verdade. O resultado foi 8 arquivos no lock: Turbo,
  Stimulus, cinco do Lit e o clipboard. Uma página do blog importa os dois pelo nome, sob a CSP estrita.
  - No Chromium 156 e no Firefox 159:
    - o `<hello-lit>` renderiza;
    - `litHtmlVersions` é `["3.3.2"]` e `reactiveElementVersions` é `["2.1.2"]`;
    - `Clipboard.prototype instanceof Controller` é `true` para o `Controller` de `/vendor/stimulus.min.js`;
    - o clique copia o texto e troca o botão para `Copied!`;
    - só `/vendor/stimulus.min.js` aparece entre os recursos com `stimulus` no nome, além do próprio
      clipboard.
  - O console do Chromium fica vazio. A captura funciona: uma linha de `console.log` posta para o teste
    apareceu.
  - Com as cópias que o R10 deixaria, montadas à mão com o lock atualizado, a mesma página dá
    `["3.3.2", "3.3.1"]` e `["2.1.2", "2.1.1"]`.
  - Com o arquivo do `lit-element` mudado sem atualizar o lock, o navegador o recusa pela `integrity` da
    import map.
- **Contra o jsdelivr de verdade** (`RWFW_VENDOR_NETWORK=1`):
  - `add lit@3.3.3` fica com uma versão de `lit-html` e uma de `@lit/reactive-element`;
  - `add @stimulus-components/clipboard@5.0.0` numa cópia da pasta `web` do `rwfw-app` não grava Stimulus;
  - o `verify` passa nos dois.
- **Cada regra tem um teste que falha sem ela.** Foram conferidas, desligando uma de cada vez:
  - a faixa;
  - a cópia velha que fica para quem importa;
  - a checagem do upgrade com nome fixo;
  - o arquivo pedido com `--file` no lugar do build;
  - a junção pelo `source`;
  - a checagem nova do `verify`.
