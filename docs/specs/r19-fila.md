# R19 — Fila: `#[job]`, papéis `web`/`worker`/`all`, unicidade, debounce e throttle, enqueue na transação

Status: pronta em 11/12/2026, saiu na 0.1.0-alpha.20. Os testes da implementação acharam e corrigiram o pânico
do backoff com durações enormes (agora com teto de 100 anos) e a posição do `New` no `enqueue_many_in` do
debounce. Antes de escrevê-la, dez escolhas foram feitas:

- **o `process::run` do core passa a ser dono do `main.rs`.** Ele lê o argumento e o papel, trata os sinais e
  desliga tudo com graça. O `main.rs` gerado vira uma chamada ao `process::run`, e o `lib.rs` ganha o
  `build_app`. Cada app edita os dois arquivos uma vez agora, e o R20 e o R32 não pedem outra edição;
- **um `main.rs` antigo com jobs registrados não sobe.** Ele enfileiraria sem nunca rodar: é a causa provável
  do backlog silencioso de 8 dias da Vizzita. O papel `web` libera, para quando outro processo roda os jobs;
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

A revisão adversarial levantou duas escolhas a mais, feitas na mesma entrevista:

- **os serviços que o app monta entram no `AppState` por `provide`.** O `RwfwApp::provide(valor)` guarda um
  `Arc<T>` por tipo. O handler o pega com `state.get::<T>()`, e o job com `ctx.get::<T>()`. O teste troca o
  serviço por um falso com o `TestApp::builder().provide`, antes do boot. O backend de e-mail do lettrebox e
  o `Pagamentos` do api-broker entram assim;
- **os apps ganham ganchos para o que faziam no próprio `main`.** O `Entry` do `process::run` vira um builder,
  para crescer sem quebrar. O `commands` recebe os comandos do app (o `admin` do Coffrebox). O
  `RwfwApp::on_worker` roda uma vez quando o worker sobe, só nos papéis `worker` e `all`, e é onde os jobs
  periódicos são semeados até o R20. O `process::serve(app, role)` dá o desligamento do
  [item 10](#10-desligamento-e-deploy) a um `main` próprio.

A spec passou por uma revisão adversarial antes de ir para aprovação: quatro leituras (fatos, código, itens
seguintes, falhas), cada uma com um verificador que tentou refutá-la. O que ela achou já está no texto.

Item R19 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o banco por teste
e o relógio) e do R18 (o barramento). O R20, o R22, o R28, o R29, o R30 e o R32 dependem dele, e o R26 e o R34
dependem através do R22.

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
5. **O padrão de worker que o R17 documenta** é reivindicar com `Scope::unscoped("worker: claim jobs")` e rodar
   cada job no seu `Scope::begin` (`docs/TENANCY.md`). O `Scope` não se serializa: as chaves `app.*` e a razão
   do `unscoped` são `&'static str` (`scope/mod.rs:51-56`).
6. **O relógio de teste chega ao `clock::now()`,** não ao `NOW()` do banco nem ao `tokio::time`
   (`clock.rs`). O `Clock::is_controlled()` diz se o relógio é o de teste (`clock.rs:71-73`).
7. **O `/health` é estático** e não consulta o banco (`app.rs:432-437`).

**Nos apps (levantamento de 10/12/2026):**

| App (pin) | Trabalho de fundo hoje | O que dói |
|---|---|---|
| lettrebox (alpha.3) | tabela própria `lettrebox.jobs`, 11 tipos, tick de 5 s no processo web, `SKIP LOCKED` em lote de 10, 5 tentativas, heartbeat de 15 s, recoloca após 60 s | o heartbeat só cobre o job que está rodando; com duas instâncias (hoje roda uma), os outros 9 do lote poderiam rodar duas vezes; quando falham sem parar (Stalwart ou DNS fora), o `reconcile` e o `reverify` são re-enfileirados do estado do domínio a cada ~2,5 min, para sempre, porque um job `failed` não conta na checagem; os testes forçam o tempo por SQL (`force_job_due`); 16 enqueues em transação e 13 fora |
| api-broker (alpha.5) | laços de 10 s (pagamentos, inbox), 30 s, 1 h e 24 h em `tokio::spawn`, com CAS | sem teto de tentativas (backoff até 6 h, de propósito); `Erro::Aguardar` adia o item até o maior entre o backoff e a espera pedida, mas a tentativa já foi contada no claim (como não há teto, só sobe o expoente do backoff); sem desligamento gracioso; o `rearme.rs` pede "todas as instâncias drenadas" e não há como drenar; o login é NOCREATEROLE; tem `main.rs` próprio |
| Coffrebox (alpha.7) | e-mails de segurança em `tokio::spawn` a partir do handler | o aviso se perde num erro ou num restart |
| portal do clia | SMTP síncrono dentro do handler | o request espera o SMTP |
| neodrive (alpha.7) | nenhum | nada |

**O que a Vizzita (pg-boss 11.1.2) ensinou, e o que responde a cada lição:**

| Lição | O que o R19 faz |
|---|---|
| S07.1: um relay de 1 s reenviava as mesmas linhas com `singletonKey` numa fila `standard`, que não deduplica: 4,2 milhões de jobs vivos | a unicidade é do tipo do job e sempre tem um índice único por trás ([item 3](#3-unicidade-debounce-e-throttle)) |
| Bravas: um poller re-enfileirava do estado do domínio a cada 5 s; 1,9 milhão de jobs, 108 criados por minuto | `unique` mais `after_dead`; o freio de backlog e o alarme pela derivada ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)) |
| a policy corrigida no código não chegava à fila: o `createQueue` não faz nada se a fila existe, e o `updateQueue` recusa | não há policy guardada por fila: as opções vêm do tipo na hora de rodar |
| `POWER(2, 127481)` estourou o float8 e derrubou o poll; 127.481 e 1.288.812 tentativas | backoff em Rust com conta saturada e teto; tentativas sempre finitas |
| o fetch levava ~2 s com 1,9 milhão de linhas, segundo a memória do incidente, porque o índice não seguia o `ORDER BY` (reproduzido com o pg-boss 11.1.2: 3,9 s, contra 2 ms com um índice na ordem do `ORDER BY`) | índice parcial igual ao `ORDER BY` do claim, com teste de EXPLAIN |
| a DLQ era uma fila que ninguém consumia: 84 mil e 99 mil dead | `dead` é um estado, com `error` no log, `on_dead` e retenção |
| um worker parado 8 dias voltou com 184 jobs de limpeza horária; a causa provável (inferida do código e de um experimento) é o agendador ligado na API, que enchia filas que ninguém consumia | o boot recusa o `main.rs` que não roda jobs; o alarme "fila sem worker"; o papel `web` nunca roda manutenção |
| `stop()` falhava os jobs em voo, e o timeout não cancelava: 929 linhas de drenagem própria | desligamento que devolve o job sem gastar tentativa, e toda transição cercada |
| 77 s entre o porteiro chamar e o push sair, por um cron de minuto | o aviso na transação acorda o worker em milissegundos |
| `job_common` de 1942 MB, que só voltou com `VACUUM FULL` | fillfactor 70, autovacuum por tabela, retenção curta e o guia sobre transações longas |
| o estado final do domínio dependia do último `catch` | `on_dead` durável, como job interno |
| um fake `{}` nos testes escondia falhas reais | os testes usam a tabela real |

### Verificado num Postgres 16

Postgres 16.15 no `rwfw-db-1`, em bancos descartáveis, já apagados. Os scripts do spike estão em
`~/trabalho/rwfw/r19-spike/` (e1 a e8). Os das outras medições (o checar e inserir, a espera de 2,6 s, o claim
de 0,807 ms e o 23505, o heartbeat em lote, o WARNING do VACUUM, o papel de execução, o SQLite e as
conferências da revisão) estão em `~/trabalho/rwfw/r19-spike/extra/`.

- **Claim:**
  - com o índice parcial `(queue, priority, run_at, id) WHERE state='available'` e o `ORDER BY` na mesma
    ordem, o SELECT do claim levou 0,155 ms e o claim inteiro (CTE e UPDATE) 0,40 ms; só com a PK, 75,1 ms. A
    forma com `priority DESC` do item 6 foi medida à parte (0,807 ms, abaixo);
  - com os jobs futuros no mesmo índice, cada claim leu 3045 buffers e levou 33,3 ms. Com um estado
    `scheduled` à parte e um stager, 33 buffers e 0,129 ms. O stager promove 1000 linhas em 18 ms;
  - 500 mil concluídos guardados não pesam no claim (0,19 a 0,21 ms): o índice parcial fica em 2448 kB, contra
    31 MB de um índice cheio;
  - com 750 mil linhas, o claim com `name = ANY(..)` levou 0,807 ms. O filtro por nome aparece como `Filter`,
    não como condição do índice;
  - 8 processos reivindicando 50 mil jobs não pegaram nenhum duas vezes.
- **Unicidade:**
  - checar e depois inserir, com 0,2 s entre os dois para abrir a janela, deixou passar 15 de 20 enqueues
    concorrentes da mesma chave. Com um índice único parcial e `ON CONFLICT`, passou 1;
  - o segundo enqueue da mesma chave espera o commit ou o rollback do primeiro, o tempo que for (nos testes, os
    ~2 s e ~2,6 s que faltavam à transação A, que dormia de propósito);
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
  - uma transação longa com xid aberta no mesmo banco levou a vazão de 1409 para 327 tps, e o claim passou a
    ler 18.056 buffers e levar 10,3 ms. Aberta em outro banco do mesmo servidor, ela só segura o vacuum da fila
    através do snapshot de alguma transação aberta no banco da fila (medido à parte: sem transação local, o
    VACUUM removeu as 20.000 linhas mortas; com um snapshot aberto no banco da fila, removeu 0). Sob carga
    sempre há uma, então na prática o efeito vale;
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
  - no modelo de lease, um limite de jobs simultâneos por tenant só ficou certo com uma tabela de semáforo, ou
    travando a linha do tenant e recontando (segurar um advisory lock com a transação aberta durante o job
    também limitou, mas é o modelo descartado, e desperdiçou slots).
- **O papel de execução do R17** usa `SKIP LOCKED`, advisory lock e `pg_notify` sem grant extra.
- **SQLite 3.45** (o do Python, não o embutido): não tem `FOR UPDATE`, `LEAST`, `GREATEST`, `now()` nem
  `make_interval`. O `UPDATE … RETURNING`, o `ON CONFLICT` com índice parcial e o upsert do debounce com o
  `min()` escalar funcionam. No 3.46.0 embutido, a revisão conferiu formas soltas: um `INSERT … SELECT` só
  aceita o `ON CONFLICT` com `WHERE true` antes dele; num merge, o `last_insert_rowid()` continua com o id do
  último INSERT; e um `DROP … IF EXISTS public.x` passa sem erro e sem apagar nada.

**Não verificado,** e por isso vira teste de aceitação em [Testes](#testes):

- que o SIGTERM chega ao app como PID 1 na imagem gerada;
- que uma conexão SSE aberta segura o desligamento gracioso do axum;
- o prazo de parada do Coolify;
- a migration inteira no SQLite 3.46.0 embutido no `libsqlite3-sys`;
- o plano do claim com jobs de nomes desconhecidos na frente da fila;
- como o cargo-watch repassa o sinal no reinício de cada save: se ele matar o app sem esperar, cada save
  durante um job é uma perda em dev, e o teste do `rwfw dev` com cargo-watch diz o que acontece;
- as vazões, medidas com o host em load de 13 a 22: podem variar até 2×. Os resultados de correção, de lock
  e de plano não dependem da carga.

## Quem usa

- **O dev do app e o agente:** declaram um job, enfileiram na transação do request, e o worker do mesmo
  binário roda.
- **O R20:**
  - o agendador roda nos papéis `worker` e `all`;
  - `unique = "pending"` só segura o tick enquanto o primeiro espera. O R20 escolhe a regra do tick (por
    exemplo, num job interno do agendador) sem trocar a regra dos tipos do app;
  - o lease do agendador usa o relógio do banco, como a fila.
- **O R22:** o job do core `rwfw.mail.send`, que renderiza com o `ViewRenderer`.
- **O R26, o R28 e o R29:** o trait `Job`, o `ctx.db()` e o enqueue na transação. Um passo e um sono duráveis
  do R29 saem do `Ok` com a continuação enfileirada no próprio `ctx.db()`
  (`enqueue_in(ctx.db(), Enqueue::new(..).delay(d))`), que faz commit junto com a conclusão cercada. Não saem
  do snooze, que volta atrás o `ctx.db()`, nem do `ctx.db().commit()` no meio, que não é cercado.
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
        let mailer = ctx.get::<Mailer>()?;                       // um serviço do app (RwfwApp::provide)
        mailer.send(&invoice, ctx.idempotency_key()).await?;    // qualquer erro: retry com backoff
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
      const HAS_ON_DEAD: bool = true;
      fn options() -> JobOptions { JobOptions::default() }
      fn key(&self) -> Option<String> { None }
      fn run(self, ctx: JobContext) -> impl Future<Output = Result<(), JobError>> + Send;
      fn on_dead(self, ctx: JobContext, failure: Failure)
          -> impl Future<Output = Result<(), JobError>> + Send { async { Ok(()) } }
  }
  ```

  A macro põe `HAS_ON_DEAD = false` quando o bloco não define `on_dead`. Escrito à mão, o tipo fica com `true`
  e ganha o hook, que roda o `on_dead` padrão, sem efeito: um hook a mais é melhor que um `on_dead` que nunca
  roda.

- **As chaves do atributo.** A macro confere cada uma na compilação, e uma chave desconhecida é erro.

  | Chave | Padrão | O que é |
  |---|---|---|
  | `name` | obrigatório | nome estável, gravado em cada linha: `[a-z0-9_.:-]`, de 1 a 100 bytes, por convenção `<módulo>.<job>`. Mudar o tipo de lugar não muda o nome. O prefixo `rwfw.` é do framework |
  | `queue` | `"default"` | `[a-z0-9_.-]`, de 1 a 64 bytes. É também o id do aviso em `rwfw.jobs` |
  | `priority` | `0` | `i16`; **maior roda primeiro**, só dentro da fila |
  | `attempts` | `10` | total de execuções, no mínimo 1. Não há "ilimitado" |
  | `backoff` / `backoff_max` | `"15s"` / `"1h"` | exponencial com jitter ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)) |
  | `timeout` | `"5m"` | prazo de cada tentativa, até 24 h |
  | `unique` | nenhum | `"pending"` ou `"active"` ([item 3](#3-unicidade-debounce-e-throttle)) |
  | `debounce` / `max_wait` | nenhum / 10 × `debounce` | não combina com `unique` nem com `throttle` |
  | `throttle` (+ `throttle_drop`) | nenhum | não combina com `unique` nem com `debounce` |
  | `after_dead` | nenhum | só com `unique` ou `debounce`: depois de um dead, segura a chave por esse tempo |
  | `key` | os args inteiros; obrigatória com `debounce` ou `throttle` | string de formato sobre os campos (`"{account_id}:{kind}"`), conferida pelo `format!`. Sem ela, a chave é o sha-256 dos args em JSON canônico. Até 200 bytes. Também dá para escrever `fn key(&self)`. Com `debounce` ou `throttle`, a macro recusa a falta: "debounce and throttle need a key: without one, calls with different args never merge". No `unique`, o guia recomenda chave explícita: um campo novo com `#[serde(default)]` muda o hash e deixa entrar um job duplicado por chave no deploy |
  | `expire_after` | nenhum | o job que ainda espera depois de `run_at + expire_after` vira dead com o motivo `expired` |
  | `sensitive` | `false` | os args nunca aparecem no log nem no CLI, e saem da linha quando o job termina |
  | `unscoped` | nenhum | `unscoped = "billing: contas a cobrar"`: o job roda com `Scope::unscoped(razão)` |
  | `max_snoozes` | `100` | quantos snoozes antes de o snooze contar como falha |

- **A regra de dedupe é uma por tipo** (`unique`, `debounce` ou `throttle`), e o enqueue só pode trocar a
  chave, não a regra. No pg-boss, a regra vinha de dois lugares, a policy guardada na fila e as opções de cada
  `send` (`singletonKey`, `singletonSeconds`), e os dois divergiram: um `singletonKey` numa fila `standard`
  não deduplica, e a policy corrigida no código não chegava à fila.
- **O registro é pelo `inventory`,** por `::rwfw_core::__private::inventory`, como o `route!`. A crate do
  módulo precisa estar linkada; o `extern crate mod_x;` que os módulos já pedem resolve (`docs/MODULES.md`).
- **Jobs registrados,** em toda a spec, são os tipos do app e os do core que a config liga (o
  `rwfw.mail.send` do R22 quando o app configura `mail`). O `rwfw.dead_hook` nunca conta e não tem fila
  própria: vai na fila do job morto. A definição vale para a recusa do boot, o vigia, as filas do worker, a
  fila aceita no enqueue e o aviso de `jobs.queues`.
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

  #[non_exhaustive]
  pub enum Enqueued {
      New(JobId),
      Duplicate(JobId),                            // unique ou throttle_drop: a chave tem um job; nada mudou
      Merged(JobId),                               // debounce ou throttle: o pendente levou estes args
      Throttled { until: DateTime<Utc> },          // throttle_drop: nada entrou
      HeldByDead { dead: JobId, until: DateTime<Utc> },  // after_dead: a chave está presa
  }
  impl Enqueued { pub fn id(&self) -> Option<JobId>; pub fn is_new(&self) -> bool; }
  ```

  O `Enqueued` não é `#[must_use]`: o caso comum ignora o resultado, e o `Result` já obriga o `?`. Quem
  precisa saber se o job entrou usa `.is_new()` ou `.id()`.

- **O builder `Enqueue::new(job)`:** `.delay(Duration)`, `.run_at(DateTime<Utc>)`, `.priority(i16)`,
  `.queue(&str)`, `.attempts(u32)`, `.timeout(Duration)`, `.key(impl Display)`, `.scope(Scope)` e
  `.expire_after(Duration)`. O `From<J: Job>` deixa passar o struct puro. `attempts` e `timeout` dados aqui
  ficam gravados na linha; sem eles, valem os do tipo na hora de rodar, então uma correção no código durante
  um incidente alcança o que já está na fila.
- **`JobConnection` é selado.** Vale para o `ScopedDb`, a `ScopedTransaction`, a `DatabaseTransaction`, a
  `DatabaseConnection` e as referências a eles. Um `#[diagnostic::on_unimplemented]` diz quais são.
- **`enqueue_many_in`** junta por chave em Rust antes do SQL: no debounce ficam os últimos args, e os outros
  devolvem `Merged` com o id da linha; no `unique` fica o primeiro, e os outros devolvem `Duplicate`. Depois
  faz um comando só, com as chaves ordenadas, para duas chamadas concorrentes não darem deadlock. Os tipos com
  `throttle` vão um a um, em ordem de chave, na mesma transação, e no SQLite o debounce também vai chave a
  chave ([item 3](#3-unicidade-debounce-e-throttle)). Um aviso por fila.
- **Conferido antes do SQL,** para a transação de quem chama continuar inteira (a regra do R18):
  - os args acima de `jobs.max_args_bytes` (64 KB): "guarde numa tabela e passe o id";
  - a chave acima de 200 bytes;
  - uma fila que nenhum job registrado nomeia e que não está em `jobs.queues`, porque nenhum processo a
    serviria;
  - a fonte sem escopo ([item 4](#4-o-escopo-do-tenant));
  - a fila acima de `max_backlog` ([item 11](#11-tentativas-dead-prazo-retenção-e-crescimento)). Os enqueues
    internos, como o `rwfw.dead_hook`, nunca passam pelo freio: um dead nunca falha por causa dele.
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
| `debounce = d` | `Merged(primeiro)`: args trocados; se ainda não rodou (`scheduled` com `runs = 0`), `run_at = min(agora + d, primeiro + max_wait)`; se já rodou e espera um backoff ou um snooze, o horário fica | `New`, com `run_at = agora + d` | `New` | `New` ou `HeldByDead` |
| `throttle = p` (juntar) | `Merged(pendente)`: args trocados, horário mantido | `New` no próximo slot | `New` no próximo slot | `New` no próximo slot |
| `throttle = p, throttle_drop` | `Throttled { until }` dentro da janela; fora dela, `Duplicate(pendente)`, e nada entra | `Throttled { until }` se um job foi aceito há menos de `p` | o mesmo | o mesmo |

- **`unique = "pending"`** é "no máximo um esperando; um pode estar rodando ao mesmo tempo" (próximo do
  `short` do pg-boss e do `ShouldBeUniqueUntilProcessing` do Laravel, que não seguram a chave num job que
  espera o retry; aqui o retry em `scheduled` segura). **`"active"`** é "nunca dois ao mesmo tempo, e nenhum
  esperando enquanto um roda" (o `exclusive` do pg-boss).
- **O debounce** roda `d` depois da última chamada de uma rajada, e no máximo `max_wait` depois da primeira.
  1000 chamadas viram uma linha com os últimos args. Uma chamada durante a execução cria um job novo, então a
  última mudança nunca se perde. O índice do debounce cobre só `scheduled` e `available`: um índice que cobre
  `running` perde essa chamada.
  - Num job que já rodou e espera um backoff ou um snooze, a chamada troca os args e mantém o horário. A
    tentativa seguinte roda com os args novos, sem zerar `attempt`.
  - Um pendente da chave sempre recebe o merge, mesmo dentro do `after_dead`. Sem pendente e com um dead na
    janela, volta `HeldByDead`.
  - Cada merge recalcula `expires_at = run_at novo + expire_after`, com o `expire_after` da última chamada,
    que a linha guarda em `expire_after_ms`. Uma rajada mais longa que o prazo não mata os últimos args.
- **O throttle espaça os `run_at`, não as execuções.** Um job aceito marca o próximo slot em `run_at + p`. Um
  retry com backoff menor que `p`, o atraso do stager e a espera por um slot livre não respeitam o período; o
  guia diz isso. O job do throttle grava `unique_mode = 'pending'`, e o merge usa o índice dos pendentes. A
  guarda do tenant é conferida por uma leitura antes de tocar em `rwfw_job_throttles`, para uma recusa não
  gastar a janela. O prazo de vida conta do slot (o `run_at` gravado), não do pedido.
  - **Juntar (o padrão):** a chamada dentro da janela vira, ou atualiza, um job pendente no próximo slot, e a
    última mudança sempre roda. O custo é travar a linha da chave em todo enqueue, até o commit de quem
    enfileira. Sozinho, em autocommit, um upsert que trava a chave fez 1.537 por segundo; dentro de um
    request, os enqueues de uma mesma chave passam um de cada vez, cada um esperando o commit do anterior.
  - **`throttle_drop`:** uma chamada por janela entra, e as outras voltam `Throttled { until }`. A recusa é
    decidida por uma leitura sem lock: 14.628 por segundo. O pendente segura a chave: a chamada que passa da
    janela e acha um pendente da chave devolve `Duplicate`, e a janela conta como usada. Assim um worker
    parado não acumula um job por janela.
- **`after_dead = "1h"`:** durante uma hora depois que um job com a chave morreu, o enqueue devolve
  `HeldByDead { dead, until }`. Depois, volta a criar. Um defeito permanente vira um ciclo por janela (as
  tentativas, o dead, o `error`, a espera), e uma falha passageira longa se resolve sem operador. É o que
  para o laço do Bravas e do `reconcile` do lettrebox. O guia pede `after_dead` em todo job que um poller
  enfileira a partir do estado do domínio.
- **A volta a um estado que segura a chave.** O retry, o release ou o resgate de um job `pending` quando já
  existe um pendente mais novo com a mesma chave daria 23505. O worker trata esse erro e grava `cancelled`,
  com o motivo "superseded by job N" em `last_error`: o mais novo tem os args mais novos. Cada linha
  transiciona sozinha. O release do desligamento é um UPDATE cercado por job, e o reaper e a varredura de
  prazo abrem um SAVEPOINT por linha. Um 23505 desfaz só aquela linha, que vira `cancelled` no mesmo
  savepoint, e o lote segue. O `jobs:retry` de um dead cuja chave está ocupada recusa e diz qual job a
  segura.
- **O SQL,** no Postgres. Todo horário sai do próprio comando, de `COALESCE($now, statement_timestamp())`
  ([item 7](#7-o-sql-do-worker)), e não de `now()`, que é o início da transação: numa transação longa, o
  `run_at`, o `delay`, a janela do debounce, o slot do throttle e o corte do `after_dead` ficariam atrasados
  pela idade dela. O horário também não sai do Rust: com o relógio do app adiantado em relação ao banco, um
  job imediato entraria `scheduled`, sem aviso. O enqueue manda `$delay_secs`
  (0 no job imediato), e só o `.run_at(t)`, um horário absoluto no relógio do app, vai como literal em
  `$run_at`. O `state` e o `expires_at` saem desse `run_at` no próprio SQL. O `$now` só é dado no harness, com
  o relógio controlado. A guarda do tenant e o `NOT EXISTS` do `after_dead` entram em toda forma de insert.

  ```sql
  -- sem regra e unique: nunca checar e depois inserir
  WITH t AS (SELECT COALESCE($now, statement_timestamp()) AS ts),
       c AS (SELECT ts, COALESCE($run_at, ts + make_interval(secs => $delay_secs)) AS run_at FROM t)
  INSERT INTO public.rwfw_jobs (name, queue, state, priority, args, tenant_id, user_id, scope_values,
                                unique_key, unique_mode, run_at, expires_at, expire_after_ms,
                                max_attempts, timeout_ms, sensitive, created_at)
  SELECT $name, $queue, CASE WHEN c.run_at <= c.ts THEN 'available' ELSE 'scheduled' END,
         $priority, $args, $tenant, $user, $values, $key, $mode, c.run_at,
         c.run_at + make_interval(secs => $expire_after_ms / 1000.0), $expire_after_ms,  -- NULL: sem prazo
         $max_attempts, $timeout_ms, $sensitive, c.ts
    FROM c
   WHERE ($explicit OR $unscoped_type                                           -- guarda do tenant
          OR NULLIF(current_setting('rwfw.tenant_id', true), '') IS NULL
          OR current_setting('rwfw.tenant_id', true) = $tenant)
     AND NOT EXISTS (SELECT 1 FROM public.rwfw_jobs d                           -- só com after_dead
                      WHERE d.state = 'dead' AND d.name = $name AND d.tenant_id = $tenant
                        AND d.unique_key = $key
                        AND d.finished_at > c.ts - make_interval(secs => $after_dead))
  ON CONFLICT DO NOTHING
  RETURNING id, state;
  -- nenhuma linha: uma leitura diz se foi Duplicate, HeldByDead ou a guarda do tenant. Se quem segurava
  -- a chave terminou entre os dois comandos, o INSERT se repete, até 3 vezes.

  -- debounce: um pendente da chave sempre junta, mesmo dentro do after_dead
  WITH c AS (SELECT COALESCE($now, statement_timestamp()) AS ts)
  INSERT INTO public.rwfw_jobs (.., state, run_at, run_by, expires_at, expire_after_ms, unique_key,
                                unique_mode, created_at, ..)
  SELECT .., 'scheduled', c.ts + $wait, c.ts + $max_wait,
         c.ts + $wait + make_interval(secs => $expire_after_ms / 1000.0), $expire_after_ms, $key,
         'pending', c.ts, ..
    FROM c
   WHERE <a guarda do tenant, como acima>
     AND (NOT EXISTS (<o dead da chave dentro do after_dead, como acima>)
          OR EXISTS (SELECT 1 FROM public.rwfw_jobs p
                      WHERE p.name = $name AND p.tenant_id = $tenant AND p.unique_key = $key
                        AND p.unique_mode IS NOT NULL AND p.state IN ('scheduled', 'available')))
  ON CONFLICT (name, tenant_id, unique_key)
     WHERE unique_mode IS NOT NULL AND state IN ('scheduled', 'available')
  DO UPDATE SET args       = EXCLUDED.args,
                run_at     = CASE WHEN rwfw_jobs.state = 'scheduled' AND rwfw_jobs.runs = 0
                                  THEN LEAST(EXCLUDED.run_at, rwfw_jobs.run_by) ELSE rwfw_jobs.run_at END,
                expire_after_ms = EXCLUDED.expire_after_ms,
                expires_at = CASE WHEN rwfw_jobs.state = 'scheduled' AND rwfw_jobs.runs = 0
                                  THEN LEAST(EXCLUDED.run_at, rwfw_jobs.run_by) ELSE rwfw_jobs.run_at END
                             + make_interval(secs => EXCLUDED.expire_after_ms / 1000.0)
  RETURNING id, (xmax = 0) AS inserted;

  -- throttle, juntando (o padrão), na transação de quem enfileira
  SELECT <a guarda do tenant, como acima>;            -- falsa: recusa antes de tocar na janela
  INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
  VALUES ($name, $tenant, $key, $epoch)
  ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = rwfw_job_throttles.next_at
  RETURNING next_at;                                  -- trava a linha da chave até o commit
  -- run_at := GREATEST(COALESCE($now, statement_timestamp()), next_at); upsert do pendente, com
  -- unique_mode = 'pending' e expires_at = run_at + expire_after, que mantém o run_at e troca os args
  -- só quando inseriu: UPDATE rwfw_job_throttles SET next_at = run_at + período

  -- throttle_drop, depois da mesma leitura da guarda
  SELECT next_at FROM public.rwfw_job_throttles
   WHERE name = $name AND tenant_id = $tenant AND unique_key = $key;   -- sem lock: > agora → Throttled
  INSERT INTO public.rwfw_job_throttles (name, tenant_id, unique_key, next_at)
  VALUES ($name, $tenant, $key, COALESCE($now, statement_timestamp()) + $period)
  ON CONFLICT (name, tenant_id, unique_key) DO UPDATE SET next_at = EXCLUDED.next_at
   WHERE rwfw_job_throttles.next_at <= COALESCE($now, statement_timestamp())
  RETURNING next_at;                                  -- nenhuma linha → Throttled; senão, o INSERT do job
  ```

  O `ON CONFLICT DO NOTHING` sem alvo cobre os dois índices únicos. O `DO NOTHING` não grava versão de linha
  numa duplicata, o que importa quando um poller enfileira a mesma chave a cada poucos segundos. Um rollback
  de quem enfileira desfaz o job e a janela do throttle juntos.

  **No SQLite,** a estrutura é a mesma, no dialeto dele: sem `FOR UPDATE`, sem o prefixo `public.`, sem o
  alias da tabela no `RETURNING` (`RETURNING id`, não `j.id`; um alias de coluna, como `AS cancel`, passa),
  com `AS` no alias da tabela de um UPDATE (`rwfw_jobs AS j`, não `rwfw_jobs j`), com `min`/`max` escalares
  no lugar de `LEAST`/`GREATEST` (o `min`/`max` do SQLite devolve NULL quando um argumento é NULL, e o
  `LEAST`/`GREATEST` do Postgres o ignora: o merge usa `min($run_at, COALESCE(run_by, $run_at))`), com
  `WHERE true` antes do
  `ON CONFLICT` num `INSERT … SELECT` (sem ele, o parser lê o `ON` como de um JOIN), e com os horários
  calculados em Rust pelo `clock::now()` e passados como texto do `Sql::time`, porque o SQLite não tem `now()`
  nem `make_interval`. O arquivo é local, então o relógio do app e o do banco são o mesmo. Não há `xmax`, e o
  `last_insert_rowid()` não serve: num merge ele continua com o id do último INSERT da conexão, que numa
  rajada da mesma chave é o próprio job. Por isso o debounce e o modo juntar do throttle rodam dentro de um
  `BEGIN IMMEDIATE` (ou de um savepoint, quando já há transação), chave a chave, com dois comandos:
  `INSERT … ON CONFLICT DO NOTHING RETURNING id` (voltou uma linha: `New`); se nada voltou, `UPDATE … WHERE
  name = $name AND tenant_id = $tenant AND unique_key = $key AND state IN ('scheduled','available') RETURNING
  id` (`Merged`); se o UPDATE também não acha a linha, um dead segura a chave, e uma leitura do dead da chave
  dá `HeldByDead { dead, until }`. Dentro do `BEGIN IMMEDIATE` ninguém mais escreve, então não há o que
  repetir.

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
- **Um tipo `unscoped`** grava `tenant_id = ''`, `user_id` NULL e nenhuma chave `app.*`, porque roda com
  `Scope::unscoped(razão)`. A chave dele é global, não por tenant.
- **A guarda do tenant no INSERT, no Postgres.** O INSERT só passa se o `rwfw.tenant_id` da sessão estiver
  vazio, for igual ao tenant do job, se o escopo vier de `.scope(..)` ou se o tipo for `unscoped`:
  `($explicit OR $unscoped_type OR <sessão sem tenant> OR <tenant igual>)`. Assim um request com tenant
  enfileira um tipo `unscoped`. A guarda pega a `ScopedTransaction` passada adiante como
  `&DatabaseTransaction`, onde o tipo perde o escopo: "this transaction has tenant 7, and job `x` would run
  without one". É o que o `WITH CHECK` de uma RLS daria, sem RLS na tabela. Só o tenant é guardado: uma
  `ScopedTransaction` sem tenant passada como `&DatabaseTransaction` perde o usuário e as chaves `app.*` sem
  aviso (com tenant, a guarda já recusa).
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
    pub fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, MissingService>;   // um serviço do app
    pub fn spawn_blocking<R: Send + 'static>(&self, f: impl FnOnce(CancelFlag) -> R + Send + 'static)
        -> impl Future<Output = R> + Send;    // segura o slot e o lease até f voltar (item 9)
}
```

O `CancelReason` (`#[non_exhaustive]`) tem `Shutdown`, `CancelRequested`, `LeaseLost` e `LeaseMayBeLost`. O
`CancelFlag` tem `is_cancelled()`, que o timeout, o cancelamento, o desligamento e a auto-cerca ligam.

**Os serviços do app.** O `AppState` não tem lugar para o que o app monta (o backend de e-mail do lettrebox, o
`Pagamentos` do api-broker). O `Module::services()`, que existe e nunca foi chamado, continua como está, e o
R19 não o usa. O R19 acrescenta `RwfwApp::provide<T: Send + Sync + 'static>(self, valor: T) -> Self`. Ele
guarda um `Arc<T>` por tipo num mapa imutável dentro do `AppState`
(`Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>`), e o último `provide` de um tipo vale.

- o handler pega o serviço por `state.get::<T>() -> Result<Arc<T>, MissingService>`, e o job por
  `ctx.get::<T>()`;
- o `build_app` do app chama o `provide`. O teste troca o serviço por um falso antes do boot, com
  `TestApp::builder().provide(valor)`. O harness leva os falsos no slot do teste, e o `RwfwApp::build_app()`
  os aplica depois dos `provide` do app e antes de o router copiar o `AppState`, então o último vale e o mapa
  continua imutável. O `another_instance` herda os falsos. Um teste com `#[rwfw_macros::test]` usa
  `app = path::to::fn`, uma fábrica que chama o builder. O `TestApp` já montado não tem `provide`, porque o
  router guarda o `AppState` por valor;
- o mapa é por tipo exato. Um serviço que o teste troca entra pelo trait:
  `provide::<Arc<dyn MailBackend>>(Arc::new(backend))`, e o job pega `ctx.get::<Arc<dyn MailBackend>>()`. Um
  falso de um tipo que o app não proveu falha o teste: "the app never provided `lettrebox::NullBackend`;
  provide the type the app gets, such as Arc<dyn MailBackend>";
- um `get` de tipo não provido devolve o erro com o nome do tipo: "service `my_app::Mailer` was not provided;
  call RwfwApp::provide(..) in build_app". No job, o `MissingService` converte em `JobError`: retry comum. No
  handler, o `From<MissingService> for AppError` dá um 500, com a mensagem no log, então o `?` funciona.

**`ctx.db()` é um `ScopedDb` montado para o job,** com as mesmas regras do request (R17):

- no Postgres, abre a transação no primeiro uso, no pool dos jobs, com o escopo do job. O `db.begin()` dentro
  dela é um savepoint, e o `db.commit()` no meio termina o que foi feito até ali;
- **quando o `run` devolve `Ok`, o worker grava a conclusão cercada nessa mesma transação e faz o commit.** Se a
  cerca não acha a linha (o lease se perdeu e outra tentativa é dona do job), o worker faz rollback, e os
  efeitos de banco da tentativa velha somem. São efeitos de banco exatamente uma vez, para jobs cujos efeitos
  estão todos no banco;
- **se a conclusão ou o commit do `ctx.db()` falhar** (a transação já abortada por um erro que o job engoliu,
  um conflito, a fila de avisos cheia, a conexão caída no commit), o worker faz rollback e grava o desfecho
  como `Err` pelo pool de controle, com a mesma cerca e um `warn`. A mensagem vai em `last_error`: "the job
  returned Ok, but its transaction did not commit: <erro>". Num commit de resultado desconhecido, se a
  conclusão entrou, a cerca dá `UPDATE 0` e nada mais acontece. Gasta tentativa e nunca conta como perda;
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
| `Ok(())` | `completed` | não se aplica | cercado, na transação do job |
| `Err(e)` (qualquer `?`) | `scheduled` em `agora + backoff(tentativa)`, ou `dead` quando acabam | sim | `last_error` guarda a mensagem, cortada em 4 KB num limite de caractere, com cada 0x00 trocado por U+FFFD, porque o TEXT do Postgres não guarda 0x00 |
| `JobError::retry_in(d, e)` | `scheduled` em `agora + d` | sim | para um `Retry-After` |
| `JobError::fatal(e)` | `dead` na hora, com `on_dead` | sim | sem mais tentativas |
| `JobError::snooze(d)` | `scheduled` em `agora + d` | **não** | depois de `max_snoozes`, o snooze conta como falha. Faz o que o `Aguardar` do api-broker queria fazer, mas sem gastar tentativa: lá o claim já a contava |
| `JobError::cancel(motivo)` | `cancelled` | não se aplica | sem alarme e sem `on_dead` ("a fatura foi apagada") |
| pânico | como `Err` | sim | cada tentativa roda no seu `tokio::spawn`, e o `JoinError::is_panic` vira "panicked: <mensagem>" |
| timeout | como `Err` | sim | "timed out after 5m" ([item 9](#9-o-worker-em-execução)) |
| qualquer desfecho que não seja `Ok`, com o cancelamento pedido ou depois do token `Shutdown` | `cancelled`, com "cancel requested" em `last_error` e sem `on_dead`; ou `available` (o release do desligamento) | não | vale para `Err`, `retry_in`, snooze, pânico, timeout e abort. O pedido de cancelamento (`cancel_requested_at`) vence o desligamento. O release não gasta tentativa até `max_releases`. O job que para por conta própria devolve o erro que quiser |
| args que não decodificam | `scheduled` em +60 s, até 10 vezes (contadas em `decode_failures`), depois `dead` sem `on_dead` | não | cobre o rolling deploy em que um worker antigo conhece o nome mas não um campo novo |

**`on_dead`** é um job interno durável, `rwfw.dead_hook`, enfileirado na mesma transação que marca o dead, na
fila do job. Ganha retries como qualquer job, e o estado final do domínio não depende do último `catch`.

- Quem marca o dead e conhece o tipo só enfileira o hook se o `HAS_ON_DEAD` do tipo for `true` ([item
  1](#1-declarar-um-job)). Quem não conhece o tipo (um binário antigo num rolling deploy) enfileira o hook
  mesmo assim. O hook que roda num binário que não conhece o tipo-alvo faz snooze de 60 s até um worker que o
  conheça pegá-lo (o tipo interno tem `max_snoozes` de 1440, um dia).
- Os args do hook são `{dead_id, runs}`. Ele lê a linha com `WHERE id = $1 AND state = 'dead' AND runs = $2`
  e, se não a acha (o `jobs:retry` a trouxe de volta, ou a purga a apagou), conclui com um `warn`, sem rodar o
  `on_dead`.
- Roda com o escopo do job morto. O `Failure` traz `reason()` (`Exhausted`, `Fatal`, `Expired`,
  `LostTooOften`, `#[non_exhaustive]`), `error()` e `attempt()`.
- Um `dead(unknown_kind)` (a varredura de nomes órfãos) não enfileira hook: nenhum binário vivo conhece o
  tipo. Quando o tipo voltar, o `jobs:retry` traz o job de volta.
- Não roda para args que não decodificam: não há como montar o `self`.
- Num job `sensitive`, os args saem da linha morta depois que o hook termina, com a mesma cerca. Quando o
  dead não enfileira hook (o tipo sem `on_dead`, o `unknown_kind` e o `undecodable`), eles saem na própria
  transição para `dead`. Um job sensível morto, por isso, não volta pelo `jobs:retry`.
- O `jobs:retry` recusa um id com o hook pendente ("job #12 has its on_dead pending; retry it after the hook
  runs"), e o `jobs:purge` o pula.
- Um hook que morre dá só o `error` e não ganha outro hook.

### 6. O esquema

**Estados e transições:**

| De | Para | Por |
|---|---|---|
| (enqueue) | `available` (pronto agora) ou `scheduled` (depois) | `enqueue_in`, `enqueue` |
| `scheduled` | `available` | o stager, quando `run_at <= agora` |
| `available` | `running` | o claim: `attempt + 1`, `runs + 1`, `worker_id`, `lease_until` |
| `running` | `completed` | `Ok`, cercado |
| `running` | `scheduled` | erro com tentativas sobrando, `retry_in`, snooze; o reaper num lease vencido |
| `running` | `available` | o release no desligamento, e todo desfecho que não seja `Ok` depois do token `Shutdown`: não gasta tentativa até `max_releases` |
| `running` | `dead` | tentativas acabadas, `fatal`, `losses` no teto, args que não decodificam |
| `running` | `cancelled` | `JobError::cancel`; superado por um pendente mais novo da mesma chave; com `cancel_requested_at` preenchido, todo desfecho que não seja `Ok` (o resgate do reaper e o release do desligamento também) |
| `scheduled`/`available` | `dead` | o prazo de vida (`expires_at`), ou o nome que nenhum worker conhece |
| `scheduled`/`available` | `cancelled` | `cancel_in`, na transação de quem chama; `jobs:cancel` |
| `running` | (cancelamento pedido) | `cancel_in` grava `cancel_requested_at` num comando próprio: no Postgres em autocommit, fora da transação de quem chama; no SQLite, na conexão de quem chama. O heartbeat dispara o token do job |
| `dead`/`cancelled` | `available` | `jobs:retry`: `attempt`, `losses`, `snoozes`, `releases` e `decode_failures` voltam a 0; `cancel_requested_at`, `dead_reason`, `finished_at`, `worker_id` e `last_error` ficam NULL; `run_at = agora`; `expires_at = agora + expire_after_ms` da linha, que guarda o do enqueue ou o do tipo, ou NULL quando a linha não tem prazo; o `--no-expire` põe NULL em `expires_at` e em `expire_after_ms`, para um merge do debounce não trazer o prazo de volta. Recusado se outro job segura a chave, se os args saíram ou se o hook do `on_dead` ainda está pendente |
| `completed`/`cancelled`/`dead` | (apagado) | a retenção |

O motivo de um `cancelled` ("superseded by job N", "cancel requested", "cancelled by jobs:cancel", o texto do
`JobError::cancel`) vai em `last_error`. O `dead_reason` é só dos dead.

**A migration do core `202612110001_create_rwfw_jobs`,** com `.sqlite.sql`, `.down.sql` e `.down.sqlite.sql`
(pelo `.down_sqlite(..)`, como a 202612100001):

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
    expire_after_ms     BIGINT,                        -- para o debounce recalcular expires_at
    attempt             INTEGER NOT NULL DEFAULT 0,    -- conta para o teto de tentativas
    runs                INTEGER NOT NULL DEFAULT 0,    -- todo claim; a cerca
    releases            INTEGER NOT NULL DEFAULT 0,
    losses              INTEGER NOT NULL DEFAULT 0,
    snoozes             INTEGER NOT NULL DEFAULT 0,
    decode_failures     INTEGER NOT NULL DEFAULT 0,    -- voltas por args que não decodificam; o teto é 10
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
CREATE INDEX rwfw_jobs_due_queue ON public.rwfw_jobs (queue, run_at) WHERE state = 'scheduled';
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
    worked_by     TEXT,           -- "{app}/{env}" desse worker
    waiting       BIGINT,         -- a soma das duas contagens da última amostra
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
  - o stager e o próximo devido, sem fila, leem o `rwfw_jobs_due`; a contagem dos `scheduled` do freio, por
    fila, lê o `rwfw_jobs_due_queue`. Sem ele, o plano genérico que o Postgres adota depois de 5 execuções do
    statement preparado é Seq Scan: 0,3 s por fila com um milhão de `scheduled`, mesmo numa fila vazia. Com
    ele, 51 ms com 200 mil jobs da fila e 0,1 ms numa fila vazia;
  - `lease_until` fica sem índice, para o heartbeat ser HOT; o reaper usa `(worker_id, id) WHERE running`;
  - nenhuma coluna de horário tem `DEFAULT`: no Postgres, o SQL grava o horário pelo
    `COALESCE($now, statement_timestamp())`; no SQLite, o horário vem do Rust, pelo `clock::now()`, como texto
    do `Sql::time` ([item 7](#7-o-sql-do-worker)).
- **O nome vai qualificado por `public.`** no DDL e nas consultas do Postgres, como o ledger
  (`public.rwfw_migrations`), por causa do achado do R17 sobre o `search_path`. O SQLite vai sem o prefixo.
- **Os grants não pedem código.** O `prepare` do R17 dá ao papel de execução e ao papel unscoped SELECT,
  INSERT, UPDATE e DELETE nas tabelas novas, pelos `ALTER DEFAULT PRIVILEGES`.
- **O gêmeo do SQLite** tem a mesma forma: `INTEGER PRIMARY KEY AUTOINCREMENT`, que nunca reusa um id (então
  uma cerca velha nunca acerta um job novo), horários `TEXT` pelo `Sql::time`, args `TEXT`, booleanos
  `INTEGER`, os mesmos `CHECK`s e índices parciais, sem parâmetros de armazenamento.
- **O down** apaga as três tabelas. O do SQLite é o `.down.sqlite.sql` e vai sem `public.`, porque lá um
  `DROP … IF EXISTS public.x` passa sem erro e sem apagar nada.
- **O corpo do Postgres congela depois do release** (o checksum cobre). O R28, o R29 e o R32 acrescentam as
  colunas deles em migrations próprias; um `ADD COLUMN` sem default é só catálogo.
- **Um estado ou um modo de unicidade novo** não é só catálogo. Ele pede trocar os `CHECK`s `rwfw_jobs_state`
  e `rwfw_jobs_unique_mode` e rever os índices parciais que listam estados (`claim`, `expiring`,
  `unique_pending`, `unique_active`). No Postgres, é um `DROP`/`ADD CONSTRAINT`. No SQLite, que não altera
  `CHECK`, é reconstruir a tabela numa migration: criar, copiar, trocar e refazer os índices.
- **Sem a tabela no boot:** o papel `worker` recusa subir com "run migrate", e o enqueue devolve
  `QueueError::NotMigrated`.

### 7. O SQL do worker

**O relógio.** Todo horário da fila sai do SQL, de `COALESCE($now, statement_timestamp())`. Não do `now()`,
que é o início da transação: no enqueue, a transação de quem enfileira pode ter começado bem antes. O `$now` é
o `state.clock.now()` e só vai preenchido no harness, com o relógio de teste (`is_controlled()`). Em produção
vale o relógio do banco: o lease e o reaper comparam horários escritos por instâncias diferentes, e a diferença
entre os relógios delas não entra. Os testes continuam com o `travel`. O enqueue manda `$delay_secs` (0 no job
imediato), e só o `.run_at(t)` absoluto entra como literal ([item 3](#3-unicidade-debounce-e-throttle)). No
SQLite, que não tem `now()` nem `make_interval`, os horários saem do Rust, pelo `clock::now()`, como texto do
`Sql::time`: o banco roda dentro do processo, então o relógio do app e o do banco são o mesmo.

**Claim,** por fila, só quantos jobs vão começar agora:

```sql
WITH next AS MATERIALIZED (
  SELECT id FROM public.rwfw_jobs
   WHERE state = 'available' AND queue = $1 AND name = ANY($2)    -- os nomes que este binário conhece
     AND NOT EXISTS (SELECT 1 FROM public.rwfw_job_queues q        -- a pausa, no próprio comando
                      WHERE q.name = $1 AND q.paused_at IS NOT NULL)
   ORDER BY priority DESC, run_at, id
   LIMIT $3                                                        -- os slots livres da fila
   FOR UPDATE SKIP LOCKED)
UPDATE public.rwfw_jobs j
   SET state = 'running', attempt = j.attempt + 1, runs = j.runs + 1, worker_id = $4,
       attempted_at = COALESCE($5, statement_timestamp()),
       lease_until = COALESCE($5, statement_timestamp()) + make_interval(secs => $6)
  FROM next WHERE j.id = next.id
RETURNING j.id, j.name, j.args, j.tenant_id, j.user_id, j.scope_values, j.attempt, j.runs,
          j.max_attempts, j.timeout_ms, j.expires_at, j.created_at, j.sensitive,
          j.snoozes, j.releases, j.losses, j.decode_failures, j.run_at, j.attempted_at;
```

- O `LIMIT` igual aos slots livres não deixa job reivindicado esperando sem heartbeat: o bug latente do lote
  de 10 do lettrebox.
- O `name = ANY($2)` faz um binário antigo, num rolling deploy, nunca pegar um nome que não conhece. A exceção
  é o `rwfw.dead_hook`, que todo binário conhece: o hook de um tipo que este binário não conhece faz snooze de
  60 s até um worker que o conheça ([item 5](#5-rodar-um-job)).
- O `MATERIALIZED` é a cerca de otimização que o Oban precisou (#652).
- A pausa é conferida no próprio claim, não numa leitura antes dele. O Postgres avalia o `NOT EXISTS` uma vez
  (One-Time Filter), e o plano continua no índice `rwfw_jobs_claim`. Um claim que começou antes do commit da
  pausa ainda passa, mas leva milissegundos, e o job dele aparece em `running`. Por isso, drenar é esperar o
  `drained` do `jobs:status`: `running 0` com a pausa gravada há mais de `heartbeat_secs`
  ([item 10](#10-desligamento-e-deploy)).
- Um job reivindicado com o prazo de vida vencido vira `dead(expired)` sem rodar.
- No SQLite: `UPDATE … WHERE id IN (SELECT … LIMIT $3) RETURNING …`. As escritas são em série, então dois
  processos no mesmo arquivo nunca pegam a mesma linha.

**Stager e próximo devido:**

```sql
UPDATE public.rwfw_jobs SET state = 'available'
 WHERE id = ANY(ARRAY(SELECT id FROM public.rwfw_jobs
                       WHERE state = 'scheduled' AND run_at <= COALESCE($1, statement_timestamp())
                       ORDER BY run_at LIMIT 1000 FOR UPDATE SKIP LOCKED))
RETURNING queue;

SELECT min(run_at) FROM public.rwfw_jobs WHERE state = 'scheduled';   -- Index Only Scan
```

O `ARRAY(..)` evita o Hash Join com Seq Scan na tabela inteira que uma CTE materializada escolhe, porque o
planejador estima as 1000 linhas do `LIMIT`: 55 ms contra 1,6 ms para promover 48 linhas numa tabela de 70 mil.
O stager roda em todo despertar de cada fila.

As filas promovidas acordam localmente e são publicadas em `rwfw.jobs`, para as outras instâncias. O worker
dorme até o menor entre o próximo devido que ele conhece e o poll. Um retry ou um job que ele já viu começa na
hora. Um job `scheduled` enfileirado por outro processo, com `run_at` antes do próximo poll (um `delay` ou um
`debounce` menor que `poll_secs`), pode começar até `poll_secs` depois do horário.

**Heartbeat,** um por processo a cada `heartbeat_secs`. No Postgres, ele roda na thread própria do heartbeat,
com runtime e conexão próprios, fora do pool de controle ([item 9](#9-o-worker-em-execução)). No SQLite, roda
no runtime do app, pelo pool único, e serve para o pedido de cancelamento e o `worked_at`: lá o lease não
decide nada para o próprio processo (veja o reaper).

```sql
WITH mine AS (
  SELECT id FROM public.rwfw_jobs
   WHERE state = 'running' AND worker_id = $1 AND id = ANY($2)
   FOR UPDATE SKIP LOCKED)
UPDATE public.rwfw_jobs j
   SET lease_until = COALESCE($3, statement_timestamp()) + make_interval(secs => $4)
  FROM mine WHERE j.id = mine.id
RETURNING j.id, j.cancel_requested_at IS NOT NULL AS cancel;
```

- Uma linha travada por outra transação (uma conclusão no meio do commit, um `cancel_in`, o CLI) é pulada.
  Pulada quer dizer "não confirmada neste ciclo", não "lease perdido". O heartbeat não espera ninguém: sem o
  `SKIP LOCKED`, uma única transação lenta congelaria o heartbeat de todos os jobs da instância.
- Para os ids que não voltaram, uma leitura sem lock diz se a linha ainda é `running` com o meu `worker_id` e o
  meu `runs`. Se não é, o lease se perdeu: o token do job dispara e sai um `warn`.
- `cancel = true` também dispara o token.
- Ao subir, antes da conferência de app e ambiente, o worker cria a linha de cada fila que serve:
  `INSERT INTO public.rwfw_job_queues (name) SELECT unnest($1::text[]) ON CONFLICT (name) DO NOTHING`. Depois
  de renovar os leases, o heartbeat grava `worked_at` e `worked_by` nessas linhas, num comando à parte, com
  `SKIP LOCKED`.

**Transições cercadas.** Toda transição depois do claim leva
`WHERE id = $id AND runs = $runs AND state = 'running' AND worker_id = $me`:

```sql
UPDATE public.rwfw_jobs
   SET state = 'completed', finished_at = COALESCE($now, statement_timestamp()),
       worker_id = NULL, lease_until = NULL,
       args = CASE WHEN sensitive THEN NULL ELSE args END
 WHERE id = $id AND runs = $runs AND state = 'running' AND worker_id = $me;
```

- `runs` só sobe, a cada claim. A cerca nunca usa `attempt`, que o snooze e o release devolvem.
- Nenhuma linha quer dizer uma tentativa velha: o resultado é descartado, a transação do `ctx.db()` volta
  atrás, e sai um `warn`.

**Reaper,** à parte da manutenção, a cada `heartbeat_secs` (15), nos papéis `worker` e `all`:

```sql
SELECT id, name, attempt, runs, losses, max_attempts, unique_key, worker_id, lease_until,
       cancel_requested_at
  FROM public.rwfw_jobs
 WHERE state = 'running' AND lease_until < COALESCE($1, statement_timestamp())
 ORDER BY id LIMIT 100 FOR UPDATE SKIP LOCKED;
```

Em Rust, cada linha transiciona sozinha, num SAVEPOINT próprio, e o lote segue:

- com `cancel_requested_at` preenchido, vai para `cancelled`, com "cancel requested" em `last_error` e sem
  `on_dead`;
- senão, vai para `scheduled` em `agora + backoff`, com `losses + 1` e `last_error = "lease lapsed: worker <id>
  stopped renewing it"`, ou para `dead` (tentativas acabadas, ou `losses` no teto: `lost_too_often`). O
  `run_at` nunca fica antes de `lease_until + heartbeat_secs`, uma folga sobre o abort da auto-cerca na
  instância velha ([item 9](#9-o-worker-em-execução));
- um 23505 (um pendente mais novo com a mesma chave) desfaz só aquela linha, que vira `cancelled` no mesmo
  savepoint, com "superseded by job N" em `last_error`;
- um nome que este binário não conhece nunca é dado como `exhausted`: vai para `scheduled` com o backoff padrão
  e `losses + 1`, e só vira `dead` por `losses ≥ max_losses` (`lost_too_often`). Ao marcar esse dead, o reaper
  enfileira o `rwfw.dead_hook` mesmo sem saber se o tipo tem `on_dead` ([item 5](#5-rodar-um-job)).

No SQLite, o lease não decide nada para o próprio processo: o reaper pula os ids que estão no conjunto vivo
deste processo, em memória, e colhe o resto, inclusive as linhas com o `worker_id` deste processo que saíram do
conjunto.

**Prazo de vida, poda e órfãos,** na manutenção, a cada `maintenance_secs` (30) com jitter, em lotes de 1000,
uma transação por lote:

- **prazo:** `state IN ('scheduled','available') AND expires_at < agora`, pelo `rwfw_jobs_expiring`, para
  `dead(expired)` com `on_dead`, um SAVEPOINT por linha, como no reaper. A expiração continua durante uma
  pausa; o guia diz;
- **poda:** por estado terminal,
  `DELETE … WHERE id IN (SELECT id … WHERE state = $s AND finished_at < $corte ORDER BY finished_at LIMIT
  1000 FOR UPDATE SKIP LOCKED)`, repetindo enquanto os lotes voltam cheios, por até 10 s por rodada. As linhas
  de throttle com `next_at` de mais de um dia também saem;
- **nomes órfãos:** a varredura olha a frente de cada fila, os 1000 primeiros na ordem do claim, que é onde um
  órfão atrasa o claim. Um nome que este binário não conhece, esperando há mais de 10 min, dá `warn`; há mais
  de 24 h, vira `dead(unknown_kind)`, sem hook ([item 5](#5-rodar-um-job)). Os dois prazos são configuráveis.

**Stats,** por fila, limitados, contados pelo vigia ([item 9](#9-o-worker-em-execução)). O freio conta os dois
primeiros, cada um pelo seu índice parcial; um `scheduled` para depois das próximas 24 h não conta:

```sql
SELECT count(*) FROM (SELECT 1 FROM public.rwfw_jobs                       -- pelo rwfw_jobs_claim
                       WHERE state = 'available' AND queue = $q LIMIT $cap) s;
SELECT count(*) FROM (SELECT 1 FROM public.rwfw_jobs                       -- pelo rwfw_jobs_due_queue
                       WHERE state = 'scheduled' AND queue = $q
                         AND run_at < COALESCE($now, statement_timestamp()) + interval '24 hours'
                       LIMIT $cap) s;
SELECT run_at FROM public.rwfw_jobs WHERE state = 'available' AND queue = $q
 ORDER BY priority DESC, run_at, id LIMIT 1;          -- a espera de quem está na frente
```

O `$cap` é `max(max_backlog, backlog_warn) + 1`, para os alarmes contarem mesmo com o freio desligado
(`max_backlog: 0`). A contagem dos `scheduled` lê o `rwfw_jobs_due_queue`, e não o `rwfw_jobs_due`, que não
tem a fila: com ele, o plano genérico lia a tabela inteira em cada fila ([item 6](#6-o-esquema)).

### 8. Acordar

- **O enqueue publica o aviso na mesma transação:** `state.bus.publish_in(conn, Message::new("rwfw.jobs",
  queue))`, só quando o job entrou `available`. Um job atrasado, um debounce e um merge não avisam: o worker
  os acha pelo timer do próximo devido ou pelo poll. Um deles enfileirado por outro processo, com `run_at`
  antes do próximo poll (um `delay` ou um `debounce` menor que `poll_secs`), pode começar até `poll_secs`
  depois do horário ([item 7](#7-o-sql-do-worker)). O payload é constante por fila, então vários enqueues numa
  transação viram um aviso.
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
    R18), e o aviso é dispensável, porque o poll cobre. Num processo que ouve, a leitura vem do heartbeat do
    barramento, que passa a guardar o último valor. Num processo que não ouve (um `web` sem assinatura), o
    vigia ([item 9](#9-o-worker-em-execução)) lê `pg_notification_queue_usage()` a cada 30 s pelo pool do app.
- **O efeito entre apps:** a trava é do servidor inteiro, então o NOTIFY do enqueue de um app põe em série os
  commits que notificam de outros apps no mesmo Postgres. O guia diz, com o `jobs.notify: false`.
- **SQLite:** o barramento em memória entrega na hora do publish, antes do commit. Não faz mal aqui: o claim
  espera a única conexão do pool, então vê a linha depois do commit, ou nada depois de um rollback.
- **PgBouncer em modo transação sem `bus.listen_url`:** o worker loga uma vez "the bus is not listening; jobs
  poll every 5s" e segue no poll.

### 9. O worker em execução

- **`jobs::Worker::start(state: AppState).await -> anyhow::Result<WorkerHandle>`** sobe um supervisor por
  processo. Antes, ele confere a tabela ([item 6](#6-o-esquema)) e a dupla app e ambiente
  ([item 12](#12-papéis-e-ponto-de-entrada)) e devolve a recusa como `Err`: o `process::run`, o
  `process::serve` e o `attach_app` saem com o erro, e um `main` próprio recebe o `Result`. O `process::run`,
  o `process::serve`, o `attach_app` do `rwfw-tauri` e o `TestJobs::start_worker` o chamam; um `main` próprio
  também pode. É `#[must_use = "dropping the WorkerHandle stops the worker"]`. O `Worker::start` não lê o
  papel: quem chama decide. Ao subir, ele roda os ganchos `on_worker` do app
  ([item 12](#12-papéis-e-ponto-de-entrada)).
- **O `WorkerHandle`:**
  - `shutdown(prazo).await -> Released` faz os passos 1, 3, 4 e 5 do [item 10](#10-desligamento-e-deploy):
    para o claim, dispara o token com `Shutdown`, espera até o prazo e devolve o que sobrou, sem gastar
    tentativa. O `Released` traz os ids devolvidos;
  - `is_idle()`;
  - o `Drop` aborta sem devolver: o lease vence, e o reaper resgata;
  - o `process::run`, o `process::serve`, o `attach_app` e o `TestApp` começam o `shutdown` do handle antes do
    `bus.close()` (no item 10, ele começa no passo 1, e o `publish` do release continua funcionando depois do
    `close()`). Um `main` próprio guarda o handle até o fim, porque largá-lo derruba o worker. Para ter o
    resto do item 10 (sinais, HTTP com graça, `bus.close()`), ele usa o `rwfw_core::process::serve(app, role)`.
- **O supervisor:**
  - tem um `worker_id` = `{hostname}:{pid}:{6 letras}`;
  - roda o laço de cada fila, o heartbeat, o reaper, a manutenção e cada tarefa de tentativa e de `on_dead`
    dentro de `state.clock.clone().scope(..)`, porque o `tokio::spawn` não herda o relógio;
  - guarda um clone forte do `AppState`, porque o `JobContext` o entrega aos jobs. Para pelo `WorkerHandle`,
    quando o banco some (SQLSTATE 3D000) ou quando o pool fecha. Um `TestApp` que apaga o banco não deixa o
    worker em laço;
  - num outro erro, reinicia com espera de 1 s a 30 s e um `warn` por queda. Nunca para calado. O reinício
    recomeça só os laços das filas, o reaper e a manutenção: o `worker_id`, as tarefas em voo e o heartbeat
    continuam;
  - uma transição que falha por conexão, commit ou deadlock (conclusão, retry, dead, release) se repete com
    espera de 1 s a 30 s até gravar, e o id continua no conjunto do heartbeat enquanto isso. Uma que falha por
    erro de dado (SQLSTATE das classes 22 e 23, fora o 23505, que tem regra própria) não se repete: grava o
    mesmo desfecho com `last_error = "the outcome could not be stored: <sqlstate>"` e dá `error`. Uma
    conclusão ou um commit do `ctx.db()` que falha volta atrás, e o desfecho é gravado como `Err` pelo pool de
    controle, com `warn`; não é perda ([item 5](#5-rodar-um-job));
  - mostra o estado no `/health`.
- **As filas:** um processo roda todas as filas que algum job registrado nomeia, mais as de `jobs.queues`.
  - A concorrência é por fila: `jobs.queues.<nome>`, ou `jobs.concurrency` (5) para as outras.
  - Uma fila listada com 0 não roda neste processo. É assim que se divide um deploy.
  - O urgente vai numa fila própria com slots próprios; a prioridade só ordena dentro da fila (a porta da
    Vizzita antes dos seeds).
- **O laço de cada fila:**
  1. espera o aviso, o poll, o timer do próximo devido, um slot livre ou o desligamento;
  2. roda o stager;
  3. reivindica os slots livres e sobe uma tarefa por job. O claim confere a pausa no próprio comando
     ([item 7](#7-o-sql-do-worker)), então uma fila pausada não começa nada;
  4. se o claim encheu os slots, tenta de novo quando um liberar.
- **Os pools, no Postgres:** o worker tem pools próprios que nunca atendem requests, montados com as opções
  do pool do app (agem como o papel de execução, como o ouvinte do R18):
  - **o de controle,** com 2 conexões (`application_name=rwfw_jobs`): claim, transições e manutenção. Nenhum
    handler o pega;
  - **o do heartbeat,** com 1 conexão (`application_name=rwfw_jobs_heartbeat`), aberta na thread do
    heartbeat (abaixo), com `acquire_timeout` igual a `heartbeat_secs`. Nada mais a pega, então o heartbeat
    não espera a fila dos requests nem a manutenção;
  - **o dos jobs,** do tamanho da soma das concorrências, para o `ctx.db()`.

  Os três usam `ConnectOptions::connect_lazy(true)` e só abrem conexão no primeiro uso. Sem isso, o
  `Database::connect` do sea-orm abre e testa uma conexão no boot, que fica ociosa até o `idle_timeout` do
  sqlx (10 min). No SQLite tudo divide a única conexão do app.
- **O timeout de cada tentativa:**
  - no prazo, a tarefa é abortada, e o future cai no próximo `.await`;
  - a transição espera a tarefa terminar. Se ela não terminou 10 s depois do abort, é código bloqueante: sai
    um `error` ("job #42 (reports.build) ignored its timeout for 10s; it is blocking a thread: move it to
    ctx.spawn_blocking"), o slot continua ocupado (a thread está mesmo ocupada), e o job sai do conjunto do
    heartbeat, para o lease vencer e o job ser tentado em outro lugar;
  - o `ctx.spawn_blocking(|cancel| ..)` segura o slot e o lease até a closure voltar, mesmo depois do abort
    do timeout. A closure recebe o `CancelFlag`, que o timeout, o cancelamento, o desligamento e a auto-cerca
    ligam. Se ela não voltou depois do timeout, sai um `error` a cada 5 min ("job #42 (reports.build) is past
    its timeout inside ctx.spawn_blocking; its slot and lease stay held"), e o lease continua. O
    `tokio::task::spawn_blocking` direto não tem essa garantia: o abort solta só o `JoinHandle`, e o slot se
    libera com a closure ainda rodando. O guia diz;
  - nem o timer do tokio nem o `tokio::time` seguem o relógio de teste.
- **O lease:** 60 s, renovado a cada 15 s. O boot exige `heartbeat_secs <= lease_secs / 3`. A vitalidade
  (lease) é separada do prazo da tentativa (timeout).
- **O heartbeat, no Postgres,** roda junto com a auto-cerca numa thread do sistema, com um runtime
  `current_thread` próprio e a conexão do heartbeat. A fila passa a ela o conjunto vivo (o id, o `runs` e a
  hora do abort de cada job), e ela dispara os tokens e os `AbortHandle`, que funcionam de qualquer thread.
  Assim, jobs presos na CPU em número igual às threads do runtime do app não param o heartbeat dos outros: um
  job bloqueante tira do conjunto só o próprio job, 10 s depois do abort. Um ciclo sem conexão conta como não
  confirmado, sem reiniciar o supervisor. A thread para com o supervisor: o `Drop` do `WorkerHandle`, o 3D000
  e o pool fechado a avisam antes de abortar as tarefas, e ela sai sem renovar mais nada. O `Drop` não espera
  por ela. O `shutdown` a mantém até o fim do passo 5.
- **A auto-cerca, só no Postgres:** o prazo local de cada job conta do instante em que o último heartbeat
  confirmado foi enviado, não de quando a resposta chegou. Sem confirmação (o banco ou a rede caíram), o job
  recebe o token com o motivo `LeaseMayBeLost` em `envio + lease_secs − heartbeat_secs`, e a tarefa é
  abortada em `envio + lease_secs` (45 s e 60 s com os padrões), porque outra instância pode rodar o job
  depois que o lease vence. O banco carimbou o `lease_until` depois do envio, então a tarefa local termina até
  ele vencer, e o job resgatado só volta em `lease_until + heartbeat_secs` ([item 7](#7-o-sql-do-worker)):
  essa é a folga. Com `heartbeat_secs` até um terço do lease, o token só sai depois de pelo menos um heartbeat
  sem confirmação. Depois desse abort, o worker não grava desfecho: o id sai do conjunto, e o reaper resgata o
  job com `losses + 1`. A exceção é a closure do `ctx.spawn_blocking`, que o abort não para: a que não olha o
  `CancelFlag` pode rodar junto com a tentativa resgatada noutra instância, e o guia diz.
- **No SQLite** não há thread à parte nem auto-cerca (uma conexão só). O heartbeat roda no runtime do app,
  pelo pool único, e serve para o pedido de cancelamento e o `worked_at`. Um heartbeat ou um claim que estoura
  o `acquire_timeout` pula o ciclo sem erro. O lease não decide nada para o próprio processo: o reaper pula os
  ids do conjunto vivo em memória e colhe o resto, inclusive as linhas com o `worker_id` deste processo que
  saíram do conjunto.
- **O cancelamento:** `cancel_in(id)` e `jobs:cancel`:
  - um job `scheduled` ou `available` vira `cancelled`, na transação de quem chama;
  - num job `running`, o `cancel_in` grava `cancel_requested_at` num comando próprio. No Postgres, ele vai em
    autocommit no pool do app, fora da transação de quem chama, e o pedido não volta atrás com ela; o pool do
    app existe em todo papel, então uma página num processo `web` cancela do mesmo jeito. No SQLite, vai pela
    conexão de quem chama, porque o pool tem uma conexão só e uma transação aberta a segura: um comando em
    autocommit esperaria a própria transação até o `acquire_timeout`. Lá o pedido volta atrás com a
    transação de quem chama, e o guia diz. O próximo heartbeat dispara o token. O job pode terminar mesmo
    assim;
  - com `cancel_requested_at` preenchido, todo desfecho que não seja `Ok` (`Err`, `retry_in`, `snooze`,
    pânico, timeout, abort, o resgate do reaper e o release do desligamento) grava `cancelled`, com o motivo
    "cancel requested" em `last_error`, sem `on_dead`. `Ok` grava `completed`. O reaper lê a coluna, e só o
    `jobs:retry` a limpa;
  - `status_in` e `cancel_in` filtram pelo escopo de quem chama, que vai como parâmetro do comando. Num
    `ScopedDb` ou numa `ScopedTransaction`, sai do `Scope`: o tenant dele, ou nenhum filtro se ele é
    unscoped. Numa conexão crua no Postgres, sai de `COALESCE(current_setting('rwfw.tenant_id', true), '')`
    (uma conexão do pool que nunca teve escopo devolve NULL) e de `current_user =
    public.rwfw_unscoped_role()`. No SQLite, uma conexão crua vale como escopo vazio. Sem tenant e sem
    unscoped, o filtro é `tenant_id = ''`, como o escopo vazio do R17, que não vê linha protegida. Assim uma
    página só vê os jobs do seu tenant.
- **A manutenção** (stager, prazo, poda e órfãos) roda só nos papéis `worker` e `all`, em toda instância, a
  cada `maintenance_secs` (30) com jitter, sem trava de "uma instância por rodada". **O reaper** roda à parte,
  nos mesmos papéis, a cada `heartbeat_secs` (15). A segurança vem do `SKIP LOCKED`. Um lock de transação não
  cobre uma rodada de várias transações, e um lock de sessão quebra no PgBouncer; a eleição de líder é do R20.
  **O papel `web` nunca roda manutenção.**
- **O vigia** roda em todo processo com jobs registrados, de qualquer papel, fora da config de teste
  ([item 12](#12-papéis-e-ponto-de-entrada)): a amostra por fila e o freio, os alarmes do
  [item 11](#11-tentativas-dead-prazo-retenção-e-crescimento) (menos o dos nomes órfãos, que sai da varredura
  da manutenção) e a leitura do disjuntor ([item 8](#8-acordar)). Quem o sobe é o `RwfwApp` no `build()` e no
  `build_app()`, então um `main` próprio e o papel `web` também o têm. Ele usa o pool do app e para no
  `bus.close()` (ou com o runtime). Num processo que ouve o barramento, o uso da fila de avisos vem do
  heartbeat do barramento, que passa a guardar o último valor; num que não ouve, o vigia lê
  `pg_notification_queue_usage()` a cada 30 s.

### 10. Desligamento e deploy

O `process::run` trata SIGTERM e SIGINT, e o `process::serve` faz o mesmo para um `main` próprio
([item 12](#12-papéis-e-ponto-de-entrada)). Com o handler instalado, o app como PID 1 recebe o SIGTERM. O
SIGTERM e o grupo de processos são só do unix (`#[cfg(unix)]`). O `rwfw-core` também compila no Windows, onde
o edge-agent da Vizzita o usa, e lá o `process::run` e o `process::serve` tratam só o Ctrl-C.

1. Para o claim (o `shutdown` do `WorkerHandle` começa aqui) e o accept do HTTP (`with_graceful_shutdown`).
2. `bus.close()`: as conexões SSE terminam, e o `EventSource` reconecta noutra instância com o refresh do R18.
   O `publish` continua funcionando depois do `close()`.
3. Dispara o token de cada job, com o motivo `Shutdown`, para quem para por conta própria. Depois dele, todo
   desfecho que não seja `Ok` vira release (`available`, sem gastar tentativa até `max_releases`), e não
   retry. Com o cancelamento pedido, vira `cancelled` ([item 9](#9-o-worker-em-execução)).
4. Espera os requests e os jobs em andamento, até `jobs.shutdown_secs` (8 s, abaixo dos 10 s do Docker antes
   do SIGKILL).
5. Aborta o que sobrou, inclusive o future do `axum::serve` com os requests que não terminaram, e devolve os
   jobs, num UPDATE cercado por job:
   - o job volta para `available` com `run_at = agora`, e o release publica `rwfw.jobs`, para outra instância
     pegar na hora;
   - não gasta tentativa enquanto `releases < max_releases` (10); depois, o release conta;
   - o release que bate num pendente mais novo da mesma chave vira `cancelled` ("superseded by job N"), e os
     outros jobs seguem;
   - um job com o cancelamento pedido vira `cancelled`;
   - um job cuja closure do `ctx.spawn_blocking` ainda roda não volta para `available`: vai para `scheduled`
     com `run_at = lease_until + heartbeat_secs`, sem gastar tentativa e sem publicar `rwfw.jobs`, porque a
     closure só para com a saída do processo. Vale também para o `WorkerHandle::shutdown` e para o segundo
     sinal.
6. Fecha os pools com prazo de 1 s e sai com `std::process::exit(0)`, sem esperar o `Drop` do runtime: um
   `spawn_blocking` ou uma tarefa presa não seguram a saída.

Um segundo sinal, em qualquer passo, devolve o que ainda roda e sai.

| Situação | O que acontece com um job em andamento |
|---|---|
| desligamento gracioso | termina dentro do prazo, ou volta sem gastar tentativa. Efeitos parciais são possíveis: pelo menos uma vez |
| rolling deploy | o mesmo, e o aviso do release acorda a instância nova. Um worker antigo nunca pega um nome novo; args que ele não decodifica esperam 60 s, até 10 vezes |
| SIGKILL, OOM, `panic = "abort"` | a linha fica `running` até o lease vencer, e o reaper a resgata entre lease e lease + `heartbeat_secs` (de 60 a 75 s com os padrões); ela volta a rodar depois do backoff, nunca antes de `lease_until + heartbeat_secs`. Conta a tentativa e `losses + 1`; com 3 perdas, `dead(lost_too_often)`, para um job que derruba o processo não derrubar um processo por tentativa |
| partição de rede | a auto-cerca aborta o job antes de o lease vencer no banco; a outra instância o resgata depois do lease; as conclusões são cercadas. Uma closure do `ctx.spawn_blocking` só para quando volta, ou quando olha o `CancelFlag` |
| `main.rs` anterior ao R19 | o boot recusa se há jobs registrados ([item 12](#12-papéis-e-ponto-de-entrada)) |
| `rwfw dev` com Ctrl-C | o app roda num grupo de processos próprio, e o Ctrl-C vira um SIGTERM a esse grupo; o `rwfw dev` espera `shutdown_secs + 1` s e só então mata. O `rwfw dev` passa `jobs.shutdown_secs: 2` pelo ambiente, então vale também para os apps que já existem |
| drenar sem sair (o `rearme.rs` do api-broker) | `jobs:pause --all`, esperar o `jobs:status` mostrar `drained` (`running 0`, com a pausa gravada há mais de `heartbeat_secs`), e `jobs:resume --all`. Isso drena só os jobs: os requests que chamam o provedor continuam |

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
  - cada um sai como `error` no log e roda o `on_dead` do tipo que o define, menos o `undecodable`, que não
    tem como montar o `self`, o `unknown_kind`, cujo tipo nenhum binário vivo conhece, e o dead do próprio
    `rwfw.dead_hook` ([item 5](#5-rodar-um-job));
  - o `jobs:retry` traz de volta.
- **O prazo de vida é opcional e conta do `run_at` gravado:** `expires_at = run_at + expire_after`, no SQL do
  enqueue. No debounce, cada chamada que junta recalcula `expires_at = run_at novo + expire_after`; no
  throttle, o prazo conta do slot gravado, não do pedido. Para isso, a linha guarda `expire_after_ms`. O
  `jobs:retry` o recalcula a partir de agora, com o `expire_after_ms` da linha. Fora isso, o prazo é fixo.
  Vale para o job que espera, antes da primeira tentativa ou entre tentativas; um job rodando não é
  interrompido. Sem prazo, um worker parado por dias acumula jobs, os alarmes disparam, e tudo roda quando ele
  volta: e-mail não vence. O guia recomenda o prazo para trabalho que perde o sentido, como um push que não
  serve depois de 30 s. O pg-boss apaga em silêncio o que está na fila há 14 dias; aqui o vencido aparece como
  `dead(expired)`.
- **Retenção:** `completed` 24 h, `cancelled` 24 h e `dead` 14 d, configuráveis. `completed_hours: 0` apaga
  na conclusão. Os args de um job sensível saem quando ele termina, e do dead depois do `on_dead`, ou na
  transição quando não há hook.
- **Limites:**

  | O que | Limitado por |
  |---|---|
  | linhas pendentes | as regras de dedupe do app, o `expire_after`, os alarmes e o freio de backlog |
  | linhas terminais | a retenção |
  | erros | só o último (`last_error`, 4 KB); o histórico por tentativa é do R30 |
  | args | `max_args_bytes` (64 KB) |
  | linhas de throttle | a poda depois de um dia |
  | linhas de fila | uma por fila |

- **O freio de backlog.** Acima de `max_backlog` jobs esperando numa fila (1 milhão por padrão; 0 desliga),
  o enqueue falha com "queue `default` has about 1,000,000 jobs waiting (jobs.max_backlog); enqueue refused.
  A loop may be enqueueing (docs/JOBS.md#runaway)". Esperando quer dizer `available`, mais `scheduled` com
  `run_at` nas próximas 24 h. Um `scheduled` mais distante não conta, para lembretes agendados não travarem a
  fila. Os enqueues internos (o `rwfw.dead_hook`) nunca passam pelo freio. Com `max_backlog: 0`, o freio
  desliga e os alarmes continuam.
- **A amostra** é do vigia ([item 9](#9-o-worker-em-execução)). Uma vez por minuto por fila, o primeiro
  processo com jobs registrados que pega a vez conta os dois estados, cada um pelo seu índice parcial, até
  `max(max_backlog, backlog_warn) + 1`, e grava a soma em `waiting`. A vez é pega em autocommit, e o INSERT
  cria a linha da fila que nenhum worker serviu ainda:

  ```sql
  INSERT INTO public.rwfw_job_queues (name, sampled_at) VALUES ($q, COALESCE($now, statement_timestamp()))
  ON CONFLICT (name) DO UPDATE SET sampled_at = EXCLUDED.sampled_at
   WHERE rwfw_job_queues.sampled_at IS NULL
      OR rwfw_job_queues.sampled_at < EXCLUDED.sampled_at - interval '1 minute'
  RETURNING name;                                        -- voltou linha: a vez é deste processo
  ```

  A contagem roda fora da transação que trava a linha, e o `waiting` é gravado depois. O worker também cria
  as linhas das suas filas ao subir ([item 7](#7-o-sql-do-worker)). Cada processo relê a
  tabela a cada minuto, e o enqueue compara com o que está em memória, sem SQL.
- **Os alarmes,** no log com alvo `rwfw::jobs`, saem do vigia, menos o dos nomes órfãos, que sai da
  varredura da manutenção:
  - `warn` quando os jobs esperando numa fila (`available` e `scheduled` das próximas 24 h, como no freio)
    passam de `backlog_warn` (10 mil);
  - `warn` quando a fila cresceu nas últimas 5 amostras e a espera de quem está na frente passa de 5 min (a
    regra da Vizzita: medir a derivada, não a taxa);
  - `error`, a cada 5 min, quando uma fila tem jobs esperando, o da frente há mais de 2 min, e nenhum worker a
    serviu nos últimos 2 min (`worked_at`). Pega o `main.rs` velho que escapou, e a divisão de papéis que
    esqueceu uma fila, porque o vigia roda em todo papel;
  - `warn` para nomes órfãos;
  - `warn` quando `n_dead_tup > 10 × n_live_tup` e o último autovacuum tem mais de 10 min.
- **VACUUM:** o worker não tenta, porque o papel de execução não é dono e o comando passaria sem fazer nada.
  A migration, que roda como dono, põe os parâmetros de autovacuum e o fillfactor. O guia explica o
  `autovacuum_naptime` (do servidor, não da tabela) para vazão alta, as transações longas que seguram o
  horizonte (no banco da fila, as que têm xid, os comandos longos e as leituras em REPEATABLE READ; em outro
  banco do servidor, as que têm xid, enquanto houver transação aberta no banco da fila) e o
  `idle_in_transaction_session_timeout` nos papéis web.

### 12. Papéis e ponto de entrada

**`rwfw_core::process::run`.** O `main.rs` gerado vira:

```rust
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rwfw_core::process::run(
        rwfw_core::process::Entry::new(my_app::build_app)
            .migrations(my_app::run_migrations)
            .modules(my_app::registered_modules),
    )
    .await
}
```

O `Entry` é um builder, para crescer sem quebrar. O `process::run` carrega a config, liga o log e lê o
argumento:

| Argumento | O que faz |
|---|---|
| (nenhum) | o papel da config (`role`, padrão `all`) |
| `web` | só HTTP; o enqueue funciona |
| `worker` | só o worker, sem listener HTTP |
| `all` | os dois |
| `__rwfw <comando>` | o `command::run`, como hoje |
| qualquer outro, e o `--help` | o `commands` do app; sem ele, ou com `Ok(false)`, o erro "unknown command `wroker`; use web, worker, all or __rwfw <command>", no lugar do web calado de hoje |

- **Os comandos do app** vão no `.commands(my_app::run_command)`, opcional:
  `async fn run_command(config: AppConfig, args: Vec<String>) -> anyhow::Result<bool>`. O `process::run` o
  chama com os argumentos que não são papel nem `__rwfw`, depois de carregar a config e ligar o log.
  `Ok(false)` quer dizer "não conheço", e aí vale o erro "unknown command". Um comando que precisa rodar antes
  da config (o `healthcheck` do api-broker) fica no `main`, antes da chamada ao `process::run`.
- **O HTTP** sobe com `axum::serve(listener,
  router.into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(..)`, e o `ConnectInfo` é
  o dos `main.rs` do lettrebox, do Coffrebox e do api-broker (só o do lettrebox tem também o desligamento
  gracioso). Assim o `ConnectInfo<SocketAddr>` continua chegando aos handlers e aos middlewares. O `main.rs`
  gerado de hoje não o tem, e passa a ter.
- **Precedência do papel:** o argumento, depois a chave `role` no topo da config (`RWFW__ROLE` pelo carregador
  de sempre), depois `all`. O papel fica no topo, e não em `jobs`, porque também governa o agendador do R20.
  O `build` lê o papel da config. O `process::run` grava nela o papel do argumento antes de chamar o
  `build_app`, então o `build`, o `/health` e o vigia veem o papel certo; um `main` próprio faz o mesmo.
- **O `lib.rs`** ganha o `build_app`, e o `build_router` fica para o `TestApp`, o `#[rwfw_macros::test]` e o
  `attach` antigo do `rwfw-tauri`:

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
  `into_router()`.
- **Um `main` próprio,** como o do api-broker, tem dois caminhos:
  - `rwfw_core::process::serve(app: App, role: Role) -> anyhow::Result<()>`, com o `App` que o `build_app`
    devolve, depois de carregar a config. Ele faz o item 10 inteiro: sinais, HTTP com graça e `ConnectInfo`,
    worker, `bus.close()` e saída. Ele recusa um papel diferente do que o `App` usou no `build`: "the app was
    built for role worker, but serve got all: set role in the config before build_app";
  - `build_app`, `into_parts` e `Worker::start(state).await?`, que devolve o `WorkerHandle`
    ([item 9](#9-o-worker-em-execução)). O `main` guarda o handle até o fim, porque largá-lo derruba o worker,
    e desliga pelo `WorkerHandle::shutdown(prazo)`.

  O `process::run` e o `process::serve` só voltam com `Err`, quando o boot falha. Depois do desligamento eles
  saem pelo `exit(0)` do passo 6 do item 10, sem rodar o código seguinte nem os destrutores. O guia diz.
- **`RwfwApp::on_worker(|state: AppState| async move { .. })`** roda uma vez quando o worker sobe, só nos
  papéis `worker` e `all`: pelo `process::run`, pelo `process::serve`, pelo `attach_app` do desktop, pelo
  `Worker::start` de um `main` próprio e pelo `start_worker()` do `app.jobs()`. Nunca roda sozinho num teste.
  Um erro dá `error` no log, e o worker segue. O worker não espera o gancho: ele roda numa tarefa à parte, e o
  claim começa junto.
  - É o lugar para semear, até o R20, os jobs periódicos que se reagendam. O tipo tem `unique = "pending"` e
    uma chave fixa; o job termina com `enqueue_in(ctx.db(), Enqueue::new(..).delay(intervalo))`, e a
    continuação faz commit junto com a conclusão.
  - O tick só enfileira o trabalho (com `unique` e `after_dead`) e a própria continuação, numa fila só dele,
    sem chamar nada de fora. Assim ele não morre quando um provedor cai, e o freio da fila do trabalho não o
    alcança. Um tick que vira dead só volta no próximo boot, com o `error` do dead.
  - Duas instâncias que semeiam ao mesmo tempo podem criar duas cadeias, que se juntam na continuação
    seguinte: a continuação que acha um pendente com a chave devolve `Duplicate`, e a cadeia dela para.
  - Com `unique = "active"` a cadeia não funciona: a continuação, inserida antes da conclusão na mesma
    transação, acha a própria linha `running` com a chave.
  - Um laço em `tokio::spawn` no `build_app` roda também no papel `web` e em cada teste; o guia diz.
- **A recusa do boot.** O `RwfwApp::build()` e o `App::into_router()` jogam o `AppState` fora, então nenhum
  worker pode subir depois deles. Com jobs registrados e papel diferente de `web`, os dois recusam fora do
  harness de testes:

  > jobs are registered (billing.send_receipt and 3 more), but nothing in this process can run them:
  > main.rs starts the app without rwfw_core::process::run (UPGRADING, 0.1.0-alpha.20). Set `role: web` if
  > another process runs the jobs

  - **O harness é a config de teste:** o `AppConfig::for_test`, o `for_test_sqlite` e o `load_for_test`
    marcam a config (um campo que nem o YAML nem o ambiente põem), e só essa marca libera. O slot task-local
    não decide a recusa. Com a marca, o `build` não recusa, o vigia não sobe e nenhum worker sobe sozinho.
  - Assim a suíte do `rwfw-app` (o `tests/common`, o e2e, o `routes.rs`, o `lazy_poll.rs` e os outros) e o
    `tests/headless.rs` do `rwfw-tauri`, que usam o `for_test`, continuam passando sem mudança com o
    `demo.export` registrado. Um teste de app que monta a config de outro jeito precisa de `role: web`.
  - Um job do core conta só quando a config o liga (o `rwfw.mail.send` do R22 conta quando o app configura
    `mail`), e o `rwfw.dead_hook` nunca conta ([item 1](#1-declarar-um-job)).
  - O que escapa (um `main` próprio que nunca chama `Worker::start`) cai no alarme "fila sem worker", que o
    vigia dá em todo processo com jobs registrados ([item 9](#9-o-worker-em-execução)).
- **O papel `worker` não abre listener HTTP no R19.** O compose e o Dockerfile gerados não têm healthcheck
  HTTP no app.
- **No papel `worker`,** o `build` não monta o pool de escopo, porque o processo não atende requests. Nos
  outros papéis, o pool de escopo abre uma conexão no boot.
- **Deploy:**
  - o entrypoint vira `exec rwfw-app "$@"`;
  - o compose gerado continua com um serviço `app` no papel `all` ("dev e apps pequenos rodam tudo num
    processo");
  - o `DISTRIBUTION.md` mostra a divisão: `app` com `RWFW__ROLE=web`, e `worker` com `command: ["worker"]`,
    `RWFW_RUN_MIGRATIONS=0`, `stop_grace_period` acima de `jobs.shutdown_secs` + 2 s e
    `healthcheck: disable: true`. O papel `worker` não abre HTTP, e o `HEALTHCHECK` que a imagem do
    Coffrebox, do neodrive e do api-broker traz o deixaria `unhealthy`, o que faz o Coolify dar o deploy como
    falho.
- **`rwfw dev`** roda o papel `all` e lista as filas do worker:
  - passa `RWFW__JOBS__SHUTDOWN_SECS=2` no ambiente do filho, como já passa o `RWFW_ENV`;
  - sobe o filho num grupo de processos próprio (o `process_group(0)` do `tokio::process::Command`, só no
    unix), para o Ctrl-C do terminal não chegar ao app direto;
  - no Ctrl-C, manda o SIGTERM ao grupo pelo `libc::kill`, espera `shutdown_secs + 1` s (3 s) e só então mata
    o grupo. Fora do unix, mantém o kill de hoje. O
    reinício a cada save, com o cargo-watch, é um dos pontos não verificados.
- **`rwfw-tauri`** ganha `attach_app(app, config, build_app)`: sobe o worker (papel `all`, SQLite), e o
  fechamento da janela roda o desligamento com 2 s de prazo. O template desktop do `rwfw new` passa a
  chamá-lo. O `attach(app, config, build_router)` antigo, com jobs registrados, recusa, com uma mensagem que
  aponta o `attach_app`. Nenhum app usa o `rwfw-tauri` ainda.
- **Um app e um ambiente por banco.** A `public.rwfw_jobs` é uma por banco, como o ledger das migrations. O
  worker grava `worked_by = "{app}/{env}"` nas filas que serve, com `{app}` igual ao nome do arquivo do
  executável (`std::env::current_exe()`), que `jobs.app_name` sobrescreve. Na imagem gerada, todo executável
  se chama `rwfw-app`, então o Dockerfile gerado põe `ENV RWFW__JOBS__APP_NAME=${APP_PACKAGE}`. O canal do
  barramento não entra. O worker cria as linhas das suas filas ao subir ([item 7](#7-o-sql-do-worker)), então
  a conferência não depende do vigia. Ao subir, se outra dupla serviu alguma dessas filas nos últimos 2 min,
  ele recusa ("another app or environment works queue `mail` in this database (my-app/production); give each
  its own database"). Em execução, a mesma situação dá `error` a cada 5 min, e o worker continua servindo os
  nomes que conhece.

### 13. Configuração

```yaml
role: all                  # web | worker | all; o argumento da linha de comando vence
jobs:
  app_name: ~              # o {app} do worked_by (item 12); sem valor, o nome do executável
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
  - zeros onde não cabem, `lease_secs < 10` e `heartbeat_secs > lease_secs / 3`;
  - concorrência fora de 0 a 1000;
  - um `after_dead` de algum tipo maior que `retention.dead_days`;
  - o papel `worker` sem a tabela.
- **O boot avisa:**
  - uma fila em `jobs.queues` que nenhum job usa;
  - um `backlog_warn` maior que um `max_backlog` ligado;
  - no Postgres, quando as conexões que este processo pode abrir (o pool do app, o de escopo, o ouvinte, o
    de controle, o do heartbeat e o dos jobs) passam da metade do `max_connections` do servidor. O guia faz a
    conta para várias réplicas.
- **O harness** não sobe worker sozinho; os testes de timeout e de lease usam valores curtos
  (`jobs.lease_secs: 10` com `heartbeat_secs: 1`, `timeout = "1s"` no tipo).

### 14. Drivers

- **`pub(crate) trait Driver`** junta o dialeto SQL: insert (sem regra, unique, debounce, throttle), stage,
  claim, heartbeat, transições, reaper, prazo, poda, stats, a vez e a amostra do vigia, pausa e retomada. Fica
  interno no R19: não há um segundo driver de fora, e o adaptador pg-boss está fora desta leva.
- **Postgres:** `SKIP LOCKED`, `xmax = 0` para "inseriu", `jsonb`, `timestamptz`.
- **SQLite e desktop:**
  - a mesma tabela, então o enqueue é transacional numa `Scope::begin` e os jobs sobrevivem ao restart;
  - a mesma estrutura de SQL, com o dialeto do [item 3](#3-unicidade-debounce-e-throttle): sem `FOR UPDATE`,
    sem o prefixo `public.`, sem o alias da tabela no `RETURNING`, `min`/`max` escalares no lugar de
    `LEAST`/`GREATEST` (o `min`/`max` devolve NULL quando um argumento é NULL, e o `LEAST`/`GREATEST` o
    ignora), `WHERE true` antes do `ON CONFLICT` num `INSERT … SELECT`, e os horários vindos do Rust
    (`clock::now()` em texto do `Sql::time`), porque o SQLite não tem `now()` nem `make_interval`;
  - sem `xmax`, o debounce e o modo juntar do throttle usam dois comandos dentro de um `BEGIN IMMEDIATE` (ou
    de um savepoint, quando já há transação): o `INSERT … ON CONFLICT DO NOTHING RETURNING id` e, se nada
    voltou, o `UPDATE … RETURNING id`;
  - o `cancel_in` de um job rodando vai pela conexão de quem chama ([item 9](#9-o-worker-em-execução));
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
  (1), o de controle (2), o do heartbeat (1) e o dos jobs (a soma das concorrências). São tetos, abertos sob
  demanda, salvo a conexão que o pool do app e o de escopo abrem no boot; três réplicas com tudo cheio já
  passam dos 100 do Postgres padrão. O guia faz a conta.

### 16. Observabilidade e health

- **Logs com alvo `rwfw::jobs`,** um span por tentativa: `job{job.name, job.id, job.queue, job.attempt,
  job.tenant}`, com os campos estáveis para o R32: `job.outcome`, `job.wait_ms` (do `run_at` ao claim) e
  `job.run_ms`. Os args nunca vão para o log, sensíveis ou não.

  | Nível | Eventos |
  |---|---|
  | `debug` | enfileirado, reivindicado, concluído |
  | `info` | worker subiu (papel e filas), jobs devolvidos no desligamento |
  | `warn` | retry agendado, lease perdido, abort da auto-cerca ou conclusão descartada pela cerca, conclusão ou commit do `ctx.db()` que falhou, resgate, args que não decodificam, hook do `on_dead` que não acha a linha morta, nome órfão, backlog e derivada, tuplas mortas, disjuntor, barramento sem ouvir, queda do banco |
  | `error` | dead, `on_dead` que falhou, `on_worker` que falhou, job preso depois do timeout (também dentro do `ctx.spawn_blocking`), desfecho que não pôde ser gravado, fila sem worker, outro app ou ambiente no banco |

- **`state.jobs.stats()`** devolve, por fila: `scheduled`, `available`, `running` e `dead` (contagens
  limitadas), a espera de quem está na frente, `paused` e `worked_at`.
- **O `/health`** continua sem consulta ao banco e ganha `"role": "all"` e `"jobs": {"worker": "running" |
  "draining" | "restarting" | "off", "running": 3}`.

### 17. Comandos `jobs:*`

Rodam como `<app> __rwfw jobs:…`, pelo login, e o `rwfw jobs …` os repassa como o `rwfw migrate`. O nome com
dois-pontos segue a regra do `command.rs`. Um app com `run_rwfw_command` próprio, como os cinco de hoje, só
ganha os `jobs:*` quando passa o `__rwfw` ao `rwfw_core::command::run`.

| Comando | O que faz |
|---|---|
| `jobs:status` | por fila: contagens, espera de quem está na frente, pausa, último worker e `drained` (`running 0`, com a pausa gravada há mais de `heartbeat_secs`) |
| `jobs:list [--state dead] [--queue q] [--name n] [--limit 50]` | id, nome, fila, estado, tentativa, `run_at`, `last_error`; args cortados, e escondidos nos sensíveis |
| `jobs:show <id>` | a linha inteira, com o erro; `<sensitive>` no lugar dos args |
| `jobs:retry <id>… [--no-expire]` ou `jobs:retry --dead [--name n] [--since 2h] --limit N [--no-expire] [--yes]` | volta para `available` com `run_at = agora`. Zera `attempt`, `losses`, `snoozes`, `releases` e `decode_failures`; põe NULL em `cancel_requested_at`, `dead_reason`, `finished_at`, `worker_id` e `last_error`; `expires_at = agora + expire_after_ms` da linha, ou NULL quando ela não tem prazo; o `--no-expire` põe NULL em `expires_at` e em `expire_after_ms`. O lote mostra a contagem antes e exige `--limit`, para não reencher a fila com 99 mil dead. Recusa o job cuja chave está ocupada, o que perdeu os args e o que tem o `on_dead` pendente |
| `jobs:cancel <id>…` ou `jobs:cancel --name n [--state available]` | cancela os que esperam e pede o cancelamento dos que rodam; também é como se descartam nomes órfãos |
| `jobs:pause <fila> \| --all [--reason ..]` e `jobs:resume …` | drenar sem sair; a fila drenou quando o `jobs:status` mostra `drained` |
| `jobs:purge --state dead [--name n] --before 7d [--yes]` | apaga em lotes; pula o dead que tem o `on_dead` pendente |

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
- **`watch_once()`:** uma rodada do vigia (a amostra, o freio, os alarmes e a leitura do disjuntor), que no
  harness não sobe sozinho. Ele sempre pega a vez e relê a tabela na hora. O alarme pela derivada pede cinco
  `watch_once()` com um `travel` de 1 min entre eles, como os 5 minutos da produção.
- **`start_worker() -> WorkerGuard` e `wait_idle()`:** um worker de verdade em segundo plano, para os testes de
  concorrência com o `another_instance`. Ele roda o `on_worker` do app. O `wait_idle` espera até 5 s e,
  se estourar, mostra os estados.
- **`TestApp::builder().provide(valor)`** troca um serviço do app por um falso antes do boot. O `build`
  aplica os falsos depois dos `provide` do app, então o `state.get::<T>()` do handler e o `ctx.get::<T>()` do
  job devolvem o falso. O `another_instance` herda os falsos. Um falso de um tipo que o app não proveu falha o
  teste ([item 5](#5-rodar-um-job)).
- **Como o harness chega ao app:** o slot task-local do R18 passa a levar o `AppState` inteiro, não só o
  `Bus`. O `TestApp` o guarda num campo, e o `Drop` para o worker antes do `bus.close()` e do banco.
- **Nenhum worker sobe sozinho num teste,** nem o vigia, nem o `on_worker`: os testes rodam num runtime de uma
  thread e devem ser determinísticos.
- **O que o teste pode supor:** no Postgres, um rollback não deixa job; no SQLite, o `ScopedDb` faz commit a
  cada comando, e o job fica, como o dado. Unicidade, debounce, throttle, backoff e prazo seguem o `travel`.

### 19. O guia e o resto da documentação

- **`docs/JOBS.md`, servido por `rwfw docs jobs`, em inglês:**
  - declarar um job, as opções, a chave explícita no `unique` (um campo novo com `#[serde(default)]` muda o
    hash dos args), evoluir os args;
  - `enqueue_in` contra `enqueue`, e a regra do escopo;
  - a tabela de dedupe, `after_dead` e o laço do poller;
  - os resultados, o `on_dead` e o `ctx.db()`;
  - os serviços do app (`provide`, `state.get` e `ctx.get`);
  - o trabalho periódico até o R20: o job que se reagenda, semeado no `on_worker`, ou o `throttle_drop` com
    chave fixa, o tick separado do trabalho, o que acontece quando ele morre, e por que não um laço em
    `tokio::spawn` no `build_app`;
  - timeouts e o `ctx.spawn_blocking` com o `CancelFlag` (o `tokio::task::spawn_blocking` direto não segura
    o slot nem o lease);
  - o `HAS_ON_DEAD` de quem escreve o trait à mão, e o `cancel_in` do SQLite, que volta atrás com a transação
    de quem chama;
  - que o `process::run` e o `process::serve` saem pelo `exit(0)`, sem rodar o código depois deles;
  - papéis, deploy, `stop_grace_period`, desligamento e o que acontece num deploy;
  - pelo menos uma vez e idempotência;
  - retenção, alarmes, o freio (`#runaway`), o vacuum e as transações longas;
  - o custo do NOTIFY, o disjuntor e o PgBouncer;
  - o orçamento de conexões;
  - SQLite e desktop;
  - o CLI e os testes;
  - migrar um worker feito à mão, com o lettrebox e o api-broker de exemplo.
- **Os outros guias:**
  - `TESTING.md`: o `app.jobs()` e o `TestApp::builder().provide`, e a linha de "fakes for queues" sai;
  - `TENANCY.md`: a seção do worker aponta para os jobs e para a `ScopedTransaction`;
  - `BUS.md`: o canal `rwfw.jobs` e o custo;
  - `MODULES.md`: jobs em módulos, que precisam estar linkados;
  - `ARCHITECTURE.md` e `DISTRIBUTION.md`: papéis, compose e entrypoint; no `DISTRIBUTION.md`, o serviço
    `worker` com `healthcheck: disable: true`, porque o papel `worker` não abre HTTP;
  - o link em `crates/rwfw-core/docs/`.
- **Skills:** uma nova, `rwfw-jobs`, em `crates/rwfw-cli/agent-files/skills/`. A `rwfw-module`, a
  `rwfw-testing` e a `rwfw-upgrade` apontam para ela.
- **ROADMAP:**
  - o princípio 2, como no item 14;
  - a linha "o pg-boss … é fila com polling": o pg-boss tem NOTIFY opcional desde a 12.21;
  - a Ordem ("fakes desde o primeiro dia") e a rodada 7 ("Os fakes (e-mail, fila, …)"): a fila testa na
    tabela real, pelo `app.jobs()`, sem fake;
  - a linha do R21 ganha "orçamento de chamadas de saída" ([Fora do R19](#fora-do-r19)).

## Mensagens

Ao subir:

- "config `jobs` is invalid: `queues.mail`: invalid type: string \"two\", expected an integer";
- "role `wroker` is not one of web, worker, all";
- "unknown command `wroker`; use web, worker, all or __rwfw <command>";
- "queue name `Mail` is not valid: use lower-case letters, digits, `_`, `.` and `-`, 1 to 64 bytes";
- "jobs.lease_secs must be at least 10", "jobs.heartbeat_secs must be at most a third of jobs.lease_secs" e
  equivalentes;
- "job `billing.send_receipt` is declared twice: billing::SendReceipt and legacy::Receipt";
- "job name `rwfw.cleanup` is reserved for rwfw (billing::Cleanup)";
- "job `accounts.reconcile` holds its key 30d after a dead job (after_dead), longer than the 14d dead jobs
  are kept (jobs.retention.dead_days)";
- "the rwfw_jobs table is missing: run the app's `migrate` command";
- a recusa do `main.rs` antigo, no [item 12](#12-papéis-e-ponto-de-entrada);
- a recusa do `attach` antigo do `rwfw-tauri`: "jobs are registered, but rwfw_tauri::desktop::attach cannot
  run them: call attach_app(app, config, build_app)";
- "another app or environment works queue `mail` in this database (my-app/production); give each its own
  database";
- "the app was built for role worker, but serve got all: set role in the config before build_app";
- `warn`: "jobs.queues lists `mial`, which no job uses";
- `warn`: "this process can open 183 connections (app 16, scope 16, bus 1, jobs 2 + heartbeat 1 + 147), more
  than half of the server's max_connections (100)".

Na execução (`QueueError`, os comandos `jobs:*` e o `MissingService`):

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
  sensitive and its args are gone";
- `jobs:retry`, com o hook do `on_dead` pendente: "job #12 has its on_dead pending; retry it after the hook
  runs";
- o `get` de um serviço que o app não proveu (`MissingService`, que no job vira retry e no handler um 500):
  "service `my_app::Mailer` was not provided; call RwfwApp::provide(..) in build_app";
- no teste, um falso de um tipo que o app não proveu: "the app never provided `lettrebox::NullBackend`;
  provide the type the app gets, such as Arc<dyn MailBackend>".

No log (alvo `rwfw::jobs`):

- `info`: "jobs worker started (role all): queues mail (2), default (5)";
- `info`: "released 3 running jobs at shutdown: #40, #41, #44";
- `warn`: "job billing.send_receipt #42 failed (attempt 2 of 10), retrying in 30s: <erro>";
- `warn`: "job billing.send_receipt #42 returned Ok, but its transaction did not commit: <erro>";
- `error`: "job billing.send_receipt #42 is dead after 10 attempts: <erro>";
- `warn`: "job #42 (billing.send_receipt) lost its lease; attempt 1's result was discarded";
- `warn`: "job #42 (billing.send_receipt) was rescued: worker <id> stopped renewing its lease";
- `error`: o job preso depois do timeout, no [item 9](#9-o-worker-em-execução);
- `error`, a cada 5 min: "job #42 (reports.build) is past its timeout inside ctx.spawn_blocking; its slot and
  lease stay held";
- `error`: "job #42 (billing.send_receipt): the outcome could not be stored (22021); recorded as an error
  instead";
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
- `error`: "on_dead of billing.send_receipt #42 failed (attempt 3 of 10): <erro>";
- `warn`: "the dead row of job #42 (run 3) was retried or purged; its on_dead did not run";
- `error`: "an on_worker hook failed: <erro>; the worker keeps running";
- `error`, a cada 5 min: "another app or environment works queue `mail` in this database (other-app/production);
  this worker keeps serving the jobs it knows".

## Onde o código mora

- `crates/rwfw-core/src/jobs/`:
  - `mod.rs`: `Jobs`, `Job`, `JobOptions`, `Enqueue`, `Enqueued`, `JobId`, `JobInfo`, `QueueStats`,
    `JobError`, `Failure`, `QueueError`, `JobConnection`, `register!` e a reexportação do `#[job]`;
  - `registry.rs`: o registro pelo `inventory` e as conferências de nome;
  - `enqueue.rs`: os inserts sem regra, unique, debounce e throttle, a guarda do tenant e o freio;
  - `context.rs`: `JobContext`, `CancelReason` e `CancelFlag`, com o `get` e o `spawn_blocking`, e o
    `ScopedDb` do job;
  - `worker.rs`: o supervisor, as filas, a thread do heartbeat, o timeout, o desligamento e o `WorkerHandle`
    (`shutdown`, `Released` e `is_idle`);
  - `maintenance.rs`: stager, reaper, prazo, poda e órfãos;
  - `watch.rs`: o vigia, com a amostra por fila, o freio, os alarmes de backlog, da derivada, de fila sem
    worker e de tuplas mortas, e a leitura do disjuntor;
  - `driver/{mod,postgres,sqlite}.rs`.
- `crates/rwfw-core/src/process.rs`: o `Entry` (o builder, com `migrations`, `modules` e `commands`), `run`,
  `serve`, o argumento, os papéis (o do argumento gravado na config antes do `build_app`), os sinais
  (`#[cfg(unix)]` para o SIGTERM) e o HTTP com `ConnectInfo`.
- `crates/rwfw-core/src/app.rs`: o campo `jobs`; `build_app` e `App`; o `provide` e o `get`; o `on_worker`; o
  vigia, que o `build` sobe; a recusa do boot; o slot de teste com o `AppState`; o `/health`; nenhum pool de
  escopo no papel `worker`.
- `crates/rwfw-core/src/scope/`: a `ScopedTransaction`; as chaves `Cow` e o `Scope::restore`; o `ScopedDb`
  para o job, com a mensagem de "escopo terminou" genérica.
- `crates/rwfw-core/src/bus/`: o heartbeat do ouvinte guarda a última leitura da fila de avisos, exposta como
  `pub(crate)` para o disjuntor.
- `crates/rwfw-core/src/migrations/202612110001_create_rwfw_jobs{,.sqlite,.down,.down.sqlite}.sql`, com o
  `.down_sqlite(..)`, e o `core_migrations()`.
- `crates/rwfw-core/src/config.rs`: `JobsConfig`, `Role`, os getters e a marca da config de teste, que o
  `for_test`, o `for_test_sqlite` e o `load_for_test` põem.
- `crates/rwfw-core/src/error.rs`: `From<QueueError> for AppError` e `From<MissingService> for AppError` (um
  500, com a mensagem no log).
- `crates/rwfw-core/src/command.rs`: `jobs:*`.
- `crates/rwfw-core/src/testing/`: `TestJobs` (com o `watch_once`), o `TestApp::builder().provide` e os falsos
  no slot, repassados ao `another_instance`, o slot, o `Drop` e a exceção no assert de tabelas de tenant.
- `crates/rwfw-macros/src/job.rs`: o `#[job]`, com testes `trybuild`.
- `crates/rwfw-cli`:
  - `rwfw jobs` repassa ao app;
  - `new_app`: `main.rs`, `lib.rs`, o entrypoint com `"$@"`, o `ENV RWFW__JOBS__APP_NAME=${APP_PACKAGE}` do
    Dockerfile e o `main.rs` do `src-tauri`, que passa a chamar
    `rwfw_tauri::desktop::attach_app(app, config, build_app)`;
  - `dev.rs`: o app num grupo de processos próprio (`process_group(0)`, só no unix),
    `RWFW__JOBS__SHUTDOWN_SECS=2` no ambiente, o SIGTERM ao grupo pelo `libc::kill` (a dependência nova do
    `rwfw-cli`) e a espera de `shutdown_secs + 1` s antes do kill;
  - o tópico `jobs` do `rwfw docs` e a skill `rwfw-jobs`.
- `crates/rwfw-tauri`: `attach_app`, e a recusa do `attach` antigo com jobs registrados.
- `crates/rwfw-app` (dogfood):
  - `main.rs` e `lib.rs` novos;
  - um job `demo.export` que publica o progresso no barramento, o exemplo do guia;
  - os testes ficam como estão, o e2e do R08 entre eles: a config de teste que eles usam (`AppConfig::for_test`
    e `for_test_sqlite`) libera o boot com o `demo.export` registrado. O `tests/headless.rs` do `rwfw-tauri`
    também.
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
- **Adotar o apalis, o graphile_worker_rs ou o pgboss.** O apalis-postgres 1.2 e o graphile_worker 0.15 estão
  no sqlx 0.9, e o rwfw usa o 0.8.6 do sea-orm, então não dividem a transação. O pgboss é 0.1.0-rc5 e
  amarraria o rwfw ao schema do pg-boss. Nos três, os esquemas e as APIs são alheios, e o ROADMAP já decidiu.
- **Particionar a tabela.** O índice parcial já mantém o claim em 0,8 ms com 750 mil linhas, e particionar
  pede DDL que o papel de execução não roda.
- **Uma tabela de heartbeat por processo,** no lugar do lease por job. Um job preso continuaria reivindicado
  enquanto o processo vivesse.
- **O `enqueue` pegando a transação do request por um task-local.** O R17 proíbe contexto escondido.
- **Um trigger de NOTIFY na tabela.** O nome do canal é config, e um trigger por comando dispara até quando o
  `ON CONFLICT` não insere nada.
- **Janelas fixas no throttle.** Dois jobs passam com 0,2 s de intervalo na virada, e a janela fica presa à
  retenção.
- **Debounce com uma linha por chamada** (o Laravel Rust). 1000 linhas contra 1.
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
  não basta entre instâncias com timers próprios: se o job da primeira já começou ou terminou, a segunda
  cria outro. Há duas saídas: timers em cada instância que enfileiram um tipo com
  `throttle = "<intervalo>", throttle_drop` e chave fixa, que aceita um por janela, esteja o anterior
  rodando, concluído ou morto, e nenhum enquanto o anterior espera; ou a cadeia que se reagenda, semeada no
  `on_worker`.
- **R21:** o rate limit sobre Postgres também serve de orçamento de chamadas de saída (as 1000 por hora do
  api-broker): o job consulta o limitador e faz `snooze` quando ele recusa. Até lá, o `snooze` com o contador
  do próprio app cobre. A linha do R21 no ROADMAP ganha "orçamento de chamadas de saída".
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

**Nada quebra agora para quem não define job, fora o `broadcaster`:**

- a migration nova cria três tabelas no próximo `migrate`;
- sem job registrado, nenhum worker, manutenção ou vigia roda, e o boot não recusa nada;
- o `/health` ganha campos;
- o `build_router` e o `TestApp` continuam como estão.

**O que muda para todos:**

- `Scope::begin` devolve `ScopedTransaction`, que faz `Deref` para `DatabaseTransaction`. Quebra só quem
  escreve o tipo;
- o `AppState.broadcaster` sai, como avisado na alpha.19. Nenhum app o usa;
- o `rwfw dev` sobe o app num grupo de processos próprio, o para com SIGTERM primeiro e passa
  `jobs.shutdown_secs: 2` pelo ambiente;
- o `main.rs` novo é recomendado para todos, porque traz o desligamento gracioso do HTTP, e obrigatório para
  quem registra um job;
- quando o R22 chegar, um app que configura `mail` precisa do `main.rs` novo, porque o job `rwfw.mail.send`
  do core passa a contar para a recusa do boot.

**No UPGRADING:**

1. rodar `migrate`;
2. trocar o `main.rs` pelo `process::run` e acrescentar o `build_app` ao `lib.rs` (o `build_router` passa a
   chamá-lo). Sem isso, o boot recusa quando há jobs registrados. Os argumentos próprios do `main` vão para o
   `.commands(..)` do `Entry`, e um comando que roda antes da config fica no `main`, antes do `process::run`.
   Quem mantém um `main` próprio usa o `process::serve(app, role)` e passa o `__rwfw` ao
   `rwfw_core::command::run`;
3. mudar o entrypoint para `exec rwfw-app "$@"`, e pôr `ENV RWFW__JOBS__APP_NAME=<o nome do pacote>` no
   Dockerfile, porque na imagem todo executável se chama `rwfw-app` e o nome do app é o que separa dois apps
   no mesmo banco ([item 12](#12-papéis-e-ponto-de-entrada));
4. para separar web e worker: `RWFW__ROLE=web` no serviço web, um serviço `worker` com a mesma imagem,
   `stop_grace_period` acima de `jobs.shutdown_secs` + 2 s e o healthcheck da imagem desligado no `worker`
   (`healthcheck: disable: true`). O papel `worker` não abre HTTP, e um `HEALTHCHECK` HTTP no Dockerfile o
   deixaria `unhealthy`;
5. atrás de um PgBouncer em modo transação, manter (ou pôr) o `bus.listen_url`; sem ele, o worker faz poll a
   cada `poll_secs`;
6. onde o tipo `DatabaseTransaction` aparece numa variável que recebe o `Scope::begin`, trocar por
   `ScopedTransaction`, ou deixar o tipo sair;
7. migrar workers feitos à mão um tipo de job por vez, com a receita do JOBS.md;
8. trocar o `broadcaster` pelo barramento, como na seção da alpha.19;
9. um servidor de teste que o app sobe com `build_router` e uma config que não vem do `AppConfig::for_test`
   nem do `TestApp` recusa o boot quando o app registra jobs: ponha `role: web` nessa config.

**Avisos aos apps, pela inbox do ai-memory, só depois do item pronto:**

- **Em todos os avisos:**
  - os `jobs:*` só chegam a quem passa o `__rwfw` ao `rwfw_core::command::run`. O `process::run` já passa. O
    `run_rwfw_command` próprio de cada app hoje só conhece `migrate`: quem fica com ele delega o `__rwfw`;
  - o conselho da alpha.18 de reivindicar com `unscoped` vale para o worker próprio, enquanto ele existir. O
    `#[job]` roda no escopo gravado, e a `rwfw_jobs` não tem RLS;
  - num serviço `worker` à parte, desligar o healthcheck HTTP da imagem (`healthcheck: disable: true`). O
    Coffrebox, o neodrive e o api-broker têm um no Dockerfile;
  - quando o R22 chegar, um app que configura `mail` precisa do `main.rs` novo.
- **lettrebox:**
  - os 11 tipos viram `#[job]`, e o `enqueue_job_in_tx` vira `enqueue_in(&tx, ..)`;
  - o `StalwartBackend` entra por `provide::<Arc<dyn MailBackend>>` no `build_app`, e o `BillingJobHandler` por
    `provide`. Os testes passam o backend falso pelo mesmo tipo, `Arc<dyn MailBackend>`, com o
    `TestApp::builder().provide(..)`, no lugar do `process_once(repo, backend, config)`;
  - o `Dockerfile.prod` ganha `ENV RWFW__JOBS__APP_NAME=lettrebox`;
  - o payload sensível vira `sensitive`: os args saem quando o job termina, o que cobre o
    `purge_after_success` e a purga de 900 s dos terminados. O `expire_after` só entra se o app quiser que uma
    troca de senha que ainda espera morra, o que hoje não acontece;
  - o `reconcile` e o `reverify` ganham `unique` com `after_dead`, o que para o re-enfileiramento a cada
    ~2,5 min quando eles falham sem parar;
  - o risco latente de execução dupla do lote de 10, com mais de uma instância, some;
  - o `enqueue_periodic_jobs` sai do tick e vira um job que se reagenda, semeado no `on_worker`, ou espera o
    R20;
  - o admin (o retry de `/admin/jobs/{id}/retry` e os jobs falhos na página da conta) não tem API pública no
    R19: o `Jobs` só tem `status_in` e `cancel_in`, e `jobs:retry` e `jobs:list` são do CLI. Até o R30, a
    falha vai para a tabela do domínio pelo `on_dead` (a caixa em `failed`, com o erro), e o retry do admin
    vira um enqueue novo, como o `retry_mailbox` já faz. O dead sai em 14 dias; se a página usar os dead,
    `retention.dead_days` maior;
  - drenar `lettrebox.jobs` antes do deploy que tira o worker próprio (o worker velho até zerar, ou copiar os
    pendentes), porque nada lê a tabela velha depois;
  - o `job_events` pode continuar, gravado pelo job no `ctx.db()`;
  - o `process::run` serve com `ConnectInfo<SocketAddr>`, como o `main.rs` de hoje. Sem ele, as quatro rotas
    do onboarding responderiam 500;
  - os testes usam o `app.jobs()` no lugar do `force_job_due`.
- **api-broker:**
  - o inbox de pagamentos pode virar um job enfileirado na transação do webhook, sem o laço de 10 s;
  - `Pagamentos`, `Telefonia`, `ApiV1` e `Recuperador` entram por `provide`;
  - o backoff sem teto vira `attempts` grande e finito com `on_dead`;
  - o `Erro::Aguardar` vira `JobError::snooze`, que ao contrário de hoje não conta tentativa nem sobe o
    backoff;
  - os laços de 30 s, 1 h e 24 h saem do `build_router`: viram jobs que se reagendam, ou ficam num `main`
    próprio só no papel `worker`;
  - o `jobs:pause --all` drena só o que virou job, e só depois de o `__rwfw` passar ao
    `rwfw_core::command::run`. Os passos `recuperar_envios`, `reconciliar_pendentes`, `reconciliar_meios` e
    `reconciliar_cadastros`, o `spawn_recovery` em `tokio::spawn` e os handlers que chamam o provedor (criar,
    cancelar, segunda via) continuam, então o `rearme.rs` ainda pede parar o tráfego financeiro;
  - o `main` próprio usa o `rwfw_core::process::serve(app, role)`, que faz o desligamento do item 10 e dá aos
    jobs o `AppState` que o laço de pagamentos não tem. Um `main` que sobe o worker com `build_app`,
    `into_parts` e `Worker::start` guarda o `WorkerHandle` até o fim e desliga com `shutdown(prazo)`. O
    `healthcheck`, que roda antes da config, fica no `main`;
  - roda com o login NOCREATEROLE, e nada no R19 pede papel novo.
- **Coffrebox:**
  - os avisos de segurança em `tokio::spawn` podem virar jobs agora; o SMTP vem com o R22; o código de
    cadastro que responde 503 fica no request;
  - registrar um job pede o `main.rs` novo; os comandos `admin` e o `--help` vão para o `commands` do `Entry`;
  - o `process::run` serve com `ConnectInfo<SocketAddr>`. Sem ele, o `ip_do_cliente` poria todos os clientes
    no balde `unknown` dos limites por IP;
  - os testes que sobem o servidor por `build_router` montam a config pelo `AppConfig::for_test`, que libera o
    boot com jobs registrados. Um que a monte de outro jeito precisa de `role: web`;
  - um aviso que vira job só sai num teste que roda o worker. O `spawn_coffrebox_server` passa a usar
    `build_app`, `into_parts` e `Worker::start`, e guarda o `WorkerHandle` até parar o servidor. Sem isso, o
    `emails_no_idioma` espera 15 s e falha;
  - o `Dockerfile.prod` ganha `ENV RWFW__JOBS__APP_NAME=coffrebox`.
- **portal do clia** (sem inbox; recebe pela main): o SMTP síncrono nos handlers vira job; o convite mantém o
  caminho "e-mail não enviado" até o job morrer; a expiração do WIRED espera o R20.
- **neodrive:** nada a fazer agora; a limpeza do `pair_request` espera o R20.

## Testes

**Core, sem banco:**

- a macro `#[job]` com `trybuild`: sem `name`, nome ou fila inválidos, chave desconhecida, duração inválida,
  `debounce` com `unique`, `debounce` sem `key`, `throttle` sem `key`, `after_dead` sem regra, `key` com um
  campo que não existe, o prefixo `rwfw.`;
- os padrões do `JobOptions`;
- backoff: saturação com a tentativa 127.481 e com `u32::MAX`, os limites do jitter, o teto;
- a chave: o tenant entra, os args são canônicos, o limite de 200 bytes;
- `JobsConfig`: o padrão, a seção nula, a que não se lê e as recusas;
- o argumento do processo;
- `Scope::restore` recusa chave ruim, e o `Debug` continua sem valores;
- `From<QueueError> for AppError` e `From<MissingService> for AppError`;
- `cargo check -p rwfw-core --target x86_64-pc-windows-gnu`, o alvo do edge-agent da Vizzita: o SIGTERM fica
  atrás de `#[cfg(unix)]`.

**Core, no SQLite:**

- a migration e o down, no SQLite 3.46.0 embutido: o `ON CONFLICT` com índice parcial, o `RETURNING` e os
  dois comandos do debounce; o rollback apaga as três tabelas, conferido no `sqlite_master`, e um `migrate`
  depois dele as cria de novo;
- enqueue pelo `ScopedDb` e pela `ScopedTransaction`; um rollback na `Scope::begin` não deixa job;
- as tabelas de unicidade, debounce e throttle, iguais às do Postgres;
- duas chamadas seguidas de debounce na mesma chave, na mesma conexão, devolvem `New` e depois `Merged`;
- o `enqueue_many_in` com a mesma chave repetida no lote dá o mesmo resultado que no Postgres;
- claim, retry, snooze, dead, `on_dead`, prazo (um `expire_after` de 30 dias entre eles) e poda;
- o `cancel_in` de um job rodando, dentro de uma `Scope::begin`, volta em milissegundos e grava o pedido no
  commit, sem esperar o `acquire_timeout`;
- o release no desligamento;
- com uma transação de 10 s segurando a conexão, a conclusão concorrente chega a `completed`;
- o job sobrevive a fechar e reabrir o arquivo;
- dois pools no mesmo arquivo nunca pegam o mesmo job;
- o worker acorda pelo barramento em memória.

**Core, no Postgres:**

- **plano:**
  - com 500 mil `scheduled`, 50 mil `available` e 200 mil concluídos, o EXPLAIN do claim usa o
    `rwfw_jobs_claim`, sem Sort e sem Seq Scan;
  - com a mesma carga, o EXPLAIN do stager não tem Seq Scan na `rwfw_jobs`;
  - com 10 mil jobs de nome desconhecido na frente da fila, o claim continua no índice, e o tempo fica
    registrado no teste;
  - com 1 milhão de `scheduled` nas próximas 24 h em 5 filas, o EXPLAIN da contagem dos `scheduled` do freio,
    com o plano genérico, usa o `rwfw_jobs_due_queue`, sem Seq Scan;
- **exatamente uma vez:** duas instâncias (`another_instance`) e 8 slots em 5000 jobs; todo job conclui uma
  vez, com `max(attempt) = 1`;
- **transação:**
  - um `Err` ou um 5xx do handler não deixa job;
  - o rollback de um savepoint descarta o job;
  - o aviso só chega depois do commit (`app.bus().wait_for("rwfw.jobs")`);
  - com o relógio do banco (sem `$now`), um `.delay(1s)` enfileirado depois de `pg_sleep(2)` na mesma
    transação grava `run_at` depois do fim do sleep;
  - um job imediato entra `available` mesmo com o relógio do app adiantado em relação ao banco. Esses dois
    rodam no próprio `rwfw-core`, chamando o driver com `$now` nulo, porque o `TestApp` sempre usa o relógio
    controlado;
- **escopo:**
  - o tenant e o usuário do request ficam gravados, e os da `ScopedTransaction` também;
  - a fonte unscoped é recusada, e o `#[job(unscoped)]` roda sem escopo;
  - um request com tenant enfileira um `#[job(unscoped)]`: a linha entra com `tenant_id` vazio, e, num tipo
    com `unique`, o mesmo enqueue vindo de outro tenant dá `Duplicate`;
  - a guarda recusa uma transação crua com tenant e um job sem tenant;
  - numa tabela protegida, o `ctx.db()` só vê o tenant do job e não grava no de outro;
  - o `assert_tenant_tables_protected` pula as tabelas da fila;
  - o `status_in` e o `cancel_in` vindos de outro tenant não veem nem cancelam o job, `running` ou não; os de
    um request sem tenant não alcançam o job de um tenant; uma conexão unscoped cancela os dois;
- **unicidade:**
  - cada regra em cada estado, com o resultado da tabela do item 3;
  - cada regra com a guarda do tenant e com `after_dead`;
  - 20 sessões concorrentes na mesma chave deixam uma linha;
  - um enqueue concorrente da mesma chave espera o commit ou o rollback do primeiro;
  - `after_dead`: `HeldByDead` dentro da janela, `New` depois;
  - o retry de um `pending` superado vira `cancelled`, e o `jobs:retry` recusa a chave ocupada;
  - um lote do reaper e um release com um job superado e um normal: o normal volta (`scheduled` com
    `losses + 1`, ou `available`), e o superado vira `cancelled`;
  - o `jobs:retry` de um `dead(expired)` roda, e o de um `dead(lost_too_often)` aguenta outras duas perdas;
  - `enqueue_many_in` em duas transações com chaves em ordem inversa não dá deadlock;
  - `enqueue_many_in` com a mesma chave repetida no lote, em cada regra, não aborta a transação e devolve
    `Merged` (debounce e throttle), `Duplicate` (`unique`) ou `Throttled` (`throttle_drop`) na posição certa;
    no debounce ficam os últimos args;
- **debounce:**
  - 1000 enqueues deixam uma linha com os últimos args; o `max_wait` limita o horário; um enqueue durante a
    execução cria um job novo;
  - com um dead dentro do `after_dead` e um pendente da mesma chave, o enqueue dá `Merged`, com os args novos;
  - uma chamada durante o backoff ou o snooze não adianta o `run_at`;
- **throttle:** a linha do tempo do spike (59,9 / 60,1 / 90 / 119 / 120,5 s) nos dois modos, com o `travel`;
  no `throttle_drop`, com o primeiro ainda `available`, uma chamada depois da janela devolve `Duplicate` e não
  cria linha;
- **cerca:**
  - com lease curto e o heartbeat pausado, o reaper passa o job para a tentativa 2;
  - a conclusão da tentativa 1 dá 0 linhas, e as escritas dela pelo `ctx.db()` voltam atrás;
  - com a linha do job travada por outra transação além do lease (`lease_secs: 10`, `heartbeat_secs: 1`), o
    job recebe `LeaseMayBeLost` 9 s depois do envio do último heartbeat confirmado e é abortado 10 s depois;
    solta a trava, o reaper devolve o job com `run_at` não antes de `lease_until + heartbeat_secs`;
- **heartbeat:**
  - o lease sobrevive a um job mais longo que ele;
  - com uma linha travada por outra transação, o heartbeat leva milissegundos, renova as outras, e o job da
    linha travada não é dado como perdido;
  - com tantos jobs presos na CPU quantas threads o runtime tem, os leases dos outros jobs continuam sendo
    renovados;
  - um `cancel_in` de um job rodando, dentro de uma transação de 2 min, grava o pedido na hora, e o job não
    perde o lease;
- **desligamento:** o release não gasta tentativa até `max_releases`, depois gasta, e publica `rwfw.jobs`;
  `losses` no teto dá `dead(lost_too_often)`; o `WorkerHandle::shutdown(prazo)` devolve o job que ainda roda
  sem gastar tentativa; um job preso no `ctx.spawn_blocking` volta `scheduled` com `run_at` depois do
  `lease_until`, sem publicar, e outra instância não o pega antes;
- **resultados:**
  - o timeout derruba o future; o job bloqueante sai no log e não libera o slot; pânico; snooze e o teto dele;
  - `cancel_in` de um job rodando; um job que devolve `Err` depois do `cancel_in` vira `cancelled`, sem
    `on_dead`; um que devolve `Err` depois do SIGTERM volta sem gastar tentativa;
  - um job que engole um erro de SQL e devolve `Ok` vai para retry com a mensagem, e não para o reaper;
  - um `Err` com um byte 0x00 na mensagem grava o retry com U+FFFD no lugar, e não repete a transição;
- **args:**
  - os que não decodificam esperam e depois morrem; um job sensível perde os args ao terminar, e o
    `jobs:retry` o recusa;
  - o `jobs:retry` com o `on_dead` pendente é recusado; um hook que não acha a linha morta com o mesmo `runs`
    conclui com `warn`, sem rodar o `on_dead` e sem apagar os args;
  - um tipo do `#[job]` sem `on_dead` morre sem enfileirar o hook, e, se é sensível, perde os args ao morrer;
    um tipo escrito à mão e registrado por `register!` ganha o hook e roda o `on_dead`;
- **prazo:** conta do `run_at`; um job com `delay` maior que o prazo não morre antes de rodar; uma rajada de
  debounce mais longa que o prazo roda os últimos args; um `expire_after` de 30 dias entra e grava o
  `expires_at` certo; depois de um `jobs:retry --no-expire`, um merge do debounce não traz o prazo de volta;
- **nomes:** um nome desconhecido não é reivindicado, dá `warn`, e morre depois do prazo configurado, sem
  enfileirar o `rwfw.dead_hook`; o
  reaper de um binário que não conhece o tipo não decide `exhausted`;
- **filas:** a fila desconhecida no enqueue é recusada; pausa e retomada; depois da pausa, nenhum claim
  começa; o `jobs:status` mostra `drained` só com `running 0` e a pausa gravada há mais de `heartbeat_secs`;
- **acordar:**
  - um job enfileirado começa em menos de 1 s sem esperar o poll;
  - uma lacuna dispara um claim;
  - com o barramento sem ouvir, o poll drena;
  - o disjuntor, com a leitura da fila simulada e o `watch_once()`;
- **manutenção:** a poda em lotes;
- **vigia** (pelo `watch_once()`; o do papel `web` também pelo binário, em Processo):
  - o alarme pela derivada;
  - só com o papel `web` e um job enfileirado, o `error` de fila sem worker sai em até 2 min, e o freio liga
    com um `max_backlog` baixo;
  - um debounce em fuga, sem worker, é recusado pelo freio; o dead de um job numa fila acima do limite ainda
    grava o hook;
  - com `max_backlog: 0`, o alarme de `backlog_warn` dispara;
  - logo depois de um worker subir numa fila nova com jobs esperando, o `error` de fila sem worker não sai;
- **ambiente:** um segundo worker com outro `env` no mesmo banco é recusado, e outro app no mesmo banco e no
  mesmo `env` também; um deploy que troca `bus.channel` não é recusado;
- **ciclo de vida:** o worker para no 3D000 e no `Drop` do `TestApp`, sem ficar em laço; depois do `Drop` do
  `WorkerHandle`, a thread do heartbeat sai, o lease dos jobs abortados vence, e o reaper os resgata; depois
  do `Drop` do `TestApp`, nenhuma thread do heartbeat fica viva;
- **grants:** o papel de execução basta.

**`TestApp`:** `run_due`, `drain` e o seu limite, `perform(..).attempt(n)`, `maintain`, os asserts e o
`start_worker` com o `another_instance`, nos dois bancos onde cabe. Com o `start_worker`, um job e um
`on_dead` que gravam `Sql::now()` gravam o horário do `travel`.

**Serviços do app:** um job pega pelo `ctx.get::<T>()` um serviço provido no `build_app`, e um handler pelo
`state.get::<T>()?`; o `TestApp::builder().provide(..)` troca o serviço por um falso, que vale num handler,
num job pelo `run_due` e no `another_instance`; um falso de um tipo que o app não proveu falha o teste; um
`get` de tipo não provido devolve o erro com o nome do tipo.

**Processo** (o binário do `rwfw-app`):

- com `worker`, um SIGTERM devolve um job longo e sai com 0 dentro do `shutdown_secs`;
- um job preso num `spawn_blocking` que ignora o SIGTERM não impede a saída com 0 dentro de
  `shutdown_secs` + 2 s, e o job volta como `scheduled` depois do lease, não pelo release;
- com `worker` só no argumento, o processo não abre o pool de escopo, e o `/health` mostra `"role": "worker"`;
- com `web`, um job enfileirado e nenhum worker, o binário loga o `error` de fila sem worker em até 2 min;
- com outra dupla de app e ambiente servindo a fila, o binário com `worker` sai com código diferente de 0;
- `wroker` sai com o erro; um argumento que o `commands` do app conhece roda o comando, e um para o qual ele
  devolve `Ok(false)` sai com o "unknown command";
- o `on_worker` roda uma vez nos papéis `worker` e `all`, e nunca no `web`;
- um `main` próprio (um binário de teste) com o `process::serve` devolve um job longo no SIGTERM e sai com 0;
  com um papel diferente do da config, o `process::serve` recusa;
- uma rota com `ConnectInfo<SocketAddr>` responde 200 pelo binário do `process::run`;
- um `build_router` com jobs registrados e uma config que não é de teste é recusado;
- `rwfw new` gera um app cujo job roda no `rwfw dev`;
- no `rwfw dev` com cargo-watch, um save durante um job longo: o teste registra se o job volta sem gastar
  tentativa ou se conta uma perda;
- um app desktop gerado com um job sobe pelo `attach_app` e roda o job;
- na imagem gerada, o SIGTERM chega ao app como PID 1, e uma conexão SSE aberta não segura o desligamento;
  o `worked_by` traz o nome do pacote, e não `rwfw-app`.

**O que já existe continua passando:** a suíte inteira nos dois bancos, agora com o `demo.export` registrado
no `rwfw-app` (o `tests/common` e o `tests/headless.rs` do `rwfw-tauri` usam o `for_test` e não mudam), o e2e
(com o poll do R08) e o smoke.

## Pronto quando

- O `#[job]`, o `state.jobs` (`enqueue_in`, `enqueue`, `enqueue_many_in`, `status_in`, `cancel_in`,
  `stats`, `pause`, `resume`), o `JobContext` com o `ctx.db()`, o `ctx.get` e o `ctx.spawn_blocking`, e todos
  os resultados existem nos dois bancos.
- Unique (os dois modos com `after_dead`), debounce e throttle (os dois modos) se comportam como a tabela do
  item 3.
- O worker reivindica pelo índice parcial, promove os devidos, acorda pelo barramento e pelo poll, roda a
  concorrência por fila, renova os leases com `SKIP LOCKED`, cerca toda transição, resgata, vence, poda em
  lotes, devolve os jobs no SIGTERM e reinicia o laço nos erros.
- O `process::run` com os papéis, o `ConnectInfo` e o `Entry` com `commands`, o `process::serve`, o
  `build_app`, o `main.rs`, o `lib.rs` e o entrypoint gerados, o `rwfw dev` com SIGTERM, a recusa do boot e o
  `attach_app` do `rwfw-tauri` existem.
- O `RwfwApp::provide` com o `state.get` e o `TestApp::builder().provide`, o `RwfwApp::on_worker` e o
  `WorkerHandle::shutdown` existem.
- `Scope::begin` devolve `ScopedTransaction`, e o escopo vai e volta pela linha do job.
- O `app.jobs()`, os comandos `jobs:*`, o `/health`, o vigia em todo papel (os alarmes, o freio e o
  disjuntor) e as recusas do boot existem.
- JOBS.md, `rwfw docs jobs`, a skill `rwfw-jobs`, TESTING, TENANCY, BUS, MODULES, ARCHITECTURE,
  DISTRIBUTION, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
- O gate passa.
