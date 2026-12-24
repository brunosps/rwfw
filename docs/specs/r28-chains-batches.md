# R28 — Chains e batches de jobs (com o R37, o flash no refresh)

Status: revisada em 23/12/2026 depois da revisão adversarial, para a 0.1.0-alpha.30. Depende do R19 (fila), pronto. O
R37 vai junto. A spec é curta, por escolha do Bruno: o detalhe fica no código e nos testes.

Os levantamentos estão em `~/trabalho/rwfw/r28/`: `pesquisa-codigo.md`, `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`. As três revisões e as 37 resoluções estão em `revisao-*.md` e
`resolucoes.md`.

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
    .then(ImportDone { import })        // todos os inseridos completaram
    .catch(ImportHadErrors { import })  // o primeiro morreu de vez
    .finally(ImportClosed { import })).await?;  // todos terminaram, de qualquer jeito
```

- **Chain.** O job guarda o resto da chain numa coluna. Quando ele termina bem, o framework enfileira o próximo
  passo na transação da conclusão. Não há estado novo na fila.
- **Batch.** É uma linha em `rwfw_job_batches`, com contadores. Cada membro que chega ao fim conta uma vez, na
  transação da sua transição. Os callbacks são jobs do app e entram uma vez só.
- **Uma falha não para os outros.** O `catch` sai na primeira morte, o `then` só se todos completaram, e o `finally`
  sempre. `cancel_batch_in` para o resto.
- **Não há dados entre passos.** Cada passo grava na tabela do app, e o próximo lê pelo id. O resultado por passo é
  do R29.
- **R37.** O flash fica preso à página que o mostrou, por uma chave, e o refresh do stream o reapresenta por 120 s.

## Escolhas do Bruno (23/12/2026)

1. A chain nasce na conclusão, sem estado novo.
2. No batch todos rodam: `catch` na primeira falha definitiva, `then` se todos deram certo, `finally` sempre.
3. Não há dados entre passos no R28.
4. No R37, o servidor reapresenta o flash ao refresh.

Processo: spec curta, etapas em paralelo, e release sem segunda aprovação se o gate passar.

## O que acontece hoje

- Um job que enfileira o próximo com `enqueue_in(ctx.db(), ..)` só faz commit junto com a conclusão no Postgres
  (`run.rs:754-766`). No SQLite o filho commita antes, e um retry do pai o duplica.
- Nada no core conta quantos terminaram. O `on_dead` é por tipo e não conhece grupos.
- O `enqueue_many_in` manda um `INSERT` só, com 14 parâmetros por linha, e passa do limite do Postgres acima de uns
  4 600 jobs.
- Nenhum dos cinco apps usa a fila do R19 ainda. O lettrebox (provisão, cascata de conta) e o vizzita (comunicado,
  convocação, relatório) são os candidatos.

## Chain

**API.**
- `Chain::new()` recebe `.then(job)`, um `J: Job` ou um `Enqueue<J>`. São de 1 a 100 passos.
- `.catch(job)` é opcional, e `.scope(scope)` vale para a chain inteira.
- `state.jobs.chain_in(&conn, chain)` devolve o `Enqueued` do primeiro passo.
- `ctx.chain()` devolve `Option<ChainInfo { id, step, remaining }>`, para o log.

**Gravação.** Cada passo e o `catch` são preparados ao criar, com o escopo da chain, e guardados como linha
decidida:
- nome, args, fila, prioridade, tentativas, timeout, `expire_after`, `delay` e `sensitive`;
- tenant, usuário e valores.

Um tipo `unscoped` muda só a si mesmo. A coluna nova `rwfw_jobs.chain` (`JSONB`, ou `TEXT` no SQLite) leva o id da
chain (UUIDv7), o índice do passo, os passos que faltam, o `catch`, a marca `caught` e a marca `sensitive`. Ela tem
até `jobs.max_args_bytes` (64 KiB); passar disso é `QueueError::ChainTooLarge`. Na criação, o nome precisa estar
registrado, a fila precisa ser conhecida e os tamanhos são conferidos.

**Avanço.**
- O claim devolve a `chain` e o `batch_id` ainda não contado. Um `Ok` faz a conclusão e o `INSERT` do próximo passo
  numa transação só.
  - O próximo é uma linha sem chave, montada da linha guardada, sem a guarda de tenant, porque o escopo foi
    conferido ao criar.
  - O notice sai no commit.
- **Onde roda a transação:**
  - na do `ctx.db()`, quando ela existe;
  - senão, no pool de jobs no Postgres e no `control` no SQLite, com `SET LOCAL lock_timeout = '5s'`.

  Ela nunca abre `Scope::begin` nem outro pool. Um job sem chain e sem batch segue como hoje, com o statement solto.
- **Cerca.** Se a conclusão devolve 0 linhas, tudo é desfeito e o próximo não nasce. Por isso um retry nunca duplica
  um passo, nos dois bancos.
- **Erro.** Com `ctx.db()`, o trabalho do job também desfaz, então refazer o job é o certo. Sem ele, o `write()`
  refaz só a transação curta.
- **`chain = NULL`.** O `complete` sempre zera a `chain` do passo que terminou, porque o próximo a carrega.

**Unicidade.**
- O primeiro passo segue a regra do tipo, mas só `unique = "active"` vale num grupo. `"pending"` deixa um retry ser
  `supersede` e é recusado.
- Um `Duplicate` ou `HeldByDead` no primeiro passo não enfileira a chain.
- Os passos seguintes e o `catch` entram sem chave.

**Falha e cancelamento.**
- **Um passo `dead` para a chain**, por qualquer `dead_reason`, inclusive expirado, `off` e `unknown_kind`.
  - O `catch` entra na transação da morte, e o `on_dead` do tipo roda como sempre.
  - Essa transação grava `caught: true`, então o `catch` roda uma vez por chain, mesmo depois de um retry e de uma
    segunda morte.
- **Cancelamento, de propósito, para a chain sem `catch`.** Contam como cancelamento:
  - um passo cancelado ou `supersede`;
  - um passo que devolve `Ok` depois de um pedido de cancelamento, porque o `complete` diz que havia o pedido;
  - um passo de um batch cancelado.
- **Retry de um passo morto.** O `jobs:retry` mantém a coluna, e se o passo terminar bem a chain continua de onde
  estava.
  - Se a chain tinha passo sensível e já saiu da linha, o passo roda sozinho, e o CLI avisa.

**`sensitive`.** Os jobs de mail são sensíveis por padrão, e o lettrebox leva senha de caixa no payload.
- Todo `args = CASE WHEN sensitive ..` dos drivers ganha um gêmeo para a `chain`, quando a marca `sensitive` dela
  está ligada.
- `jobs show` mostra só os nomes dos passos, nunca os args da chain.

## Batch

**API.**
- `Batch::new(name)` recebe:
  - `.add(job)`, `.add_many(iter)` e `.add_chain(chain)`;
  - `.then(job)`, `.catch(job)` e `.finally(job)`, todos opcionais;
  - `.scope(scope)`.
- O `name` segue as regras de nome de job.
- `state.jobs.batch_in(&conn, batch)` devolve `BatchEnqueued { id, added, duplicates }`.
- `ctx.batch()` devolve `Option<BatchRef { id, name }>`, para o log.

**Tabela `rwfw_job_batches`.**
- **Colunas:**
  - `id` (UUIDv7 em texto), `name`, `tenant_id`, `user_id` e `scope_values`;
  - os contadores `total`, `pending`, `completed`, `failed` e `cancelled`;
  - `callbacks` (JSON com os três jobs preparados);
  - `caught_at`, `cancelled_at`, `finished_at` e `created_at`.
- **Padrão das tabelas laterais do core:** sem RLS, tempos do statement, só a PK, `fillfactor = 50` e o autovacuum de
  `rwfw_jobs`, porque uma linha leva um update por membro.
- **Em `rwfw_jobs`:**
  - `batch_id TEXT` e `batch_counted BOOLEAN NOT NULL DEFAULT FALSE`, que quer dizer "não deve mais nada ao batch";
  - o índice `(batch_id, state) WHERE batch_id IS NOT NULL`, para a CLI e o cancelamento;
  - o índice `(finished_at) WHERE batch_id IS NOT NULL AND NOT batch_counted AND state IN ('completed', 'dead',
    'cancelled')`, para a varredura, quase sempre vazio.

**Criar.**
- A linha do batch e os membros entram numa transação. Se a conexão não é uma, o framework abre uma.
- Os inserts vão de 1000 em 1000, com um notice por fila. `batch_in` confere `amostra + membros > max_backlog`.
- Cada membro é preparado com o escopo do batch, como na chain. `total` é quantos entraram, e `Duplicate` e
  `HeldByDead` contam em `duplicates`.
- Um batch sem membros, vazio ou todo duplicado, dispara `then` e `finally` na mesma transação.
- Um leque entre tenants vira um batch por tenant, e o guia mostra como.

**Contar.** Um helper só, `jobs/group.rs::settle`, é chamado por todo caminho terminal.
1. A transição grava `batch_counted = TRUE` no mesmo `UPDATE` que muda o estado.
2. O batch muda num `UPDATE` só, por último na transação: `pending`, o contador do estado que o SQL devolveu, e
   `caught_at`/`finished_at`. Ele devolve as flags de disparo e os callbacks. O lock da linha serializa quem termina
   junto.
3. **A ordem dos locks é sempre o membro e depois o batch.** Nenhum caminho trava o batch e depois espera um membro.
4. **Um batch que não existe mais** (retenção) faz da conta um no-op, nunca um erro na conclusão.

**Caminhos terminais.**
- **Contam na hora, na transação da transição:**
  - `complete`, inclusive o `DELETE` com `completed_hours = 0`, depois da cerca;
  - `back` com cancelamento;
  - `supersede`;
  - `dead` do runner e do reaper;
  - `cancel_running`;
  - os frios de morte: `expire`, `turned_off` e `orphans`, cada linha na sua transação, para o `catch` da chain sair
    também.
- **Ficam para a varredura da manutenção:**
  - `cancel_waiting` e `cancel_named` (`jobs:cancel`), que não têm `catch`;
  - a guarda é o estado final mais `NOT batch_counted`, com `FOR UPDATE SKIP LOCKED`.
- **Purges.** As duas, o `prune` e o `purge_filter` do CLI, poupam o membro não contado.
- **Workers antigos.** A varredura conta como `failed` um `completed` não contado que ainda tem `chain` cheia, que
  foi um worker alpha.29, e loga o erro.
- **Reconciliação.** A manutenção fecha um batch aberto com `pending > 0` que não tem membro vivo nem pendente de
  conta.
  - Esse caso só acontece com um worker antigo ou um `DELETE` à mão.
  - Ela trava a linha do batch e depois só lê os membros.
  - O que falta conta como `failed`, com um log de erro, e `catch` e `finally` disparam.

**Callbacks.** Entram na transação que mudou o contador, com o escopo do batch, como linhas sem chave.
- `catch` sai quando `failed` passa de 0 para 1.
- `then` sai quando `pending` chega a 0 com `completed = total` e sem `cancelled_at`.
- `finally` sai quando `pending` chega a 0, com `finished_at = now` e `callbacks = NULL`.

Não há ordem entre `catch` e `finally` quando a última morte dispara os dois. Um membro que devolve
`JobError::cancel` conta como `cancelled`, e o `then` não roda. Os dois casos vão no guia.

**Chain dentro do batch.** `.add_chain(chain)` conta a chain como um membro.
- O passo que passa a vez grava `batch_counted = TRUE` e não mexe no contador.
- O próximo nasce com o `batch_id` e o `batch_counted` do anterior.
- Conta o último passo, ou o que para a chain.
- Antes de avançar, a conclusão lê o `cancelled_at` do batch, sem lock. Se o batch foi cancelado, a chain para e conta
  como `cancelled`.

Batch dentro de chain fica de fora; o `then` do batch continua o trabalho.

**Cancelar.** `state.jobs.cancel_batch_in(&conn, id)`, nesta ordem:
1. confere o batch pelo tenant de quem chama;
2. grava `cancelled_at`, sozinho;
3. pede o cancelamento aos membros que rodam;
4. numa transação, cancela os que esperam e só então atualiza os contadores.

No Postgres, os passos 2 a 4 rodam na conexão do framework, não na transação de quem chama, como o `cancel_in`. No
SQLite rodam pela conexão dada. O `then` não roda mais, e o `finally` roda quando o último terminar.

**Retry de um membro.** O `jobs:retry` de um membro já contado roda solto, porque a linha tem `batch_counted = TRUE`.
O CLI avisa: `counted by batch <id>; it runs on its own`. Se o membro é uma chain, os passos seguintes também rodam
fora do batch.

**Retenção.** A manutenção apaga os batches terminados depois de `jobs.batch_days` (padrão 7), de 1000 em 1000. Com
`0`, a linha sai na rodada seguinte.

## Opções que não valem num grupo

Dão um erro só, `QueueError::NotInGroup { job, option }`:
- `.scope(..)` num passo ou membro, porque o escopo é o da chain ou do batch;
- `debounce` e `throttle` em qualquer um, inclusive no `catch` e nos callbacks;
- `unique = "pending"` num passo ou membro;
- `key` e `run_at` dos passos seguintes, e `key` dos callbacks.

## Volume

- O `enqueue_many_in` passa a fatiar de 1000 em 1000, com um notice por fila. Quando vai mais de um statement, ele
  abre `conn.__connection().begin()`. Isso vira savepoint dentro de uma transação, ou transação num pool. Até 1000
  continua um statement.
- No SQLite, um batch enorme segura a única conexão enquanto entra. O guia dá o limite prático.

## R37 — o flash sobrevive ao refresh do stream

**Hoje.** O `flash::take` apaga a linha na primeira página. O refresh de um stream (`X-Rwfw-Refresh: 1`) não lê o
flash (`view/shared.rs:125-137`). Ele renderiza sem o flash, e o morph apaga a mensagem e os erros. Isso acontece
logo depois do boot, num deploy, numa reconexão do bus ou numa mensagem do canal logo depois de um redirect.

**Muda:** o flash fica preso à renderização que o mostrou.
1. **Antes do handler**, o middleware lê a linha ainda não mostrada, dentro do prazo. Se ela existe, cria uma chave
   aleatória `k` e a entrega aos shared props.
2. **Depois do handler, só numa resposta 2xx**, marca a linha:
   - `shown_key = sha256(k)`, `shown_session` (o hash da sessão), `shown_at` e `expires_at = agora + 120 s`;
   - `WHERE id AND shown_at IS NULL`.

   Um 3xx (guarda de login, barra final) não marca, e a página final ainda recebe o flash, o que hoje se perde. O
   cookie expira quando a linha é marcada ou quando não há linha, como hoje.
3. **A chave vai no stream.** O componente `<x-stream>` do framework renderiza `<rwfw-stream .. flash="k">`. Só
   páginas com stream fazem refresh, e o layout do app não muda.
4. **O refresh** manda `X-Rwfw-Flash: k`, lido do elemento.
   - O servidor lê a linha por `shown_key`, dentro do prazo e com a mesma sessão, sem cookie e sem mudar nada.
   - A resposta renderiza a mesma chave, então os refreshes seguintes também acham o flash.
5. **Nada apaga a linha mostrada.** Ela vence e sai no `DELETE .. WHERE expires_at < now` que o `store` já faz.
6. **Quem não vê:**
   - outra aba, o formulário aberto de novo, outra sessão;
   - frames, favicon, polls, o sino e o upload: nenhum deles tem a chave, e ninguém mais procura pelo cookie.
7. **O que fica como está:**
   - o `flash::take` público, porque o middleware usa funções novas `pub(crate)`;
   - o `peek` do harness ignora linhas mostradas, então o `carried()` continua sendo "o que ficou para a próxima
     página";
   - num schema sem as colunas, a leitura cai no `take` de hoje.
8. **Fica de fora:** um formulário dentro de um frame, e um app que sobrescreve `components/stream` e perde a
   chave. Os dois vão no guia.

## Migrations

Ambas entram na main num commit meu, a **etapa 0**, antes das outras. Junto vão a `core_migrations()` e as cinco
listas e contagens de `tests/migration.rs`, porque mudanças iguais nas duas etapas se fundiriam errado.

- **`202612230001_add_job_chains_and_batches`.**
  - `SET LOCAL lock_timeout = '5s'`.
  - Em `rwfw_jobs`: as três colunas e os dois índices.
  - `CREATE TABLE rwfw_job_batches`.
  - Downs nos dois bancos. No SQLite, os índices caem antes das colunas.
- **`202612230002_add_shown_to_rwfw_flash`.**
  - Em `rwfw_flash`: `shown_key`, `shown_session` e `shown_at`, mais o índice de `shown_key`.
  - `Migration::with_sqlite`, com um `ADD COLUMN` por statement.
  - `lock_timeout` e downs nos dois bancos.
  - Os tempos são ISO calculados no Rust (`now_plus_seconds_iso`).

As colunas entram em cada statement que as usa:
- `insert` e `insert_many`;
- `claim` e `claim_one`;
- `lapsed`;
- `complete`, `back`, `supersede`, `dead` e `dead_row`, `dead_waiting` e `cancel_running`.

O worker ganha uma sonda (`batches_exist` e as colunas) e **não sobe sem `migrate`**. A `rwfw_job_batches` entra em
`is_missing_table`.

## Harness

- `app.jobs().batch(id)` devolve `BatchInfo { name, total, pending, completed, failed, cancelled, caught,
  cancelled_at, finished }`.
- `assert_batch_finished(id)` e `assert_batch_open(id)`.
- `Ran::cancelled()`; a ordem da chain sai no `Ran::names()`, que já existe.
- `assert_chained::<A, B>()` confere que o passo atual é `A` e que o próximo é `B`.
- `drain()` roda a chain inteira quando os passos não têm `delay`. Com `delay`, use `travel` antes. Para mais de
  1000 jobs, confira as linhas, porque o `drain()` para em 1000.
- A atomicidade só se prova no Postgres: o pai que falha não deixa filho, e o callback roda uma vez com dois
  workers. Esses testes ficam marcados assim no TESTING.md.

## CLI

- `rwfw jobs batches [--open] [--name n]` lista ID, NAME, TOTAL, PENDING, FAILED, CANCELLED, CREATED e FINISHED.
- `rwfw jobs batch <id>` mostra os contadores, os callbacks (só os nomes) e os 20 primeiros membros que não
  completaram.
- `rwfw jobs cancel --batch <id>` chama `cancel_batch_in`.
- `jobs show` ganha as linhas `chain` (id, passo e os nomes do que falta) e `batch`, por uma query própria.
- O `jobs:retry` avisa quando o membro já foi contado e quando a chain sensível saiu.

O painel e o `/health` ficam para o R30.

## Mensagens

Todas em inglês, como o resto do framework:
- `ChainTooLarge`: `the chain is N bytes; jobs.max_args_bytes is M: keep the data in a table and pass its id`;
- `NotInGroup`: `<job>: <option> does not apply inside a chain or a batch`;
- o worker sem migrate: o mesmo texto `run the app's migrate` da sonda das schedules;
- a chain parada por worker antigo: `chain <id> stopped at step <n>: a worker older than alpha.30 completed it`.

## Fora do R28

- O resultado de um passo para o próximo, `run.step`, `run.sleep` e `#[workflow]`: são do R29.
- Um membro que acrescenta membros (`add_in`). Nenhum app pede, e ele precisaria de dois caminhos por banco.
- Batch dentro de chain, batches aninhados e progresso empurrado pela fila. O app publica num canal.
- Reabrir um batch terminado pelo retry de um membro.
- O painel, as métricas e a fila no `/health`, que são do R30 e do R32.

## Release (UPGRADING alpha.29 → alpha.30)

1. **`migrate`.** Entram as duas migrations do core. Sem elas, o worker não sobe, e um binário novo perde o flash até
   o `migrate`.
2. **Pare todo worker alpha.29 antes do primeiro `chain_in` ou `batch_in`.** Um worker antigo conclui um passo sem
   enfileirar o próximo. A varredura conta isso como falha. Um rollback para a alpha.29 perde as chains em andamento.
3. **`enqueue_many_in`** com mais de 1000 jobs vai em vários `INSERT`s numa transação. Nada muda para quem chama.
4. **O flash.** O refresh do stream o reapresenta por 120 s. Um app que sobrescreve `components/stream` precisa
   repassar o atributo `flash`.
5. **`rwfw agents sync`** atualiza a skill `rwfw-jobs`.

## Testes

- **Core, nos dois bancos:**
  - a chain roda em ordem; para na morte, com `catch` uma vez mesmo depois de retry e de segunda morte;
  - o `catch` sai nos frios: expirado, `off` e `unknown_kind`;
  - o cancelamento, o `supersede` e o `Ok` depois do pedido param a chain sem `catch`;
  - o retry continua a chain; com chain sensível, o passo roda sozinho;
  - o escopo numa chain com passo `unscoped` no meio;
  - o `sensitive`: a chain zerada e o `jobs show` sem args;
  - o `ChainTooLarge` e cada caso de `NotInGroup`;
  - o batch com `then` e `finally`, com uma morte (`catch` uma vez, sem `then`), vazio e todo duplicado;
  - o `cancel_batch_in`, o filtro de tenant e a chain dentro de um batch cancelado;
  - a chain dentro do batch, contada uma vez, inclusive com o retry de um passo já contado;
  - a varredura (`jobs:cancel` de quem espera), a reconciliação de um membro apagado à mão e o batch sem linha;
  - as duas purges poupando o não contado, e a retenção;
  - o `enqueue_many_in` com 5000 jobs, conferido pelas linhas;
  - o worker que recusa o schema sem migrate.
- **Só no Postgres:**
  - o pai que falha não deixa o próximo passo;
  - dois workers terminam os últimos membros juntos, e o `then` roda uma vez (200 membros, `start_worker` duas
    vezes);
  - o `cancel_batch_in` com membros terminando ao mesmo tempo, sem deadlock;
  - o `DELETE` com `completed_hours = 0` conta.
- **R37 (no core, por request):**
  - o refresh com a chave reapresenta, e sem a chave não;
  - outra sessão não vê;
  - o 3xx não marca;
  - um frame GET e o favicon entre a página e o refresh não mexem em nada;
  - a linha vence em 120 s.
- **R37 (e2e):** boot próprio sem a espera de 2,1 s. O teste posta com erro, força `app.bus().await.gap()`, e o erro,
  o `old` e o flash continuam. Os outros e2e mantêm a espera.
- **CLI:** `jobs batches`, `jobs batch` e `jobs cancel --batch`, como os testes de `jobs status`.
- **Gate:** o do R27, sem os passos de S3.

## Etapas

- **0, as migrations (eu, na main).** As duas migrations, a `core_migrations()` e o `tests/migration.rs`. A e B partem
  deste commit.
- **A, o R37 (executor, worktree própria).**
  - Arquivos: `flash.rs`, `view/shared.rs`, o componente `stream`, `stream.js` (o header), `testing/response.rs`
    (`peek`) e os testes do flash, mais o e2e.
  - Não toca em `jobs/`.
- **B, o núcleo do R28 (executor, worktree própria, com a minha revisão linha a linha).**
  - `jobs/group.rs` e os drivers, nos dois bancos e no mesmo commit;
  - o runner, o reaper e a manutenção (varredura e reconciliação);
  - o fatiamento do `enqueue_many_in`, o harness e os testes do core.
  - Não toca em `view/`, `flash.rs` nem no `e2e.rs`.
- **C, a CLI, o demo e a documentação (executor, depois de A e B).**
  - Os três comandos e os avisos do `jobs:retry`.
  - O `/demo/batch`.
  - O JOBS.md (seções "Chains" e "Batches"), o TESTING.md, o STREAMS.md (o refresh e o flash) e a skill `rwfw-jobs`.
  - O CHANGELOG e o UPGRADING.

O gancho por Host (`RwfwApp::host`, pedido do clia studio) segue numa worktree à parte e entra na mesma alpha.

## Pronto quando

- O gate passa nos dois bancos.
- O `/demo/batch` mostra uma chain de três passos e um batch de 50 jobs com `then` e `finally`, cujos contadores
  sobem ao vivo pelo canal da página.
- O e2e do R37 passa sem a espera de 2,1 s.
- O CHANGELOG, o UPGRADING e o guia estão escritos.

## O que a implementação mudou

- **`ctx.batch_id() -> Option<&str>`** no lugar de um `BatchRef`. É só o id que o membro ainda deve ao batch, para o
  log.
- **Erros novos no `QueueError`:**
  - `ChainSteps { steps }`, para uma chain vazia ou com mais de 100 passos;
  - `BatchName`, para um nome fora de 1 a 100 caracteres de `a-z`, `0-9`, `_`, `.`, `:` e `-`;
  - `BatchTooLarge`, para callbacks que juntos passam do `jobs.max_args_bytes`;
  - `TooFar`, para um `delay` ou `expire_after` de mais de 100 anos num job de grupo. O enqueue simples não tinha
    limite, e o avanço da chain não pode falhar por dado.
- **`unique`:** o `"pending"` é recusado só no primeiro passo e nos membros. Os passos seguintes, o `catch` e os
  callbacks não têm chave, então a regra `unique` do tipo não vale para eles.
- **`NotInGroup { job: "chain" }`** para uma chain com `.scope(..)` própria dentro de um batch: ela herda o escopo do
  batch.
- **Cancelar** (resolução 15, depois da revisão do código):
  1. grava o `cancelled_at` sozinho e já tira o `then` dos callbacks;
  2. pede o cancelamento aos membros que rodam;
  3. numa transação curta, cancela os que esperam, pede o cancelamento de novo e conta o batch uma vez, por último.

  No Postgres o cancelamento roda na conexão do framework, então o batch precisa estar commitado. O avanço da chain lê
  o `cancelled_at` sem lock.
- **Locks na manutenção.** O reaper e o expire acumulam o que cada linha deve ao batch e contam no fim da transação da
  rodada, em ordem de id do batch, depois de todas as linhas de membro. O `turned_off` e o `orphans` vão linha a
  linha, e um erro numa linha vai para o log e não para a rodada.
- **Erro de lock na conclusão.** Com `ctx.db()`, um 55P03, 40P01 ou 40001 vindo da conclusão em grupo devolve o job
  com a tentativa devolvida, até `jobs.max_releases`. As transições em grupo usam o pool de jobs, não o `control`.
- **Tenant guard.** O `chain_in`, o `batch_in` e o `enqueue_many_in` de jobs simples comparam o tenant da sessão com
  o de todo job que não é `guard_free`, uma vez, antes de qualquer insert. O `enqueue_many_in` não tinha guard
  nenhum desde antes do R28; isso saiu como Fixed.
- **`sensitive`.**
  - O `dead` com hook já tira a `chain` sensível na morte, sem esperar o `on_dead`.
  - Os callbacks perdem o `catch` e o `then` na primeira morte, e o `then` no cancelamento.
  - O `count_batch` só devolve os callbacks quando algo dispara.
  - Os tipos que guardam args têm `Debug` à mão, que não mostra os args.
- **`jobs:retry`** de um membro que terminou sem contagem (cancelado esperando, antes da varredura) o conta antes,
  na transação do retry, e ele roda fora do batch, como no retry depois da varredura.
  - O aviso da CLI "o resto da chain sensível se foi" não existe: sem a coluna, um passo assim é igual a um job que
    nunca teve chain. O guia diz isso.
- **Reconcile.** A listagem já filtra os batches sem membro devendo, para que um batch preso não fique atrás de 100
  batches saudáveis.
- **SQLite.** O `enqueue_many_in` com mais de um job abre transação, porque lá cada job é um statement.
- **Chain ilegível** na conclusão conta `failed`.
- **Demo.** A página `/demo/batch` conta pelo log do próprio demo, que commita antes da mensagem do canal, e mostra
  o `rwfw jobs batch <id>` para os números do core.
