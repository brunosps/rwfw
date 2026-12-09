# R15 — Migrations: down, rollback e status

Status: aprovada em 09/12/2026 e implementada na branch `feat/r15-migrations`, à espera do merge. Antes de
escrevê-la, cinco escolhas foram feitas:

- o SQL de desfazer fica num arquivo próprio (`.down.sql`), ligado à migration por `.down(..)`. O checksum
  continua só sobre o up;
- o `rwfw migrate rollback` desfaz o último lote, e `--step N` desfaz as N últimas. O ledger ganha o lote e a
  ordem;
- entram também a transação por migration, o lock no Postgres, o `rwfw generate migration` e o status como
  API do core;
- em produção, o rollback só roda com `--force`.

Item R15 do [ROADMAP](../ROADMAP.md), onda 2: `down` opcional, `rwfw migrate rollback` e `status`, mantendo
ledger e checksum. Não depende de outro item.

## O que acontece hoje

Lido no código do rwfw e dos apps em 09/12/2026.

1. **As migrations só andam para frente:**
   - uma `Migration` tem versão, nome, o SQL do Postgres e, opcionalmente, o do SQLite. Não há como dizer
     como desfazê-la;
   - o `rwfw migrate` roda `cargo run -p <app> -- __rwfw migrate`, e o `main.rs` do app, gerado pelo
     `rwfw new`, chama o `run_migrations` do app. É o único comando: não há como ver o estado nem desfazer;
   - o `docs/MODULES.md` diz "There are no down migrations. To undo, write a new migration".
2. **O ledger (`rwfw_migrations`) não guarda ordem nem lote.** Ele tem módulo, versão, nome, checksum e
   `applied_at`. O `applied_at` tem milissegundos e vem do relógio do app, e num teste com o relógio
   congelado todas as linhas têm a mesma hora.
3. **Não há transação.** O runner roda o corpo com `execute_unprepared` e grava a linha do ledger depois:
   - no SQLite, cada instrução confirma sozinha. Se o corpo falha no meio, as instruções que já rodaram
     ficam, e nada vai para o ledger. O próximo `migrate` roda tudo de novo e para no que não é idempotente.
     O api-broker tem uma migration sem `IF NOT EXISTS` e 4 `ADD COLUMN` sem guarda;
   - no Postgres, um corpo de várias instruções vai numa mensagem só e roda numa transação implícita, então
     ele já não fica pela metade (visto no teste do R15);
   - nos dois bancos, se o corpo passa e o `INSERT` no ledger falha, a migration fica aplicada sem registro.
4. **Não há lock.** O entrypoint que o `rwfw new` gera migra no boot (`RWFW_RUN_MIGRATIONS=1`), e 4 dos 5
   apps sobem assim:
   - com duas réplicas, as duas leem o ledger, aplicam a mesma migration, e uma falha na chave do ledger;
   - o neodrive anotou no `docker-entrypoint.sh` que, com mais de uma réplica, o migrate tem de virar um
     job à parte.
5. **O checksum depende de um algoritmo que a std não promete manter:**
   - ele vem do `DefaultHasher`, e a documentação do Rust diz que o algoritmo pode mudar entre versões. Se
     mudar, todo app para com `Migration checksum mismatch` em todas as migrations;
   - hoje o algoritmo é SipHash-1-3 com chave zero. Em 09/12/2026 o `SipHasher13` do crate `siphasher`
     (1.0.3, já no `Cargo.lock`) deu os mesmos valores para a migration do flash e para a de `auth_users`.
6. **Migration sem model é escrita à mão.** Só o `rwfw generate model` e o `scaffold` escrevem migration. Fora
   deles, o dev cria o arquivo e a entrada no `mod.rs`, e a versão gerada é o epoch em segundos
   (`1796824795`), enquanto o guia e os apps usam data e hora (`20261209153000`).

**Nos apps (levantamento de 09/12/2026):**

- **Ninguém tem down.** Nenhum app tem arquivo de down nem rollback, e nenhum apaga linha do ledger à mão.
- **Desfazer, hoje, é voltar a imagem ou recriar o banco:**
  - o Coffrebox volta a imagem sem tocar no banco (`publicar.sh --voltar`). Isso só é seguro porque um
    checador (`deploy/fluxo/migracoes.py`) aceita apenas migration que acrescenta, e o que remove sai numa
    release seguinte. Antes de uma release com migration, há backup;
  - o api-broker volta por feature flag (`docs/operations.md`), com backup antes, e em produção migra num
    passo separado, pelo instalador;
  - no dev, o lettrebox e o Coffrebox recriam o banco (`scripts/dev-reset.sh`, `recriar-develop`).
- **Migration editada logo depois de criada:**
  - no Coffrebox (`527b71f`, `69eca63`, `de913df`) e no api-broker (`163d487ca`, `f6b21361d`), a migration
    mudou no mesmo dia da versão;
  - o portal do clia registrou o mesmo arquivo com outra versão para escapar do checksum. Outra migration
    dele apaga dados com 19 `DELETE` ("Development reset").
- **Boa parte das migrations não tem volta simples:**
  - mudam dados: cerca de 10 de 28 no api-broker, 9 de 10 no portal e 3 no lettrebox;
  - `CREATE EXTENSION pgcrypto`, cerca de 16 funções e triggers no api-broker, e vários `DROP CONSTRAINT`.
- **O api-broker reimplementa a conferência do ledger.** O `/ready` (`crates/app/src/readiness.rs`) responde
  503 enquanto faltar algum (módulo, versão, checksum).
- **Ordem dos módulos:** o Coffrebox e o lettrebox fixam a ordem no `run_migrations` e passam os módulos
  ordenados ao `run_pending_migrations`.
- **Nada que brigue com uma transação:** nenhuma migration dos apps tem `BEGIN`/`COMMIT` próprio,
  `CONCURRENTLY` ou `PRAGMA`.

## Quem usa

- **O dev:** desfaz a migration que acabou de rodar, corrige e roda de novo, sem recriar o banco.
- **O deploy:**
  - o lock deixa várias réplicas migrarem no boot;
  - a transação impede que uma migration que falha deixe o banco pela metade;
  - o `status` mostra o que falta antes de subir.
- **api-broker:** o `/ready` usa o `status` do core no lugar da conferência própria.
- **Coffrebox:** a estratégia não muda (voltar a imagem e só acrescentar). As colunas novas do ledger aceitam
  nulo, então uma imagem anterior continua gravando nele, e o `--voltar` segue seguro.
- **R17 (tenant e RLS), R19 (fila) e os seguintes:** criam tabelas e políticas, e com o down o dev itera nelas.

## O que muda

### 1. O down

```rust
Migration::with_sqlite(
    "20261209153000",
    "create_invoices",
    include_str!("20261209153000_create_invoices.sql"),
    include_str!("20261209153000_create_invoices.sqlite.sql"),
)
.down(include_str!("20261209153000_create_invoices.down.sql"))
```

- **Como se escreve:**
  - `.down(sql)` é o SQL que desfaz a migration, nos dois bancos;
  - `.down_sqlite(sql)` é o do SQLite, quando ele é diferente;
  - as duas são `const fn`, como o `new` e o `with_sqlite`.
- **Os arquivos:** `<versão>_<nome>.down.sql` e `<versão>_<nome>.down.sqlite.sql`, ao lado do up.
- **É opcional.** Sem down, a migration não volta, e um rollback que a alcança recusa tudo (seção 3).
- **O checksum continua só sobre o up do Postgres,** então acrescentar ou corrigir o down de uma migration
  que já rodou não muda nada no ledger.
- **O down roda como o up:** numa transação, junto com a mudança no ledger (seção 5).

### 2. O ledger

- **Duas colunas novas:**
  - `batch INTEGER` é o lote, ou seja, as migrations que um mesmo `migrate` aplicou;
  - `seq INTEGER` é a ordem em que a migration foi aplicada naquele banco.
- **Um ledger antigo ganha as colunas.** O runner faz o `ALTER TABLE ... ADD COLUMN`, que roda nos dois
  bancos. As linhas que já existiam ficam com nulo.
- **Linha sem lote conta como lote 1, o mais antigo:**
  - é o caso das linhas de antes do R15 e das que uma imagem com um rwfw anterior gravar depois;
  - entre elas, a ordem é a do `applied_at` e, no empate, a da versão;
  - o rollback padrão não chega nelas, a não ser que não exista lote mais novo.
- **Uma chamada ao `run_pending_migrations` aplica um lote só,** o maior lote mais 1, com todos os módulos. O
  `run_module_migrations`, chamado sozinho, faz um lote próprio.
- **O resto fica igual:** o nome da tabela, as colunas que já existem e o checksum (seção 7).

### 3. `rwfw migrate rollback`

```bash
rwfw migrate rollback             # o último lote
rwfw migrate rollback --step 2    # as duas últimas migrations, de qualquer lote
```

- **A ordem é a inversa da aplicação.** Para cada migration, o rollback roda o down e apaga a linha do ledger,
  numa transação (seção 5).
- **Antes de rodar qualquer coisa, ele confere todas.** Recusa o rollback inteiro, listando as migrations, se
  alguma não tem down ou não está mais no código, como quando um módulo saiu ou uma versão foi trocada. Nunca
  desfaz pela metade por falta de down.
- **Up alterado depois de rodar:** o rollback desfaz a migration e avisa, e o down que roda é o do código
  atual. É o caminho do dev que editou a migration: rollback, ajuste e migrate.
- **Em produção (`env: production`):**
  - sem `--force`, o rollback lista o que desfaria e sai com código 1, sem tocar no banco;
  - com `--force`, ele roda.
- **Saída:** uma linha por migration (`Rolled back blog:20261209153000 create_products`) e o total. Quando não
  há nada a desfazer, imprime `Nothing to roll back.` e sai com 0.
- **Sem o CLI** (num container de produção, sem cargo), o comando é
  `rwfw-app __rwfw migrate:rollback --force`.
- **API:** `rwfw_core::migration::rollback(&db, &modules, Rollback::LastBatch | Rollback::Steps(n))` devolve
  um relatório como o do `migrate`.

### 4. `rwfw migrate status`

```text
Module  Version         Name                Status   Batch  Down
rwfw    202612080001    create_flash_table  applied  1      no
blog    20261209153000  create_products     applied  2      yes
blog    20261210090000  add_due_date        pending  -      yes
```

- **Os estados:**
  - `applied`;
  - `pending`;
  - `changed`: a migration rodou com outro up, e o próximo `migrate` vai parar nela;
  - `missing`: a migration está no ledger, mas não no código.
- **A ordem:** primeiro as aplicadas, na ordem de aplicação, depois as pendentes, por módulo e na ordem do
  código.
- **O código de saída é 1 quando há alguma `changed`.** Pendente não é erro.
- **API:** `rwfw_core::migration::status(&db, &modules)` devolve um `MigrationStatus` por migration, com
  `module`, `version`, `name`, `state`, `batch`, `applied_at` e `has_down`. Um `/ready` como o do api-broker
  confere que nenhuma está `pending` nem `changed`.
- **Sem o CLI:** `rwfw-app __rwfw migrate:status`.

### 5. Transação por migration

- **O up (ou o down) e a mudança no ledger rodam numa transação só,** nos dois bancos, porque o SQLite também
  faz DDL em transação. Se a migration falha no meio, nada fica, e a mensagem traz o `módulo:versão` e o erro
  do banco.
- **`.without_transaction()` é para o que não roda em transação:**
  - no Postgres, `CREATE INDEX CONCURRENTLY`, `VACUUM` e `ALTER TYPE ... ADD VALUE` antes do 12;
  - no SQLite, uma reconstrução de tabela que precise de `PRAGMA foreign_keys = OFF`.

  Sem transação, uma falha no meio pode deixar parte da migration, e a mensagem diz isso. No SQLite, cada
  instrução confirma sozinha. O Postgres roda um corpo de várias instruções numa transação implícita mesmo
  assim, então um `CREATE INDEX CONCURRENTLY` precisa estar sozinho na migration.
- **Uma migration com `BEGIN` ou `COMMIT` próprio quebra dentro da transação.** Nenhuma dos apps tem, e o
  guia diz para não pôr.

### 6. Lock no Postgres

- **No começo da transação, cada migration pega um lock e só então confere o ledger.** O lock é
  `pg_advisory_xact_lock`, com uma chave fixa do rwfw. Vale também para cada down.
  - Quando duas réplicas sobem juntas, a segunda espera a primeira terminar a migration, vê a linha no ledger e
    pula.
  - O lock solta sozinho no commit, no rollback ou quando o processo morre.
- **O lock vale por banco,** então os testes em paralelo, com um banco cada, não esperam uns pelos outros.
- **Uma migration `without_transaction` usa um lock de sessão** (`pg_advisory_lock`), numa conexão só, desde
  a conferência do ledger até a gravação.
- **O lote de duas réplicas:** as duas calculam o mesmo número, e as migrations de uma mesma subida ficam no
  mesmo lote.
- **No SQLite não há lock.** Se dois processos migram o mesmo arquivo, o segundo espera a escrita do primeiro
  ou falha. Nunca aplica duas vezes, e rodar de novo pula o que já está no ledger.

### 7. Checksum fixo

O checksum passa a usar o `siphasher::sip::SipHasher13::new()`, o mesmo algoritmo de hoje, agora fixado
pela versão do crate:

- os valores não mudam, e um teste fixa os de duas migrations;
- o formato da coluna também é o mesmo, 16 dígitos hexadecimais.

### 8. `rwfw generate migration`

```bash
rwfw generate migration add_due_date --module billing
```

- **O que escreve:**
  - `<versão>_add_due_date.sql`, `.sqlite.sql` e `.down.sql`, cada um com um comentário do que vai nele;
  - a entrada `Migration::with_sqlite(..).down(..)` no fim do `migrations()` do módulo.
- **O nome** é snake_case. O comando recusa um nome que já existe no módulo.
- **A versão,** aqui e no model e no scaffold, passa a ser data e hora UTC (`20261209153000`), como no guia e
  nos apps. A ordem de execução continua sendo a da lista no `mod.rs`.
- **O model e o scaffold também escrevem o `.down.sql`,** com `DROP TABLE IF EXISTS <tabela>;`, que serve aos
  dois bancos, e o `.down(..)` na entrada. O template novo é o `migration.down.sql.tera`, e o `rwfw new`
  copia esse template para o `.rwfw/templates`.

### 9. O comando no app

Hoje o `main.rs` gerado trata o `__rwfw migrate` por conta própria. Ele passa a entregar os comandos ao core:

```rust
if args.next().as_deref() == Some("__rwfw") {
    let args: Vec<String> = args.collect();
    return rwfw_core::command::run(&args, &config, app::run_migrations, app::registered_modules).await;
}
```

- **O que cada comando usa:**
  - o `migrate` continua passando pelo `run_migrations` do app, que fixa a ordem dos módulos no Coffrebox e
    no lettrebox;
  - o `status` e o `rollback` usam o `registered_modules()`.
- **Nomes novos no protocolo.** O CLI chama `__rwfw migrate:status` e `__rwfw migrate:rollback`, e não
  `__rwfw migrate status`.
  - Um `main.rs` antigo só olha a primeira palavra. Com `migrate status`, ele aplicaria as pendentes em vez de
    mostrar o estado.
  - Com os nomes novos, ele responde `Unknown RWFW app command`, e o CLI, nesse erro, aponta o trecho do
    UPGRADING.
- **O `rwfw migrate` sem subcomando continua igual** num app antigo.

### 10. Guia, skills e agentes

- `docs/MODULES.md`, seção "Migrations":
  - o down, o rollback, o status, a transação, o lock e o `generate migration`;
  - sai o "There are no down migrations";
  - fica a regra de nunca editar migration que rodou fora da sua máquina. Para corrigir na sua máquina, o
    caminho passa a ser rollback, ajuste e migrate.
- `docs/CLI_CONTRACT.md`: os comandos novos e o que o scaffold escreve.
- Skills: `rwfw-module` (o down, a transação, o caminho do rollback) e `rwfw-scaffold` (revisar o down também).
- CHANGELOG, UPGRADING (as linhas do `main.rs`) e ROADMAP.

## Mensagens

- **Falta down:** "Cannot roll back: billing:20261209153000 add_due_date has no down migration (add one with
  `.down(..)`). Nothing was rolled back."
- **Fora do código:** "Cannot roll back: billing:20261209153000 is in rwfw_migrations but not in the code of
  module billing. Nothing was rolled back."
- **Produção sem `--force`:** "env is production. This would roll back: … Run it again with --force to do
  it."
- **Up alterado:** "billing:20261209153000 add_due_date changed after it ran; rolling it back with the down
  in the code now."
- **Migration que falhou:**
  - em transação: "Migration billing:20261209153000 (add_due_date) failed and was rolled back: <erro>";
  - sem transação: "… failed outside a transaction, so part of it may have run: <erro>".
- **`main.rs` antigo:** "This app's main.rs only knows `__rwfw migrate`. UPGRADING.md shows the lines that add
  `rwfw migrate status` and `rollback`."

## Onde o código mora

- `crates/rwfw-core/src/migration.rs` vira o módulo `migration/`:
  - `mod.rs`: a `Migration` com `down`, `down_sqlite` e `without_transaction`, mais o `migrate`;
  - `ledger.rs`: as colunas novas, o lote, a ordem e o checksum fixo;
  - `lock.rs`: o lock do Postgres;
  - `status.rs` e `rollback.rs`.
- `crates/rwfw-core/src/command.rs` (novo): os comandos `__rwfw` do app.
- `crates/rwfw-core/Cargo.toml`: o `siphasher`.
- `crates/rwfw-app/src/main.rs` e o `main.rs` que o `rwfw new` gera: a chamada ao core.
- `crates/modules/blog`: o down das migrations de post, para o rwfw-app testar o rollback.
- `crates/rwfw-cli/src/main.rs` e `commands/migrate.rs`: os subcomandos `status` e `rollback` e a mensagem do
  `main.rs` antigo.
- `crates/rwfw-cli/src/commands/generate.rs`: o `generate migration`, o down no model e no scaffold, e a
  versão por data.
- `crates/rwfw-cli/src/commands/new_app/`: o `main.rs` e o template `migration.down.sql.tera`.

## Alternativas descartadas

- **O down numa seção do mesmo arquivo** (`-- rwfw:down`). O checksum teria de ignorar a seção, e a lista do
  `mod.rs` não mostraria quais migrations têm volta.
- **Só `--step N`, sem lote.** Depois de um `migrate` que aplicou três migrations de módulos diferentes, o dev
  teria de contar quantas desfazer.
- **Um lock de sessão para o `migrate` inteiro.** Seguraria uma conexão do pool durante a subida toda, e o
  pool do teste tem 4. O lock por transação solta sozinho e não deixa lock preso.
- **Uma tabela de lock.** Se o processo morre, alguém precisa limpar a linha.
- **Down em Rust** (uma fn async). Daria mais poder, mas as migrations são SQL, e um down que precisa de Rust
  é uma migration nova.
- **Inferir o down do up** (`CREATE TABLE` vira `DROP TABLE`). Só cobre o caso fácil, e esse o scaffold já
  escreve.
- **Rodar o rollback do `main.rs` antigo com `migrate rollback`.** O `main.rs` antigo aplicaria as pendentes no
  lugar.

## Fora do R15

- `migrate:fresh`, `reset`, `refresh` e `--pretend`. Os apps já recriam o banco de dev por script.
- Rollback até uma versão (`--to`).
- Down nas migrations do próprio rwfw, do core e do mod-auth. São a base do app: o pgcrypto, o schema e a troca
  do token de sessão pelo hash. Desfazê-las é recriar o banco. Um rollback que as alcança recusa, como
  qualquer migration sem down.
- Escrever o down das migrations dos apps. Isso vai nos avisos da release.
- Um teste pronto que roda migrate, rollback e migrate em todo down do app. O guia mostra como escrever um.
- Conferir no `/health` se há migration pendente.

## Release

Nada quebra para quem não usa:

- o down é opcional;
- as colunas novas do ledger aceitam nulo;
- o checksum dá os mesmos valores;
- o `rwfw migrate` segue igual num app antigo.

**O que muda de comportamento:**

- **Cada migration roda numa transação.** Uma que dependa de rodar fora de transação precisa de
  `.without_transaction()`. Nos apps, nenhuma.
- **No Postgres, o `migrate` pega o lock.** Duas réplicas que sobem juntas passam a esperar uma pela outra, em
  vez de uma falhar.

**O UPGRADING traz os trechos para:**

1. trocar o `run_rwfw_command` do `main.rs` pela chamada ao core, para ter o `status` e o `rollback`;
2. escrever o down de uma migration, com o arquivo e o `.down(..)`;
3. usar o `status` num `/ready`;
4. marcar com `.without_transaction()` a migration que precise rodar fora de transação.

**Avisos aos apps, pela inbox do ai-memory:**

- **Coffrebox:**
  - o rollback não muda a estratégia de voltar a imagem;
  - os `.down.sql` são arquivos novos ao lado das migrations, e o `tests/inventario_de_migracoes.rs` e o
    `migracoes.py` precisam aceitá-los;
  - o lock vale no boot.
- **api-broker:** o `status` do core substitui o `readiness.rs`. As migrations com trigger, função ou dado ficam
  sem down.
- **lettrebox e neodrive:** o lock deixa várias réplicas migrarem no boot. O neodrive pode tirar a nota do
  entrypoint.
- **portal do clia:** sem inbox. Recebe pela main, e o rollback dá ao dev o caminho que hoje é a versão trocada.

## Testes

**Core, no SQLite e no Postgres:**

- o rollback padrão desfaz só o último lote, em ordem inversa, e apaga as linhas do ledger;
- o `--step N` atravessa lotes;
- sem down, ou fora do código, o rollback recusa e não desfaz nada;
- uma migration com o up alterado volta, com o aviso;
- um ledger antigo, sem as colunas, ganha as colunas, e as linhas dele contam como lote 1;
- um `INSERT` sem as colunas novas, como o de um rwfw anterior, continua funcionando;
- a transação: uma migration que falha no meio não deixa nada, nem linha no ledger, e uma
  `without_transaction` deixa o que rodou;
- o lock: duas tarefas migrando o mesmo banco Postgres ao mesmo tempo aplicam cada migration uma vez só (só no
  Postgres);
- o `status`: os quatro estados, o lote e o `has_down`;
- o checksum: os valores de duas migrations fixados, iguais aos do `DefaultHasher` de hoje;
- em produção, o rollback sem `--force` só lista, e com `--force` desfaz.

**Os comandos do app** (`rwfw_core::command`): `migrate`, `migrate:status`, `migrate:rollback --step` e
`--force`, e o erro de um comando desconhecido.

**CLI, unitários:**

- o `generate migration`: os arquivos, a entrada, a recusa de nome repetido e a versão por data;
- o down no model e no scaffold;
- os subcomandos do clap;
- a mensagem do `main.rs` antigo.

**rwfw-app:** o blog ganha o down, e um teste faz migrate, rollback e migrate pelo comando do core.

**Smoke, no app SQLite, sem Docker:**

- `rwfw migrate`, então `status` com tudo `applied`;
- `rollback` desfaz o scaffold, e `status` mostra as migrations dele `pending`;
- `migrate` de novo;
- uma migration do `generate migration` compila e roda.

**Gate:** SQLite, Postgres, e2e, smoke, clippy sem aviso novo nos arquivos mexidos e `cargo fmt --check`.

## Pronto quando

- Uma migration pode ter down, e o `rwfw migrate rollback` desfaz o último lote ou as N últimas, recusando
  quando falta down.
- O `rwfw migrate status` e o `migration::status` mostram o estado de cada migration.
- Cada migration roda numa transação, e duas réplicas no Postgres não aplicam a mesma migration duas vezes.
- O checksum não depende mais do `DefaultHasher`, e os valores são os mesmos.
- O `rwfw generate migration` existe, e o model e o scaffold escrevem o down.
- Um `main.rs` antigo continua migrando e recebe uma mensagem clara no `status` e no `rollback`.
- O guia, as skills, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

Do que apareceu durante a implementação, em 09/12/2026:

- **O Postgres já rodava o corpo da migration numa transação implícita.** O `execute_unprepared` manda o
  corpo numa mensagem só, e o Postgres executa uma mensagem de várias instruções numa transação implícita.
  O corpo não ficava pela metade, só a linha do ledger ficava fora dele. No SQLite, cada instrução confirma
  sozinha, e o problema era real. Com o R15, o corpo e o ledger andam juntos nos dois bancos.
- **`CREATE INDEX CONCURRENTLY` precisa estar sozinho na migration.** Mesmo com `.without_transaction()`, um
  corpo de várias instruções roda numa transação implícita no Postgres, que recusa essa instrução lá dentro.
- **A ordem dos módulos no rwfw-app vem do `inventory`.** O teste de migrate, rollback e migrate de novo não
  pode contar com o blog no fim da lista. Ele põe as linhas do blog no lote 2, como se o blog tivesse vindo
  num deploy depois, e usa o rollback padrão.
- **O blog que o `rwfw new app` gera também ganhou o down.** É o exemplo que o desenvolvedor copia, e o
  model e o scaffold já escrevem o down.
- **Um `main.rs` antigo foi conferido à mão.** Num app com o `main.rs` do 0.1.0-alpha.15 e o framework do
  R15, `rwfw migrate` aplicou as 14 migrations, e `status` e `rollback` pararam com a mensagem do UPGRADING.
- **O smoke chama o binário do CLI direto nos comandos de migration.** Por `cargo run`, cada comando
  recompilava o CLI e depois o app, que dividem a pasta `target`, e somava de 30 a 60 s.
