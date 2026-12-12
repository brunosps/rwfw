# R20 — Agendador: `every` e `cron` no código, um disparo por horário pela marca no banco

Status: rascunho de 12/12/2026, para revisão e aprovação. Quatro escolhas foram feitas antes de escrevê-la:

- **o disparo único vem de uma marca por schedule, e não de um líder.** A tabela `rwfw_schedules` guarda, por
  schedule, até que instante os horários já foram tratados. O worker que trava a linha enfileira o job e
  avança a marca na mesma transação, e os outros pulam a linha travada. Ninguém é eleito, e o SQLite funciona
  igual. A definição continua no código: o banco guarda só o estado (até onde foi, o último job e a pausa);
- **um horário perdido roda uma vez, o mais recente.** Quando nenhum worker estava de pé (deploy, queda, app
  desktop fechado), o agendador dispara ao voltar um job só, pelo horário perdido mais recente, e o job sabe
  qual foi (`ctx.scheduled_for()`). Cada schedule pode trocar para `skip` ou `all`;
- **um horário em que o job anterior ainda espera ou roda é pulado.** Um worker parado ou uma fila pausada
  nunca acumula mais de um job por schedule. Cada schedule pode trocar para `allow`;
- **um cron que fala de hora, dia ou mês exige um fuso.** O boot recusa `cron("0 3 * * *")` sem `.tz(..)` e
  sem `schedule.timezone`, e nada roda em UTC por engano.

Item R20 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R19 (a fila, o
`enqueue_in`, os papéis e o `$now` do relógio de teste). O R21 (a poda do cache), o R27, o R29 e o R30
o usam.

## O que acontece hoje

Lido no código do rwfw e dos apps em 11 e 12/12/2026. O levantamento dos apps, a pesquisa dos sistemas maduros
e a dos crates estão em `~/trabalho/rwfw/r20/` (fora do repositório).

1. **O rwfw não agenda nada.** O guia da fila ensina, "until the scheduler", um job que se reagenda, semeado no
   `RwfwApp::on_worker` (`docs/JOBS.md:264-296`, `crates/rwfw-core/src/app.rs:135-137`), ou um tipo com
   `throttle_drop` e chave fixa. O `Module` não tem onde declarar horários (`module.rs:39-75`).
2. **A manutenção do R19 roda em toda instância, sem líder,** e a spec da fila deixou "a eleição de líder é do
   R20" (`r19-fila.md`, item 9). O R20 conclui que nada precisa de líder (ver
   [Alternativas](#alternativas-descartadas)).
3. **O único crate de tempo é o `chrono` 0.4** (`Cargo.toml:46`). O `chrono-tz` só chega pelo `tera` do
   `rwfw-cli`, fora do runtime.

**Nos apps (levantamento de 11/12/2026):**

| App | Trabalho periódico hoje | O que dói |
|---|---|---|
| lettrebox (alpha.3) | um `tokio::spawn` no processo web com `interval(5 s)` (`crates/app/src/main.rs:64-71`, `worker/mod.rs:15,77-113`): o mesmo tick roda até 10 jobs e depois enfileira `reconcile` (15 min), um `reverify_domain` por domínio vencido (24 h) e `reconcile_billing` (15 min) | checar e depois inserir, sem lock: com duas réplicas, os dois enfileiram; a janela do `reconcile` não conta `failed` (`repository.rs:3994`), e ele volta 5 s depois de falhar; o tick espera o job pesado que roda dentro dele |
| api-broker (rwfw rev 0209969) | quatro laços em `tokio::spawn` a partir do `build_router` e do `router()`, em toda réplica: o `Recuperador` a cada 30 s (`crates/app/src/lib.rs:119-133`), a retenção de auditoria com `sleep` de 24 h (`lib.rs:135-178`), a limpeza de veículos a cada 1 h (`veiculos.rs:303-328`) e seis passos de pagamentos a cada 10 s, com HTTP de 30 s cada (`modules/pagamentos/src/servico.rs:597-638`) | o `sleep` de 24 h recomeça a cada deploy; o tick de pagamentos faz I/O externo pesado; os laços sobem como efeito colateral de montar o router, também nos testes |
| neodrive (alpha.7) | nenhum | o `pair_request` vence em 5 min e nunca é apagado (`crates/modules/sync/src/routes/pairing.rs:23,283-329`): "a limpeza espera o R20" |
| portal do clia | nenhum | a tarefa WIRED nasce com `expires_at = NOW() + 10 min` e só é conferida quando o device a atualiza (`crates/modules/app/src/repository.rs:3064-3068,3118`); o status `expired` existe e nunca é gravado (`:6367`) |
| Coffrebox (alpha.7) | nenhum | a limpeza dos códigos de cadastro vencidos roda dentro de todo request de cadastro (`crates/modules/api/src/codigo_de_cadastro.rs:155,216-226`); sessões e tokens vencidos nunca saem; o `audit_events` cresce ~288 linhas por dia por app e a retenção ficou "para depois" (`docs/relatorio-fase-4.md:142-144`) |

**O que a Vizzita (pg-boss 11.1.2, 38 schedules no `worker-cloud`) ensinou:**

| Lição | O que o R20 faz |
|---|---|
| 184 jobs de limpeza horária esperando quando o worker de homologação voltou de 8 dias parado (`.dw/spec/prd-interfone-frontend/HANDOFF-2026-09-05.md:315-319`). O pg-boss 11 nunca repõe horário perdido: só envia se a ocorrência anterior tem menos de 60 s (`src/timekeeper.js:146-156`). Então os 184 foram criados durante a queda, por outra instância com o relógio ligado. O pg-boss liga o relógio em toda instância por padrão (`attorney.js:128`), e o `api-cloud` não o desliga (`services/api-cloud/src/pg-boss-runtime.ts:2-7`; inferido, não se sabe qual processo os criou) | o agendador só roda nos papéis `worker` e `all`; o horário cujo job anterior ainda espera é pulado, então uma fila parada segura um job por schedule, não um por hora |
| 183 daquelas 184 execuções não fizeram nada: a limpeza é idempotente (`sessao/sessao-cleanup.worker.ts:22-31`) | horários perdidos viram um só |
| quase todos os crons de horário fixo rodam em UTC sem querer: só um dos 8 passa `tz` (`home-abc-summary.worker.ts:63`); o ciclo mensal das 03:00 do dia 1 roda às 00:00 de Brasília (`outbox.module.ts:1113`) | o boot exige o fuso em todo cron que fala de hora, dia ou mês |
| um ciclo mensal que cai num deploy se perde: o pg-boss 11 descarta o que venceu há mais de 60 s (inferido do código) | o mais recente perdido roda na volta |
| a granularidade de minuto foi lenta demais: 77 s para o push sair, contra um `ttl` de 30 s, e um poll de 2 s à parte (`outbox.module.ts:1345-1385`) | `every` desce a 1 s, e a fila do R19 acorda o worker na hora |
| o MG3000 precisou da policy `exclusive` para "coalescer os ticks" e de um commit para "pular varreduras sobrepostas" (`mg3000-remocao.worker.ts:38-43`, commit `93fa7c056`) | a sobreposição é pulada por padrão, sem mexer no `unique` do tipo |
| a linha do schedule fica no banco depois que o código a tira, e foi preciso um `unschedule` à mão (`mg3000-remocao.worker.ts:39`) | a definição mora no código; a linha de estado sem dono sai sozinha em 7 dias |
| o `api-cloud` tem um `setInterval` que repete o cron `comunicado.agendados` do worker (`comunicados-agendados.scheduler.ts:25`, `outbox.module.ts:1010`) | um schedule por nome, conferido no boot |

### Verificado

**No Postgres 16.15** (o `rwfw-db-1`, num banco `r20_spike` criado e apagado no teste), com `pgbench`, oito
clientes rodando a reivindicação como o worker fará: em comandos separados numa transação, o `SELECT .. FOR
UPDATE SKIP LOCKED` da linha com `through < k`, o `INSERT` do job e o `UPDATE .. SET through = k WHERE
through = prev`, com `k` = o segundo do `statement_timestamp()`.

| Variante | Duração | Transações | Horários | Jobs | Duplicados |
|---|---|---|---|---|---|
| `FOR UPDATE SKIP LOCKED` | 20 s | 250.463 (12.526/s), 0 falhas | 21 | 21 (7 clientes diferentes ganharam) | 0 |
| `FOR UPDATE` sem `SKIP LOCKED` | 10 s | 113.362 (11.344/s), 0 falhas | 10 | 10 | 0 |

Os 32 updates da linha foram HOT (`fillfactor = 50`). A trava da linha já basta para um job por horário; o
`SKIP LOCKED` tira a espera e a comparação do `through` é a cerca do SQLite.

**Os crates** (um spike em `~/trabalho/rwfw/r20-cron-spike/`, saída crua em `output.txt`). O `croner` 5.0.2,
com o `jiff` 1.1, foi o único entre `croner`, `cron` 0.17, `cronexpr` 2.0.0 e `cron-parser` 0.13.0 a tratar a
mudança de horário de verão como o cron do Unix:

- `30 2 * * *` em America/New_York, no dia em que 02:00 pula para 03:00 (08/03/2026): o `croner` roda às
  03:00; os outros três pulam o dia;
- `30 1 * * *` em America/New_York, no dia em que 01:xx se repete (01/11/2026): o `croner` roda uma vez; os
  outros, duas;
- `0 0 * * *` em America/Sao_Paulo em 04/11/2018, quando a meia-noite pulou para 01:00: o `croner` roda à
  01:00; os outros pulam o dia;
- `*/15 * * * *` na hora repetida: oito disparos em todos, em ordem no `croner`, no `cronexpr` e no
  `cron-parser`; o `cron` 0.17 os devolve fora de ordem (zslayton/cron#156);
- `30 1,13 * * *`: com a regra padrão do `croner` (`FixedTimeRule::SingleValue`), roda duas vezes na hora
  repetida; com `FixedTimeRule::NoWildcard`, uma;
- `0 3 31 2 *` passa no parse do `croner` e só falha na busca (`TimeSearchLimitExceeded`).

O `croner` 5 tem `find_previous_occurrence` e `describe()` ("At 03:00.", "At 02:30, on Monday, Tuesday,
Wednesday, Thursday, and Friday."). O `chrono` e o `chrono-tz` ganharam avisos "unmaintained" do RustSec em
17/11/2026 (RUSTSEC-2026-0543 e RUSTSEC-2026-0555); o repositório do `chrono-tz` está arquivado, e ele embute a
tzdata 2025b, contra a 2026f atual. Num binário mínimo, `chrono-tz` com `croner` somou 1,98 MB; `jiff` com
`tzdb-bundle-always` e `croner`, 0,71 MB. Com o `/usr/share/zoneinfo` escondido, o `jiff` padrão entra em
pânico ao pedir America/Sao_Paulo, e com `tzdb-bundle-always` funciona.

**Não verificado,** e por isso vira teste em [Testes](#testes):

- quanto custa contar um ano de horários perdidos de `* * * * *` no `croner`;
- o `jiff` com a tzdata embutida no `cargo check` para `x86_64-pc-windows-gnu` e numa imagem sem
  `/usr/share/zoneinfo`;
- qual processo da Vizzita criou os 184 jobs (fora do rwfw; vai como observação, não como aviso).

## Quem usa

- **O dev do app e o agente:** declaram num `schedule.rs` do módulo o job e o horário, e o worker do mesmo
  binário dispara.
- **O próprio core:** pode declarar schedules `rwfw.*`. O R21 poda o cache vencido assim, e o R27 os uploads
  abandonados.
- **O R29:** o `run.sleep` durável continua um job com `delay`, sem o agendador.
- **O R30:** o painel lê `rwfw_schedules` e o mesmo resumo do `schedule:list`.
- **O R32:** os campos estáveis do span `schedule`.
- **Os apps:** veja os avisos em [Release](#release).

## O que muda

### 1. Declarar

```rust
// crates/modules/accounts/src/schedule.rs
use rwfw_core::schedule::{Missed, Overlap, Schedule, Units as _};

use crate::jobs::{PurgeTokens, Reconcile, Report, ReverifyDue};

pub fn schedule(s: &mut Schedule) {
    s.job(Reconcile::default()).every(15.minutes());
    s.job(ReverifyDue).every(1.hours());
    s.job(PurgeTokens).cron("0 3 * * *").tz("America/Sao_Paulo");
    s.job(Report::daily()).name("accounts.report_daily").cron("0 7 * * 1-5");
    s.job(Report::monthly()).name("accounts.report_monthly").cron("0 6 1 * *").missed(Missed::Skip);
}

// crates/modules/accounts/src/lib.rs
impl Module for Accounts {
    fn schedule(&self, s: &mut Schedule) {
        schedule::schedule(s)
    }
    // ..
}
```

- **`Schedule::job(job)`** recebe um valor de um tipo `#[job]` que seja `Clone`; cada disparo enfileira um
  clone. O valor é fixo: o que muda a cada disparo, o job lê do banco ou do `ctx.scheduled_for()`.
- **O nome** é o do tipo (`J::NAME`) por padrão. Um tipo agendado duas vezes pede `.name(..)` em cada
  entrada, e o boot recusa o nome repetido. O nome segue a regra dos jobs (`[a-z0-9_.:-]`, 1 a 100 bytes), e
  `rwfw.` é do core. Trocar o nome é trocar de schedule: a linha velha sai em 7 dias, e a nova começa do zero.
- **Quando:** `.every(duração)` ou `.cron("expressão")`, um dos dois. `.tz("Zona/IANA")` só com `cron`.
- **Políticas:** `.missed(Missed::Once | Missed::Skip | Missed::All { max })` e
  `.overlap(Overlap::Skip | Overlap::Allow)`, com `Once` e `Skip` por padrão ([itens 4](#4-horários-perdidos)
  e [5](#5-sobreposição)).
- **O `Units`** dá `15.minutes()`, `10.seconds()`, `1.hours()` e `2.days()` aos inteiros (`u64`), como o
  ROADMAP escreveu. `Duration::from_secs(900)` também serve.
- **Onde se declara:**
  - `Module::schedule(&self, s: &mut Schedule)`, um método novo com corpo vazio por padrão, que chama o
    `schedule.rs` do módulo. O `rwfw new module` passa a gerar esse arquivo, vazio, e a ligação no `lib.rs`;
  - `RwfwApp::schedule(|s| ..)` no `build_app`, para o que depende da config (o `reconcile_billing` do
    lettrebox só existe com a chave do Stripe) ou não tem módulo. Pode ser chamado mais de uma vez.
- **O boot confere tudo,** no `build()` e no `build_app()`, então qualquer teste que sobe o app pega o erro
  ([Mensagens](#mensagens)):
  - `every` ou `cron`, um e só um;
  - `every` em segundos inteiros, de 1 s a 366 dias;
  - o `cron` se lê, tem cinco campos (o campo de segundos é recusado: abaixo de um minuto é `every`) ou é um
    dos `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily` e `@hourly`, e tem um próximo horário (pega o
    `0 3 31 2 *`);
  - o fuso existe na tzdata, e é exigido quando o cron fala de hora, dia ou mês ([item 2](#2-quando-dispara));
  - `.tz(..)` com `every` é recusado: `every` conta tempo absoluto;
  - o tipo do job está registrado (um tipo escrito à mão sem `register!` é recusado);
  - `Missed::All` exige `Overlap::Allow`, e `max` vai de 1 a 1000;
  - nome repetido, ou com `rwfw.` fora do core.

### 2. Quando dispara

**`every(d)`** dispara nos múltiplos de `d` contados de 1970-01-01T00:00:00Z: `every(15.minutes())` às :00,
:15, :30 e :45 de toda hora, em UTC e em qualquer fuso; `every(1.hours())` na virada de cada hora;
`every(7.minutes())` em horários fixos, ainda que pouco redondos. Todas as instâncias calculam os mesmos
instantes, que é o que a marca precisa. Para uma hora do dia, o caminho é o `cron`.

**`cron(..)`** é o cron de cinco campos do Unix, lido pelo `croner`:

- dia do mês e dia da semana valem como OU, como no Vixie cron (`0 0 1 * 1` é "todo dia 1 e toda segunda");
- `L`, `W`, `#`, nomes de mês e de dia, e os `@` listados acima;
- **o fuso:** `.tz(..)` na entrada, ou `schedule.timezone` na config. É exigido quando o campo da hora, do dia
  do mês, do mês ou do dia da semana não é `*`. `*/5 * * * *` e `15 * * * *` não pedem fuso; `0 3 * * *`,
  `0 */6 * * *`, `0 0 * * 1` e `@daily` pedem. Sem nenhum dos dois, o boot recusa e diz o que pôr. A
  definição grava o fuso resolvido, então mudar `schedule.timezone` conta como mudar a definição
  ([item 9](#9-definição-que-muda-pausa-e-schedule-removido));
- **a mudança de horário de verão** segue o `croner` com `FixedTimeRule::NoWildcard`:
  - um cron de horário fixo (os campos de minuto e hora sem `*` e sem passo) que cai na hora que não existe
    roda no primeiro instante depois do pulo (`30 2 * * *` às 03:00), e na hora que se repete roda uma vez, na
    primeira passagem;
  - um cron de intervalo (minuto ou hora com `*` ou passo) roda em cada instante real: oito vezes em
    `*/15` na hora repetida, nenhuma na hora pulada.

  O Brasil não tem horário de verão desde 2019, mas um app com clientes de fora tem; os casos do spike viram
  testes ([Testes](#testes)).

### 3. Um disparo por horário

A tabela `rwfw_schedules` tem uma linha por schedule. A coluna **`through`** é a marca: todo horário até ela já
foi tratado (disparado, pulado ou descartado de propósito). Cada instância calcula, com a sua definição, o
próximo horário depois da marca e dorme até ele.

**A rodada de um schedule,** numa transação só:

1. `now` é o horário do banco: `COALESCE($now, statement_timestamp())` no Postgres, como na fila (o `$now` só
   vem no teste, com o relógio controlado); `clock::now()` no SQLite.
2. A instância trava a linha, se ela ainda não passou do horário que a instância espera
   (`through < $due`), com `FOR UPDATE SKIP LOCKED` no Postgres. Nenhuma linha: outra instância a tem, ou já
   a tratou, ou ela está pausada. No SQLite, a transação é `BEGIN IMMEDIATE`.
3. Os horários da sua definição em `(through, now]`. Se a definição gravada na linha não é a sua, o início do
   intervalo sobe para `max(through, now - 60 s)` ([item 9](#9-definição-que-muda-pausa-e-schedule-removido)).
4. A política de perdidos escolhe o que disparar ([item 4](#4-horários-perdidos)), e a de sobreposição pode
   pular tudo ([item 5](#5-sobreposição)).
5. Cada disparo passa pelo `state.jobs.enqueue_in(&tx, ..)` do R19, com o nome do schedule e o horário
   ([item 6](#6-o-job-agendado)). O `unique`, o debounce e o throttle do tipo valem como em qualquer enqueue.
6. `UPDATE .. SET through = now, next_at = <o próximo horário da sua definição>, definition = <a sua>, ..
   WHERE name = $1 AND through = <o through lido>`. Zero linhas desfazem tudo (não acontece com a trava; é a
   cerca do SQLite e de um erro de código).
7. Commit. O job e a marca entram juntos ou não entram, e o aviso que acorda o worker sai no commit.

**Por que funciona:** a trava e a comparação do `through` fazem de cada horário um único dono, qualquer que
seja o número de instâncias, o relógio de cada uma ou o atraso de quem acordou tarde. Uma instância que acorda
depois da outra acha `through >= $due` e não faz nada. O spike mostrou um job por horário com oito
instâncias disputando ([Verificado](#verificado)). Como a marca é um instante, e não um contador, duas
definições diferentes da mesma linha (um deploy rolante) disparam cada uma os seus horários, sem repetir os da
outra ([item 9](#9-definição-que-muda-pausa-e-schedule-removido)).

**O registro:** ao subir, o worker faz um upsert das linhas dos schedules que declara. Uma linha nova nasce
com `through = now`: o primeiro disparo é o próximo horário depois do boot, e nada de antes dele roda. Uma linha
que já existe só ganha `seen_at`.

### 4. Horários perdidos

Os horários em `(through, now]` passam de um quando nenhuma instância rodou o agendador no horário: todos os
workers fora, um deploy longo, o app desktop fechado, a instância presa.

| `.missed(..)` | O que dispara | O resto |
|---|---|---|
| `Missed::Once` (padrão) | o horário mais recente do intervalo | contado em `missed` e no log `info` |
| `Missed::Skip` | o mais recente, se venceu há 60 s ou menos; nenhum, se não (`last_outcome = missed`) | contado |
| `Missed::All { max }` | os `max` mais recentes, do mais velho ao mais novo, cada um com o seu horário | contado; exige `Overlap::Allow` |

- O horário que acabou de vencer também está no intervalo, então numa rodada normal o `Once` e o `Skip`
  disparam o mesmo job. A diferença aparece só depois de uma ausência.
- Com `Once`, o deploy que cai às 03:00 dispara o diário assim que o worker volta, e o ciclo do dia 1 não se
  perde. O job recebe o horário em `ctx.scheduled_for()` e decide se ainda vale: um resumo das 09:00 que chega
  às 15:00 pode sair, ou não fazer nada.
- `All` serve a quem precisa de um job por horário, cada um com os seus dados (o relatório de cada hora). O
  pg-boss tirou o `missed: 'all'` antes de lançá-lo porque o job não sabia de que hora era (pg-boss PR #898);
  aqui ele sabe.
- A contagem para em 1000 ("1000+ runs"), e o horário mais recente vem do `find_previous_occurrence` do
  `croner` (ou da conta, no `every`), sem percorrer o intervalo.

### 5. Sobreposição

`last_job_id` guarda o job que o schedule enfileirou por último. Antes de disparar, a rodada olha o estado
dele em `rwfw_jobs`:

| `.overlap(..)` | O job anterior espera (`scheduled`, `available`) ou roda (`running`) | O anterior terminou, morreu, foi cancelado ou já foi podado |
|---|---|---|
| `Overlap::Skip` (padrão) | nenhum disparo; a marca avança; `skipped` + 1 | dispara |
| `Overlap::Allow` | dispara | dispara |

- Um job anterior que espera um retry conta como esperando: ele ainda não terminou.
- Com `Skip`, uma fila pausada (`jobs:pause`), um worker que não serve a fila ou um job de 2 h num schedule de
  hora em hora seguram um job, e não um por horário. É o `concurrencyPolicy: Forbid` do Kubernetes.
- **O `unique` do tipo continua valendo,** e é outra coisa: ele compara com qualquer job da chave, venha do
  agendador ou de um handler. O desfecho dele (`Duplicate`, `Merged`, `Throttled`, `HeldByDead`) é gravado em
  `last_outcome`; um `Duplicate` ou `Merged` aponta `last_job_id` para o job que segura a chave, e o próximo
  horário compara com ele.
- `Replace` (cancelar o que roda e começar outro) fica de fora: pede cancelamento no meio, e nenhum app
  precisou.

### 6. O job agendado

- **`ctx.schedule()`** dá o nome do schedule e **`ctx.scheduled_for()`** o horário de que ele veio (o horário
  nominal, não o do enqueue nem o do claim); os dois são `None` num job enfileirado à mão. O `JobInfo` do
  `status_in` e o `jobs:show` mostram os dois.
- **O job agendado roda sem tenant e sem usuário,** como um enqueue fora de request. O trabalho de um tenant se
  espalha a partir dele: um tipo com `unscoped = "fan out the hourly billing"` lê os tenants e enfileira um job
  por tenant com `.scope(..)`, cada um com `unique` e `after_dead`. O guia mostra o padrão, também para o fuso
  por tenant (a régua de cobrança da Vizzita roda de hora em hora e confere, por condomínio, se o dia virou).
- **O tick separado do trabalho, que o R19 recomendava, não é mais preciso:** o agendador enfileira o trabalho
  direto, e a sobreposição faz o papel do `unique` do tick. Uma fila de trabalho com backlog não para o
  agendador: os horários são pulados e contados.

### 7. O esquema

Migration do core `202612120001_create_rwfw_schedules`, com a versão do SQLite e os downs:

```sql
CREATE TABLE public.rwfw_schedules (
    name          TEXT PRIMARY KEY,
    job           TEXT NOT NULL,          -- o nome do tipo
    definition    TEXT NOT NULL,          -- "every 900s" ou "cron 0 3 * * * America/Sao_Paulo"
    through       TIMESTAMPTZ NOT NULL,   -- a marca: tudo até aqui foi tratado
    next_at       TIMESTAMPTZ NOT NULL,   -- o próximo horário, pela definição gravada
    last_at       TIMESTAMPTZ,            -- o horário do último job enfileirado
    last_job_id   BIGINT,                 -- sem FK: a poda da fila apaga o job
    last_outcome  TEXT,
    handled_at    TIMESTAMPTZ,            -- quando a última rodada tratou a linha
    missed        BIGINT NOT NULL DEFAULT 0,
    skipped       BIGINT NOT NULL DEFAULT 0,
    streak        INTEGER NOT NULL DEFAULT 0,  -- rodadas seguidas puladas por sobreposição
    paused_at     TIMESTAMPTZ,
    paused_reason TEXT,
    seen_at       TIMESTAMPTZ NOT NULL,   -- a última vez que um worker a declarou
    created_at    TIMESTAMPTZ NOT NULL,
    CONSTRAINT rwfw_schedules_outcome CHECK (last_outcome IN
        ('enqueued', 'duplicate', 'merged', 'throttled', 'held_by_dead', 'refused', 'overlap', 'missed',
         'manual'))
) WITH (fillfactor = 50);

ALTER TABLE public.rwfw_jobs ADD COLUMN schedule TEXT, ADD COLUMN scheduled_for TIMESTAMPTZ;
CREATE INDEX rwfw_jobs_schedule ON public.rwfw_jobs (schedule, id) WHERE schedule IS NOT NULL;
```

- Nenhuma coluna da `rwfw_schedules` tem índice além da chave, então os updates da marca são HOT.
- O `ADD COLUMN` sem default não reescreve a `rwfw_jobs` no Postgres. O índice parcial só cobre jobs agendados
  e serve ao `schedule:show`.
- **Sem RLS,** como as tabelas da fila: o agendador trata schedules de todo o app, e nenhuma linha tem tenant.
  Os grants e os default privileges do R17 alcançam a tabela nova, e o `assert_tenant_tables_protected` ganha
  `rwfw_schedules` na exceção da fila.
- **No SQLite,** os horários são o texto do `Sql::time`, e o `ADD COLUMN` e o `DROP COLUMN` do down valem no
  3.46 embutido.

### 8. O SQL

No Postgres; o SQLite tem a mesma estrutura, no dialeto dele (sem `FOR UPDATE`, sem `public.`, os horários
vindos do Rust e a rodada dentro de `BEGIN IMMEDIATE`).

```sql
-- a vista da instância, a cada volta do laço
SELECT name, definition, through, paused_at IS NOT NULL AS paused,
       COALESCE($now, statement_timestamp()) AS now
  FROM public.rwfw_schedules
 WHERE name = ANY($names);

-- o registro, ao subir ($nexts calculados em Rust a partir do now lido acima)
INSERT INTO public.rwfw_schedules (name, job, definition, through, next_at, seen_at, created_at)
SELECT u.name, u.job, u.definition, t.now, u.next_at, t.now, t.now
  FROM unnest($names, $jobs, $definitions, $nexts) AS u(name, job, definition, next_at),
       (SELECT COALESCE($now, statement_timestamp()) AS now) t
ON CONFLICT (name) DO UPDATE SET seen_at = EXCLUDED.seen_at;

-- a rodada de um schedule, numa transação
SELECT definition, through, last_job_id, COALESCE($now, statement_timestamp()) AS now
  FROM public.rwfw_schedules
 WHERE name = $name AND paused_at IS NULL AND through < $due
   FOR UPDATE SKIP LOCKED;                       -- nenhuma linha: nada a fazer
SELECT state FROM public.rwfw_jobs WHERE id = $last_job_id;   -- só com Overlap::Skip
-- os enqueue_in(&tx, ..) do R19, com schedule e scheduled_for
UPDATE public.rwfw_schedules
   SET through = $now, next_at = $next, definition = $definition, job = $job,
       last_at = COALESCE($last_at, last_at), last_job_id = COALESCE($last_job_id, last_job_id),
       last_outcome = $outcome, handled_at = $now,
       missed = missed + $missed, skipped = skipped + $skipped, streak = $streak
 WHERE name = $name AND through = $through;
```

O `through` volta como foi lido (o tipo do banco, sem arredondar no Rust), para a comparação do `UPDATE`
casar.

### 9. Definição que muda, pausa e schedule removido

- **A definição muda** quando o deploy troca o `every`, o `cron`, o fuso da entrada ou o `schedule.timezone`.
  As políticas não fazem parte dela. Na primeira rodada da definição nova, o intervalo começa em
  `max(through, now - 60 s)`: um horário passado da definição nova não é reposto, mas o que acabou de vencer
  roda. Num deploy rolante, o binário velho e o novo disparam cada um os seus horários, sem repetir. Só um
  horário de um binário que caia dentro do atraso de uma rodada do outro (normalmente ~100 ms; mais, se ela
  esperou o banco) pode se perder, porque a marca dessa rodada passa por cima dele. Cada troca de dono grava a
  definição de quem tratou a linha, e o `info` diz
  "schedule `x` changed: cron 0 3 * * * America/Sao_Paulo → cron 0 4 * * * America/Sao_Paulo". O pg-boss 12.40
  e o Oban Pro fazem o mesmo: mudar a expressão não repõe o passado.
- **Pausa:** `rwfw schedule pause <nome> [--reason ..]` grava `paused_at`, e as rodadas pulam a linha. O
  `resume` limpa a pausa e põe `through = now`, então o período pausado não é reposto. A pausa mora no banco
  de cada ambiente: é o jeito de não rodar em homologação o que só vale em produção.
- **Schedule removido do código:** a linha fica, e o `schedule:list` a mostra como "not declared by this
  binary". A manutenção de um worker apaga as linhas que ele não declara e que nenhum worker viu há 7 dias. O
  `seen_at` sobe no boot e uma vez por hora. Um app desktop fechado por um mês não perde a linha: quem apaga é
  um worker que não a declara. `rwfw schedule forget <nome>` apaga antes, e recusa um schedule que o binário
  declara.

### 10. O agendador no worker

- **Papéis:** roda dentro do `Worker::start`, então nos papéis `worker` e `all`, no `process::serve`, no
  `attach_app` do desktop e num `main` próprio que suba o worker. **Nunca no papel `web`**, que é a lição dos
  184. `schedule.enabled: false` o desliga num processo que roda jobs (um worker só de uma fila pesada, por
  exemplo). Sem schedule declarado, nada sobe.
- **O laço:**
  1. lê a vista das suas linhas e o horário do banco, e guarda a diferença para o relógio local (a do banco
     manda). O horário que a instância espera de cada schedule (`$due`) é o primeiro da sua definição depois
     da marca, ou depois de `now - 60 s` quando a linha tem outra definição;
  2. trata os schedules vencidos, um por transação, pela conexão de controle do worker;
  3. dorme até o próximo horário entre os seus schedules, mais 50 ms, e no máximo 60 s, para ver pausas e o
     progresso das outras instâncias;
  4. acorda antes no desligamento, e para no passo 1 dele (sem novas rodadas; a que está no meio termina).
- **Erros:** uma rodada que falha volta atrás e dá `warn`; a próxima tentativa espera 1, 2, 4… até 60 s, para
  um erro fixo não virar um laço quente. A queda do banco para o worker inteiro, como no R19.
- **Precisão:** o job entra em `available` em geral até ~100 ms depois do horário, e o aviso na transação
  acorda o worker na hora (R19). Um schedule de 1 s em três réplicas custa três leituras e três tentativas de
  trava por segundo, das quais uma escreve.
- **Conexões:** o agendador usa o pool de controle do worker, que passa de 2 para 3 conexões quando o app
  declara schedules, para uma rodada não atrasar o claim das filas. A conta de conexões do guia da fila muda
  nesse ponto.

### 11. Observabilidade, alarme e health

**Logs com alvo `rwfw::schedule`,** um span por rodada: `schedule{schedule.name, schedule.at}`, com os campos
estáveis para o R32: `schedule.outcome`, `schedule.late_ms` (do horário ao enqueue) e `schedule.missed`.

| Nível | Eventos |
|---|---|
| `debug` | disparo (`enqueued`, `duplicate`, `merged`, `throttled`), sobreposição depois da primeira de uma sequência |
| `info` | agendador subiu (quantos schedules), horários perdidos, a primeira sobreposição de uma sequência e o fim dela, `held_by_dead`, definição que mudou, pausa, retomada, disparo manual, linha esquecida |
| `warn` | enqueue recusado (o freio de backlog), rodada que falhou |
| `error` | schedule atrasado (o vigia) |

**O alarme de atraso** fica no vigia do R19, que roda em todo processo com jobs, de qualquer papel, fora da
config de teste. A cada volta, para os schedules que o binário declara e que não estão pausados: um `next_at`
vencido há mais de 5 min dá `error`, repetido a cada 5 min, desde que o processo esteja de pé há 5 min (o
desktop que acabou de abrir não grita). Ele pega o agendador desligado em todo lugar (só papel `web`,
`schedule.enabled: false`), o worker preso e a rodada que falha sem parar: o caso do Solid Queue #763, em que
os recorrentes pararam sem aviso.

**O `/health`** ganha `"scheduler": "running" | "off"` dentro de `"jobs"`, sem consulta ao banco.

### 12. Comandos `schedule:*`

Rodam dentro do binário do app, como os `jobs:*` (`rwfw schedule ..` repassa a `<app> __rwfw schedule:..`):

| Comando | O que faz |
|---|---|
| `rwfw schedule list` | por schedule: o nome, o job, quando ("every 15m", ou o `describe()` do `croner` com o fuso: "At 03:00. (America/Sao_Paulo)"), o próximo horário no fuso e em UTC, o último (horário, desfecho, job e estado dele), as políticas, `missed`, `skipped`, a pausa; e as linhas que o binário não declara |
| `rwfw schedule show <nome>` | a linha inteira, os próximos 10 horários no fuso e em UTC (para conferir a mudança de horário de verão) e os últimos 5 jobs do schedule |
| `rwfw schedule run <nome>` | enfileira agora, com `scheduled_for` = agora e `last_outcome = manual`; não mexe na marca; ignora a sobreposição, mas não o `unique` do tipo; vale num schedule pausado |
| `rwfw schedule pause <nome> [--reason ..]`, `rwfw schedule resume <nome>` | o [item 9](#9-definição-que-muda-pausa-e-schedule-removido) |
| `rwfw schedule forget <nome>` | apaga a linha de um schedule que o binário não declara |

### 13. Configuração

```yaml
schedule:
  timezone: America/Sao_Paulo   # o fuso dos crons sem .tz(..); sem padrão
  enabled: true                 # false: o worker deste processo não roda o agendador
```

A seção inteira é opcional, e uma que não se lê é erro, como a `jobs`. `RWFW__SCHEDULE__TIMEZONE` e
`RWFW__SCHEDULE__ENABLED` valem. O `rwfw new` não põe o fuso: o primeiro cron com hora pede a escolha, com a
mensagem dizendo onde.

### 14. Os testes do app: `app.schedule()`

```rust
#[rwfw_macros::test]
async fn reconcile_runs_every_fifteen_minutes(app: TestApp) {
    let schedule = app.schedule();
    schedule.run_due().await.assert_nothing_fired();   // registra: conta a partir de agora
    app.travel(chrono::Duration::minutes(15));
    schedule.run_due().await.assert_fired("accounts.reconcile");
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test]
async fn purge_runs_at_three_in_sao_paulo(app: TestApp) {
    app.travel_to(Utc.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap());
    let next = app.schedule().upcoming("accounts.purge_tokens", 1);
    assert_eq!(next[0], Utc.with_ymd_and_hms(2026, 12, 13, 6, 0, 0).unwrap()); // 03:00 em São Paulo
}
```

- **`run_due()`** faz uma rodada de todos os schedules no horário do relógio do teste (o `$now` do SQL), pelo
  mesmo código do laço. Na primeira vez, registra as linhas, que começam no horário do relógio; um `travel`
  depois faz os horários vencerem. Devolve o `Fired`: `assert_fired(nome)`, `assert_not_fired(nome)`,
  `assert_skipped(nome)` (sobreposição), `assert_nothing_fired()`, `missed(nome)` e os ids dos jobs.
- **`fire(nome)`** é o `schedule run`; **`upcoming(nome, n)`** dá os próximos `n` horários depois do relógio,
  sem tocar no banco.
- **O agendador nunca roda sozinho num teste:** o `start_worker()` não o sobe, porque o relógio do teste não
  move os timers do tokio. O teste anda o relógio e chama `run_due()`.
- O guia recomenda também testar o job direto (`app.jobs().perform(..)`), sem o agendador.

### 15. Dependências

- **`croner = { version = "~5.0", default-features = false, features = ["std", "jiff"] }`:** o parse com
  `Seconds::Disallowed`, `FixedTimeRule::NoWildcard` e dia do mês OU dia da semana; o `describe()` do
  `schedule:list`. Fixado em `~5.0`, porque o `croner` teve dois majors em três meses, e os casos do spike
  viram testes de regressão.
- **`jiff = { version = "1.1", features = ["tzdb-bundle-always"] }`:** o fuso e a busca dos horários. Ele usa a
  tzdata do sistema quando existe (a imagem `bookworm-slim` tem a 2026f) e a embutida quando não existe (uma
  imagem distroless, o Windows do desktop). A embutida só muda com o `jiff-tzdb`, e o passo de release do
  `DISTRIBUTION.md` ganha `cargo update -p jiff-tzdb`.
- **A fronteira:** o agendador calcula em `jiff` e entrega `chrono::DateTime<Utc>` à fila, ao `ctx` e ao SQL.
  O resto do rwfw fica no `chrono`, porque o sea-orm e o sqlx ainda não têm `jiff`; tirar o `chrono` é outra
  decisão.

### 16. O guia e o resto da documentação

- **`docs/SCHEDULE.md`, servido por `rwfw docs schedule`, em inglês:** declarar no `schedule.rs` e no
  `RwfwApp::schedule`; `every` contra `cron`; o fuso e o horário de verão com os exemplos do spike; a marca e
  o que acontece com várias réplicas; perdidos e sobreposição com as tabelas; o job agendado (`ctx`, sem
  tenant, o fan-out por tenant e o fuso por tenant); mudar a definição, pausar e remover; os comandos; os
  testes; o que não fazer (um laço em `tokio::spawn` no `build_router`, que roda em toda réplica, no papel
  `web` e em todo teste).
- **`docs/JOBS.md`:** a seção "Periodic work, until the scheduler" vira um apontamento para o `SCHEDULE.md`,
  e o job que se reagenda fica só para intervalos que mudam com os dados (o próximo envio de um relatório que o
  usuário configurou).
- `TESTING.md` (a seção "Schedules"), `MODULES.md` (o `schedule.rs`), `ARCHITECTURE.md`, `DISTRIBUTION.md` (o
  agendador vai no worker; o `cargo update -p jiff-tzdb` no release), a skill nova `rwfw-schedule`, as skills
  `rwfw-jobs`, `rwfw-module` e `rwfw-testing`, o bloco do `rwfw agents`, CHANGELOG, UPGRADING e ROADMAP.

## Mensagens

Ao subir:

- "schedule `accounts.purge_tokens`: cron `0 3 * * *` names an hour, so it needs a time zone: add
  .tz(\"America/Sao_Paulo\") or set schedule.timezone";
- "schedule `accounts.purge_tokens`: cron `0 3 31 2 *` never runs";
- "schedule `accounts.purge_tokens`: cron `0 3 * *` is not valid: <erro do croner>";
- "schedule `accounts.purge_tokens`: cron has a seconds field; below a minute, use every(..)";
- "schedule `accounts.reconcile`: every must be whole seconds, from 1s to 366 days";
- "schedule `accounts.reconcile`: tz goes with cron; every counts absolute time";
- "schedule `accounts.reconcile` gives neither every nor cron" e "gives both every and cron";
- "schedule `accounts.reconcile`: time zone `America/Sao_Pualo` is not in the tz database";
- "schedule `accounts.report` is declared twice (accounts::Report): give each a .name(..)";
- "schedule name `rwfw.cleanup` is reserved for rwfw";
- "schedule `accounts.reconcile`: job `accounts::Reconcile` is not registered: use #[job] or register!";
- "schedule `accounts.hourly_report`: missed All needs overlap Allow, or the runs would skip each other";
- "config `schedule` is invalid: <erro>";
- "the rwfw_schedules table is missing: run the app's `migrate` command".

Nos comandos:

- "no schedule `acounts.reconcile`; `rwfw schedule list` shows them";
- "schedule `legacy.cleanup` is declared by this binary; it comes back at the next worker start: remove it from
  the code first".

No log (alvo `rwfw::schedule`):

- `info`: "scheduler started: 5 schedules";
- `info`: "schedule `accounts.purge_tokens` missed 7 runs while no worker ran it (04/12 03:00 to 10/12 03:00
  America/Sao_Paulo); running the one for 11/12 03:00";
- `info`: "schedule `accounts.reconcile` skipped 14:30: job #1832 is still running; the next run waits for it";
- `info`: "schedule `accounts.reconcile` runs again: job #1832 finished; 3 runs were skipped";
- `info`: "schedule `accounts.purge_tokens` changed: cron 0 3 * * * America/Sao_Paulo → cron 0 4 * * *
  America/Sao_Paulo";
- `info`: "schedule `accounts.reconcile`: job is held by dead job #1790 until 15:30 (after_dead)";
- `warn`: "schedule `accounts.reconcile` could not enqueue for 14:30: <erro do freio>";
- `warn`: "schedule `accounts.reconcile` round failed: <erro>; trying again in 4s";
- `error`: "schedule `accounts.purge_tokens` is late: its run for 03:00 has not happened for 12 min; no
  process runs the scheduler (a worker or all role with schedule.enabled)".

## Onde o código mora

- `crates/rwfw-core/src/schedule/`:
  - `mod.rs`: `Schedule`, `Entry`, `Missed`, `Overlap`, `Units`, as conferências do boot e a definição
    canônica;
  - `when.rs`: `every` e `cron` sobre o `croner` e o `jiff`, os horários num intervalo, o mais recente e a
    contagem com teto;
  - `scheduler.rs`: o laço, o registro, a rodada e a retomada com espera;
  - `admin.rs`: os `schedule:*`;
  - `driver/{mod,postgres,sqlite}.rs`.
- `crates/rwfw-core/src/jobs/`: `schedule` e `scheduled_for` no `Enqueue` (interno), no insert, no
  `JobContext` e no `JobInfo`; o agendador no `Worker::start`; o alarme de atraso no `watch.rs`; a limpeza das
  linhas sem dono no `maintenance.rs`.
- `crates/rwfw-core/src/module.rs`: `Module::schedule`. `app.rs`: `RwfwApp::schedule`, a coleta e a
  conferência no `build`, o `/health`.
- `crates/rwfw-core/src/config.rs`: `ScheduleConfig`.
- `crates/rwfw-core/src/migrations/202612120001_create_rwfw_schedules{,.sqlite,.down,.down.sqlite}.sql` e o
  `core_migrations()`.
- `crates/rwfw-core/src/testing/`: `TestSchedule` e `Fired`; `rwfw_schedules` nas tabelas da fila do
  `tenant_guard`.
- `crates/rwfw-cli`: `rwfw schedule` repassa ao app; o `new module` gera o `schedule.rs`; o tópico `schedule`
  do `rwfw docs`; a skill `rwfw-schedule`.
- `crates/rwfw-app` (dogfood): o módulo demo ganha `demo.prune_exports`, `every(1.hours())`, que poda os
  exports velhos do mapa do R08, o exemplo do guia.
- Os documentos do [item 16](#16-o-guia-e-o-resto-da-documentação).

## Alternativas descartadas

- **Lease de líder (Oban, River, Sidekiq Enterprise).** Um líder com lease no banco e só ele dispara. Sem uma
  cerca dentro do insert, o líder velho dispara junto (Oban #1488: um cron diário duas vezes por dia durante 19
  dias; River #1602: a tabela UNLOGGED do líder some num crash e dois líderes disparam), e na troca de líder
  horários se perdem (a doc do River: "periodic jobs will sometimes be skipped"; pg-boss #914). Com a cerca, já
  é uma comparação por insert, que é a marca. O R19 deixou a eleição de líder para o R20: nada precisa dela. A
  manutenção é segura com `SKIP LOCKED` em toda instância, e o agendador tem a trava por linha.
- **Uma linha por disparo (Solid Queue, GoodJob).** Uma chave única por (schedule, horário) num registro
  próprio. Uma linha por disparo (86.400 por dia num schedule de 1 s), uma poda própria, o "último disparo" por
  `max()`, e a garantia some quando o registro é podado ("as long as you keep the jobs around").
- **O `unique` do R19 como dedupe do tick.** Ele só segura a chave enquanto o job espera ou roda: uma instância
  atrasada enfileira de novo o horário que outra já disparou e concluiu (o "Fora do R19" já dizia isso).
- **Schedule guardado no banco (pg-boss).** A linha sobrevive ao código (o `unschedule` à mão da Vizzita), e
  dois binários disputam a definição. Aqui o banco guarda só o estado.
- **`#[job(cron = "..")]` no próprio tipo.** Um tipo agendado com dois valores diferentes não cabe, e o horário
  às vezes depende da config. O `schedule.rs` deixa o que roda e quando juntos e à vista, como o ROADMAP
  previu.
- **Repor um job por horário perdido, por padrão.** É o que encheu a fila da Vizzita de limpezas inúteis; o
  pg-boss tirou o `all` antes de lançar. Fica como `Missed::All`, explícito e com teto.
- **Não repor nada, por padrão (como o ROADMAP dizia).** Um deploy de 40 s às 03:00 perde o diário do dia
  (GoodJob #1484). Fica como `Missed::Skip`.
- **UTC por padrão (Laravel, pg-boss, graphile-worker).** É o engano dos crons da Vizzita; a Laravel avisa que
  um cron com fuso "may run twice or even not run at all" na mudança de horário, e o `croner` resolve isso.
- **`tokio-cron-scheduler` ou `apalis-cron`.** Rodam no processo, sem disparo único entre réplicas, e usam o
  `croner` 3 (antes das correções de horário de verão) ou o `cron` 0.17, com o `chrono-tz`.
- **`cron` 0.17, `cronexpr` e `cron-parser`.** Os três pulam o dia na hora que não existe e rodam duas vezes na
  hora repetida; o `cron` 0.17 exige o campo de segundos e conta o domingo como 1.
- **`chrono-tz`.** Sem manutenção, com a tzdata parada em 2025b, e quase três vezes maior que o `jiff` com a
  tzdata embutida.
- **Campo de segundos no cron e RRULE.** `every` cobre o abaixo de um minuto; RRULE ninguém pediu.
- **Ticks por processo (o `tick` do Laravel for Rust).** Rodam em toda instância, sem banco. Quem precisa disso
  (uma varredura de memória local) usa o `on_worker` com `tokio`.
- **O `start_worker()` com o agendador nos testes.** O relógio do teste não move os timers; o `run_due()` é
  determinístico.
- **Jitter.** As instâncias que perdem a corrida pulam a linha travada sem custo, e o pg-boss também não usa.
- **Trocar o rwfw inteiro do `chrono` para o `jiff` agora.** O sea-orm e o sqlx não têm `jiff`.

## Fora do R20

- **Schedules por usuário ou por tenant guardados no banco** (o relatório que cada usuário marca): um schedule
  fixo que lê os vencidos e enfileira, como o `relatorio.tick` da Vizzita. O guia mostra.
- **Concorrência por tenant e chains:** R28. **Painel:** R30, sobre a `rwfw_schedules`. **Métricas:** R32.
- **Notificar a Vizzita sobre o relógio do pg-boss no `api-cloud`:** não é aviso do rwfw. Vai como observação
  para o dono decidir.

## Release

0.1.0-alpha.21. **Nada quebra:**

- a migration nova cria a `rwfw_schedules` e duas colunas na `rwfw_jobs` no próximo `migrate`;
- `Module::schedule` tem corpo padrão; `RwfwApp::schedule`, `ctx.schedule()`, `ctx.scheduled_for()` e os
  campos novos do `JobInfo` são adições (os campos do `JobInfo` são privados, com getters);
- sem schedule declarado, nada sobe, e o `/health` só ganha um campo;
- o binário cresce ~0,7 MB (o `jiff` com a tzdata).

**No UPGRADING:**

1. rodar `migrate`;
2. trocar os laços em `tokio::spawn`, o job que se reagenda no `on_worker` e o `throttle_drop` de chave fixa
   por um `schedule.rs`. O app precisa do `main.rs` do R19, e um worker de pé;
3. pôr `schedule.timezone` na config se algum cron fala de hora, dia ou mês;
4. conferir com `rwfw schedule list`, num ambiente com o banco.

**Avisos aos apps** (pela caixa do ai-memory, depois do item pronto na branch):

- **lettrebox** (app na alpha.3; os passos do R19 antes):
  - o `enqueue_periodic_jobs` sai do tick de 5 s e vira o `schedule.rs` do módulo `accounts`: `reconcile` a
    cada 15 min (a sobreposição pulada substitui a janela de 15 min e fecha a volta em 5 s depois de falhar);
    um `reverify_due` de hora em hora que enfileira um `reverify_domain` por domínio vencido, com `unique` pelo
    domínio e `after_dead`; o `reconcile_billing` a cada 15 min no `RwfwApp::schedule` do `build_app`, só com a
    chave do Stripe;
  - a reposição de 72 h dos eventos do Stripe continua no job; o `Missed::Once` cobre o deploy;
  - o tick de 5 s some do processo web.
- **api-broker:**
  - os quatro laços saem do `build_router` e do `router()`: o `Recuperador` em `every(30.seconds())`, a
    limpeza de veículos em `every(1.hours())`, a retenção de auditoria em `cron("0 4 * * *")` com o fuso (sem
    o reinício a cada deploy) e os pagamentos em `every(10.seconds())`;
  - a sobreposição pulada faz o papel das travas de processo: um passo de pagamentos de 30 s não empilha
    ticks;
  - separar os seis passos de pagamentos em schedules próprios isola o timeout de um do outro;
  - com mais de uma réplica, cada horário roda uma vez;
  - o timer `vizzita-pagamentos-financeiro.timer` do host é Python e fica.
- **neodrive:** a limpeza do `pair_request` vencido pode entrar agora, como um `every(15.minutes())`.
- **Coffrebox:** a limpeza dos códigos de cadastro sai do request para um schedule de hora em hora; sessões e
  tokens vencidos e a retenção do `audit_events` ganham um cron diário com fuso.
- **portal do clia** (sem caixa; recebe pela main): a expiração do WIRED vira um `every(1.minutes())` que grava
  `expired`; a presença que fica `online` depois de um crash e os convites vencidos podem ir junto.

## Testes

**Core, sem banco:**

- `every`: os múltiplos de 1970, o horário seguinte e o mais recente, 1 s, `7.minutes()`, 366 dias;
- `cron` com o `croner` e o `jiff`: os casos do spike como regressão (`30 2 * * *` e `30 1 * * *` em
  America/New_York em 08/03 e 01/11/2026, `0 0 * * *` em America/Sao_Paulo em 04/11/2018, `30 23 * * *` em
  16/02/2019, `*/15` nas duas mudanças, `30 1,13 * * *` com `NoWildcard`, OU entre dia do mês e dia da
  semana), e a retomada dentro da hora repetida que não repete o fixo;
- a contagem com teto de 1000 num ano de `* * * * *`, e quanto tempo ela leva;
- as conferências do boot, uma por mensagem;
- a regra do fuso exigido, campo por campo;
- a definição canônica (o fuso resolvido entra; as políticas não);
- `ScheduleConfig`: o padrão, a seção nula e a que não se lê;
- a tzdata embutida: o fuso de São Paulo com `TZDIR` apontando para um diretório vazio;
- `cargo check -p rwfw-core --target x86_64-pc-windows-gnu`.

**Core, nos dois bancos:**

- a migration e o down (a tabela, as colunas, o índice; um `migrate` depois do rollback os cria de novo), e as
  contagens do `tests/migration.rs`;
- o registro: linha nova com `through = agora`, linha velha só com `seen_at`;
- a rodada: um job por horário, com `schedule` e `scheduled_for`; nada antes do horário; o `through` e o
  `next_at` depois;
- **um disparo por horário com instâncias concorrentes:** oito tarefas no Postgres e quatro no SQLite, cada uma
  com a sua conexão, rodando a rodada do mesmo horário; um job por horário em 200 horários;
- perdidos: `Once`, `Skip` (dentro e fora dos 60 s) e `All { max }` depois de um `travel`, com a contagem;
- sobreposição: `Skip` com o anterior em `scheduled`, `available`, `running`, esperando retry, concluído,
  morto, cancelado e podado; `Allow`; o `streak` e os dois `info`;
- o `unique` do tipo: `Duplicate` aponta `last_job_id` para o job da chave; `HeldByDead` e `Throttled` gravam o
  desfecho;
- o freio de backlog recusa: a marca avança e o `warn` sai;
- a definição que muda: o passado não é reposto, o horário do último minuto roda, e dois binários alternando
  disparam cada um os seus horários sem repetir;
- pausa e retomada sem reposição; `forget`; a limpeza das linhas sem dono depois de 7 dias, que poupa as
  declaradas;
- a rodada que falha volta atrás (o job e a marca), e a espera cresce;
- o alarme de atraso, pelo `watch_once`: dispara depois de 5 min de atraso, não antes de 5 min de processo,
  nem numa linha pausada;
- `ctx.schedule()`, `ctx.scheduled_for()` e o `JobInfo`;
- os comandos `schedule:*`, com a saída;
- o `app.schedule()`: `run_due`, `fire`, `upcoming` e os asserts do `Fired`.

**Só no Postgres:**

- o laço de verdade, com o relógio do sistema: um `every(1.seconds())` e três instâncias com `Worker::start`
  (uma no app, duas no `another_instance`) por ~3,5 s; um job por segundo, sem duplicata;
- o `$now` do relógio de teste chega a todo comando do agendador;
- os updates da `rwfw_schedules` são HOT (`pg_stat_user_tables`).

**Processo (`crates/rwfw-app/tests/process.rs`, unix):**

- o binário no papel `all` registra o `demo.prune_exports` (a linha aparece), e no papel `web` não roda o
  agendador (`/health` com `"scheduler": "off"`);
- `__rwfw schedule:list` mostra o schedule.

**O resto:** o `scripts/smoke-template.sh`, com o `schedule.rs` vazio que o `new module` gera.

## Pronto quando

- `Schedule` com `job`, `every`, `cron`, `tz`, `name`, `missed` e `overlap`, o `Units`, o `Module::schedule`
  e o `RwfwApp::schedule` existem, e o boot confere tudo.
- O agendador roda no worker (papéis `worker` e `all`, desktop, `process::serve`), dispara um job por horário
  com várias instâncias, trata perdidos, sobreposição, definição que muda, pausa e linhas sem dono, e para no
  desligamento.
- `ctx.schedule()`, `ctx.scheduled_for()`, o alarme de atraso, o `/health`, os comandos `schedule:*` e o
  `app.schedule()` existem nos dois bancos.
- O `croner` e o `jiff` passam os casos de horário de verão, e o `cargo check` do Windows passa.
- SCHEDULE.md, `rwfw docs schedule`, a skill `rwfw-schedule`, JOBS, TESTING, MODULES, ARCHITECTURE,
  DISTRIBUTION, as skills, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
- O gate passa.
