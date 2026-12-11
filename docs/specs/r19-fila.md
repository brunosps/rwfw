# R19 — Fila: `#[job]`, papéis `web`/`worker`/`all`, unicidade, debounce e throttle, enqueue na transação

Status: rascunho de 11/12/2026, esperando aprovação. Antes de escrevê-la, dez escolhas foram feitas:

- **o `process::run` do core passa a ser dono do `main.rs`.** Ele lê o argumento e o papel, trata os sinais e
  desliga tudo com graça. O `main.rs` gerado vira cinco linhas, e o `lib.rs` ganha o `build_app`. Cada app
  edita os dois arquivos uma vez agora, e o R20 e o R32 não pedem outra edição;
- **um `main.rs` antigo com jobs registrados não sobe.** Ele enfileiraria sem nunca rodar: é o backlog
  silencioso de 8 dias da Vizzita. O papel `web` libera, para quando outro processo roda os jobs;
- **sem Postgres, a fila é a mesma tabela no SQLite.** O job entra no mesmo commit do dado e sobrevive a um
  restart. O princípio 2 do ROADMAP muda: o barramento tem driver em memória, e a fila não;
- **o trabalho de banco do job roda em `ctx.db()`, uma transação do framework que faz commit junto com a
  conclusão.** Se o job perdeu o lease, tudo volta atrás. Os efeitos de banco ficam exatamente uma vez sem o
  dev lembrar de nada;
- **10 tentativas por padrão, e não existe "para sempre".** Quem precisa de meses põe um número grande e
  finito e recebe o dead no fim;
- **o prazo de vida é opcional, por tipo, e conta do `run_at`.** Nenhum job vence sem o tipo pedir;
- **depois de um dead, a chave fica presa por uma espera configurável** (`after_dead`). O enqueue devolve
  `HeldByDead { until }`, e o laço "morre, o poller cria outro" passa a girar no máximo uma vez por janela;
- **uma fila com mais de `max_backlog` jobs esperando (1 milhão por padrão) recusa o enqueue,** além dos
  alarmes;
- **o aviso que acorda o worker vai na transação do enqueue,** com um disjuntor e o `jobs.notify: false`. O
  spike recomendou o contrário, e a seção [Acordar](#8-acordar) diz por que a spec não segue;
- **no throttle, a chamada que chega dentro da janela é juntada no próximo slot por padrão,** e o
  `throttle_drop` descarta.

Item R19 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o banco por teste
e o relógio) e do R18 (o barramento). O R20, o R22, o R28, o R29, o R30 e o R32 dependem dele.

## O que acontece hoje

Lido no código do rwfw e dos apps em 10 e 11/12/2026.

1. **Não há fila.** O "job" do R08 é um `HashMap` estático no módulo demo (`crates/modules/demo/src/lib.rs`).
   O `TESTING.md` promete "fakes for … queues" na seção "What is not here yet".
2. **O `AppState` nunca sai do `build`.** O `RwfwApp::build()` devolve só o `Router` (`app.rs:153-394`). A
   única tarefa de fundo com ciclo de vida é o ouvinte do barramento, que nasce na primeira assinatura. Os
   testes pegam o `Bus` por um slot task-local (`bus/mod.rs:540-559`).
3. **O `main.rs` gerado** (`crates/rwfw-cli/src/commands/new_app/blog.rs:204-258`):
   - só reconhece `__rwfw`. Qualquer outro argumento sobe o servidor web em silêncio;
   - roda o `axum::serve` sem desligamento gracioso. Nada no core trata SIGTERM;
   - o entrypoint do Docker faz `exec rwfw-app` sem `"$@"` (`new_app/docker.rs:184`), então um argumento
     nunca chega ao app;
   - o `rwfw dev` para o app com `kill()`, que é SIGKILL (`dev.rs:19-34`).
4. **O R18 passou ao R19** o worker, os papéis, o jeito de uma tarefa de fundo pegar o barramento, o poll de
   reserva e o desligamento gracioso (`r18-barramento.md`, "Fora do R18"). O canal `rwfw.jobs` já é válido.
5. **O padrão de worker que o R17 documenta** é reivindicar sem escopo e rodar cada job no seu `Scope::begin`
   (`docs/TENANCY.md`). O `Scope` não se serializa: as chaves `app.*` e a razão do `unscoped` são
   `&'static str` (`scope/mod.rs:51-56`).
6. **O relógio de teste chega ao `clock::now()`,** não ao `NOW()` do banco nem ao `tokio::time`
   (`clock.rs`). O `Clock::is_controlled()` diz se o relógio é o de teste (`clock.rs:71-73`).
7. **O `/health` é estático** e não consulta o banco (`app.rs:432-437`).

**Nos apps (levantamento de 10/12/2026):**

| App (pin) | Trabalho de fundo hoje | O que dói |
|---|---|---|
| lettrebox (alpha.3) | tabela própria `lettrebox.jobs`, 11 tipos, tick de 5 s no processo web, `SKIP LOCKED` em lote de 10, 5 tentativas, heartbeat de 15 s, recoloca após 60 s | o heartbeat só cobre o job que está rodando, e os outros 9 do lote podem rodar duas vezes; o `reconcile` e o `reverify` são re-enfileirados do estado do domínio a cada ~2,5 min para sempre; os testes forçam o tempo por SQL (`force_job_due`); 16 enqueues em transação e 13 fora |
| api-broker (alpha.5) | laços de 10 s (pagamentos, inbox), 30 s, 1 h e 24 h em `tokio::spawn`, com CAS | sem teto de tentativas (backoff até 6 h, de propósito); `Erro::Aguardar` adia sem gastar tentativa; sem desligamento gracioso; o `rearme.rs` pede "todas as instâncias drenadas" e não há como drenar; o login é NOCREATEROLE; tem `main.rs` próprio |
| Coffrebox (alpha.7) | e-mails de segurança em `tokio::spawn` a partir do handler | o aviso se perde num erro ou num restart |
| portal do clia | SMTP síncrono dentro do handler | o request espera o SMTP |
| neodrive (alpha.7) | nenhum | — |

**O que a Vizzita (pg-boss 11.1.2) ensinou, e o que responde a cada lição:**

| Lição | O que o R19 faz |
|---|---|
| S07.1: um relay de 1 s reenviava as mesmas linhas com `singletonKey` numa fila `standard`, que não deduplica: 4,2 milhões de jobs vivos | a unicidade é do tipo do job e sempre tem um índice único por trás ([item 3](#3-unicidade-debounce-e-throttle)) |
| Bravas: um poller re-enfileirava do estado do domínio a cada 5 s; 1,9 milhão de jobs, 108 criados por minuto | `unique` mais `after_dead`; o freio de backlog e o alarme pela derivada ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)) |
| a policy corrigida no código não chegava à fila: o `createQueue` não faz nada se a fila existe, e o `updateQueue` recusa | não há policy guardada por fila: as opções vêm do tipo na hora de rodar |
| `POWER(2, 127481)` estourou o float8 e derrubou o poll; 127.481 e 1.288.812 tentativas | backoff em Rust com conta saturada e teto; tentativas sempre finitas |
| o fetch levava 3,9 s com 1,9 milhão de linhas, porque o índice não seguia o `ORDER BY` | índice parcial igual ao `ORDER BY` do claim, com teste de EXPLAIN |
| a DLQ era uma fila que ninguém consumia: 84 mil e 99 mil dead | `dead` é um estado, com `error` no log, `on_dead` e retenção |
| um worker parado 8 dias voltou com backlog; o agendador ligado na API enchia filas que ninguém consumia | o boot recusa o `main.rs` que não roda jobs; o alarme "fila sem worker"; o papel `web` nunca roda manutenção |
| `stop()` falhava os jobs em voo, e o timeout não cancelava: 929 linhas de drenagem própria | desligamento que devolve o job sem gastar tentativa, e toda transição cercada |
| 77 s entre o porteiro chamar e o push sair, por um cron de minuto | o aviso na transação acorda o worker em milissegundos |
| `job_common` de 1942 MB, que só voltou com `VACUUM FULL` | fillfactor 70, autovacuum por tabela, retenção curta e o guia sobre transações longas |
| o estado final do domínio dependia do último `catch` | `on_dead` durável, como job interno |
| um fake `{}` nos testes escondia falhas reais | os testes usam a tabela real |

### Verificado num Postgres 16

Postgres 16.15 no `rwfw-db-1`, em bancos descartáveis, já apagados. Os scripts estão em
`~/trabalho/rwfw/r19-spike/`.

- **Claim:**
  - com o índice parcial `(queue, priority DESC, run_at, id) WHERE state='available'`, 0,155 ms. Só com a PK,
    75,1 ms;
  - com os jobs futuros no mesmo índice, cada claim leu 3045 buffers e levou 33,3 ms. Com um estado
    `scheduled` à parte e um stager, 33 buffers e 0,129 ms. O stager promove 1000 linhas em 18 ms;
  - 500 mil concluídos guardados não pesam no claim (0,19 a 0,21 ms): o índice parcial fica em 2448 kB, contra
    31 MB de um índice cheio;
  - com 750 mil linhas, o claim com `name = ANY(..)` levou 0,807 ms. O filtro por nome aparece como `Filter`,
    não como condição do índice;
  - 8 processos reivindicando 50 mil jobs não pegaram nenhum duas vezes.
- **Unicidade:**
  - checar e depois inserir deixou passar 15 de 20 enqueues concorrentes da mesma chave. Com um índice único
    parcial e `ON CONFLICT`, passou 1;
  - o segundo enqueue da mesma chave espera o commit do primeiro: 1,99 s no spike, 2,6 s num teste à parte;
  - duas transações que pegam duas chaves em ordem inversa dão deadlock (40P01);
  - no debounce, um índice que cobre `running` perde a chamada que chega durante a execução;
  - o retry de um job `pending` quando já existe um pendente mais novo com a mesma chave dá 23505.
- **Throttle:**
  - com janelas fixas, dois jobs passaram com 0,2 s de intervalo na virada da janela;
  - uma tabela própria com janela deslizante e leitura sem lock antes do upsert fez 14.628 tentativas por
    segundo, com intervalo mínimo de 1,000008 s entre aceitos;
  - o upsert que trava a linha da chave a cada tentativa fez 1.537 por segundo.
- **Bloat:**
  - apagar na conclusão, marcar e apagar depois, ou mover para outra tabela dão quase a mesma vazão; o que pesa
    é a frequência do vacuum;
  - com o autovacuum padrão (naptime de 60 s), o heap foi de 59 para 4757 páginas em 56 s; um VACUUM a cada 5 s
    levou a vazão de 3698 para 4566 tps;
  - uma transação longa com xid em qualquer banco do servidor levou a vazão de 1409 para 327 tps, e o claim
    passou a ler 18.056 buffers e levar 10,3 ms;
  - um papel que não é dono da tabela recebe `WARNING: permission denied to vacuum`, e o comando termina sem
    erro, sem fazer nada.
- **Lease:**
  - uma sessão que segura o lock e é morta solta a linha na hora;
  - com lease de 3 s e um reaper a cada 1 s, o job foi recuperado em cerca de 3,4 s;
  - a conclusão atrasada de quem perdeu o lease, cercada pelo contador, deu `UPDATE 0`;
  - com `fillfactor 70` e sem índice em `lease_until`, 96,9% dos heartbeats foram HOT. Com `lease_until`
    indexado, 0%;
  - o heartbeat em lote (`WHERE id = ANY(..)`) esperou 2,5 s por uma linha travada por outra transação. Com
    `lock_timeout`, o lote inteiro falhou. Com `FOR UPDATE SKIP LOCKED`, levou 3,1 ms e devolveu as outras.
- **NOTIFY:**
  - com 8 clientes, 1 job por transação e `synchronous_commit` ligado: 6688 tps sem NOTIFY e 1860 com. 7 dos 8
    backends esperavam em `Lock(object)`, a trava de commit do servidor que o R18 já descreveu;
  - avisos com o mesmo payload na mesma transação viram um;
  - um trigger por comando dispara até quando o `ON CONFLICT` não insere nada.
- **Tenant (RLS):**
  - sem RLS na tabela da fila, o papel de execução reivindica jobs de todos os tenants;
  - com RLS, a conclusão de um job de outro tenant vira `UPDATE 0` em silêncio, dentro da transação com
    escopo;
  - uma chave única sem o tenant engole em silêncio o job do outro tenant e revela que a chave existe;
  - um limite de jobs simultâneos por tenant só ficou certo com uma tabela de semáforo, ou travando a linha do
    tenant e recontando.
- **O papel de execução do R17** usa `SKIP LOCKED`, advisory lock e `pg_notify` sem grant extra.
- **SQLite 3.45** (o do Python, não o embutido): não tem `FOR UPDATE`. O `UPDATE … RETURNING`, o `ON
  CONFLICT` com índice parcial e o upsert do debounce funcionam.

**Não verificado,** e por isso vira teste de aceitação em [Testes](#testes):

- que o SIGTERM chega ao app como PID 1 na imagem gerada;
- que uma conexão SSE aberta segura o desligamento gracioso do axum;
- o prazo de parada do Coolify;
- o SQLite 3.46.0 embutido no `libsqlite3-sys`;
- se o pool de escopo abre conexão logo no boot;
- o plano do claim com jobs de nomes desconhecidos na frente da fila;
- as vazões, medidas com o host em load de 13 a 22: podem variar até 2×. Os resultados de correção, de lock
  e de plano não dependem da carga.

## Quem usa

- **O dev do app e o agente:** declaram um job, enfileiram na transação do request, e o worker do mesmo
  binário roda.
- **O R20:**
  - o agendador roda nos papéis `worker` e `all`;
  - cada tick enfileira com `unique = "pending"` e a chave do tick;
  - o lease do agendador usa o relógio do banco, como a fila.
- **O R22:** o job do core `rwfw.mail.send`, que renderiza com o `ViewRenderer`.
- **O R26, o R28 e o R29:** o trait `Job`, o snooze e o `ctx.db()`.
- **O R30:** o `stats()`, os estados e os comandos `jobs:*`.
- **O R32:** os campos estáveis do tracing.
- **Os apps:** veja os avisos em [Release](#release).

## O que muda

### 1. Declarar um job

```rust
use rwfw_core::jobs::{job, Failure, Job, JobContext, JobError};
use rwfw_core::sql::{Sql, sql};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Manda o recibo de uma fatura paga.
#[derive(Serialize, Deserialize)]
pub struct SendReceipt {
    pub invoice_id: Uuid,
}

#[job(name = "billing.send_receipt", queue = "mail", unique = "active", key = "{invoice_id}")]
impl Job for SendReceipt {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let id = self.invoice_id;
        let invoice = sql!("SELECT number, email FROM invoices WHERE id = {id}")
            .optional_as::<Invoice>(ctx.db())
            .await?
            .ok_or_else(|| JobError::cancel("the invoice is gone"))?;
        mailer::send(&invoice, ctx.idempotency_key()).await?;   // qualquer erro: retry com backoff
        let now = Sql::now();
        sql!("UPDATE invoices SET receipt_sent_at = {now} WHERE id = {id}")
            .execute(ctx.db())
            .await?;                                         // commit junto com a conclusão do job
        Ok(())
    }

    // opcional: roda quando o job vira dead
    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        let id = self.invoice_id;
        sql!("UPDATE invoices SET receipt_failed = true WHERE id = {id}").execute(ctx.db()).await?;
        Ok(())
    }
}
```

- **O trait é público, e a macro o preenche.** Dá para escrevê-lo à mão e registrar com
  `rwfw_core::jobs::register!(SendReceipt)`:

  ```rust
  pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
      const NAME: &'static str;
      fn options() -> JobOptions { JobOptions::default() }
      fn key(&self) -> Option<String> { None }
      fn run(self, ctx: JobContext) -> impl Future<Output = Result<(), JobError>> + Send;
      fn on_dead(self, ctx: JobContext, failure: Failure)
          -> impl Future<Output = Result<(), JobError>> + Send { async { Ok(()) } }
  }
  ```

- **As chaves do atributo.** A macro confere cada uma na compilação, e uma chave desconhecida é erro.

  | Chave | Padrão | O que é |
  |---|---|---|
  | `name` | obrigatório | nome estável, gravado em cada linha: `[a-z0-9_.:-]`, de 1 a 100 bytes, por convenção `<módulo>.<job>`. Mudar o tipo de lugar não muda o nome. O prefixo `rwfw.` é do framework |
  | `queue` | `"default"` | `[a-z0-9_.-]`, de 1 a 64 bytes. É também o id do aviso em `rwfw.jobs` |
  | `priority` | `0` | `i16`; **maior roda primeiro**, só dentro da fila |
  | `attempts` | `10` | total de execuções, no mínimo 1. Não há "ilimitado" |
  | `backoff` / `backoff_max` | `"15s"` / `"1h"` | exponencial com jitter ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)) |
  | `timeout` | `"5m"` | prazo de cada tentativa, até 24 h |
  | `unique` | — | `"pending"` ou `"active"` ([item 3](#3-unicidade-debounce-e-throttle)) |
  | `debounce` / `max_wait` | — / 10 × `debounce` | não combina com `unique` nem com `throttle` |
  | `throttle` (+ `throttle_drop`) | — | não combina com `unique` nem com `debounce` |
  | `after_dead` | — | só com `unique` ou `debounce`: depois de um dead, segura a chave por esse tempo |
  | `key` | os args inteiros | string de formato sobre os campos (`"{account_id}:{kind}"`), conferida pelo `format!`. Sem ela, a chave é o sha-256 dos args em JSON canônico. Até 200 bytes. Também dá para escrever `fn key(&self)` |
  | `expire_after` | — | o job que ainda espera depois de `run_at + expire_after` vira dead com o motivo `expired` |
  | `sensitive` | `false` | os args nunca aparecem no log nem no CLI, e saem da linha quando o job termina |
  | `unscoped` | — | `unscoped = "billing: contas a cobrar"`: o job roda com `Scope::unscoped(razão)` |
  | `max_snoozes` | `100` | quantos snoozes antes de o snooze contar como falha |

- **A regra de dedupe é uma por tipo** (`unique`, `debounce` ou `throttle`), e o enqueue só pode trocar a
  chave, não a regra. Uma regra por enqueue é como as policies do pg-boss divergiram.
- **O registro é pelo `inventory`,** por `::rwfw_core::__private::inventory`, como o `route!`. A crate do
  módulo precisa estar linkada; o `extern crate mod_x;` que os módulos já pedem resolve (`docs/MODULES.md`).
- **O boot confere:**
  - nome repetido é recusado, com os dois tipos Rust;
  - um nome `rwfw.*` registrado fora das crates do rwfw é recusado;
  - um `after_dead` maior que a retenção dos dead é recusado (a poda cortaria a espera calada).
- **Evolução dos args:** campo novo com `#[serde(default)]`, renomeação com `#[serde(alias)]`. Campo
  desconhecido é ignorado, que é o padrão do serde, então um worker antigo lê args novos. Mudança incompatível
  pede um nome novo (`billing.send_receipt.v2`), e o guia mostra a migração em dois deploys.

### 2. Enfileirar

```rust
// num handler: na transação do request, com o escopo do request (o jeito padrão)
async fn pay(State(state): State<AppState>, db: ScopedDb, Path(id): Path<Uuid>)
    -> Result<Redirect, AppError>
{
    let now = Sql::now();
    sql!("UPDATE invoices SET paid_at = {now} WHERE id = {id}").execute(&db).await?;
    state.jobs.enqueue_in(&db, SendReceipt { invoice_id: id }).await?;   // some se o request voltar atrás
    Ok(Redirect::to("/invoices"))
}

// com opções
state.jobs.enqueue_in(&db, Enqueue::new(Reindex { post_id })
    .delay(Duration::from_secs(600))
    .priority(5)
    .queue("bulk")).await?;

// fora do request: a transação do Scope::begin conhece o escopo
let tx = Scope::new().tenant(account_id).begin(&state.db).await?;    // ScopedTransaction
sql!("UPDATE accounts SET plan = {plan} WHERE id = {account_id}").execute(&tx).await?;
state.jobs.enqueue_in(&tx, Reconcile { account_id }).await?;         // roda como o tenant account_id
tx.commit().await?;

// um comando sozinho, no state.db: escopo vazio, a menos que dado
state.jobs.enqueue(Enqueue::new(Rebuild { day }).scope(Scope::new().tenant(t))).await?;

// vários de uma vez: um comando, chaves em ordem, um aviso
state.jobs.enqueue_many_in(&db, ids.into_iter().map(|id| Index { id })).await?;   // Vec<Enqueued>
```

- **`state.jobs: Jobs`** é um campo novo do `AppState`, um por app, nunca global.
- **As assinaturas:**

  ```rust
  impl Jobs {
      pub async fn enqueue_in<C: JobConnection, J: Job>(&self, conn: &C, job: impl Into<Enqueue<J>>)
          -> Result<Enqueued, QueueError>;
      pub async fn enqueue<J: Job>(&self, job: impl Into<Enqueue<J>>) -> Result<Enqueued, QueueError>;
      pub async fn enqueue_many_in<C: JobConnection, J: Job>(&self, conn: &C,
          jobs: impl IntoIterator<Item = impl Into<Enqueue<J>>>) -> Result<Vec<Enqueued>, QueueError>;
      pub async fn status_in<C: JobConnection>(&self, conn: &C, id: JobId) -> Result<Option<JobInfo>, QueueError>;
      pub async fn cancel_in<C: JobConnection>(&self, conn: &C, id: JobId) -> Result<bool, QueueError>;
      pub async fn stats(&self) -> Result<Vec<QueueStats>, QueueError>;
      pub async fn pause(&self, queue: &str, reason: &str) -> Result<(), QueueError>;
      pub async fn resume(&self, queue: &str) -> Result<(), QueueError>;
  }

  #[must_use]
  #[non_exhaustive]
  pub enum Enqueued {
      New(JobId),
      Duplicate(JobId),                            // unique: um job com a chave existe; nada mudou
      Merged(JobId),                               // debounce ou throttle: o pendente levou estes args
      Throttled { until: DateTime<Utc> },          // throttle_drop: nada entrou
      HeldByDead { dead: JobId, until: DateTime<Utc> },  // after_dead: a chave está presa
  }
  impl Enqueued { pub fn id(&self) -> Option<JobId>; pub fn is_new(&self) -> bool; }
  ```

- **O builder `Enqueue::new(job)`:** `.delay(Duration)`, `.run_at(DateTime<Utc>)`, `.priority(i16)`,
  `.queue(&str)`, `.attempts(u32)`, `.timeout(Duration)`, `.key(impl Display)`, `.scope(Scope)` e
  `.expire_after(Duration)`. O `From<J: Job>` deixa passar o struct puro. `attempts` e `timeout` dados aqui
  ficam gravados na linha; sem eles, valem os do tipo na hora de rodar, então uma correção no código durante
  um incidente alcança o que já está na fila.
- **`JobConnection` é selado.** Vale para o `ScopedDb`, a `ScopedTransaction`, a `DatabaseTransaction`, a
  `DatabaseConnection` e as referências a eles. Um `#[diagnostic::on_unimplemented]` diz quais são.
- **`enqueue_many_in`** faz um comando só, com as chaves ordenadas, para duas chamadas concorrentes não
  darem deadlock. Um aviso por fila.
- **Conferido antes do SQL,** para a transação de quem chama continuar inteira (a regra do R18):
  - os args acima de `jobs.max_args_bytes` (64 KB): "guarde numa tabela e passe o id";
  - a chave acima de 200 bytes;
  - uma fila que nenhum job registrado nomeia e que não está em `jobs.queues`, porque nenhum processo a serviria;
  - a fonte sem escopo ([item 4](#4-o-escopo-do-tenant));
  - a fila acima de `max_backlog` ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)).
- **`QueueError` é `#[non_exhaustive]`.** O `From<QueueError> for AppError` passa o `Database` pelo
  `From<DbErr>`, como o `BusError`. Dentro de uma transação, um erro do banco já a abortou: propague com `?`.
- **As armadilhas, que o guia diz:**
  - `state.jobs.enqueue(..)` dentro de um handler que grava pelo `ScopedDb` pode rodar o job antes do commit,
    e o job não ver a linha. Use `enqueue_in(&db, ..)`, como no `bus.publish`;
  - um enqueue com chave dentro de uma transação longa faz os outros enqueues da mesma chave esperarem o
    commit;
  - duas transações que enfileiram chaves em ordem inversa podem dar deadlock (40P01). Enfileire em ordem, ou
    use `enqueue_many_in`. O 40P01 vira uma mensagem que explica isso.

### 3. Unicidade, debounce e throttle

**A chave** fica em colunas separadas: `(name, tenant_id, unique_key)`. O tenant entra sempre, porque ids não
são únicos entre tenants. `tenant_id` vazio quer dizer sem tenant, como o `rwfw_tenant_id()` do R17, e assim o
índice não precisa de expressão e é o mesmo no SQLite.

**O segundo enqueue de uma chave, conforme o estado do primeiro job:**

| Regra | primeiro em `scheduled`/`available` | primeiro em `running` | primeiro em `completed`/`cancelled` | primeiro em `dead` |
|---|---|---|---|---|
| sem regra | `New` | `New` | `New` | `New` |
| `unique = "pending"` | `Duplicate(primeiro)` | `New`: a mudança que chegou durante a execução não se perde | `New` | `New`, ou `HeldByDead` dentro do `after_dead` |
| `unique = "active"` | `Duplicate` | `Duplicate`: a mudança durante a execução é descartada (o guia diz) | `New` | `New` ou `HeldByDead` |
| `debounce = d` | `Merged(primeiro)`: args trocados; se ainda `scheduled`, `run_at = min(agora + d, primeiro + max_wait)` | `New`, com `run_at = agora + d` | `New` | `New` ou `HeldByDead` |
| `throttle = p` (juntar) | `Merged(pendente)`: args trocados, horário mantido | `New` no próximo slot | `New` no próximo slot | `New` no próximo slot |
| `throttle = p, throttle_drop` | `Throttled { until }` se um job foi aceito há menos de `p` | o mesmo | o mesmo | o mesmo |

- **`unique = "pending"`** é "no máximo um esperando; um pode estar rodando ao mesmo tempo" (o `short` do
  pg-boss, o `ShouldBeUniqueUntilProcessing` do Laravel). **`"active"`** é "nunca dois ao mesmo tempo, e
  nenhum esperando enquanto um roda" (o `exclusive` do pg-boss).
- **O debounce** roda `d` depois da última chamada de uma rajada, e no máximo `max_wait` depois da primeira.
  1000 chamadas viram uma linha com os últimos args. Uma chamada durante a execução cria um job novo, então a
  última mudança nunca se perde. O índice do debounce cobre só `scheduled` e `available`: um índice que cobre
  `running` perde essa chamada.
- **O throttle espaça os `run_at`, não as execuções.** Um job aceito marca o próximo slot em `run_at + p`. Um
  retry com backoff menor que `p`, o atraso do stager e a espera por um slot livre não respeitam o período; o
  guia diz isso.
  - **Juntar (o padrão):** a chamada dentro da janela vira, ou atualiza, um job pendente no próximo slot, e a
    última mudança sempre roda. O custo é travar a linha da chave em todo enqueue, até o commit de quem
    enfileira: 1.537 tentativas por segundo numa chave só.
  - **`throttle_drop`:** uma chamada por janela entra, e as outras voltam `Throttled { until }`. A recusa é
    decidida por uma leitura sem lock: 14.628 por segundo.
- **`after_dead = "1h"`:** durante uma hora depois que um job com a chave morreu, o enqueue devolve
  `HeldByDead { dead, until }`. Depois, volta a criar. Um defeito permanente vira um ciclo por janela (as
  tentativas, o dead, o `error`, a espera), e uma falha passageira longa se resolve sem operador. É o que
  para o laço do Bravas e do `reconcile` do lettrebox. O guia pede `after_dead` em todo job que um poller
  enfileira a partir do estado do domínio.
- **A volta a um estado que segura a chave.** O retry, o release ou o resgate de um job `pending` quando já
  existe um pendente mais novo com a mesma chave daria 23505. O worker trata esse erro e grava `cancelled`,
  com o motivo "superseded by job N": o mais novo tem os args mais novos. O `jobs:retry` de um dead cuja
  chave está ocupada recusa e diz qual job a segura.
- **O SQL,** no Postgres. O SQLite usa as mesmas formas, sem `FOR UPDATE` e com `last_insert_rowid()` no lugar
  do `xmax`. Todo horário sai de `COALESCE($now, now())` ([item 7](#7-o-sql-do-worker)).

  ```sql
  -- sem regra, unique e after_dead: nunca checar e depois inserir
  INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id, scope_values,
                                unique_key, unique_mode, run_at, expires_at, max_attempts, timeout_ms,
                                sensitive, created_at)
  SELECT $name, $queue,
         CASE WHEN $run_at <= COALESCE($now, now()) THEN 'available' ELSE 'scheduled' END,
         $priority, $args, $tenant, $user, $values, $key, $mode, $run_at, $expires,
         $max_attempts, $timeout_ms, $sensitive, COALESCE($now, now())
   WHERE ($explicit OR NULLIF(current_setting('rwfw.tenant_id', true), '') IS NULL
                    OR current_setting('rwfw.tenant_id', true) = $tenant)      -- guarda do tenant
     AND NOT EXISTS (SELECT 1 FROM public.rwfw_jobs d                           -- só com after_dead
                      WHERE d.state = 'dead' AND d.name = $name AND d.tenant_id = $tenant
                        AND d.unique_key = $key
                        AND d.finished_at > COALESCE($now, now()) - make_interval(secs => $after_dead))
  ON CONFLICT DO NOTHING
  RETURNING id, state;
  -- nenhuma linha: uma leitura diz se foi Duplicate, HeldByDead ou a guarda do tenant. Se quem segurava
  -- a chave terminou entre os dois comandos, o INSERT se repete, até 3 vezes.

  -- debounce
  INSERT INTO public.rwfw_jobs (.., state, run_at, run_by, unique_key, unique_mode, ..)
  VALUES (.., 'scheduled', COALESCE($now, now()) + $wait, COALESCE($now, now()) + $max_wait, $key, 'pending', ..)
  ON CONFLICT (name, tenant_id, unique_key)
     WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available')
  DO UPDATE SET args   = EXCLUDED.args,
                run_at = CASE WHEN rwfw_jobs.state = 'scheduled'
                              THEN LEAST(EXCLUDED.run_at, rwfw_jobs.run_by) ELSE rwfw_jobs.run_at END
  RETURNING id, (xmax = 0) AS inserted;

  -- throttle, juntando (o padrão), na transação de quem enfileira
  INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
  VALUES ($name, $tenant, $key, $epoch)
  ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = rwfw_job_throttles.next_at
  RETURNING next_at;                                  -- trava a linha da chave até o commit
  -- run_at := max(agora, next_at); upsert pendente que mantém o run_at e troca os args
  -- só quando inseriu: UPDATE rwfw_job_throttles SET next_at = run_at + período

  -- throttle_drop
  SELECT next_at FROM public.rwfw_job_throttles
   WHERE name = $name AND tenant_id = $tenant AND unique_key = $key;   -- sem lock: > agora → Throttled
  INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
  VALUES ($name, $tenant, $key, COALESCE($now, now()) + $period)
  ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = EXCLUDED.next_at
   WHERE rwfw_job_throttles.next_at <= COALESCE($now, now())
  RETURNING next_at;                                  -- nenhuma linha → Throttled; senão, o INSERT do job
  ```

  O `ON CONFLICT DO NOTHING` sem alvo cobre os dois índices únicos. O `DO NOTHING` não grava versão de linha
  numa duplicata, o que importa quando um poller enfileira a mesma chave a cada poucos segundos. Um rollback
  de quem enfileira desfaz o job e a janela do throttle juntos.

### 4. O escopo do tenant

**A regra: o job roda no escopo da conexão que o enfileirou.**

| Enfileirado por | O job roda com |
|---|---|
| o `ScopedDb` de um request | o escopo do request: tenant, usuário e as chaves `app.*` |
| o `ctx.db()` de outro job | o escopo do job pai |
| uma `ScopedTransaction` (o `Scope::begin`) | o escopo dela |
| uma transação crua ou o `state.db` | o escopo vazio, que no Postgres não vê nenhuma linha protegida, como a própria conexão |
| qualquer um, com `.scope(s)` | `s` |
| uma fonte `unscoped` (uma rota admin), sem `.scope(..)` | recusado, a não ser que o job seja `#[job(unscoped = "..")]` |
| qualquer um, num job `#[job(unscoped = "razão")]` | `Scope::unscoped(razão)` |

- **`Scope::begin` passa a devolver `ScopedTransaction`.** Ela faz `Deref` para `DatabaseTransaction`,
  implementa `ConnectionTrait`, `TransactionTrait` e `StreamTrait`, e tem `commit()`, `rollback()` e
  `scope()`. Quem passa `&tx` para uma função que pede `&DatabaseTransaction` continua compilando pela
  coerção do `Deref`. Só quebra o código que escreve o tipo `DatabaseTransaction` na variável. Nenhum app usa
  `Scope` hoje (grep em `~/code`; o único acerto é o `Scope` do openidconnect no api-broker).
- **A fonte unscoped é recusada** porque a razão é `&'static str` e não volta de uma linha, e o R17 quer
  cada uso de `unscoped` achável por grep onde ele roda.
- **O que fica gravado:** `tenant_id`, `user_id` e as chaves `app.*` (`scope_values`, jsonb). Na execução,
  viram um `Scope` pelo `Scope::restore(..)`, `pub(crate)`, que confere cada chave com a regra `app.` e
  transforma uma chave ruim num dead. Por dentro, o `Scope` passa a guardar as chaves como
  `Cow<'static, str>`; o `set(&'static str, ..)` e o `get(&str)` públicos não mudam.
- **A guarda do tenant no INSERT, no Postgres.** O INSERT só passa se o `rwfw.tenant_id` da sessão estiver
  vazio, for igual ao tenant do job, ou se o escopo vier de `.scope(..)`. Ela pega a `ScopedTransaction`
  passada adiante como `&DatabaseTransaction`, onde o tipo perde o escopo: "this transaction has tenant 7,
  and job `x` would run without one". É o que o `WITH CHECK` de uma RLS daria, sem RLS na tabela.
- **Isso segue o R17:** "o tenant não viaja escondido num task-local". Ele viaja na linha do job.

### 5. Rodar um job

```rust
impl JobContext {
    pub fn state(&self) -> &AppState;          // config, bus, view, clock, state.jobs
    pub fn db(&self) -> &ScopedDb;             // a transação do job, com o escopo do job
    pub fn scope(&self) -> &Scope;
    pub fn id(&self) -> JobId;
    pub fn name(&self) -> &'static str;
    pub fn queue(&self) -> &str;
    pub fn attempt(&self) -> u32;              // começa em 1
    pub fn max_attempts(&self) -> u32;
    pub fn is_last_attempt(&self) -> bool;
    pub fn enqueued_at(&self) -> DateTime<Utc>;
    pub fn idempotency_key(&self) -> String;   // "{name}:{id}", igual em todas as tentativas
    pub fn cancelled(&self) -> impl Future<Output = ()> + Send;   // desligamento, cancelamento ou lease
    pub fn is_cancelled(&self) -> bool;
    pub fn cancel_reason(&self) -> Option<CancelReason>;
}
```

**`ctx.db()` é um `ScopedDb` montado para o job,** com as mesmas regras do request (R17):

- no Postgres, abre a transação no primeiro uso, no pool dos jobs, com o escopo do job. O `db.begin()` dentro
  dela é um savepoint, e o `db.commit()` no meio termina o que foi feito até ali;
- **quando o `run` devolve `Ok`, o worker grava a conclusão cercada nessa mesma transação e faz o commit.** Se a
  cerca não acha a linha (o lease se perdeu e outra tentativa é dona do job), o worker faz rollback, e os
  efeitos de banco da tentativa velha somem. São efeitos de banco exatamente uma vez, para jobs cujos efeitos
  estão todos no banco;
- no `Err`, no pânico, no timeout, no snooze e no cancel, a transação volta atrás. Para guardar alguma coisa e
  ainda assim devolver o erro, chame `ctx.db().commit()` antes;
- um job que nunca chama `ctx.db()` não segura conexão enquanto roda, e a conclusão vai pelo pool de controle;
- no SQLite não há transação, como no `ScopedDb` do request: cada comando faz commit, e a conclusão é um
  comando à parte;
- o guia pede para abrir o `ctx.db()` depois das chamadas HTTP, não antes. Uma transação que escreve e depois
  espera segura o horizonte do vacuum e deixa todo claim mais lento.

**Os resultados.** O `run` devolve `Result<(), JobError>`. O `JobError` não implementa `std::error::Error`, de
propósito, para o `?` funcionar com qualquer erro por `From<E: Into<anyhow::Error>>`.

| Devolvido | Estado depois | Gasta tentativa | Notas |
|---|---|---|---|
| `Ok(())` | `completed` | — | cercado, na transação do job |
| `Err(e)` (qualquer `?`) | `scheduled` em `agora + backoff(tentativa)`, ou `dead` quando acabam | sim | `last_error` guarda a mensagem, cortada em 4 KB |
| `JobError::retry_in(d, e)` | `scheduled` em `agora + d` | sim | para um `Retry-After` |
| `JobError::fatal(e)` | `dead` na hora, com `on_dead` | sim | sem mais tentativas |
| `JobError::snooze(d)` | `scheduled` em `agora + d` | **não** | depois de `max_snoozes`, o snooze conta como falha. É o `Aguardar` do api-broker |
| `JobError::cancel(motivo)` | `cancelled` | — | sem alarme e sem `on_dead` ("a fatura foi apagada") |
| pânico | como `Err` | sim | cada tentativa roda no seu `tokio::spawn`, e o `JoinError::is_panic` vira "panicked: <mensagem>" |
| timeout | como `Err` | sim | "timed out after 5m" ([item 9](#9-o-worker-em-execução)) |
| args que não decodificam | `scheduled` em +60 s, até 10 vezes, depois `dead` sem `on_dead` | não | cobre o rolling deploy em que um worker antigo conhece o nome mas não um campo novo |

**`on_dead`** é um job interno durável, `rwfw.dead_hook`, enfileirado na mesma transação que marca o dead, na
fila do job. Ganha retries como qualquer job, e o estado final do domínio não depende do último `catch`.

- Só existe para os tipos que definem `on_dead`.
- Roda com o escopo do job morto. O `Failure` traz `reason()` (`Exhausted`, `Fatal`, `Expired`,
  `LostTooOften`, `#[non_exhaustive]`), `error()` e `attempt()`.
- Não roda para args que não decodificam nem para nomes desconhecidos: não há como montar o `self`.
- Num job `sensitive`, os args saem da linha morta depois que o hook termina. Um job sensível morto, por isso,
  não volta pelo `jobs:retry`.

### 6. O esquema

**Estados e transições:**

| De | Para | Por |
|---|---|---|
| (enqueue) | `available` (pronto agora) ou `scheduled` (depois) | `enqueue_in`, `enqueue` |
| `scheduled` | `available` | o stager, quando `run_at <= agora` |
| `available` | `running` | o claim: `attempt + 1`, `runs + 1`, `worker_id`, `lease_until` |
| `running` | `completed` | `Ok`, cercado |
| `running` | `scheduled` | erro com tentativas sobrando, `retry_in`, snooze; o reaper num lease vencido |
| `running` | `available` | o release no desligamento: não gasta tentativa até `max_releases` |
| `running` | `dead` | tentativas acabadas, `fatal`, `losses` no teto, args que não decodificam |
| `running` | `cancelled` | `JobError::cancel`, ou superado por um pendente mais novo da mesma chave |
| `scheduled`/`available` | `dead` | o prazo de vida (`expires_at`), ou o nome que nenhum worker conhece |
| `scheduled`/`available` | `cancelled` | `cancel_in`, `jobs:cancel` |
| `running` | (cancelamento pedido) | `cancel_in` grava `cancel_requested_at`, e o heartbeat dispara o token do job |
| `dead`/`cancelled` | `available` | `jobs:retry`: `attempt = 0`; recusado se outro job segura a chave ou se os args saíram |
| `completed`/`cancelled`/`dead` | (apagado) | a retenção |

**A migration do core `202612110001_create_rwfw_jobs`,** com `.sqlite.sql` e `.down.sql:`

```sql
CREATE TABLE public.rwfw_jobs (
    id                  BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    name                TEXT NOT NULL,
    queue               TEXT NOT NULL,
    state               TEXT NOT NULL,
    priority            SMALLINT NOT NULL DEFAULT 0,
    args                JSONB,                         -- NULL depois que um job sensível termina
    tenant_id           TEXT NOT NULL DEFAULT '',      -- '' = sem tenant
    user_id             TEXT,
    scope_values        JSONB,                         -- {"app.condominio": "…"}
    unique_key          TEXT,
    unique_mode         TEXT,                          -- 'pending' ou 'active'
    run_at              TIMESTAMPTZ NOT NULL,
    run_by              TIMESTAMPTZ,                   -- teto do debounce
    expires_at          TIMESTAMPTZ,
    attempt             INTEGER NOT NULL DEFAULT 0,    -- conta para o teto de tentativas
    runs                INTEGER NOT NULL DEFAULT 0,    -- todo claim; a cerca
    releases            INTEGER NOT NULL DEFAULT 0,
    losses              INTEGER NOT NULL DEFAULT 0,
    snoozes             INTEGER NOT NULL DEFAULT 0,
    max_attempts        INTEGER,                       -- só quando dado no enqueue
    timeout_ms          INTEGER,                       -- idem
    worker_id           TEXT,
    attempted_at        TIMESTAMPTZ,
    lease_until         TIMESTAMPTZ,                   -- sem índice: o heartbeat fica HOT
    cancel_requested_at TIMESTAMPTZ,
    sensitive           BOOLEAN NOT NULL DEFAULT false,
    last_error          TEXT,
    dead_reason         TEXT,
    created_at          TIMESTAMPTZ NOT NULL,
    finished_at         TIMESTAMPTZ,
    CONSTRAINT rwfw_jobs_state CHECK (state IN
        ('scheduled', 'available', 'running', 'completed', 'dead', 'cancelled')),
    CONSTRAINT rwfw_jobs_unique_mode CHECK (unique_mode IN ('pending', 'active'))
) WITH (fillfactor = 70, autovacuum_vacuum_scale_factor = 0.01, autovacuum_vacuum_threshold = 1000,
        autovacuum_analyze_scale_factor = 0.02);

CREATE INDEX rwfw_jobs_claim    ON public.rwfw_jobs (queue, priority DESC, run_at, id) WHERE state = 'available';
CREATE INDEX rwfw_jobs_due      ON public.rwfw_jobs (run_at) WHERE state = 'scheduled';
CREATE INDEX rwfw_jobs_running  ON public.rwfw_jobs (worker_id, id) WHERE state = 'running';
CREATE INDEX rwfw_jobs_finished ON public.rwfw_jobs (state, finished_at)
    WHERE state IN ('completed', 'dead', 'cancelled');
CREATE INDEX rwfw_jobs_expiring ON public.rwfw_jobs (expires_at)
    WHERE expires_at IS NOT NULL AND state IN ('scheduled', 'available');
CREATE UNIQUE INDEX rwfw_jobs_unique_pending ON public.rwfw_jobs (name, tenant_id, unique_key)
    WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available');
CREATE UNIQUE INDEX rwfw_jobs_unique_active ON public.rwfw_jobs (name, tenant_id, unique_key)
    WHERE unique_mode = 'active' AND state IN ('scheduled', 'available', 'running');
CREATE INDEX rwfw_jobs_dead_key ON public.rwfw_jobs (name, tenant_id, unique_key, finished_at)
    WHERE unique_key IS NOT NULL AND state = 'dead';

CREATE TABLE public.rwfw_job_queues (
    name          TEXT PRIMARY KEY,
    paused_at     TIMESTAMPTZ,
    paused_reason TEXT,
    worked_at     TIMESTAMPTZ,    -- último heartbeat de um worker que serve a fila
    worked_by     TEXT,           -- "{env}/{bus.channel}" desse worker
    waiting       BIGINT,         -- a última contagem, até max_backlog + 1
    sampled_at    TIMESTAMPTZ
);

CREATE TABLE public.rwfw_job_throttles (
    name       TEXT NOT NULL,
    tenant_id  TEXT NOT NULL,
    unique_key TEXT NOT NULL,
    next_at    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (name, tenant_id, unique_key)
);
```

- **Por que esses índices:**
  - o claim lê só o índice parcial de `available`, na ordem exata do `ORDER BY` do claim;
  - os jobs futuros ficam em `scheduled`, com índice próprio, para o claim não atravessá-los;
  - `lease_until` fica sem índice, para o heartbeat ser HOT; o reaper usa `(worker_id, id) WHERE running`;
  - nenhuma coluna de horário tem `DEFAULT`: o SQL grava o horário pelo `COALESCE($now, now())`.
- **O nome vai qualificado por `public.`** no DDL e nas consultas, como o ledger (`public.rwfw_migrations`),
  por causa do achado do R17 sobre o `search_path`.
- **Os grants não pedem código.** O `prepare` do R17 dá ao papel de execução e ao papel unscoped SELECT,
  INSERT, UPDATE e DELETE nas tabelas novas, pelos `ALTER DEFAULT PRIVILEGES`.
- **O gêmeo do SQLite** tem a mesma forma: `INTEGER PRIMARY KEY AUTOINCREMENT`, que nunca reusa um id (então
  uma cerca velha nunca acerta um job novo), horários `TEXT` pelo `Sql::time`, args `TEXT`, booleanos
  `INTEGER`, os mesmos `CHECK`s e índices parciais, sem parâmetros de armazenamento.
- **O down** apaga as três tabelas.
- **O corpo do Postgres congela depois do release** (o checksum cobre). O R28, o R29 e o R32 acrescentam as
  colunas deles em migrations próprias; um `ADD COLUMN` sem default é só catálogo.
- **Sem a tabela no boot:** o papel `worker` recusa subir com "run migrate", e o enqueue devolve
  `QueueError::NotMigrated`.

### 7. O SQL do worker

**O relógio.** Todo horário da fila sai de `COALESCE($now, now())`. O `$now` é o `state.clock.now()` só quando
o relógio é o de teste (`is_controlled()`). Em produção vale o relógio do banco: o lease e o reaper comparam
horários escritos por instâncias diferentes, e a diferença entre os relógios delas não entra. Os testes
continuam com o `travel`. O driver do SQLite sempre passa o `$now`.

**Claim,** por fila, só quantos jobs vão começar agora:

```sql
WITH next AS MATERIALIZED (
  SELECT id FROM public.rwfw_jobs
   WHERE state = 'available' AND queue = $1 AND name = ANY($2)    -- os nomes que este binário conhece
   ORDER BY priority DESC, run_at, id
   LIMIT $3                                                        -- os slots livres da fila
   FOR UPDATE SKIP LOCKED)
UPDATE public.rwfw_jobs j
   SET state = 'running', attempt = j.attempt + 1, runs = j.runs + 1, worker_id = $4,
       attempted_at = COALESCE($5, now()), lease_until = COALESCE($5, now()) + make_interval(secs => $6)
  FROM next WHERE j.id = next.id
RETURNING j.id, j.name, j.args, j.tenant_id, j.user_id, j.scope_values, j.attempt, j.runs,
          j.max_attempts, j.timeout_ms, j.expires_at, j.created_at, j.sensitive,
          j.snoozes, j.releases, j.losses;
```

- O `LIMIT` igual aos slots livres não deixa job reivindicado esperando sem heartbeat: o bug latente do lote
  de 10 do lettrebox.
- O `name = ANY($2)` faz um binário antigo, num rolling deploy, nunca pegar um nome que não conhece.
- O `MATERIALIZED` é a cerca de otimização que o Oban precisou (#652).
- A fila pausada é pulada antes do claim, pela leitura de `rwfw_job_queues`; o claim não tem join.
- Um job reivindicado com o prazo de vida vencido vira `dead(expired)` sem rodar.
- No SQLite: `UPDATE … WHERE id IN (SELECT … LIMIT $3) RETURNING …`. As escritas são em série, então dois
  processos no mesmo arquivo nunca pegam a mesma linha.

**Stager e próximo devido:**

```sql
WITH due AS MATERIALIZED (
  SELECT id FROM public.rwfw_jobs
   WHERE state = 'scheduled' AND run_at <= COALESCE($1, now())
   ORDER BY run_at LIMIT 1000 FOR UPDATE SKIP LOCKED)
UPDATE public.rwfw_jobs j SET state = 'available' FROM due WHERE j.id = due.id
RETURNING j.queue;

SELECT min(run_at) FROM public.rwfw_jobs WHERE state = 'scheduled';   -- Index Only Scan
```

As filas promovidas acordam localmente e são publicadas em `rwfw.jobs`, para as outras instâncias. O worker
dorme até o menor entre o próximo devido e o poll, então um job atrasado ou um retry começa na hora.

**Heartbeat,** um por processo a cada `heartbeat_secs`, no pool de controle:

```sql
WITH mine AS (
  SELECT id FROM public.rwfw_jobs
   WHERE state = 'running' AND worker_id = $1 AND id = ANY($2)
   FOR UPDATE SKIP LOCKED)
UPDATE public.rwfw_jobs j SET lease_until = COALESCE($3, now()) + make_interval(secs => $4)
  FROM mine WHERE j.id = mine.id
RETURNING j.id, j.cancel_requested_at IS NOT NULL AS cancel;
```

- Uma linha travada por outra transação (uma conclusão no meio do commit, um `cancel_in`, o CLI) é pulada.
  Pulada quer dizer "não confirmada neste ciclo", não "lease perdido". O heartbeat não espera ninguém: sem o
  `SKIP LOCKED`, uma única transação lenta congelaria o heartbeat de todos os jobs da instância.
- Para os ids que não voltaram, uma leitura sem lock diz se a linha ainda é `running` com o meu `worker_id` e o
  meu `runs`. Se não é, o lease se perdeu: o token do job dispara e sai um `warn`.
- `cancel = true` também dispara o token.
- O mesmo heartbeat grava `worked_at` e `worked_by` nas filas que o processo serve.

**Transições cercadas.** Toda transição depois do claim leva
`WHERE id = $id AND runs = $runs AND state = 'running' AND worker_id = $me`:

```sql
UPDATE public.rwfw_jobs
   SET state = 'completed', finished_at = COALESCE($now, now()), worker_id = NULL, lease_until = NULL,
       args = CASE WHEN sensitive THEN NULL ELSE args END
 WHERE id = $id AND runs = $runs AND state = 'running' AND worker_id = $me;
```

- `runs` só sobe, a cada claim. A cerca nunca usa `attempt`, que o snooze e o release devolvem.
- Nenhuma linha quer dizer uma tentativa velha: o resultado é descartado, a transação do `ctx.db()` volta
  atrás, e sai um `warn`.

**Reaper,** na manutenção, a cada `heartbeat_secs`:

```sql
SELECT id, name, attempt, runs, losses, max_attempts, unique_key FROM public.rwfw_jobs
 WHERE state = 'running' AND lease_until < COALESCE($1, now())
 ORDER BY id LIMIT 100 FOR UPDATE SKIP LOCKED;
```

Em Rust, cada linha vai para `scheduled` em `agora + backoff`, com `losses + 1` e `last_error = "lease lapsed:
worker <id> stopped renewing it"`, ou para `dead`. Um nome que este binário não conhece usa o backoff e as
tentativas padrão da config. No SQLite, o reaper nunca colhe os jobs do próprio processo.

**Prazo de vida, poda e órfãos,** na manutenção, em lotes de 1000, uma transação por lote:

- **prazo:** `state IN ('scheduled','available') AND expires_at < agora`, pelo `rwfw_jobs_expiring`, para
  `dead(expired)` com `on_dead`. A expiração continua durante uma pausa; o guia diz;
- **poda:** por estado terminal,
  `DELETE … WHERE id IN (SELECT id … WHERE state = $s AND finished_at < $corte ORDER BY finished_at LIMIT
  1000 FOR UPDATE SKIP LOCKED)`, repetindo enquanto os lotes voltam cheios, por até 10 s por rodada. As linhas
  de throttle com `next_at` de mais de um dia também saem;
- **nomes órfãos:** a varredura olha a frente de cada fila, os 1000 primeiros na ordem do claim, que é onde um
  órfão atrasa o claim. Um nome que este binário não conhece, esperando há mais de 10 min, dá `warn`; há mais
  de 24 h, vira `dead(unknown_kind)`. Os dois prazos são configuráveis.

**Stats,** por fila, limitados:

```sql
SELECT count(*) FROM (SELECT 1 FROM public.rwfw_jobs
                       WHERE state = 'available' AND queue = $q LIMIT $max_backlog + 1) s;
SELECT run_at FROM public.rwfw_jobs WHERE state = 'available' AND queue = $q
 ORDER BY priority DESC, run_at, id LIMIT 1;          -- a espera de quem está na frente
```

### 8. Acordar

- **O enqueue publica o aviso na mesma transação:** `state.bus.publish_in(conn, Message::new("rwfw.jobs",
  queue))`, só quando o job entrou `available`. Um job atrasado, um debounce e um merge não avisam: o timer do
  próximo devido os acha. O payload é constante por fila, então vários enqueues numa transação viram um aviso.
- **O worker assina `rwfw.jobs`.** O `Delivery::Message(m)` acorda a fila `m.id()`, e o `Delivery::Gap`
  acorda todas. Os despertares passam por um `tokio::sync::Notify` por fila, então uma rajada de avisos faz um
  claim por fila.
- **O poll de reserva sempre roda:** a cada `poll_secs` (5 s) com jitter de 10%, mais o timer do próximo
  devido. Toda biblioteca mantém um, e o pg-boss teve ouvinte meio aberto (#850). O release, o stager e o
  `jobs:retry` também publicam.
- **O custo, e por que a spec contraria o spike.** Uma transação que faz NOTIFY pega a trava de commit do
  servidor. Com 8 clientes, 1 job por transação e `synchronous_commit` ligado, a vazão caiu de 6688 para 1860
  tps. O spike recomendou commitar sem NOTIFY e acordar por fora. A spec mantém o aviso na transação porque:
  - a alternativa medida que não perde vazão é um aviso fora da transação, depois do commit. Isso só funciona
    onde o rwfw vê o commit (no fim do `ScopedDb` e do job), não numa `Scope::begin` nem numa transação crua,
    e uma queda entre o commit e o aviso perde o aviso. É a escolha que o R18 recusou para o barramento;
  - os números são do pior caso, um job por transação sem mais nada. Num request real, o job entra numa
    transação que já grava e já faz fsync, e os apps de hoje enfileiram dezenas de jobs por minuto, não
    milhares por segundo. A taxa de enqueue dos apps não foi medida, e o guia diz isso;
  - a latência importa: 77 s para o push da Vizzita.

  **As saídas:**
  - `jobs.notify: false` deixa só o poll, para quem medir o custo;
  - **o disjuntor:** com a fila de avisos do servidor acima de 50%, o enqueue para de avisar até ela cair
    abaixo de 25%, com um `warn` por minuto. Com a fila cheia, todo commit que notifica falharia com 54000 (o
    R18), e o aviso é dispensável, porque o poll cobre. A leitura vem do heartbeat do barramento quando o
    processo ouve; num processo que não ouve (um `web` sem assinatura), a fila lê
    `pg_notification_queue_usage()` a cada 30 s pelo pool do app.
- **O efeito entre apps:** a trava é do servidor inteiro, então o NOTIFY do enqueue de um app põe em série os
  commits que notificam de outros apps no mesmo Postgres. O guia diz, com o `jobs.notify: false`.
- **SQLite:** o barramento em memória entrega na hora do publish, antes do commit. Não faz mal aqui: o claim
  espera a única conexão do pool, então vê a linha depois do commit, ou nada depois de um rollback.
- **PgBouncer em modo transação sem `bus.listen_url`:** o worker loga uma vez "the bus is not listening; jobs
  poll every 5s" e segue no poll.

### 9. O worker em execução

- **`jobs::Worker::start(state: AppState) -> WorkerHandle`** sobe um supervisor por processo. O
  `process::run`, o `rwfw-tauri` e o `TestJobs::start_worker` o chamam; um `main` próprio também pode.
- **O supervisor:**
  - tem um `worker_id` = `{hostname}:{pid}:{6 letras}`;
  - roda o laço de cada fila, o heartbeat e a manutenção, todos dentro de `state.clock.clone().scope(..)`;
  - guarda só referências fracas ao `AppState`, como o ouvinte do R18, e para quando o banco some (SQLSTATE
    3D000) ou o pool fecha. Um `TestApp` que apaga o banco não deixa o worker em laço;
  - num outro erro, reinicia com espera de 1 s a 30 s e um `warn` por queda. Nunca para calado;
  - mostra o estado no `/health`.
- **As filas:** um processo roda todas as filas que algum job registrado nomeia, mais as de `jobs.queues`.
  - A concorrência é por fila: `jobs.queues.<nome>`, ou `jobs.concurrency` (5) para as outras.
  - Uma fila listada com 0 não roda neste processo. É assim que se divide um deploy.
  - O urgente vai numa fila própria com slots próprios; a prioridade só ordena dentro da fila (a porta da
    Vizzita antes dos seeds).
- **O laço de cada fila:**
  1. espera o aviso, o poll, o timer do próximo devido, um slot livre ou o desligamento;
  2. pula se a fila está pausada;
  3. roda o stager;
  4. reivindica os slots livres e sobe uma tarefa por job;
  5. se o claim encheu os slots, tenta de novo quando um liberar.
- **Os pools, no Postgres:** o worker tem pools próprios que nunca atendem requests, montados com as opções
  do pool do app (agem como o papel de execução, como o ouvinte do R18):
  - **o de controle,** com 2 conexões (`application_name=rwfw_jobs`): claim, heartbeat, transições e
    manutenção. Nenhum handler o pega, então o heartbeat não espera na fila dos requests;
  - **o dos jobs,** do tamanho da soma das concorrências, para o `ctx.db()`. Abre conexões sob demanda.

  No SQLite tudo divide a única conexão do app.
- **O timeout de cada tentativa:**
  - no prazo, a tarefa é abortada, e o future cai no próximo `.await`;
  - a transição espera a tarefa terminar. Se ela não terminou 10 s depois do abort, é código bloqueante: sai
    um `error` ("job #42 (reports.build) ignored its timeout for 10s; it is blocking a thread: move it to
    spawn_blocking"), o slot continua ocupado (a thread está mesmo ocupada), e o heartbeat para de renovar
    esse job, para o lease vencer e o job ser tentado em outro lugar;
  - nem o timer do tokio nem o `tokio::time` seguem o relógio de teste.
- **O lease:** 60 s, renovado a cada 15 s. O boot exige `heartbeat_secs <= lease_secs / 2`. A vitalidade
  (lease) é separada do prazo da tentativa (timeout).
- **A auto-cerca, só no Postgres:** um job cuja linha não foi confirmada por `lease_secs - heartbeat_secs`
  (o banco ou a rede caíram) recebe o token com o motivo `LeaseMayBeLost`; quando o lease vence, a tarefa é
  abortada, porque outra instância pode já estar rodando o job. A conclusão dela é cercada de qualquer jeito.
  No SQLite não há auto-cerca: o heartbeat espera a única conexão, e uma espera longa não quer dizer outra
  instância.
- **O cancelamento:** `cancel_in(id)` e `jobs:cancel`:
  - um job `scheduled` ou `available` vira `cancelled`;
  - um `running` ganha `cancel_requested_at`, e o próximo heartbeat dispara o token. O job pode terminar
    mesmo assim;
  - `status_in` e `cancel_in` filtram pelo tenant da conexão (salvo numa conexão unscoped), então uma página
    só vê os jobs do seu tenant.
- **A manutenção** (stager, reaper, prazo, poda, órfãos e alarmes) roda só nos papéis `worker` e `all`, em
  toda instância, a cada `maintenance_secs` (30) com jitter, sem trava de "uma instância por rodada". A
  segurança vem do `SKIP LOCKED`. Um lock de transação não cobre uma rodada de várias transações, e um lock de
  sessão quebra no PgBouncer; a eleição de líder é do R20. **O papel `web` nunca roda manutenção.**

### 10. Desligamento e deploy

O `process::run` trata SIGTERM e SIGINT. Com o handler instalado, o app como PID 1 recebe o SIGTERM.

1. Para o claim e o accept do HTTP (`with_graceful_shutdown`).
2. `bus.close()`: as conexões SSE terminam, e o `EventSource` reconecta noutra instância com o refresh do R18.
   O `publish` continua funcionando depois do `close()`.
3. Dispara o token de cada job, com o motivo `Shutdown`, para quem para por conta própria.
4. Espera os requests e os jobs em andamento, até `jobs.shutdown_secs` (8 s, abaixo dos 10 s do Docker antes
   do SIGKILL).
5. Aborta o que sobrou e devolve, num UPDATE cercado:
   - o job volta para `available` com `run_at = agora`, e o release publica `rwfw.jobs`, para outra instância
     pegar na hora;
   - não gasta tentativa enquanto `releases < max_releases` (10); depois, o release conta;
   - o release que bate num pendente mais novo da mesma chave vira `cancelled(superseded)`.
6. Fecha os pools e sai com 0.

Um segundo sinal pula para o passo 5.

| Situação | O que acontece com um job em andamento |
|---|---|
| desligamento gracioso | termina dentro do prazo, ou volta sem gastar tentativa. Efeitos parciais são possíveis: pelo menos uma vez |
| rolling deploy | o mesmo, e o aviso do release acorda a instância nova. Um worker antigo nunca pega um nome novo; args que ele não decodifica esperam 60 s, até 10 vezes |
| SIGKILL, OOM, `panic = "abort"` | a linha fica `running` até o lease vencer, e o reaper a resgata em cerca de lease + 30 s. Conta a tentativa e `losses + 1`; com 3 perdas, `dead(lost_too_often)`, para um job que derruba o processo não derrubar um processo por tentativa |
| partição de rede | a auto-cerca aborta o job; a outra instância o resgata depois do lease; as conclusões são cercadas |
| `main.rs` anterior ao R19 | o boot recusa se há jobs registrados ([item 12](#12-papéis-e-ponto-de-entrada)) |
| `rwfw dev` com Ctrl-C | SIGTERM, até 3 s, e só então o kill; o `development.yaml` gerado põe `jobs.shutdown_secs: 2` |
| drenar sem sair (o `rearme.rs` do api-broker) | `jobs:pause --all`, esperar `running 0` no `jobs:status`, e `jobs:resume --all` |

**Pelo menos uma vez, e o que o guia pede:** idempotência nos handlers; uma chave de dedupe onde fizer
sentido; o `ctx.db()` para o trabalho de banco; o `ctx.idempotency_key()` para APIs de fora.

### 11. Tentativas, dead, prazo, retenção e crescimento

- **Backoff:** `delay = min(backoff_max, backoff × 2^min(tentativa − 1, 20)) × jitter[0,75; 1,25]`, em Rust,
  com conta saturada. O padrão (10 tentativas, base de 15 s, teto de 1 h) dá cerca de 2 h no total: 15 s,
  30 s, 1 min, 2 min, 4 min, 8 min, 16 min, 32 min e 1 h. Cobre uma queda de SMTP ou de provedor no R22.
- **Não existe "para sempre".** Quem quer meses põe um número grande: o laço do api-broker vira `attempts =
  1000, backoff_max = "6h"`, com o `on_dead` no fim.
- **O dead é um estado,** não uma fila que ninguém lê:
  - os motivos são `exhausted`, `fatal`, `expired`, `lost_too_often`, `undecodable` e `unknown_kind`;
  - nada o reivindica de novo;
  - cada um sai como `error` no log e roda o `on_dead`;
  - o `jobs:retry` traz de volta.
- **O prazo de vida é opcional e conta do `run_at` pedido no enqueue:** `expires_at = run_at +
  expire_after`, fixo. Vale para o job que espera, antes da primeira tentativa ou entre tentativas; um job
  rodando não é interrompido. Sem prazo, um worker parado por dias acumula jobs, os alarmes disparam, e tudo
  roda quando ele volta: e-mail não vence. O guia recomenda o prazo para trabalho que perde o sentido, como um
  push que não serve depois de 30 s. O pg-boss apaga em silêncio o que está na fila há 14 dias; aqui o
  vencido aparece como `dead(expired)`.
- **Retenção:** `completed` 24 h, `cancelled` 24 h e `dead` 14 d, configuráveis. `completed_hours: 0` apaga
  na conclusão. Os args de um job sensível saem quando ele termina, e do dead depois do `on_dead`.
- **Limites:**

  | O que | Limitado por |
  |---|---|
  | linhas pendentes | as regras de dedupe do app, o `expire_after`, os alarmes e o freio de backlog |
  | linhas terminais | a retenção |
  | erros | só o último (`last_error`, 4 KB); o histórico por tentativa é do R30 |
  | args | `max_args_bytes` (64 KB) |
  | linhas de throttle | a poda depois de um dia |
  | linhas de fila | uma por fila |

- **O freio de backlog.** Acima de `max_backlog` jobs `available` numa fila (1 milhão por padrão; 0 desliga),
  o enqueue falha com "queue `default` has about 1,000,000 jobs waiting (jobs.max_backlog); enqueue refused.
  A loop may be enqueueing (docs/JOBS.md#runaway)". A contagem é amostrada: uma vez por minuto por fila, o
  primeiro processo com jobs registrados que pega a vez (um UPDATE condicional em `rwfw_job_queues.sampled_at`)
  conta até `max_backlog + 1` e grava em `waiting`. Cada processo relê a tabela a cada minuto, e o enqueue
  compara com o que está em memória, sem SQL.
- **Os alarmes,** no log com alvo `rwfw::jobs`:
  - `warn` quando uma fila passa de `backlog_warn` (10 mil);
  - `warn` quando a fila cresceu nas últimas 5 amostras e a espera de quem está na frente passa de 5 min (a
    regra da Vizzita: medir a derivada, não a taxa);
  - `error`, a cada 5 min, quando uma fila tem jobs esperando e nenhum worker a serviu nos últimos 2 min
    (`worked_at`). Pega o `main.rs` velho que escapou, e a divisão de papéis que esqueceu uma fila;
  - `warn` para nomes órfãos;
  - `warn` quando `n_dead_tup > 10 × n_live_tup` e o último autovacuum tem mais de 10 min.
- **VACUUM:** o worker não tenta, porque o papel de execução não é dono e o comando passaria sem fazer nada.
  A migration, que roda como dono, põe os parâmetros de autovacuum e o fillfactor. O guia explica o
  `autovacuum_naptime` (do servidor, não da tabela) para vazão alta, as transações longas que seguram o
  horizonte (qualquer uma com xid no servidor, e as leituras em REPEATABLE READ) e o
  `idle_in_transaction_session_timeout` nos papéis web.

### 12. Papéis e ponto de entrada

**`rwfw_core::process::run`.** O `main.rs` gerado vira:

```rust
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rwfw_core::process::run(rwfw_core::process::Entry {
        build: my_app::build_app,
        run_migrations: my_app::run_migrations,
        modules: my_app::registered_modules,
    })
    .await
}
```

O `process::run` carrega a config, liga o log e lê o argumento:

| Argumento | O que faz |
|---|---|
| (nenhum) | o papel da config (`role`, padrão `all`) |
| `web` | só HTTP; o enqueue funciona |
| `worker` | só o worker, sem listener HTTP |
| `all` | os dois |
| `__rwfw <comando>` | o `command::run`, como hoje |
| qualquer outro | o erro "unknown command `wroker`; use web, worker, all or __rwfw <command>", no lugar do web calado de hoje |

- **Precedência do papel:** o argumento, depois a chave `role` no topo da config (`RWFW__ROLE` pelo carregador
  de sempre), depois `all`. O papel fica no topo, e não em `jobs`, porque também governa o agendador do R20.
- **O `lib.rs`** ganha o `build_app`, e o `build_router` fica para o `TestApp`, o `#[rwfw_macros::test]` e o
  `rwfw-tauri`:

  ```rust
  pub async fn build_app(config: AppConfig) -> anyhow::Result<rwfw_core::app::App> {
      let mut builder = RwfwApp::new(config).web_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("web"));
      for module in registered_modules() { builder = builder.module(module); }
      Ok(builder.build_app().await?.map_router(|r| r.route("/", get(root_redirect))))
  }

  pub async fn build_router(config: AppConfig) -> anyhow::Result<Router> {
      build_app(config).await?.into_router()
  }
  ```

  O `RwfwApp::build_app()` devolve `App { router, state }`, com `map_router`, `state()`, `into_parts()` e
  `into_router()`. Um `main` próprio, como o do api-broker, usa `build_app`, `into_parts` e
  `Worker::start(state)`.
- **A recusa do boot.** O `RwfwApp::build()` e o `App::into_router()` jogam o `AppState` fora, então nenhum
  worker pode subir depois deles. Com jobs registrados e papel diferente de `web`, os dois recusam fora do
  harness de testes:

  > jobs are registered (billing.send_receipt and 3 more), but nothing in this process can run them:
  > main.rs starts the app without rwfw_core::process::run (UPGRADING, 0.1.0-alpha.20). Set `role: web` if
  > another process runs the jobs

  O job interno `rwfw.dead_hook` não conta; um job do core como o e-mail do R22 conta. O que escapa (um `main`
  próprio que nunca chama `Worker::start`) cai no alarme "fila sem worker".
- **O papel `worker` não abre listener HTTP no R19.** O compose e o Dockerfile gerados não têm healthcheck
  HTTP no app.
- **No papel `worker`,** o `build` não monta o pool de escopo, porque o processo não atende requests. Se o
  sqlx abre esse pool no boot é um dos pontos não verificados.
- **Deploy:**
  - o entrypoint vira `exec rwfw-app "$@"`;
  - o compose gerado continua com um serviço `app` no papel `all` ("dev e apps pequenos rodam tudo num
    processo");
  - o `DISTRIBUTION.md` mostra a divisão: `app` com `RWFW__ROLE=web`, e `worker` com `command: ["worker"]`,
    `RWFW_RUN_MIGRATIONS=0` e `stop_grace_period` acima de `jobs.shutdown_secs` + 2 s.
- **`rwfw dev`** roda o papel `all`, lista as filas do worker e para com SIGTERM, espera até 3 s e só então
  mata.
- **`rwfw-tauri`** ganha `attach_app(build_app)`: sobe o worker (papel `all`, SQLite), e o fechamento da
  janela roda o desligamento com 2 s de prazo. Nenhum app usa o `rwfw-tauri` ainda.
- **Um app e um ambiente por banco.** A `public.rwfw_jobs` é uma por banco, como o ledger das migrations. O
  worker grava `worked_by = "{env}/{bus.channel}"` nas filas que serve. Ao subir, se outra dupla serviu
  alguma dessas filas nos últimos 2 min, ele recusa ("another app or environment works queue `mail` in this
  database (production/rwfw_bus); give each its own database"). Em execução, a mesma situação dá `error` e
  o worker para de servir a fila.

### 13. Configuração

```yaml
role: all                  # web | worker | all; o argumento da linha de comando vence
jobs:
  concurrency: 5           # jobs ao mesmo tempo, por fila, para as filas que não estão abaixo
  queues: {}               # por fila neste processo, ex.: { mail: 2, bulk: 0 }; 0 = não roda aqui
  poll_secs: 5
  notify: true             # o aviso na transação do enqueue
  lease_secs: 60
  heartbeat_secs: 15
  shutdown_secs: 8
  max_releases: 10
  max_losses: 3
  max_args_bytes: 65536
  max_backlog: 1000000     # por fila, amostrado; 0 desliga
  backlog_warn: 10000
  maintenance_secs: 30
  unknown_warn_mins: 10
  unknown_dead_hours: 24
  defaults: { attempts: 10, backoff_secs: 15, backoff_max_secs: 3600 }   # para nomes que o binário não conhece
  retention: { completed_hours: 24, cancelled_hours: 24, dead_days: 14 }
```

- **O `JobsConfig` segue o `BusConfig`:** `#[serde(default, deny_unknown_fields)]`, `#[non_exhaustive]`,
  `Default`, um `check()` e o `AppConfig::jobs() -> Result`, que trata a seção ausente ou nula como o padrão
  e diz qual chave não se lê.
- **O boot recusa:**
  - a seção que não se lê e um `role` inválido;
  - um nome de fila inválido;
  - zeros onde não cabem, `lease_secs < 10` e `heartbeat_secs > lease_secs / 2`;
  - concorrência fora de 0 a 1000;
  - um `after_dead` de algum tipo maior que `retention.dead_days`;
  - o papel `worker` sem a tabela.
- **O boot avisa:**
  - uma fila em `jobs.queues` que nenhum job usa;
  - no Postgres, quando as conexões que este processo pode abrir (o pool do app, o de escopo, o ouvinte, o
    de controle e o dos jobs) passam da metade do `max_connections` do servidor. O guia faz a conta para
    várias réplicas.
- **O harness** não sobe worker sozinho; os testes de timeout e de lease usam valores curtos
  (`jobs.lease_secs: 10` com `heartbeat_secs: 1`, `timeout = "1s"` no tipo).

### 14. Drivers

- **`pub(crate) trait Driver`** junta o dialeto SQL: insert (sem regra, unique, debounce, throttle), stage,
  claim, heartbeat, transições, reaper, prazo, poda, stats, pausa e retomada. Fica interno no R19: não há um
  segundo driver de fora, e o adaptador pg-boss está fora desta leva.
- **Postgres:** `SKIP LOCKED`, `xmax = 0` para "inseriu", `jsonb`, `timestamptz`.
- **SQLite e desktop:**
  - a mesma tabela, então o enqueue é transacional numa `Scope::begin` e os jobs sobrevivem ao restart;
  - os jobs dividem a única conexão para o trabalho de banco: a vazão é baixa, e um job com transação longa
    trava o app inteiro;
  - o `ScopedDb` do SQLite não tem transação de request, então um job enfileirado pelo handler faz commit na
    hora, como o dado do handler (o R17);
  - vários processos no mesmo arquivo (o app desktop e um CLI) são seguros, porque as escritas são em série, e
    se acham pelo poll;
  - sem RLS, sem auto-cerca, sem exatamente uma vez no `ctx.db()`.
- **Sem driver em memória.** Rodaria jobs sobre dados que voltaram atrás, perderia jobs num restart, e os
  testes não bateriam com a produção. O princípio 2 do ROADMAP passa a dizer: "Barramento com driver em memória
  para dev, SQLite e desktop; a fila usa a mesma tabela no SQLite".

### 15. Banco: papéis, grants e RLS

- **As três tabelas da fila ficam sem RLS:**
  - com RLS, toda app teria uma tabela protegida, e o boot recusaria os apps superusuário sem `runtime_role`,
    quebrando a promessa do R17 ("Nada quebra");
  - exigiria CREATEROLE, que o login do api-broker não tem;
  - a conclusão de um job de outro tenant, ou de um job sem tenant, viraria `UPDATE 0` em silêncio.
- **O worker reivindica como o papel de execução,** sem `Scope::unscoped`. Os grants e os default privileges do
  R17 já alcançam as tabelas novas.
- **O isolamento fica nas tabelas do app:** o `ctx.db()` aplica o escopo gravado, e o job só vê e grava as
  linhas do seu tenant. A conclusão dentro de uma transação com escopo funciona porque a tabela da fila não tem
  política.
- **O `assert_tenant_tables_protected`** ganha uma exceção embutida para as três tabelas, com o motivo "the
  rwfw queue: the worker claims across tenants, and the scope is stored with each job".
- **PgBouncer em modo transação:** claim, heartbeat e transições são comandos sozinhos ou transações curtas;
  nada usa estado de sessão nem advisory lock de sessão. O LISTEN precisa do `bus.listen_url` (R18); sem ele,
  o worker faz poll.
- **O orçamento de conexões por processo `all`:** o pool do app (16 por padrão), o de escopo (16), o ouvinte
  (1), o de controle (2) e o dos jobs (a soma das concorrências). São tetos, abertos sob demanda; três
  réplicas com tudo cheio já passam dos 100 do Postgres padrão. O guia faz a conta.

### 16. Observabilidade e health

- **Logs com alvo `rwfw::jobs`,** um span por tentativa: `job{job.name, job.id, job.queue, job.attempt,
  job.tenant}`, com os campos estáveis para o R32: `job.outcome`, `job.wait_ms` (do `run_at` ao claim) e
  `job.run_ms`. Os args nunca vão para o log, sensíveis ou não.

  | Nível | Eventos |
  |---|---|
  | `debug` | enfileirado, reivindicado, concluído |
  | `info` | worker subiu (papel e filas), jobs devolvidos no desligamento |
  | `warn` | retry agendado, lease perdido ou conclusão descartada pela cerca, resgate, args que não decodificam, nome órfão, backlog e derivada, tuplas mortas, disjuntor, barramento sem ouvir, queda do banco |
  | `error` | dead, `on_dead` que falhou, job preso depois do timeout, fila sem worker, outro ambiente no banco |

- **`state.jobs.stats()`** devolve, por fila: `scheduled`, `available`, `running` e `dead` (contagens
  limitadas), a espera de quem está na frente, `paused` e `worked_at`.
- **O `/health`** continua sem consulta ao banco e ganha `"role": "all"` e `"jobs": {"worker": "running" |
  "draining" | "restarting" | "off", "running": 3}`.

### 17. Comandos `jobs:*`

Rodam como `<app> __rwfw jobs:…`, pelo login, e o `rwfw jobs …` os repassa como o `rwfw migrate`. O nome com
dois-pontos segue a regra do `command.rs`.

| Comando | O que faz |
|---|---|
| `jobs:status` | por fila: contagens, espera de quem está na frente, pausa, último worker |
| `jobs:list [--state dead] [--queue q] [--name n] [--limit 50]` | id, nome, fila, estado, tentativa, `run_at`, `last_error`; args cortados, e escondidos nos sensíveis |
| `jobs:show <id>` | a linha inteira, com o erro; `<sensitive>` no lugar dos args |
| `jobs:retry <id>…` ou `jobs:retry --dead [--name n] [--since 2h] --limit N [--yes]` | volta para `available` com `attempt = 0`. O lote mostra a contagem antes e exige `--limit`, para não reencher a fila com 99 mil dead. Recusa o job cuja chave está ocupada e o que perdeu os args |
| `jobs:cancel <id>…` ou `jobs:cancel --name n [--state available]` | cancela os que esperam e pede o cancelamento dos que rodam; também é como se descartam nomes órfãos |
| `jobs:pause <fila> \| --all [--reason ..]` e `jobs:resume …` | drenar sem sair |
| `jobs:purge --state dead [--name n] --before 7d [--yes]` | apaga em lotes |

Os comandos que deixam jobs prontos publicam `rwfw.jobs`; qualquer papel do banco pode fazer NOTIFY.

### 18. Os testes do app: `app.jobs()`

A tabela real e os handlers reais, como o R18 escolheu o driver real em vez de um fake.

```rust
#[rwfw_macros::test]
async fn paying_sends_the_receipt(app: TestApp) {
    let jobs = app.jobs();
    app.post("/invoices/42/pay").send().await.assert_redirect();
    jobs.assert_enqueued_where::<SendReceipt>(|job, info| job.invoice_id == ID && info.tenant() == Some(T)).await;
    jobs.run_due().await.assert_all_completed();          // roda uma vez o que está devido pelo relógio do app
    app.assert_database_has("invoices", json!({"id": ID, "receipt_sent": true})).await;
}

#[rwfw_macros::test]
async fn a_failing_receipt_retries_then_dies(app: TestApp) {
    let jobs = app.jobs();
    jobs.perform(Enqueue::new(SendReceipt { invoice_id: ID }).scope(Scope::new().tenant(T)))
        .attempt(10).await
        .assert_dead();
    app.travel(Duration::hours(1));
    jobs.maintain().await;                                // uma rodada: stage, reaper, prazo, poda
}
```

- **Os asserts:** `assert_enqueued::<J>()`, `assert_enqueued_where::<J>(|&J, &JobInfo| ..)`,
  `assert_enqueued_times::<J>(n)`, `assert_not_enqueued::<J>()` e `assert_nothing_enqueued()`. Olham linhas
  de qualquer estado e decodificam por `J`, então o teste também confere que os args vão e voltam pelo serde.
- **`waiting::<J>() -> Vec<Queued<J>>`.**
- **`run_due() -> Ran`:** uma passada. Reivindica o que está devido pelo `app.clock()` e roda na tarefa do
  teste, dentro do relógio. O relatório tem `assert_all_completed`, `completed()`, `retrying()`, `dead()`.
- **`drain()`:** passadas até nada estar devido; entra em pânico depois de 1000 execuções ("a job keeps
  enqueuing another").
- **`perform(job).attempt(n)` → `Performed`:** uma linha real, rodada na hora como se fosse a tentativa `n`,
  com `assert_completed`, `assert_retrying`, `assert_snoozed`, `assert_cancelled` e `assert_dead`.
- **`maintain()`:** uma rodada de manutenção.
- **`start_worker() -> WorkerGuard` e `wait_idle()`:** um worker de verdade em segundo plano, para os testes de
  concorrência com o `another_instance`. O `wait_idle` espera até 5 s e, se estourar, mostra os estados.
- **Como o harness chega ao app:** o slot task-local do R18 passa a levar o `AppState` inteiro, não só o
  `Bus`. O `TestApp` o guarda num campo, e o `Drop` para o worker antes do `bus.close()` e do banco.
- **Nenhum worker sobe sozinho num teste:** os testes rodam num runtime de uma thread e devem ser
  determinísticos.
- **O que o teste pode supor:** no Postgres, um rollback não deixa job; no SQLite, o `ScopedDb` faz commit a
  cada comando, e o job fica, como o dado. Unicidade, debounce, throttle, backoff e prazo seguem o `travel`.

### 19. O guia e o resto da documentação

- **`docs/JOBS.md`, servido por `rwfw docs jobs`, em inglês:**
  - declarar um job, as opções, evoluir os args;
  - `enqueue_in` contra `enqueue`, e a regra do escopo;
  - a tabela de dedupe, `after_dead` e o laço do poller;
  - os resultados, o `on_dead` e o `ctx.db()`;
  - timeouts e `spawn_blocking`;
  - papéis, deploy, `stop_grace_period`, desligamento e o que acontece num deploy;
  - pelo menos uma vez e idempotência;
  - retenção, alarmes, o freio (`#runaway`), o vacuum e as transações longas;
  - o custo do NOTIFY, o disjuntor e o PgBouncer;
  - o orçamento de conexões;
  - SQLite e desktop;
  - o CLI e os testes;
  - migrar um worker feito à mão, com o lettrebox e o api-broker de exemplo.
- **Os outros guias:**
  - `TESTING.md`: o `app.jobs()`, e a linha de "fakes for queues" sai;
  - `TENANCY.md`: a seção do worker aponta para os jobs e para a `ScopedTransaction`;
  - `BUS.md`: o canal `rwfw.jobs` e o custo;
  - `MODULES.md`: jobs em módulos, que precisam estar linkados;
  - `ARCHITECTURE.md` e `DISTRIBUTION.md`: papéis, compose e entrypoint;
  - o link em `crates/rwfw-core/docs/`.
- **Skills:** uma nova, `rwfw-jobs`, em `crates/rwfw-cli/agent-files/skills/`. A `rwfw-module`, a `rwfw-testing` e a
  `rwfw-upgrade` apontam para ela.
- **ROADMAP:**
  - o princípio 2, como no item 14;
  - a linha "o pg-boss … é fila com polling": o pg-boss tem NOTIFY opcional desde a 12.21.

## Mensagens

Ao subir:

- "config `jobs` is invalid: `queues.mail`: invalid type: string \"two\", expected an integer";
- "role `wroker` is not one of web, worker, all";
- "unknown command `wroker`; use web, worker, all or __rwfw <command>";
- "queue name `Mail` is not valid: use lower-case letters, digits, `_`, `.` and `-`, 1 to 64 bytes";
- "jobs.lease_secs must be at least 10", "jobs.heartbeat_secs must be at most half of jobs.lease_secs" e
  equivalentes;
- "job `billing.send_receipt` is declared twice: billing::SendReceipt and legacy::Receipt";
- "job name `rwfw.cleanup` is reserved for rwfw (billing::Cleanup)";
- "job `accounts.reconcile` holds its key 30d after a dead job (after_dead), longer than the 14d dead jobs
  are kept (jobs.retention.dead_days)";
- "the rwfw_jobs table is missing: run the app's `migrate` command";
- a recusa do `main.rs` antigo, no [item 12](#12-papéis-e-ponto-de-entrada);
- "another app or environment works queue `mail` in this database (production/rwfw_bus); give each its own
  database";
- `warn`: "jobs.queues lists `mial`, which no job uses";
- `warn`: "this process can open 182 connections (app 16, scope 16, bus 1, jobs 2 + 147), more than half of
  the server's max_connections (100)".

Na execução (`QueueError`):

- "job args are 300 KB; the limit is 64 KB (jobs.max_args_bytes): store the data in a table and pass its id";
- "job key is longer than 200 bytes";
- "queue `urgnt` is not served by any job or by jobs.queues, so nothing would run this job";
- "this scope is unscoped (`admin`); a job does not inherit an unscoped scope: give it `.scope(..)` with the
  tenant, or declare the job `#[job(unscoped = \"..\")]`";
- "this transaction has tenant 7, and job `billing.send_receipt` would run without one: enqueue through the
  ScopedTransaction or the ScopedDb, or give `.scope(..)`";
- a do freio de backlog, no [item 11](#11-tentativas-dead-prazo-retenção-e-crescimento);
- "the rwfw_jobs table is missing: run the app's `migrate` command";
- o deadlock: "two transactions enqueued unique jobs in opposite key order (deadlock); enqueue in key order or
  use enqueue_many_in";
- `jobs:retry`: "job #12 cannot be retried: job #40 with the same key is waiting or running" e "job #12 is
  sensitive and its args are gone".

No log (alvo `rwfw::jobs`):

- `info`: "jobs worker started (role all): queues mail (2), default (5)";
- `info`: "released 3 running jobs at shutdown: #40, #41, #44";
- `warn`: "job billing.send_receipt #42 failed (attempt 2 of 10), retrying in 30s: <erro>";
- `error`: "job billing.send_receipt #42 is dead after 10 attempts: <erro>";
- `warn`: "job #42 (billing.send_receipt) lost its lease; attempt 1's result was discarded";
- `warn`: "job #42 (billing.send_receipt) was rescued: worker <id> stopped renewing its lease";
- `error`: o job preso depois do timeout, no [item 9](#9-o-worker-em-execução);
- `warn`: "job #42's args do not decode as billing.send_receipt (missing field `x`); retrying in 60s (3 of
  10): a rolling deploy may be running";
- `warn`: "queue `mail` has 12 waiting jobs named `legacy.foo`, which this worker does not know";
- `warn`: "queue `mail` has 12,400 waiting jobs and has grown for 5 minutes; the job at its head has waited
  14m (docs/JOBS.md#runaway)";
- `error`: "queue `mail` has 120 waiting jobs, the one at its head for 14m, and no worker has served it since
  10:02 (or ever): start a worker with role `worker` or `all`";
- `warn`: "the Postgres notification queue is 52% full; enqueues stop notifying workers, who poll every 5s,
  until it drops below 25%";
- `warn`: "the bus is not listening; jobs poll every 5s";
- `warn`: "rwfw_jobs has 2,400,000 dead tuples against 30,000 live, and autovacuum last ran 25m ago; a long
  transaction may be holding it back (docs/JOBS.md#vacuum)";
- `warn`: "the jobs worker lost its database connection; retrying";
- `error`: "on_dead of billing.send_receipt #42 failed (attempt 3 of 10): <erro>".

## Onde o código mora

- `crates/rwfw-core/src/jobs/`:
  - `mod.rs`: `Jobs`, `Job`, `JobOptions`, `Enqueue`, `Enqueued`, `JobId`, `JobInfo`, `QueueStats`,
    `JobError`, `Failure`, `QueueError`, `JobConnection`, `register!` e a reexportação do `#[job]`;
  - `registry.rs`: o registro pelo `inventory` e as conferências de nome;
  - `enqueue.rs`: os inserts sem regra, unique, debounce e throttle, a guarda do tenant e o freio;
  - `context.rs`: `JobContext` e o `ScopedDb` do job;
  - `worker.rs`: o supervisor, as filas, o heartbeat, o timeout, o desligamento e o `WorkerHandle`;
  - `maintenance.rs`: stager, reaper, prazo, poda, órfãos, amostras e alarmes;
  - `driver/{mod,postgres,sqlite}.rs`.
- `crates/rwfw-core/src/process.rs`: `Entry`, `run`, o argumento, os papéis e os sinais.
- `crates/rwfw-core/src/app.rs`: o campo `jobs`; `build_app` e `App`; a recusa do boot; o slot de teste com
  o `AppState`; o `/health`; nenhum pool de escopo no papel `worker`.
- `crates/rwfw-core/src/scope/`: a `ScopedTransaction`; as chaves `Cow` e o `Scope::restore`; o `ScopedDb`
  para o job, com a mensagem de "escopo terminou" genérica.
- `crates/rwfw-core/src/bus/`: a leitura da fila de avisos exposta como `pub(crate)` para o disjuntor.
- `crates/rwfw-core/src/migrations/202612110001_create_rwfw_jobs{,.sqlite,.down}.sql` e o `core_migrations()`.
- `crates/rwfw-core/src/config.rs`: `JobsConfig`, `Role` e os getters.
- `crates/rwfw-core/src/error.rs`: `From<QueueError> for AppError`.
- `crates/rwfw-core/src/command.rs`: `jobs:*`.
- `crates/rwfw-core/src/testing/`: `TestJobs`, o slot, o `Drop` e a exceção no assert de tabelas de tenant.
- `crates/rwfw-macros/src/job.rs`: o `#[job]`, com testes `trybuild`.
- `crates/rwfw-cli`:
  - `rwfw jobs` repassa ao app;
  - `new_app`: `main.rs`, `lib.rs`, o entrypoint com `"$@"` e o `development.yaml`;
  - `dev.rs`: SIGTERM primeiro;
  - o tópico `jobs` do `rwfw docs` e a skill `rwfw-jobs`.
- `crates/rwfw-tauri`: `attach_app`.
- `crates/rwfw-app` (dogfood):
  - `main.rs` e `lib.rs` novos;
  - um job `demo.export` que publica o progresso no barramento, o exemplo do guia;
  - o e2e do R08 fica como está.
- `docs/JOBS.md` (com o link em `crates/rwfw-core/docs/`), `TESTING.md`, `TENANCY.md`, `BUS.md`,
  `MODULES.md`, `ARCHITECTURE.md`, `DISTRIBUTION.md`, as skills, CHANGELOG, UPGRADING e ROADMAP.

## Alternativas descartadas

- **Commitar sem NOTIFY e acordar por fora,** a recomendação do spike. Só funciona onde o rwfw vê o commit, e
  uma queda entre o commit e o aviso o perde. Fica o `jobs.notify: false` para quem medir o custo
  ([item 8](#8-acordar)).
- **Driver em memória** para dev, SQLite e desktop, como dizia o princípio 2. Rodaria o job antes do commit,
  perderia jobs num restart e faria os testes divergirem.
- **Policies por fila, como no pg-boss.** Divergem do código, não mudam depois de criadas, e uma fila
  `standard` ignora a `singletonKey`.
- **Unicidade por advisory lock mais `SELECT`, ou checar e depois inserir.** Correm: 15 de 20 passaram.
- **Dispatch depois do commit** (o Laravel Rust). Um push que falha depois do commit perde o job.
- **Segurar o lock da linha ou uma transação durante o job todo** (o underway). Prende uma conexão, faz de cada
  job uma transação longa, que degrada o claim, e perde o debounce.
- **Adotar o apalis, o graphile_worker_rs ou o pgboss.** Estão no sqlx 0.9, e o rwfw usa o sqlx 0.8.6 do
  sea-orm, então não dividem a transação; os esquemas e as APIs são alheios; o ROADMAP já decidiu.
- **Particionar a tabela.** O índice parcial já mantém o claim em 0,8 ms com 750 mil linhas, e particionar
  pede DDL que o papel de execução não roda.
- **Uma tabela de heartbeat por processo,** no lugar do lease por job. Um job preso continuaria reivindicado
  enquanto o processo vivesse.
- **O `enqueue` pegando a transação do request por um task-local.** O R17 proíbe contexto escondido.
- **Um trigger de NOTIFY na tabela.** O nome do canal é config, e um trigger por comando dispara até quando o
  `ON CONFLICT` não insere nada.
- **Janelas fixas no throttle.** Dois jobs passam com 0,2 s de intervalo na virada, e a janela fica presa à
  retenção.
- **Debounce com uma linha por chamada** (o Laravel). 1000 linhas contra 1.
- **O dead segurando a chave até alguém agir** (`active_or_dead`). Para o laço de vez, mas deixa o item parado
  mesmo quando a causa já passou. Foi a opção recusada na entrevista.
- **"Ilimitado" com prazo de vida finito, e 25 tentativas em cerca de 3 dias.** Recusadas na entrevista.
- **Um prazo de vida padrão de 7 ou de 30 dias.** Recusado na entrevista: e-mail não vence.
- **Só alarmes, sem freio; ou um teto por tipo.** Recusados na entrevista.
- **Uma transação explícita (`ctx.begin()` e `complete_in`), ou nenhuma.** Recusadas na entrevista. A
  explícita deixa segurar a linha depois de concluir, o que trava o heartbeat da instância.
- **`serve::run` que só serve, ou o `build()` subindo o worker.** Recusados na entrevista. O segundo não tem
  desligamento gracioso, e um `main.rs` antigo viraria web e worker em silêncio.
- **Um lock de transação para a manutenção rodar numa instância só.** O lock sai no commit, e a rodada tem
  várias transações.
- **RLS nas tabelas da fila.** Veja o [item 15](#15-banco-papéis-grants-e-rls).
- **O relógio do app nos leases.** A diferença de relógio entre instâncias roubaria leases; o relógio do banco
  não tem esse problema, e o teste continua com o `travel`.
- **Uma tabela de eventos por job agora.** Dobra as escritas; é do R30 e do R32.
- **Um fake que grava o enqueue, e um modo inline.** Gravariam os rollbacks, rodariam antes do commit e
  esconderiam o serde real (o fake `{}` da Vizzita).
- **Uma coluna `meta` reservada para os itens seguintes.** Cada item acrescenta as colunas dele.

## Fora do R19

- **R20:** cron, o lease do agendador e o enqueue periódico. Até lá, `unique = "pending"` com a chave do tick
  deixa um app enfileirar trabalho periódico sem duplicar.
- **R21:** orçamentos externos (as 1000 chamadas por hora do api-broker) e rate limit; o `snooze` cobre até
  lá.
- **R22:** e-mail. **R26:** notificações. **R28:** chains e batches. **R29:** workflows duráveis.
- **R30:** o painel e o histórico por tentativa. **R32:** trace id, métricas e OpenTelemetry.
- Concorrência global por chave ou por tenant ("no máximo 2 rodando por tenant"). O spike deixou o desenho certo
  (uma tabela de semáforo, ou travar a linha do tenant e recontar). O `unique = "active"` cobre "nunca dois
  ao mesmo tempo".
- Justiça entre tenants (um tenant com 100 mil jobs atrasa os outros) e concorrência por tipo.
- Particionamento, Redis, o adaptador pg-boss, o trait de driver público e criptografia dos args.
- Listener HTTP no papel `worker` e um `/ready` com o banco.

## Release

0.1.0-alpha.20. Tira também o `broadcaster`, depreciado na alpha.19.

**Nada quebra para quem não define job:**

- a migration nova cria três tabelas no próximo `migrate`;
- sem job registrado, nenhum worker nem manutenção roda, e o boot não recusa nada;
- o `/health` ganha campos;
- o `build_router` e o `TestApp` continuam como estão.

**O que muda para todos:**

- `Scope::begin` devolve `ScopedTransaction`, que faz `Deref` para `DatabaseTransaction`. Quebra só quem
  escreve o tipo;
- o `rwfw dev` para o app com SIGTERM primeiro;
- o `main.rs` novo é recomendado para todos, porque traz o desligamento gracioso do HTTP, e obrigatório para
  quem registra um job.

**No UPGRADING:**

1. rodar `migrate`;
2. trocar o `main.rs` pelo `process::run` e acrescentar o `build_app` ao `lib.rs` (o `build_router` passa a
   chamá-lo). Sem isso, o boot recusa quando há jobs registrados;
3. mudar o entrypoint para `exec rwfw-app "$@"`;
4. para separar web e worker: `RWFW__ROLE=web` no serviço web, um serviço `worker` com a mesma imagem, e
   `stop_grace_period` acima de `jobs.shutdown_secs` + 2 s;
5. atrás de um PgBouncer em modo transação, manter (ou pôr) o `bus.listen_url`; sem ele, o worker faz poll a
   cada `poll_secs`;
6. onde o tipo `DatabaseTransaction` aparece numa variável que recebe o `Scope::begin`, trocar por
   `ScopedTransaction`, ou deixar o tipo sair;
7. migrar workers feitos à mão um tipo de job por vez, com a receita do JOBS.md.

**Avisos aos apps, pela inbox do ai-memory, só depois do item pronto:**

- **lettrebox:**
  - os 11 tipos viram `#[job]`, e o `enqueue_job_in_tx` vira `enqueue_in(&tx, ..)`;
  - o payload sensível vira `sensitive` mais `expire_after`;
  - o `reconcile` e o `reverify` ganham `unique` com `after_dead`, o que para o re-enfileiramento a cada
    ~2,5 min;
  - a execução dupla do lote de 10 some;
  - o enqueue periódico espera o R20, ou usa `unique = "pending"` até lá;
  - os testes usam o `app.jobs()` no lugar do `force_job_due`.
- **api-broker:**
  - o inbox de pagamentos pode virar um job enfileirado na transação do webhook, sem o laço de 10 s;
  - o backoff sem teto vira `attempts` grande e finito com `on_dead`;
  - o `Erro::Aguardar` vira `JobError::snooze`;
  - a drenagem do `rearme.rs` vira `jobs:pause --all`;
  - o `main` próprio usa `build_app`, `into_parts` e `Worker::start`, e ganha o `AppState` que o laço de
    pagamentos não tem;
  - roda com o login NOCREATEROLE, e nada no R19 pede papel novo.
- **Coffrebox:** os avisos de segurança em `tokio::spawn` podem virar jobs agora; o SMTP vem com o R22; o
  código de cadastro que responde 503 fica no request.
- **portal do clia** (sem inbox; recebe pela main): o SMTP síncrono nos handlers vira job; o convite mantém o
  caminho "e-mail não enviado" até o job morrer; a expiração do WIRED espera o R20.
- **neodrive:** nada a fazer; a limpeza do `pair_request` espera o R20.

## Testes

**Core, sem banco:**

- a macro `#[job]` com `trybuild`: sem `name`, nome ou fila inválidos, chave desconhecida, duração inválida,
  `debounce` com `unique`, `after_dead` sem regra, `key` com um campo que não existe, o prefixo `rwfw.`;
- os padrões do `JobOptions`;
- backoff: saturação com a tentativa 127.481 e com `u32::MAX`, os limites do jitter, o teto;
- a chave: o tenant entra, os args são canônicos, o limite de 200 bytes;
- `JobsConfig`: o padrão, a seção nula, a que não se lê e as recusas;
- o argumento do processo;
- `Scope::restore` recusa chave ruim, e o `Debug` continua sem valores;
- `From<QueueError> for AppError`.

**Core, no SQLite:**

- a migration e o down, no SQLite 3.46.0 embutido: o `ON CONFLICT` com índice parcial, o `RETURNING` e o
  upsert do debounce;
- enqueue pelo `ScopedDb` e pela `ScopedTransaction`; um rollback na `Scope::begin` não deixa job;
- as tabelas de unicidade, debounce e throttle, iguais às do Postgres;
- claim, retry, snooze, dead, `on_dead`, prazo e poda;
- o release no desligamento;
- o job sobrevive a fechar e reabrir o arquivo;
- dois pools no mesmo arquivo nunca pegam o mesmo job;
- o worker acorda pelo barramento em memória.

**Core, no Postgres:**

- **plano:**
  - com 500 mil `scheduled`, 50 mil `available` e 200 mil concluídos, o EXPLAIN do claim usa o
    `rwfw_jobs_claim`, sem Sort e sem Seq Scan;
  - com 10 mil jobs de nome desconhecido na frente da fila, o claim continua no índice, e o tempo fica
    registrado no teste;
- **exatamente uma vez:** duas instâncias (`another_instance`) e 8 slots em 5000 jobs; todo job conclui uma
  vez, com `max(attempt) = 1`;
- **transação:**
  - um `Err` ou um 5xx do handler não deixa job;
  - o rollback de um savepoint descarta o job;
  - o aviso só chega depois do commit (`app.bus().wait_for("rwfw.jobs")`);
- **escopo:**
  - o tenant e o usuário do request ficam gravados, e os da `ScopedTransaction` também;
  - a fonte unscoped é recusada, e o `#[job(unscoped)]` roda sem escopo;
  - a guarda recusa uma transação crua com tenant e um job sem tenant;
  - numa tabela protegida, o `ctx.db()` só vê o tenant do job e não grava no de outro;
  - o `assert_tenant_tables_protected` pula as tabelas da fila;
- **unicidade:**
  - cada regra em cada estado, com o resultado da tabela do item 3;
  - 20 sessões concorrentes na mesma chave deixam uma linha;
  - um enqueue concorrente da mesma chave espera o commit ou o rollback do primeiro;
  - `after_dead`: `HeldByDead` dentro da janela, `New` depois;
  - o retry de um `pending` superado vira `cancelled`, e o `jobs:retry` recusa a chave ocupada;
  - `enqueue_many_in` em duas transações com chaves em ordem inversa não dá deadlock;
- **debounce:** 1000 enqueues deixam uma linha com os últimos args; o `max_wait` limita o horário; um enqueue
  durante a execução cria um job novo;
- **throttle:** a linha do tempo do spike (59,9 / 60,1 / 90 / 119 / 120,5 s) nos dois modos, com o `travel`;
- **cerca:**
  - com lease curto e o heartbeat pausado, o reaper passa o job para a tentativa 2;
  - a conclusão da tentativa 1 dá 0 linhas, e as escritas dela pelo `ctx.db()` voltam atrás;
- **heartbeat:**
  - o lease sobrevive a um job mais longo que ele;
  - com uma linha travada por outra transação, o heartbeat leva milissegundos, renova as outras, e o job da
    linha travada não é dado como perdido;
- **desligamento:** o release não gasta tentativa até `max_releases`, depois gasta, e publica `rwfw.jobs`;
  `losses` no teto dá `dead(lost_too_often)`;
- **resultados:** o timeout derruba o future; o job bloqueante sai no log e não libera o slot; pânico;
  snooze e o teto dele; `cancel_in` de um job rodando;
- **args:** os que não decodificam esperam e depois morrem; um job sensível perde os args ao terminar, e o
  `jobs:retry` o recusa;
- **prazo:** conta do `run_at`; um job com `delay` maior que o prazo não morre antes de rodar;
- **nomes:** um nome desconhecido não é reivindicado, dá `warn`, e morre depois do prazo configurado;
- **filas:** a fila desconhecida no enqueue é recusada; pausa e retomada;
- **acordar:**
  - um job enfileirado começa em menos de 1 s sem esperar o poll;
  - uma lacuna dispara um claim;
  - com o barramento sem ouvir, o poll drena;
  - o disjuntor, com a leitura da fila simulada;
- **manutenção:** a poda em lotes; o alarme pela derivada; o "fila sem worker"; o freio de backlog com um
  `max_backlog` baixo;
- **ambiente:** um segundo worker com outro `env` no mesmo banco é recusado;
- **ciclo de vida:** o worker para no 3D000 e no `Drop` do `TestApp`, sem ficar em laço;
- **grants:** o papel de execução basta.

**`TestApp`:** `run_due`, `drain` e o seu limite, `perform(..).attempt(n)`, `maintain`, os asserts e o
`start_worker` com o `another_instance`, nos dois bancos onde cabe.

**Processo** (o binário do `rwfw-app`):

- com `worker`, um SIGTERM devolve um job longo e sai com 0 dentro do `shutdown_secs`;
- `wroker` sai com o erro;
- um `build_router` com jobs registrados, fora do harness, é recusado;
- `rwfw new` gera um app cujo job roda no `rwfw dev`;
- na imagem gerada, o SIGTERM chega ao app como PID 1, e uma conexão SSE aberta não segura o desligamento.

**O que já existe continua passando:** a suíte inteira nos dois bancos, o e2e (com o poll do R08) e o smoke.

## Pronto quando

- O `#[job]`, o `state.jobs` (`enqueue_in`, `enqueue`, `enqueue_many_in`, `status_in`, `cancel_in`,
  `stats`, `pause`, `resume`), o `JobContext` com o `ctx.db()` e todos os resultados existem nos dois bancos.
- Unique (os dois modos com `after_dead`), debounce e throttle (os dois modos) se comportam como a tabela do
  item 3.
- O worker reivindica pelo índice parcial, promove os devidos, acorda pelo barramento e pelo poll, roda a
  concorrência por fila, renova os leases com `SKIP LOCKED`, cerca toda transição, resgata, vence, poda em
  lotes, devolve os jobs no SIGTERM e reinicia o laço nos erros.
- O `process::run` com os papéis, o `build_app`, o `main.rs`, o `lib.rs` e o entrypoint gerados, o `rwfw dev`
  com SIGTERM, a recusa do boot e o `attach_app` do `rwfw-tauri` existem.
- `Scope::begin` devolve `ScopedTransaction`, e o escopo vai e volta pela linha do job.
- O `app.jobs()`, os comandos `jobs:*`, o `/health`, os alarmes, o freio, o disjuntor e as recusas do boot
  existem.
- JOBS.md, `rwfw docs jobs`, a skill `rwfw-jobs`, TESTING, TENANCY, BUS, MODULES, ARCHITECTURE,
  DISTRIBUTION, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
- O gate passa.
