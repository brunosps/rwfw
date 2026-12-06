# R02 — Base para agentes: instruções, skills e a doc da versão pinada

Status: ✅ pronto em 06/12/2026; publicado na 0.1.0-alpha.9 (tag `v0.1.0-alpha.9` e crates.io) no mesmo dia.
A release levou junto a remoção da casca `rwfw_core::inertia` do R01.

Item R02 do [ROADMAP](../ROADMAP.md), onda 0. Decidido na rodada 7: o app gerado traz `AGENTS.md`,
`CLAUDE.md` e skills, e o CLI serve a doc da versão pinada no `Cargo.lock`, para o agente não ler doc de
outra versão.

## Por quê

O rwfw está em alpha e quebra entre versões: a alpha.8 trocou `Inertia::redirect*` por `Redirect::to(..)
.with_*(..)` e o formato de `auth_sessions.token`. Um agente que trabalha num app rwfw hoje:

1. **Não sabe que o app é rwfw nem quais são as regras da casa.** O app gerado não tem `AGENTS.md` nem
   `CLAUDE.md`. O agente descobre lendo código e tropeça no que não está à vista: sem npm, CSP sem
   `unsafe-inline`, migration aplicada que não se edita, sessão só pelo `rwfw_core::auth`.
2. **Lê a doc errada.** A doc vive na `main` do GitHub ou na memória do modelo. O app pode estar duas alphas
   atrás.
3. **Não tem roteiro para tarefas recorrentes**, como criar um módulo, fazer uma página com formulário,
   gerar um CRUD ou subir de versão.

O Laravel Rust resolve com `AGENTS.md`, `CLAUDE.md` e `.agents/skills/` no app novo, e com a doc em Markdown
dentro do crate, na versão exata do `Cargo.lock`. O R02 traz a mesma coisa, adaptada ao jeito do rwfw e ao
`dev-workflow` que os apps já usam.

## Quem usa

| Onde | Hoje | Com o R02 |
|---|---|---|
| App novo (`rwfw new app`) | sem instruções para agente | `AGENTS.md`, `CLAUDE.md` e skills `rwfw-*`, já preenchidos |
| Apps existentes (Coffrebox, Vizzita, lettrebox, neodrive, clia) | `AGENTS.md`/`CLAUDE.md` do `dev-workflow` em alguns; nada do rwfw | `rwfw agents sync` acrescenta o bloco e as skills do rwfw sem tocar no resto |
| Agente (Claude, Codex, OpenCode) | lê a doc da `main` ou chuta | `rwfw docs <tópico>` lê a doc da versão pinada |
| Mantenedor do rwfw | escreve doc em `docs/` | o mesmo, mais um link em `crates/rwfw-core/docs/` quando o guia é novo |

### Convivência com o `dev-workflow`

Coffrebox, Vizzita, loreful e winbox-gui já têm `AGENTS.md` e `CLAUDE.md`. Neles, o `dev-workflow` mantém um
bloco entre `<!-- dev-workflow:start -->` e `<!-- dev-workflow:end -->`, igual nos dois arquivos, e copia as
skills dele (`dw-*`) para `.agents/skills/` e `.claude/skills/`. As skills são finas: um `SKILL.md` com nome,
descrição e um ponteiro para o arquivo com o conteúdo. O R02 segue o mesmo padrão:

- **Bloco próprio:** entre `<!-- rwfw:start -->` e `<!-- rwfw:end -->`. Fora dele, nada é tocado.
- **Mesmo bloco nos dois arquivos:** `AGENTS.md` (Codex, OpenCode e outros) e `CLAUDE.md` (Claude Code).
- **Skills com prefixo `rwfw-`:** nas duas pastas, `.agents/skills/` e `.claude/skills/`. As `dw-*` e
  qualquer outra ficam como estão.

## O que muda

### 1. A doc vai dentro do `rwfw-core`, por link simbólico

Os guias continuam onde estão (`docs/*.md`, `UPGRADING.md`, `CHANGELOG.md`). O `rwfw-core` ganha
`crates/rwfw-core/docs/` com um link simbólico por guia. O `cargo package` grava o conteúdo do arquivo no
`.crate` (testado em 05/12/2026), então cada versão publicada leva a doc daquela versão. Num checkout git ou
path, o link aponta para o próprio `docs/` do repositório.

| Tópico (`rwfw docs <tópico>`) | Arquivo |
|---|---|
| `architecture` | `docs/ARCHITECTURE.md` |
| `modules` | `docs/MODULES.md` (**novo**, ver item 5) |
| `frontend` | `docs/FRONTEND.md` |
| `reactive` | `docs/REACTIVE.md` |
| `auth` | `docs/AUTH.md` |
| `sso` | `docs/SSO.md` |
| `cli-contract` | `docs/CLI_CONTRACT.md` |
| `template-contract` | `docs/TEMPLATE_CONTRACT.md` |
| `distribution` | `docs/DISTRIBUTION.md` |
| `upgrading` | `UPGRADING.md` |
| `changelog` | `CHANGELOG.md` |

Os links mantêm o nome original do arquivo (por exemplo `AUTH.md`), para que os links entre guias continuem
funcionando na pasta empacotada. O tópico é o nome em minúsculas, com `_` virando `-`. O roadmap, as specs
e o `FRONTEND_NPM_FREE.md` (documento de decisão, em português) ficam de fora.

**Por que link e não cópia.** No alpha.8, o `rwfw-cli` passou a guardar cópias em `template-assets/`, mais
um teste que acusa divergência e um script que sincroniza. Com link não há duplicação, teste de divergência
nem script, e o mesmo mecanismo vale para os dois casos. Por isso o R02 também troca as cópias do
`template-assets/` por links e apaga `scripts/sync-cli-template-assets.sh`. O teste vira "todo link
resolve". O custo é que, no Windows, um clone git sem `core.symlinks` traz o link como um texto com o
caminho. Isso só afeta quem compila o rwfw de um clone git no Windows (hoje, ninguém); o pacote do
crates.io leva os arquivos de verdade. Fica anotado no `DISTRIBUTION.md`.

### 2. `rwfw docs`

```text
rwfw docs                 lista os tópicos (nome e título) e a versão de onde vêm
rwfw docs <tópico>        imprime o guia em Markdown no stdout
rwfw docs --path          imprime a pasta dos guias, para grep e leitura direta
```

Como acha a versão:

1. Roda `cargo metadata --format-version 1` na pasta atual. Ele respeita o `Cargo.lock` e resolve igual para
   crates.io, git e path.
2. Procura o pacote `rwfw-core` no grafo e lê `<pasta do rwfw-core>/docs/`.
3. **Mais de um `rwfw-core`** (versões ou origens misturadas): erro com a lista do que achou e o conserto
   ("todo crate do rwfw com a mesma versão e a mesma origem"). Hoje esse erro só aparece como conflito de
   tipos, longe da causa.
4. **Nenhum `rwfw-core`:** erro, a pasta não é um app rwfw.
5. **Versão sem `docs/` no pacote** (até a alpha.8):
   - pino git ou path: lê `docs/`, `UPGRADING.md` e `CHANGELOG.md` da raiz do checkout, que estão lá;
   - pino do crates.io: diz que a versão não traz a doc e dá o link da tag no GitHub
     (`https://github.com/brunosps/rwfw/tree/v<versão>/docs`).

O cabeçalho da listagem diz a versão e a origem, por exemplo `RWFW 0.1.0-alpha.9 (crates.io)`. O guia sai sem
cabeçalho, para o stdout ser só o Markdown. Basta qualquer `rwfw-cli` a partir da versão que trouxer o R02,
porque a doc vem do crate pinado, não do binário.

O `cargo metadata` pode gerar o `Cargo.lock` se ele não existir e baixar dependências que faltam. É o mesmo
que um `cargo check` faria.

### 3. Bloco do rwfw no `AGENTS.md` e no `CLAUDE.md`

Texto proposto (inglês, como o resto do app gerado). Ele não cita versão, então não envelhece quando o app
sobe de alpha:

```markdown
<!-- rwfw:start -->
## RWFW

This app runs on RWFW, a Rust web framework (axum, MiniJinja templates, Hotwire, no npm). RWFW is in
alpha and its API changes between releases, so do not rely on memory or on the web for it:

- `rwfw docs` lists the guides of the exact RWFW version in `Cargo.lock`; `rwfw docs <topic>` prints one,
  and `rwfw docs --path` prints their folder for grep.
- Read the guide before using an RWFW API you have not seen in this codebase.
- No `rwfw` command? `cargo install rwfw-cli --version <the rwfw-core version in Cargo.lock>`.

Layout:
- `crates/app`: the binary, layouts (`web/templates/layouts`), CSS and vendored JS (`web/vendor`,
  `web/vendor.lock`).
- `crates/modules/<name>`: one crate per feature, with file-based routes (`src/routes/`), its own
  migrations (`src/migrations/`) and templates (`web/templates/`). `rwfw new module <name>` creates one.
- `config/<env>.yaml`: settings. Secrets come from `RWFW__SECTION__KEY` environment variables, never from
  these files.
- `.rwfw/templates`: the templates `rwfw generate scaffold` uses.

Rules:
- No npm, Node or bundler. Third-party JS is vendored, with its SRI hash in `web/vendor.lock`.
- No inline `<script>` and no `on*=` attributes: the Content Security Policy blocks them. Behavior goes in
  Stimulus controllers.
- Never edit a migration that already ran: its checksum is checked and a changed one is refused. Add a
  new migration.
- Sign-in, sessions and users go through `rwfw_core::auth`; never write `auth_sessions` yourself.
- Every RWFW crate, in every `Cargo.toml`, uses the same version from the same source.

Before you finish: `cargo check --workspace` and `cargo test --workspace`; `rwfw dev` serves the app.

This block is managed by `rwfw agents sync`. Write your own instructions outside the markers.
<!-- rwfw:end -->
```

As regras são as que valem hoje, conferidas no código: o prefixo `RWFW` com separador `__` do
`AppConfig`, o checksum em `migration.rs`, o `session_token_hash` do S01. Quando um item mudar uma regra,
ele atualiza este texto.

### 4. Skills `rwfw-*`

Finas como as do `dev-workflow`: o conteúdo de verdade está na doc da versão pinada, e a skill não
envelhece quando o app sobe de alpha. Cada uma é um `SKILL.md` com:

- `name` e `description`: o gatilho;
- os passos: rodar `rwfw docs <tópico>` e ler o guia inteiro, as regras que mais pesam naquela tarefa e
  como verificar;
- a linha `<!-- rwfw:generated -->`, que marca o arquivo como gerado pelo rwfw.

| Skill | Quando | Tópicos |
|---|---|---|
| `rwfw-module` | criar ou mudar um módulo: rotas, migrations, permissões, templates | `modules`, `architecture` |
| `rwfw-frontend` | páginas, formulários, componentes, Turbo, Stimulus, tempo real | `frontend`, `reactive` |
| `rwfw-auth` | login, cadastro, sessões, papéis e permissões, SSO | `auth`, `sso` |
| `rwfw-scaffold` | `rwfw generate` e os templates em `.rwfw/templates` | `cli-contract`, `template-contract` |
| `rwfw-upgrade` | subir o app para outra versão do rwfw | `upgrading`, `changelog`, `distribution` |

As skills de input, filas, tempo real e testes, citadas na rodada 7, entram com os itens que criam essas
APIs: R12, R19, R23 e R14. A partir do R02, a definição de pronto de cada item inclui o guia (link em
`crates/rwfw-core/docs/`) e a skill, quando couber.

A `rwfw-upgrade` define a ordem: trocar o pino de todos os crates do rwfw de uma vez, rodar `cargo update -p
rwfw-core`, depois `rwfw docs upgrading` (já da versão nova) e `rwfw agents sync`.

### 5. Guia novo: `docs/MODULES.md`

Hoje nenhum guia explica um módulo de ponta a ponta. O que existe está espalhado entre `ARCHITECTURE.md`
("Generated App Contract"), `CLI_CONTRACT.md` e o código do módulo `blog`. O guia novo, em inglês, cobre:

- a anatomia do módulo e como o app o registra (`inventory`);
- as rotas por arquivo, com `[id]` e `index.rs`, cada arquivo com um `pub fn route()` que monta o
  `MethodRouter`;
- as migrations do módulo, com o par `.sql`/`.sqlite.sql`, o ledger, o checksum e só para frente;
- as permissões RBAC do módulo;
- os templates e a ordem de busca (o app sobrescreve o módulo);
- o `rwfw new module` e o que ele gera.

Exemplos tirados do módulo `blog` gerado, que compila.

### 6. `rwfw agents sync`

Um comando que cria ou atualiza o bloco e as skills. O `rwfw new app` chama o mesmo código.

- `AGENTS.md` e `CLAUDE.md`:
  - sem o arquivo, cria com o bloco;
  - com o arquivo e sem o bloco, acrescenta o bloco no fim;
  - com o bloco, troca só o que está entre os marcadores.
- Skills:
  - escreve `.agents/skills/rwfw-*/SKILL.md` e `.claude/skills/rwfw-*/SKILL.md`;
  - apaga uma `rwfw-*` que deixou de existir só se ela tiver `<!-- rwfw:generated -->`;
  - não toca nas outras skills.
- Pode rodar quantas vezes quiser: a segunda execução não muda nada, e o comando lista o que criou,
  atualizou e manteve.
- Roda na raiz do app, achada pelo `rwfw.toml` (como os outros comandos), ou com `--dir`.

Os textos ficam embutidos no `rwfw-cli` (`crates/rwfw-cli/agent-files/`). Eles não dependem da versão do app:
o que depende está na doc.

### 7. Ajustes no app gerado

- O comentário do `auth:` no YAML gerado troca `docs/AUTH.md` por `rwfw docs auth`.
- O README gerado ganha a seção "Working with coding agents": `AGENTS.md`, as skills, `rwfw docs` e
  `rwfw agents sync`.

## Fora do R02

- Servidor MCP (o `search-docs` do Laravel Boost). `rwfw docs --path` mais o grep do próprio agente cobrem o
  caso por enquanto.
- `rwfw docs --search`.
- `AGENTS.md` do próprio repositório do rwfw, para quem trabalha no framework.
- Skills de input, filas, tempo real e testes, que entram com R12, R19, R23 e R14.

## Release

O R02 só acrescenta coisas e não quebra API, mas a próxima tag é a alpha.9, e o `UPGRADING.md` promete
tirar nela a casca `rwfw_core::inertia` do R01. Na hora da tag há duas opções:

- soltar o R02 como alpha.9 e tirar a casca junto;
- juntar o R02 com os próximos itens para dar mais tempo aos apps.

A decisão fica para a hora da tag. **Decidido em 06/12/2026:** R02 e a remoção da casca saíram juntos na
alpha.9.

## Testes

- **`rwfw docs`, unitário:**
  - resolve o tópico (minúsculas, `_` → `-`, tópico inexistente lista os válidos);
  - lê o `cargo metadata` de um JSON de exemplo: um `rwfw-core`, dois (erro com a lista) e nenhum;
  - cai para a raiz do checkout quando o pacote não tem `docs/`.
- **`rwfw docs`, integração:** num app gerado com `--rwfw-path`, `rwfw docs` lista os 11 tópicos,
  `rwfw docs auth` imprime o `AUTH.md` e `rwfw docs --path` aponta para `crates/rwfw-core/docs`. Entra no
  `scripts/smoke-template.sh`.
- **`rwfw agents sync`** (pasta temporária):
  - cria tudo num app sem nada;
  - a segunda execução não muda nenhum byte;
  - preserva o bloco `dev-workflow` e o texto fora dos marcadores;
  - troca um bloco `rwfw` antigo;
  - não toca em `dw-*` nem numa `rwfw-*` sem a marca;
  - apaga uma `rwfw-*` obsoleta com a marca.
- **Links:** todo arquivo em `crates/rwfw-core/docs/` e em `crates/rwfw-cli/template-assets/` resolve e não
  está vazio.
- **Pacote:** `cargo package -p rwfw-core --list` contém os 11 guias, e o `.crate` traz o conteúdo, não o
  link.

## Pronto quando

- `rwfw docs` e `rwfw agents sync` funcionam e estão documentados no `CLI_CONTRACT.md`.
- O app gerado traz o bloco nos dois arquivos e as cinco skills nas duas pastas.
- `docs/MODULES.md` escrito e servido como `rwfw docs modules`.
- `template-assets/` com links no lugar das cópias, sem `sync-cli-template-assets.sh`.
- Testes verdes em SQLite, Postgres, e2e e smoke, mais o `cargo publish --workspace --dry-run`.
- `CHANGELOG.md` e `DISTRIBUTION.md` atualizados (doc no crate, links, Windows). O `UPGRADING.md` só
  ganha a dica do `rwfw agents sync` para apps existentes.
- Apps avisados: Coffrebox, Vizzita, lettrebox, neodrive e clia podem rodar `rwfw agents sync`, que
  convive com o bloco do `dev-workflow`, e `rwfw docs` passa a servir a doc deles a partir da versão que
  trouxer o R02.
