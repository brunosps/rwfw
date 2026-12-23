# R28 — Chains e batches de jobs (com o R37, o flash no refresh)

Status: rascunho de 23/12/2026, para a 0.1.0-alpha.30. Depende do R19 (fila), pronto. O R37 vai junto. Spec curta
por escolha do Bruno: o detalhe fica no código e nos testes.

Os levantamentos estão em `~/trabalho/rwfw/r28/`: `pesquisa-codigo.md` (D1 a D11), `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`.

## Em uma página

```rust
use rwfw_core::jobs::{Batch, Chain, Enqueue};

// Um depois do outro: o próximo nasce quando o anterior termina bem.
state.jobs.chain_in(&db, Chain::new()
    .then(ProvisionDomain { account })
    .then(Enqueue::new(CreateMailboxes { account }).queue("provision"))
    .then(SendWelcome { account })
    .catch(ProvisionFailed { account })).await?;

// Em paralelo, com contagem e callbacks.
let batch = state.jobs.batch_in(&db, Batch::new("import")
    .add_many(rows.iter().map(|row| ImportRow { import, row: row.id }))
    .then(ImportDone { import })        // todos terminaram bem
    .catch(ImportHadErrors { import })  // o primeiro morreu de vez
    .finally(ImportClosed { import })).await?;  // todos terminaram, de qualquer jeito
```

- **Chain:** o job guarda o resto da chain numa coluna. Quando ele termina bem, o framework enfileira o próximo na
  mesma transação da conclusão. Não há estado novo na fila.
- **Batch:** uma linha em `rwfw_job_batches` com contadores. Cada membro que chega a um estado final desconta na
  mesma transação da transição. Os callbacks são jobs do app, enfileirados uma vez só.
- **Uma falha não para os outros:** o `catch` roda na primeira morte, o `then` só se todos completaram e o `finally`
  sempre. `cancel_batch_in` para o resto.
- **Sem dados entre passos.** Cada passo grava na tabela do app e o próximo lê pelo id. O resultado por passo é do
  R29.
- **R37:** a página que mostra o flash o marca como mostrado, em vez de apagá-lo. Só um refresh de stream o lê de
  novo.

## Escolhas do Bruno (23/12/2026)

1. A chain nasce na conclusão, sem estado novo (D1a).
2. No batch todos rodam: `catch` na primeira falha definitiva, `then` se todos deram certo, `finally` sempre.
3. Não há dados entre passos no R28.
4. No R37, o servidor reapresenta o flash ao refresh.

Processo: spec curta, etapas em paralelo, e release sem segunda aprovação se o gate passar.

## O que acontece hoje

- Um job que enfileira o próximo com `enqueue_in(ctx.db(), ..)` faz commit junto com a conclusão só no Postgres
  (`run.rs:754-766`). No SQLite o filho commita antes, e um retry do pai o duplica.
- Nada no core conta "quantos terminaram". O `on_dead` é por tipo, e não sabe de grupo nenhum.
- `enqueue_many_in` manda um `INSERT` só, com 14 parâmetros por linha. Passa do limite do Postgres (65 535) acima
  de uns 4 600 jobs. O `enqueue_prepared_many` interno fatia de 1000 em 1000.
- Dos cinco apps, nenhum usa a fila do R19 ainda. Lettrebox e vizzita fazem leque à mão, sem saber quando
  termina. Lettrebox liga as etapas da provisão por guarda de estado.

## Chain

**API.** `Chain::new()` com `.then(job)` (um `J: Job` ou um `Enqueue<J>`), pelo menos um passo e até 100.
`.catch(job)` é opcional. `.scope(scope)` vale para a chain inteira.
`state.jobs.chain_in(&conn, chain)` devolve o `Enqueued` do primeiro passo.

**Gravação.** A coluna nova `rwfw_jobs.chain` (`JSONB`, `TEXT` no SQLite) leva:
- o id da chain (UUIDv7);
- o índice do passo;
- os passos que faltam, já preparados: nome, args, fila, prioridade, tentativas, timeout, `expire_after` e
  `delay`;
- o `catch`.

Cada passo é validado ao criar: o nome registrado, a fila conhecida e o tamanho dos args. A coluna inteira tem até
`jobs.max_args_bytes` (64 KiB), e passar disso é `QueueError::ChainTooLarge`.

**Avanço.**
- Um `Ok` de um job com `chain` faz a conclusão e o `INSERT` do próximo passo numa transação. O próximo leva o
  resto da chain, e o notice sai no commit.
- No Postgres com o `ctx.db()` aberto, é a transação dele. Sem ele, e no SQLite, o runner abre uma transação na
  conexão de controle.
- Um job sem `chain` e sem batch segue como hoje, com o statement solto.
- A cerca vale. Uma conclusão que devolve 0 linhas desfaz tudo, e o próximo não nasce.
- Por isso um retry nunca duplica um passo, nos dois bancos.

**Escopo.** O primeiro passo pega o escopo da conexão, ou o `.scope(..)` da chain. Os seguintes copiam
`tenant_id`, `user_id` e `scope_values` da linha do anterior. Um `.scope(..)` num passo é `QueueError::ScopeInGroup`.

**Unicidade.** O primeiro passo segue a regra do tipo, e um `Duplicate` não enfileira a chain. Os passos seguintes
entram sem chave, porque a chain já passou pela regra. Um tipo com `debounce` ou `throttle` em qualquer passo é
`QueueError::DedupeInGroup`, ao criar.

**Falha.**
- Um passo `dead` (por qualquer `dead_reason`) para a chain. O `catch` é enfileirado na transação da morte, com o
  escopo do passo, e o `on_dead` do tipo roda como sempre.
- Um passo cancelado para a chain sem `catch`, porque o cancelamento é de propósito.
- Um `jobs:retry` do passo morto mantém a coluna. Se ele terminar bem, a chain continua do ponto em que estava, e o
  `catch` que já rodou não volta.

**`ctx.chain()`** devolve `Option<ChainInfo { id, step, remaining }>`, para log.

## Batch

**API.** `Batch::new(name)`:
- `.add(job)`, `.add_many(iter)` e `.add_chain(chain)`;
- `.then(job)`, `.catch(job)` e `.finally(job)`, todos opcionais;
- `.scope(scope)`.

O `name` segue as regras de nome de job e serve para a CLI e os logs. `state.jobs.batch_in(&conn, batch)` devolve
`BatchEnqueued { id, added, duplicates }`.

**Tabela** `rwfw_job_batches`:
- `id` (UUIDv7 em texto), `name`, `tenant_id`, `user_id`, `scope_values`;
- `total`, `pending`, `completed`, `failed` e `cancelled`;
- `callbacks` (JSON com os três jobs preparados);
- `caught_at`, `cancelled_at`, `finished_at` e `created_at`.

A tabela segue o padrão das tabelas laterais do core: sem RLS, os tempos vindos do statement e só a PK indexada,
para os updates ficarem HOT. Em `rwfw_jobs` entram:
- `batch_id`;
- `batch_counted BOOLEAN NOT NULL DEFAULT FALSE`;
- o índice parcial `(batch_id, state) WHERE batch_id IS NOT NULL`.

**Criar.**
- A linha do batch e os membros entram numa transação só. Se a conexão não é uma transação, o framework abre uma.
- Os inserts vão de 1000 em 1000, com um notice por fila.
- `total` é o número de membros que entraram. Um membro `unique` que deu `Duplicate` não entra, e conta em
  `duplicates`.
- `debounce`, `throttle` e `.scope(..)` num membro são recusados, como na chain.
- Um batch sem membros, vazio ou todo duplicado, dispara `then` e `finally` na hora, na mesma transação.

**Contar.**
- Cada membro que chega a `completed`, `dead` ou `cancelled` desconta uma vez: `UPDATE rwfw_jobs SET batch_counted
  = TRUE WHERE id = $1 AND NOT batch_counted RETURNING ..`.
- Se esse `UPDATE` afetou a linha, vem `UPDATE rwfw_job_batches SET pending = pending - 1, <contador> = .. + 1 ..
  RETURNING pending, completed, failed, cancelled, caught_at, cancelled_at`.
- Tudo isso vai por último, na transação da transição. A linha do batch fica travada pouco tempo, e o lock dela
  serializa quem termina junto.
- **Os caminhos quentes descontam na hora:**
  - `complete` (inclusive o `DELETE` com `completed_hours = 0`, que desconta antes);
  - `dead` vindo do runner e do reaper;
  - `cancel_running`;
  - o `back` com cancelamento pedido.
- **Os caminhos frios ficam para a manutenção**, que roda a cada `maintenance_secs`. São eles: `dead_waiting`
  (expirado, `off`, `unknown_kind`), `cancel_waiting` e `cancel_named` (`jobs:cancel`). A manutenção acha os
  membros em estado final com `batch_counted = FALSE` e desconta cada um pelo mesmo caminho.
- A purge não apaga um membro com `batch_counted = FALSE`, como já não apaga um `dead` com hook pendente.

**Callbacks.** São enfileirados na transação que mudou o contador, com o escopo do batch:
- `catch`, quando `failed` passa de 0 para 1, guardado por `caught_at IS NULL`;
- `then`, quando `pending` chega a 0 com `completed = total` e sem `cancelled_at`;
- `finally`, quando `pending` chega a 0. Junto, `finished_at = now`.

Uma morte depois do `then`, ou um segundo `catch`, não acontece: o `UPDATE` com guarda garante.

**Chain dentro do batch.** `.add_chain(chain)` conta a chain como um membro:
- os passos levam o `batch_id`;
- um passo que termina bem e passa a vez ao próximo não desconta;
- desconta o último passo, ou o passo que para a chain, morto ou cancelado.

Batch dentro de chain fica de fora: o `then` do batch continua o trabalho.

**Membro que acrescenta.** `ctx.batch()` devolve `Option<BatchHandle>`. `handle.add_in(ctx.db(), job)` acrescenta
um membro e soma em `total` e `pending` na mesma transação. Só um membro faz isso: enquanto ele roda, `pending` é pelo
menos 1, então o batch não fecha no meio. Num batch cancelado, é `QueueError::BatchCancelled`.

**Cancelar.** `state.jobs.cancel_batch_in(&conn, id)`:
- grava `cancelled_at`;
- cancela os membros que esperam (`scheduled`, `available`) e desconta-os na mesma transação;
- pede o cancelamento aos que rodam (`cancel_requested_at`).

O `then` não roda mais, e o `finally` roda quando o último terminar.

**Retry de um membro.** O `jobs:retry` de um membro morto ou cancelado roda solto, porque o batch já o contou. A
linha fica com `batch_counted = TRUE`, e o CLI avisa: `counted by batch <id>; it runs on its own`.

**Retenção.** A manutenção apaga os batches terminados depois de `jobs.batch_days` (padrão 7), de 1000 em 1000.
`jobs.batch_days = 0` não guarda nada depois do `finally`.

## Volume

- `enqueue_many_in` passa a fatiar de 1000 em 1000, como o `enqueue_prepared_many`, com um notice por fila. Até
  aqui, acima de uns 4 600 jobs ele falhava no Postgres. Agora não.
- `Batch::add_many` usa o mesmo caminho. O freio `jobs.max_backlog` continua por amostra, como no R19.

## Testes (harness)

- `app.jobs().drain()` roda a chain inteira, porque cada passo nasce `available` para o passe seguinte.
- `app.jobs().batch(id)` devolve `BatchInfo { name, total, pending, completed, failed, cancelled, caught,
  cancelled_at, finished }`.
- `assert_batch_finished(id)` e `assert_batch_open(id)`.
- `Ran::cancelled()` e `Ran::names()`. A ordem da chain sai em `names()`.
- `assert_chained::<A, B>()` confere que o passo atual é `A` e que o próximo da coluna é `B`.
- A atomicidade, como um pai que falha e não deixa filho, ou o callback que roda uma vez com dois workers, só se
  prova no Postgres. Esses testes ficam marcados assim no TESTING.md.

## CLI

- `rwfw jobs batches [--open] [--name n]` lista: ID, NAME, TOTAL, PENDING, FAILED, CANCELLED, CREATED e FINISHED.
- `rwfw jobs batch <id>` mostra os contadores, os callbacks e os 20 primeiros membros que não completaram.
- `rwfw jobs cancel --batch <id> [--yes]` chama `cancel_batch_in`.
- `jobs show` ganha as linhas `chain` (id, passo e o que falta) e `batch`.

O painel e o `/health` ficam para o R30.

## Migration

`202612230001_add_job_chains_and_batches`:
- `SET LOCAL lock_timeout = '5s'`, como no R20 e no R21;
- `ALTER TABLE rwfw_jobs ADD COLUMN chain .., ADD COLUMN batch_id TEXT, ADD COLUMN batch_counted BOOLEAN NOT NULL
  DEFAULT FALSE`;
- o índice parcial;
- `CREATE TABLE rwfw_job_batches`.

A gêmea SQLite usa `ADD COLUMN`, e o down do SQLite apaga o índice antes das colunas.

As colunas entram no `NewJob`, no `insert` e no `RETURNING` do claim, como as do R20. Um binário novo num schema
velho recebe `Outdated`, e o boot recusa com "run migrate". Não há estado novo, então nem `CHECK` nem tabela
reconstruída. O `tests/migration.rs` ganha a versão.

## R37 — o flash sobrevive ao refresh do stream

**Hoje.** `flash::take` apaga a linha na primeira página. O refresh de um stream (header `X-Rwfw-Refresh: 1`) não
lê o flash (`view/shared.rs:125-137`), renderiza sem ele, e o morph apaga a mensagem e os erros da página. O gate do
R27 viu isso nos e2e, logo depois do boot e do gap do primeiro `LISTEN`. Em produção, acontece num deploy, numa
reconexão do bus ou numa mensagem no canal logo depois de um redirect.

**Muda.**
- `rwfw_flash` ganha `shown_at` e `shown_path`, pela migration `202612230002_add_shown_to_rwfw_flash`.
- A página que consome o flash faz `UPDATE .. SET shown_at = now, shown_path = <path e query>, expires_at = now +
  120 s WHERE id AND shown_at IS NULL RETURNING data`, no lugar do `DELETE`.
- Um GET com `X-Rwfw-Refresh: 1` lê a linha mostrada, sem mudá-la, se ainda está no prazo e se `shown_path` é o da
  URL dele. A página de outra aba, em outro caminho, não vê os erros desta.
- Um GET normal, sem o header, apaga a linha mostrada e segue sem flash, como hoje. O prefetch e a precognição
  continuam sem ler.
- A linha vencida sai no `DELETE .. WHERE expires_at < now` que o `store` já faz.

**Teste.** Um e2e posta o formulário com erro e espera a página. Depois `app.bus().await.gap()` força o refresh, e o
erro, o `old` e o flash continuam lá. Sem a mudança, o teste falha. Os 2,1 s de espera do `tests/common` ficam,
porque protegem outros testes.

## Mensagens

Todas em inglês, como o resto do framework:
- `ChainTooLarge`: `the chain is N bytes; jobs.max_args_bytes is M: keep the data in a table and pass its id`;
- `DedupeInGroup`: `<name> debounces or throttles and cannot be a step of a chain or a member of a batch`;
- `ScopeInGroup`: `a step or a member takes the scope of its chain or batch`;
- `BatchCancelled`: `batch <id> was cancelled`.

## Fora do R28

- Resultado de um passo para o próximo, `run.step`, `run.sleep` e `#[workflow]`: são do R29, que continua pelo
  mesmo "enfileirar na conclusão".
- Batch dentro de chain, batches aninhados e progresso empurrado pela fila. O app publica num canal, como o demo do
  export.
- Reabrir um batch terminado pelo retry de um membro.
- O painel, as métricas e a fila no `/health`, que são do R30 e do R32.

## Release (UPGRADING alpha.29 → alpha.30)

1. **`migrate`.** Entram as duas migrations do core. Sem elas, o boot recusa com "run migrate", porque o claim lê
   as colunas novas.
2. **`enqueue_many_in`** com mais de 1000 jobs vai em vários `INSERT`s na mesma transação. Nada muda para quem
   chamava.
3. **`rwfw agents sync`** atualiza a skill `rwfw-jobs` com chains e batches.

## Testes

- **Core, nos dois bancos:**
  - a chain roda em ordem e para na morte com `catch`;
  - o cancelamento para a chain sem `catch`;
  - o retry do passo morto continua a chain;
  - o `ChainTooLarge`, o `DedupeInGroup` e o `ScopeInGroup`;
  - o escopo copiado de passo a passo;
  - o batch com `then` e `finally`, com uma morte (`catch` uma vez, sem `then`) e vazio;
  - o batch com membro duplicado, o `cancel_batch_in`, o `add_in` de um membro e a chain dentro do batch;
  - os caminhos frios descontados pela manutenção: expiração, `jobs:cancel` e `off`;
  - a retenção, e a purge que poupa o membro ainda não contado;
  - o `enqueue_many_in` com 5000 jobs;
  - o retry de membro, que roda solto.
- **Só no Postgres:**
  - o pai que falha não deixa o próximo passo;
  - dois workers terminam os últimos membros juntos, e o `then` roda uma vez (200 membros, `start_worker` duas
    vezes);
  - o `DELETE` com `completed_hours = 0` desconta.
- **CLI:** `jobs batches`, `jobs batch` e `jobs cancel --batch`, como os testes de `jobs status`.
- **R37:** o e2e acima, e os testes de unidade do `take`, do `shown_path` e do GET sem header que apaga.
- **Gate:** o do R27, sem os passos de S3.

## Etapas (em paralelo, cada uma numa worktree)

- **A, o R37 (executor).** São `flash.rs`, `view/shared.rs`, a migration `202612230002`, os testes e o e2e. Não toca
  em `jobs/`.
- **B, o núcleo do R28 (executor, com a minha revisão linha a linha):**
  - a migration `202612230001`;
  - os drivers (colunas, desconto, callbacks, cancelamento, purge e manutenção);
  - o runner (a conclusão em transação quando há chain ou batch);
  - `Chain`, `Batch`, `ctx.chain()`, `ctx.batch()` e o fatiamento do `enqueue_many_in`;
  - o harness e os testes do core.
- **C, a CLI e a documentação (executor, depois de B):** os três comandos, o JOBS.md (seções "Chains" e "Batches"),
  o TESTING.md, a skill `rwfw-jobs`, o CHANGELOG e o UPGRADING.

As duas migrations têm versões fixas, então A e B não disputam número. O conflito na lista `core_migrations()` e no
`tests/migration.rs` é de uma linha, e eu resolvo no merge.

## Pronto quando

- O gate passa nos dois bancos.
- A chain e o batch rodam no demo. A página `/demo/batch` mostra os dois:
  - uma chain de três passos;
  - um batch de 50 jobs com `then` e `finally`, cujos contadores sobem ao vivo pelo canal da página.
- O e2e do R37 passa sem a espera de 2,1 s.
- O CHANGELOG, o UPGRADING e o guia estão escritos.
