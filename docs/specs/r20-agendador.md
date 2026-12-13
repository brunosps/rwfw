# R20 — Agendador: `every` e `cron` no código, um disparo por horário pela marca no banco

Status: pronta em 13/12/2026, saiu na 0.1.0-alpha.21. Os testes da implementação acharam e corrigiram três
erros: o registro que esperava uma linha travada por uma rodada (agora pula com `SKIP LOCKED` e tenta de novo
na volta seguinte), o relógio que volta, que o laço nunca alcançava, e os comandos que liam o relógio do
sistema no lugar do relógio do teste. Na revisão, o adiantamento passou a valer só para o retry de uma falha
(`retry_wait`). Quatro escolhas foram feitas antes de escrevê-la:

- **o disparo único vem de uma marca por schedule, e não de um líder.** A tabela `rwfw_schedules` guarda, por
  schedule, até que instante os horários já foram tratados. O worker que trava a linha enfileira o job e
  avança a marca na mesma transação, e os outros pulam a linha travada. Ninguém é eleito, e o SQLite funciona
  igual. A definição continua no código: o banco guarda o estado (até onde foi, o último job, a pausa) e uma
  cópia do que o código declarou, para os comandos;
- **um horário perdido roda uma vez, o mais recente.** Quando nenhum worker estava de pé (deploy, queda, app
  desktop fechado), o agendador dispara ao voltar um job só, pelo horário perdido mais recente, e o job sabe
  qual foi (`ctx.scheduled_for()`). Cada schedule pode trocar para `Skip` ou `All`;
- **um horário em que o job anterior do schedule ainda espera ou roda é pulado.** Um worker parado ou uma fila
  pausada nunca acumula mais de um job por schedule. Cada schedule pode trocar para `Allow`;
- **um cron que fala de hora, dia ou mês exige um fuso.** O boot recusa `cron("0 3 * * *")` sem `.tz(..)` e
  sem `schedule.timezone`.

A spec passou por uma revisão adversarial antes de ir para aprovação: três leituras (os fatos, o encaixe no
código do R19, os casos de falha). Ela achou três pontos que bloqueavam (a definição nova só valia na primeira
rodada, o que podia perder o ciclo mensal seguinte; a regra do `.name` forçava renomear o schedule que já
existia, o que dispara duas vezes num deploy rolante; os comandos `schedule:*` não enxergavam o
`RwfwApp::schedule`) e uns 70 menores. O que ela achou já está no texto. Três escolhas que ela levantou foram
feitas na aprovação: `every` vai até menos de um dia (para mais, `cron` com fuso); com `database.runtime_role`,
o boot exige `#[job(unscoped = "..")]` no tipo agendado; e entra `schedule.disabled` na config.

Item R20 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R19 (a fila, o
`enqueue_in`, os papéis e o `$now` do relógio de teste). O R29 depende dele; o R21, o R27 e o R30 podem
usá-lo (a poda do cache e dos uploads, o painel).

## O que acontece hoje

Lido no código do rwfw e dos apps em 11 e 12/12/2026. O levantamento dos apps, a pesquisa dos sistemas maduros
e a dos crates estão em `~/trabalho/rwfw/r20/` (fora do repositório).

1. **O rwfw não agenda nada.** O guia da fila ensina, "until the scheduler", um job que se reagenda, semeado no
   `RwfwApp::on_worker` (`docs/JOBS.md:264-291`, `crates/rwfw-core/src/app.rs:134-137`); a spec do R19 lembra
   também o tipo com `throttle_drop` e chave fixa (`r19-fila.md:1828-1833`). O `Module` não tem onde declarar
   horários (`module.rs:39-75`).
2. **A manutenção do R19 roda em toda instância, sem líder,** e a spec da fila deixou "a eleição de líder é do
   R20" (`r19-fila.md:1151`). O R20 conclui que nada precisa de líder (ver
   [Alternativas](#alternativas-descartadas)).
3. **O único crate de tempo declarado é o `chrono` 0.4** (`Cargo.toml:46`). O `time` 0.3 chega por
   dependência de outros crates, e o `chrono-tz` só pelo `tera` do `rwfw-cli`, fora do runtime.

**Nos apps (levantamento de 11/12/2026):**

| App | Trabalho periódico hoje | O que dói |
|---|---|---|
| lettrebox (alpha.3) | um `tokio::spawn` no processo web com `interval(5 s)` (`crates/app/src/main.rs:64-71`, `crates/modules/accounts/src/worker/mod.rs:15,77-113`): o mesmo tick roda até 10 jobs e depois enfileira `reconcile` (15 min), um `reverify_domain` por domínio vencido (24 h) e `reconcile_billing` (15 min) | checar e depois inserir, sem lock: com duas réplicas, os dois enfileiram; a janela do `reconcile` não conta `failed` (`crates/modules/accounts/src/repository.rs:3994`), então depois de esgotar as tentativas ele volta 5 s depois; o tick espera o job pesado que roda dentro dele |
| api-broker (rwfw rev 0209969) | quatro laços em `tokio::spawn` a partir do `build_router` e do `router()`, em toda réplica: o `Recuperador` a cada 30 s (`crates/app/src/lib.rs:119-133`), a retenção de auditoria com `sleep` de 24 h (`lib.rs:135-178`), a limpeza de veículos a cada 1 h (`crates/app/src/veiculos.rs:303-328`) e seis passos de pagamentos a cada 10 s, com chamadas HTTP de até 30 s (`crates/modules/pagamentos/src/servico.rs:597-638`) | o `sleep` de 24 h recomeça a cada deploy; o tick de pagamentos faz I/O externo pesado; os laços sobem como efeito colateral de montar o router, também nos testes |
| neodrive (alpha.7) | nenhum | o `pair_request` vence em 5 min e nunca é apagado (`server/crates/modules/sync/src/routes/pairing.rs:23,283-329`); o ROADMAP anota que a limpeza espera o R20 (`ROADMAP.md:122`) |
| portal do clia | nenhum | a tarefa WIRED nasce com `expires_at = NOW() + 10 min` e o prazo só é conferido quando o device a atualiza (`crates/modules/app/src/repository.rs:3064-3068,3118`); o servidor nunca grava `expired` ao vencer (`:6357-6368`) |
| Coffrebox (alpha.7) | nenhum | a limpeza dos códigos de cadastro vencidos roda dentro de todo request de cadastro (`crates/modules/api/src/codigo_de_cadastro.rs:155,216-226`); sessões e tokens saem no logout e na revogação, mas nenhuma varredura apaga os vencidos; o `audit_events` cresce ~288 linhas por dia por app, e a retenção ficou "para depois" (`docs/relatorio-fase-4.md:142-144`) |

**O que a Vizzita (pg-boss 11.1.2, 38 schedules no `worker-cloud`) ensinou:**

| Lição | O que o R20 faz |
|---|---|
| 184 jobs de limpeza horária esperando quando o worker de homologação voltou de 8 dias parado (`.dw/spec/prd-interfone-frontend/HANDOFF-2026-09-05.md:315-319`). O pg-boss 11 nunca repõe horário perdido: só envia se a ocorrência anterior tem menos de 60 s (`src/timekeeper.js:146-156`). Então os 184 foram criados durante a queda, por outra instância com o relógio ligado. O pg-boss liga o relógio em toda instância por padrão (`attorney.js:128`), e o `api-cloud` não o desliga (`services/api-cloud/src/pg-boss-runtime.ts:2-7`; inferido: não se sabe qual processo os criou) | o agendador só roda nos papéis `worker` e `all`; o horário cujo job anterior ainda espera é pulado, então uma fila parada segura um job por schedule, não um por hora |
| 183 daquelas 184 execuções não fizeram nada: a limpeza é idempotente (`sessao/sessao-cleanup.worker.ts:22-31`) | horários perdidos viram um só |
| seis dos 8 crons de horário fixo rodam em UTC sem dizer; um passa America/Sao_Paulo (`home-abc-summary.worker.ts:63`) e um passa `'UTC'` explícito (`:46`). O ciclo mensal das 03:00 do dia 1 roda às 00:00 de Brasília (`outbox.module.ts:1113`) | o boot exige o fuso em todo cron que fala de hora, dia ou mês |
| um horário que cai quando ninguém tem o relógio ligado se perde: o pg-boss 11 descarta o que venceu há mais de 60 s (inferido do código; na Vizzita, a API mantém o relógio ligado). O GoodJob tem o mesmo defeito registrado: "cron jobs can be missed if deploys are timed just right" (GoodJob #1484) | o mais recente perdido roda na volta |
| a granularidade de minuto foi lenta demais: 77 s para o push sair, contra um `ttl` de 30 s, e um poll de 2 s à parte (`outbox.module.ts:1345-1385`) | `every` desce a 1 s, e a fila do R19 acorda o worker na hora |
| o MG3000: "A v2 coalesce os ticks" com a policy `exclusive` (`mg3000-remocao.worker.ts:38-43`), depois de um commit para "pular varreduras de remoção sobrepostas" (`93fa7c056`) | a sobreposição é pulada por padrão, sem mexer no `unique` do tipo |
| a linha do schedule fica no banco depois que o código a tira, e foi preciso um `unschedule` à mão (`mg3000-remocao.worker.ts:39`) | a definição mora no código; a linha sem dono sai sozinha em 7 dias |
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
`SKIP LOCKED` tira a espera, e a comparação do `through` é a cerca.

**Os crates** (um spike em `~/trabalho/rwfw/r20-cron-spike/`, saída crua em `output.txt`). O `croner` 5.0.2,
com o `chrono-tz` ou com o `jiff`, foi o único entre `croner`, `cron` 0.17, `cronexpr` 2.0.0 e `cron-parser`
0.13.0 a tratar a mudança de horário de verão como o cron do Unix:

- `30 2 * * *` em America/New_York, no dia em que 02:00 pula para 03:00 (08/03/2026): o `croner` roda às
  03:00; os outros três pulam o dia;
- `30 1 * * *` em America/New_York, no dia em que 01:xx se repete (01/11/2026): o `croner` roda uma vez; os
  outros, duas;
- `0 0 * * *` em America/Sao_Paulo em 04/11/2018, quando a meia-noite pulou para 01:00: o `croner` roda à
  01:00; os outros pulam o dia;
- `*/15 * * * *` na hora repetida: oito disparos em todos, em ordem no `croner`, no `cronexpr` e no
  `cron-parser`; o `cron` 0.17 os devolve fora de ordem (zslayton/cron#156);
- `30 1,13 * * *`: com a regra padrão do `croner` (`FixedTimeRule::SingleValue`), roda duas vezes na hora
  repetida; com `FixedTimeRule::NoWildcard`, que entrou na 5.0.1, uma;
- `0 3 31 2 *` passa no parse do `croner` e só falha na busca (`TimeSearchLimitExceeded`).

O `croner` 5.0.2 aceita `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily` e `@hourly`, recusa
`@reboot` e `@midnight`, e tem `find_previous_occurrence` e `describe()` ("At 03:00.", "At 02:30, on Monday,
Tuesday, Wednesday, Thursday, and Friday."). O `chrono` e o `chrono-tz` têm avisos "unmaintained" do RustSec
(RUSTSEC-2026-0543 e RUSTSEC-2026-0555, de 14/09/2026, publicados em 17/11/2026); o repositório do
`chrono-tz` está arquivado, e ele embute a tzdata 2025b, contra a 2026f atual. Num binário mínimo, `chrono-tz`
com `croner` somou 1,98 MB; `jiff` com `tzdb-bundle-always` e `croner`, 0,71 MB. O `jiff` tem
`TimeZoneDatabase::bundled()`, e com `tzdb-bundle-always` a tzdata embutida existe em toda plataforma; sem
ela, e sem `/usr/share/zoneinfo`, o fuso America/Sao_Paulo não se acha.

**Não verificado,** e por isso vira teste em [Testes](#testes):

- quanto custa contar um ano de horários perdidos de `* * * * *` no `croner`;
- o `jiff` com a tzdata embutida no `cargo check` para `x86_64-pc-windows-gnu`;
- qual processo da Vizzita criou os 184 jobs (fora do rwfw; vai como observação, não como aviso).

## Quem usa

- **O dev do app e o agente:** declaram num `schedule.rs` do módulo o job e o horário, e o worker do mesmo
  binário dispara.
- **O R29:** um workflow que começa num horário começa por um schedule; o `run.sleep` durável continua um job
  com `delay`.
- **O R21 e o R27:** podem declarar schedules `rwfw.*` do core (a poda do cache, os uploads abandonados). Um
  schedule do core registra um job do core, e aí todo app passa a ter um registro não vazio: worker, vigia e a
  conferência da `rwfw_jobs` sobem em todo app, e o boot recusa o `main.rs` antigo. Esses itens decidem como
  ligar o schedule só quando o recurso está em uso.
- **O R30:** o painel lê a `rwfw_schedules`, com o mesmo resumo do `schedule:list`.
- **O R32:** os campos estáveis do span `schedule`.
- **Os apps:** veja os avisos em [Release](#release).

## O que muda

### 1. Declarar

```rust
// crates/modules/accounts/src/schedule.rs
use rwfw_core::schedule::{Missed, Schedule, Units as _};

use crate::jobs::{PurgeTokens, Reconcile, Report, ReverifyDue};

pub fn schedule(s: &mut Schedule) {
    s.job(Reconcile::default()).every(15.minutes());
    s.job(ReverifyDue).every(1.hours());
    s.job(PurgeTokens).cron("0 3 * * *").tz("America/Sao_Paulo");
    s.job(Report::daily()).cron("0 7 * * 1-5");                       // nome: o do tipo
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

- **`Schedule::job(job)`** recebe um valor de um tipo `#[job]`, serializado na declaração; cada disparo
  enfileira esses args (o tipo não precisa ser `Clone`). O valor é fixo: o que muda a cada disparo, o job lê
  do banco ou do `ctx.scheduled_for()`.
- **O nome** é o do tipo (`J::NAME`) por padrão. Um tipo agendado mais de uma vez pede `.name(..)` em todas as
  entradas menos uma, que fica com o nome do tipo. Assim acrescentar uma entrada nunca renomeia a que já
  existe. O nome segue a regra dos jobs (`[a-z0-9_.:-]`, 1 a 100 bytes), e `rwfw.` é do core.
- **Renomear é trocar de schedule:** a linha nova começa do zero, sem repor nada, e a velha sai em 7 dias.
  Num deploy rolante, o binário velho dispara pelo nome velho e o novo pelo nome novo, então o horário que cai
  durante a troca roda duas vezes. O guia diz isso e recomenda `unique` no tipo de um schedule que vai mudar de
  nome.
- **Quando:** `.every(duração)` ou `.cron("expressão")`, um dos dois. `.tz("Zona/IANA")` só com `cron`.
- **Políticas:** `.missed(Missed::Once | Missed::Skip | Missed::All { max })` e
  `.overlap(Overlap::Skip | Overlap::Allow)`, com `Missed::Once` e `Overlap::Skip` por padrão
  ([itens 4](#4-horários-perdidos) e [5](#5-sobreposição)).
- **O `Units`** dá `15.minutes()`, `10.seconds()` e `1.hours()` aos inteiros (`u64`), como o ROADMAP
  escreveu. `Duration::from_secs(900)` também serve.
- **Onde se declara:**
  - `Module::schedule(&self, s: &mut Schedule)`, um método novo com corpo vazio por padrão, que chama o
    `schedule.rs` do módulo. O `rwfw new module` passa a gerar esse arquivo, vazio, e a ligação no `lib.rs`;
  - `RwfwApp::schedule(|s| ..)` no `build_app`, para o que depende da config (o `reconcile_billing` do
    lettrebox só existe com a chave do Stripe) ou não tem módulo. Pode ser chamado mais de uma vez.
- **O boot confere tudo,** no `build()` e no `build_app()`, então qualquer teste que sobe o app pega o erro
  ([Mensagens](#mensagens)):
  - `every` ou `cron`, um e só um;
  - `every` em segundos inteiros, de 1 s a menos de um dia ([item 2](#2-quando-dispara));
  - o `cron` se lê, tem cinco campos (o campo de segundos é recusado: abaixo de um minuto é `every`) ou é um
    dos `@` aceitos, e tem um próximo horário (pega o `0 3 31 2 *`);
  - o fuso existe na tzdata embutida, e é exigido quando o cron fala de hora, dia ou mês;
  - `.tz(..)` com `every` é recusado: `every` conta tempo absoluto;
  - o tipo do job está registrado (um tipo escrito à mão sem `register!` é recusado);
  - o valor serializa, cabe em `jobs.max_args_bytes` e dá uma chave de até 200 bytes: os erros do enqueue que
    dependem só do valor aparecem no boot, e não a cada horário;
  - `Missed::All` exige `Overlap::Allow` e um tipo sem `unique`, debounce ou throttle (com regra, os horários
    de um valor fixo dariam um job só), e `max` vai de 1 a 1000;
  - com `database.runtime_role` na config (o isolamento por tenant do R17 em uso), o tipo agendado precisa ser
    `#[job(unscoped = "..")]` ([item 6](#6-o-job-agendado));
  - nome repetido, ou com `rwfw.` fora do core;
  - um nome em `schedule.disabled` que nenhum código declara dá `warn`.

### 2. Quando dispara

**`every(d)`** dispara nos múltiplos de `d` contados de 1970-01-01T00:00:00Z: `every(15.minutes())` às :00,
:15, :30 e :45 de toda hora UTC; `every(1.hours())` na virada de cada hora UTC; `every(7.minutes())` em
horários fixos, ainda que pouco redondos. Todas as instâncias calculam os mesmos instantes, que é o que a
marca precisa.

- **`every` vai de 1 s a menos de um dia.** `every(1.days())` rodaria às 00:00 UTC, 21:00 em São Paulo: o
  engano do fuso por outro caminho. Para todo dia e mais, o boot manda usar `cron(..).tz(..)`.
- Nos fusos com deslocamento fracionário (Índia, Nepal, Terra Nova, partes da Austrália), a hora UTC não vira
  junto com a local: `every(1.hours())` cai no :30 ou no :45 local. O guia diz.

**`cron(..)`** é o cron de cinco campos do Unix, lido pelo `croner`:

- dia do mês e dia da semana valem como OU, como no Vixie cron (`0 0 1 * 1` é "todo dia 1 e toda segunda");
- `L`, `W`, `#`, nomes de mês e de dia, e `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily` e
  `@hourly`;
- **o fuso:** `.tz(..)` na entrada; senão, `schedule.timezone` da config; senão, UTC. É exigido quando o campo
  da hora, do dia do mês, do mês ou do dia da semana não é `*`: `*/5 * * * *` e `15 * * * *` não pedem fuso;
  `0 3 * * *`, `0 */6 * * *`, `0 0 * * 1` e `@daily` pedem, e sem `.tz(..)` nem `schedule.timezone` o boot
  recusa e diz o que pôr. Um cron só de minutos sem fuso roda nos minutos UTC, que só diferem dos locais nos
  fusos fracionários; o guia diz para pôr o fuso nesse caso;
- **a mudança de horário de verão** segue o `croner` com `FixedTimeRule::NoWildcard`:
  - um cron de horário fixo (os campos de minuto e hora sem `*` e sem passo) que cai na hora que não existe
    roda no primeiro instante depois do pulo (`30 2 * * *` às 03:00), e na hora que se repete roda uma vez, na
    primeira passagem;
  - um cron de intervalo (minuto ou hora com `*` ou passo) roda em cada instante real: oito vezes em `*/15`
    na hora repetida, nenhuma na hora pulada;
  - duas ressalvas, que o guia mostra: um cron fixo restrito a um dia cujo pulo termina no dia seguinte pode
    não rodar naquele dia (croner #74, o caso de `30 23 30 * *` em America/Nuuk em 03/2024), e `0 */6 * * *`
    num fuso que pula à meia-noite (Chile, Paraguai, o Brasil até 2019) é de intervalo e perde o das 00:00,
    enquanto `0 0,6,12,18 * * *` é fixo e roda à 01:00.

  O Brasil não tem horário de verão desde 2019, mas um app com clientes de fora tem; os casos do spike viram
  testes ([Testes](#testes)).
- **A tzdata é sempre a embutida** (`TimeZoneDatabase::bundled()` do `jiff`), e não a do sistema. Assim todas
  as réplicas de um binário calculam os mesmos instantes, mesmo com a tzdata do host diferente. A versão vai
  no `info` de quando o agendador sobe. Uma regra de fuso nova chega com `cargo update -p jiff-tzdb`, no app
  ou no release do rwfw.

### 3. Um disparo por horário

A tabela `rwfw_schedules` tem uma linha por schedule. A coluna **`through`** é a marca: todo horário até ela já
foi tratado (disparado, pulado ou descartado de propósito). Cada instância calcula, com a sua definição, o
próximo horário depois da marca (`$due`) e dorme até ele.

**A rodada de um schedule,** numa transação só:

1. **A trava.** No Postgres, `SET LOCAL lock_timeout = '5s'` e `statement_timeout = '30s'`, e o `SELECT ..
   FOR UPDATE SKIP LOCKED` da linha, se ela não está pausada e ainda não passou do horário esperado
   (`through < $due`). O mesmo comando devolve o horário do banco, `COALESCE($now::timestamptz,
   statement_timestamp())` (o `$now` só vem no teste, com o relógio controlado), que é o **`now` da rodada**.
   No SQLite, o primeiro comando da transação é um `UPDATE .. RETURNING` sem efeito na mesma linha, que pega a
   trava de escrita na hora e espera o `busy_timeout`; o `now` é o `clock::now()`. Nenhuma linha: outra
   instância a tem, já a tratou ou ela está pausada, e a rodada desfaz e acaba.
2. **Os horários** da sua definição em `(início, now]`. O início é `through`, ou mais tarde depois de uma troca
   de definição ([item 9](#9-definição-que-muda-pausa-config-linhas-sem-dono-e-relógio)). Nenhum horário (a
   estimativa local do horário do banco adiantou): desfaz e dorme até `$due`.
3. A política de perdidos escolhe o que disparar ([item 4](#4-horários-perdidos)), e a de sobreposição pode
   pular tudo ([item 5](#5-sobreposição)).
4. Cada disparo passa pelo `state.jobs.enqueue_in(&tx, ..)` do R19, com o nome do schedule e o horário
   ([item 6](#6-o-job-agendado)). O `unique`, o debounce e o throttle do tipo valem como em qualquer enqueue.
5. O `UPDATE` grava `through = GREATEST(through, now da rodada)`, o `next_at`, o desfecho e os contadores,
   `WHERE name = $1 AND through = <o through lido>`. O `now` é sempre o que a trava devolveu, nunca um horário
   tirado no `UPDATE`: o horário que vence durante uma rodada lenta (uma chave do `unique` que espera outro
   commit) fica para a rodada seguinte, e não some. Zero linhas desfazem tudo (não acontece com a trava; é a
   cerca contra um erro de código).
6. Commit. O job e a marca entram juntos ou não entram. No Postgres, o aviso que acorda o worker sai no commit.

**Por que funciona:** a trava e a comparação do `through` fazem de cada horário um único dono, qualquer que
seja o número de instâncias, o relógio de cada uma ou o atraso de quem acordou tarde. Uma instância que acorda
depois da outra acha `through >= $due` e não faz nada. O spike mostrou um job por horário com oito instâncias
disputando ([Verificado](#verificado)).

**O `through` volta como foi lido:** no Postgres, o valor do banco em microssegundos, e o `now` da rodada
também vem do banco (o `$now` do teste, em nanossegundos, é arredondado por ele); no SQLite, `through`,
`$due`, o `now` e o `next_at` vão sempre como o texto do `Sql::time`, em milissegundos fixos. Os horários são
segundos inteiros, então o corte em milissegundos não cruza nenhum.

**O registro:** ao subir, o worker lê o horário do banco e faz um upsert das linhas que declara. Uma linha nova
nasce com `through = now`: o primeiro disparo é o próximo horário depois do boot, e nada de antes dele roda.
Uma linha que já existe ganha `seen_at`, os args e as políticas do binário que subiu, e a definição dele
quando ela mudou ([item 9](#9-definição-que-muda-pausa-config-linhas-sem-dono-e-relógio)).

### 4. Horários perdidos

Os horários em `(início, now]` passam de um quando ninguém tratou a linha no horário: todos os workers fora, um
deploy longo, o app desktop fechado, uma instância presa, ou só uma rodada atrasada (um `every(1.seconds())`
com o banco lento, trezentos crons das 03:00 tratados em fila).

| `.missed(..)` | O que dispara | O resto |
|---|---|---|
| `Missed::Once` (padrão) | o horário mais recente do intervalo | contado em `missed` |
| `Missed::Skip` | o mais recente, se a rodada o trata até 60 s depois do horário; nenhum, se não (`last_outcome = missed`) | contado |
| `Missed::All { max }` | os `max` mais recentes, do mais velho ao mais novo, cada um com o seu horário | contado |

- O horário que acabou de vencer também está no intervalo, então numa rodada normal o `Once` e o `Skip`
  disparam o mesmo job. A diferença aparece depois de uma ausência.
- Com `Once`, o deploy que cai às 03:00 dispara o diário assim que o worker volta, e o ciclo do dia 1 não se
  perde. O job recebe o horário em `ctx.scheduled_for()` e decide se ainda vale: um resumo das 09:00 que chega
  às 15:00 pode sair, ou não fazer nada.
- `Skip` serve ao que não vale atrasado. Com workers de pé, uma rodada mais de 60 s atrasada também perde o
  horário; o guia diz.
- `All` serve a quem precisa de um job por horário, cada um com os seus dados (o relatório de cada hora). O
  pg-boss tirou o `missed: 'all'` antes de lançá-lo porque o job não sabia de que hora era (pg-boss PR #898);
  aqui ele sabe.
- O `info` sai quando o horário perdido mais velho tem mais de 60 s ("missed 7 runs"); a rodada só um pouco
  atrasada fica no `debug`. A contagem para em 1000 ("1000+ runs"), e o horário mais recente vem do
  `find_previous_occurrence` do `croner` (ou da conta, no `every`), sem percorrer o intervalo.
- Com `Once` e `Overlap::Skip`, depois de uma queda o job de ontem pode ainda estar esperando: a rodada pula o
  de hoje, e roda só o de ontem, que pelo `ctx.scheduled_for()` sabe que está velho. O guia mostra.

### 5. Sobreposição

`last_job_id` guarda o último job **do schedule**: um job que ele criou, ou o job da chave do `unique` quando
esse job também veio dele. Antes de disparar, a rodada olha o estado desse job em `rwfw_jobs` (`WHERE id =
$last_job_id AND name = $job`):

| `.overlap(..)` | O anterior espera a vez (`available`, ou `scheduled` sem ser retry) ou roda (`running`) | O anterior falhou e espera o backoff (`scheduled` com `retry_wait`) | O anterior terminou, morreu, foi cancelado ou já foi podado |
|---|---|---|---|
| `Overlap::Skip` (padrão) | nenhum disparo; a marca avança; `skipped` + 1, `last_outcome = overlap` | a tentativa é adiantada para agora, com o `scheduled_for` novo; `last_outcome = advanced` | dispara |
| `Overlap::Allow` | dispara | dispara | dispara |

- **O schedule não para por causa de um retry.** O backoff do R19 vai de 15 s a 1 h em 10 tentativas, mais
  de 2 h até o job desistir; um schedule de 10 s que chama um provedor fora do ar ficaria esse tempo sem
  disparar, e a volta do provedor esperaria a tentativa seguinte. Com a tentativa adiantada, o ritmo do
  schedule manda: continua um job por schedule, e cada horário é uma tentativa. As tentativas contam;
  esgotadas, o job morre (com o `on_dead`), e o horário seguinte cria outro. Num diário, o backoff é mais curto
  que o intervalo, e nada muda. O guia recomenda `attempts` baixo num schedule de segundos.
- **Só um retry de falha é adiantado.** A coluna nova `rwfw_jobs.retry_wait` fica verdadeira quando uma
  tentativa falhou e o job espera o backoff, e falsa em qualquer outra volta para a espera: o snooze (o job
  pediu para esperar), o job devolvido enquanto o código bloqueante ainda roda, o resgate do reaper (o worker
  antigo pode estar vivo atrás de uma partição), o job que este binário não conhece e os args que não
  decodificam. Adiantar um desses rodaria o job duas vezes ao mesmo tempo, ou contra o pedido dele; a rodada o
  trata como um job que espera a vez.
- Com `Skip`, uma fila pausada (`jobs:pause`), um worker que não serve a fila ou um job de 2 h num schedule de
  hora em hora seguram um job, e não um por horário. É o `concurrencyPolicy: Forbid` do Kubernetes.
- **O `unique` do tipo continua valendo,** e é outra coisa: ele compara com qualquer job da chave, venha do
  agendador ou de um handler. O desfecho (`Duplicate`, `Merged`, `Throttled`, `HeldByDead`) vai para
  `last_outcome`. Um `Duplicate` só vira o `last_job_id` quando o job da chave tem `schedule` igual ao nome do
  schedule; um job enfileirado por um handler não segura a sobreposição. Um `Merged` troca, além dos args, o
  `schedule` e o `scheduled_for` do job que esperava, então ele passa a ser do schedule.
- `Replace` (cancelar o que roda e começar outro) fica de fora: pede cancelamento no meio, e nenhum app
  precisou.

### 6. O job agendado

- **`ctx.schedule()`** dá o nome do schedule e **`ctx.scheduled_for()`** o horário de que ele veio (o horário
  nominal, não o do enqueue nem o do claim); os dois são `None` num job enfileirado à mão. O `JobInfo` do
  `status_in` e o `jobs:show` mostram os dois.
- **O job agendado roda sem tenant e sem usuário,** como um enqueue fora de request: a rodada enfileira pela
  conexão de controle do worker, que nunca tem escopo.
  - No Postgres com o R17, o escopo vazio não vê nenhuma linha protegida: um job de limpeza concluiria todo
    dia sem apagar nada. Por isso, com `database.runtime_role` na config, o boot exige que o tipo agendado seja
    `#[job(unscoped = "..")]`, com o motivo. No SQLite, que não tem RLS, a mesma regra vale, porque vem da
    config.
  - O trabalho de um tenant se espalha a partir dele: o tipo `unscoped` lê os tenants e enfileira um job por
    tenant com `.scope(..)`, cada um com `unique` e `after_dead`. O guia mostra o padrão, também para o fuso
    por tenant (a régua de cobrança da Vizzita roda de hora em hora e confere, por condomínio, se o dia virou).
- **O tick separado do trabalho, que o R19 recomendava, não é mais preciso:** o agendador enfileira o trabalho
  direto, e a sobreposição faz o papel do `unique` do tick.

### 7. O esquema

Migration do core `202612120001_create_rwfw_schedules`, com a versão do SQLite e os downs:

```sql
SET LOCAL lock_timeout = '5s';   -- o ALTER pega ACCESS EXCLUSIVE na rwfw_jobs; melhor falhar que travar a fila

CREATE TABLE public.rwfw_schedules (
    name          TEXT PRIMARY KEY,
    job           TEXT NOT NULL,          -- o nome do tipo
    args          JSONB NOT NULL,         -- o valor declarado, para o schedule:run
    definition    TEXT NOT NULL,          -- "every 900s" ou "cron 0 3 * * * America/Sao_Paulo"
    defined_at    TIMESTAMPTZ NOT NULL,   -- quando essa definição foi gravada
    on_missed     TEXT NOT NULL,          -- "once", "skip" ou "all:24"
    on_overlap    TEXT NOT NULL,          -- "skip" ou "allow"
    through       TIMESTAMPTZ NOT NULL,   -- a marca: tudo até aqui foi tratado
    next_at       TIMESTAMPTZ NOT NULL,   -- o próximo horário, para mostrar
    last_at       TIMESTAMPTZ,            -- o horário do último job do schedule
    last_job_id   BIGINT,                 -- sem FK: a poda da fila apaga o job
    last_outcome  TEXT,
    last_new_at   TIMESTAMPTZ,            -- quando o schedule criou um job pela última vez
    handled_at    TIMESTAMPTZ,            -- quando uma rodada tratou a linha pela última vez
    manual_at     TIMESTAMPTZ,            -- o último schedule:run
    failed_at     TIMESTAMPTZ,            -- a última rodada que falhou, e o erro
    last_error    TEXT,
    missed        BIGINT NOT NULL DEFAULT 0,
    skipped       BIGINT NOT NULL DEFAULT 0,
    streak        INTEGER NOT NULL DEFAULT 0,  -- rodadas seguidas sem job novo
    paused_at     TIMESTAMPTZ,
    paused_reason TEXT,
    seen_at       TIMESTAMPTZ NOT NULL,   -- a última vez que um worker a declarou
    created_at    TIMESTAMPTZ NOT NULL,
    CONSTRAINT rwfw_schedules_outcome CHECK (last_outcome IN
        ('enqueued', 'duplicate', 'merged', 'throttled', 'held_by_dead', 'overlap', 'advanced',
         'missed'))
) WITH (fillfactor = 50);

ALTER TABLE public.rwfw_jobs ADD COLUMN schedule TEXT, ADD COLUMN scheduled_for TIMESTAMPTZ,
    ADD COLUMN retry_wait BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX rwfw_jobs_schedule ON public.rwfw_jobs (schedule, id) WHERE schedule IS NOT NULL;
```

- Nenhuma coluna da `rwfw_schedules` tem índice além da chave, então os updates da marca são HOT.
- Os `ADD COLUMN` (sem default, ou com um default constante) não reescrevem a `rwfw_jobs` no Postgres 11+, mas esperam o `ACCESS EXCLUSIVE`; o
  `lock_timeout` faz o `migrate` falhar em 5 s atrás de uma transação longa, em vez de parar claims e enqueues
  na fila de locks. A migration roda numa transação, e o `migrate` pode ser repetido.
- O índice parcial só cobre jobs agendados e serve ao `schedule:show`.
- **Sem RLS,** como as tabelas da fila: o agendador trata schedules de todo o app, e nenhuma linha tem tenant.
  Os grants e os default privileges do R17 alcançam a tabela nova.
- **No SQLite:** os horários são o texto do `Sql::time`, os args são texto JSON, e são três `ALTER TABLE ..
  ADD COLUMN`. O down apaga o índice `rwfw_jobs_schedule` antes dos `DROP COLUMN`, porque o SQLite não
  apaga uma coluna indexada; o 3.46 embutido tem `DROP COLUMN`.

### 8. O SQL

No Postgres. O SQLite tem a mesma estrutura no dialeto dele: listas com `IN (..)` e `VALUES` no lugar de
`ANY` e `unnest` (como o R19), sem `FOR UPDATE` e sem `public.`, os horários vindos do Rust como texto, e a
trava pelo `UPDATE .. RETURNING` do [item 3](#3-um-disparo-por-horário).

```sql
-- o registro, ao subir: primeiro o horário, depois, por schedule, o update que pula a linha travada e o
-- insert que não espera ($next calculado em Rust sobre o horário). Uma linha que uma rodada segura fica
-- para a volta seguinte do laço: o registro nunca espera uma trava.
SELECT COALESCE($now::timestamptz, statement_timestamp()) AS now;
UPDATE public.rwfw_schedules s
   SET seen_at = $at, job = $job, args = $args, on_missed = $on_missed, on_overlap = $on_overlap,
       defined_at = CASE WHEN s.definition = $definition THEN s.defined_at ELSE $at END,
       next_at    = CASE WHEN s.definition = $definition THEN s.next_at ELSE $next END,
       definition = $definition
 WHERE s.name = (SELECT name FROM public.rwfw_schedules WHERE name = $name FOR UPDATE SKIP LOCKED);
-- nenhuma linha atualizada:
INSERT INTO public.rwfw_schedules (name, job, args, definition, defined_at, on_missed, on_overlap,
                                   through, next_at, seen_at, created_at)
VALUES ($name, $job, $args, $definition, $at, $on_missed, $on_overlap, $at, $next, $at, $at)
ON CONFLICT (name) DO NOTHING;
-- nada inserido: a linha existe e está travada; o nome volta na lista do laço

-- a vista da instância, a cada volta do laço
SELECT name, definition, defined_at, through, paused_at IS NOT NULL AS paused,
       COALESCE($now::timestamptz, statement_timestamp()) AS now
  FROM public.rwfw_schedules
 WHERE name = ANY($names);

-- a rodada de um schedule, numa transação
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';
SELECT definition, defined_at, through, last_job_id, COALESCE($now::timestamptz, statement_timestamp()) AS now
  FROM public.rwfw_schedules
 WHERE name = $name AND paused_at IS NULL AND through < $due
   FOR UPDATE SKIP LOCKED;                                   -- nenhuma linha: desfaz e acaba
SELECT state, retry_wait FROM public.rwfw_jobs WHERE id = $last_job_id AND name = $job;   -- só com Overlap::Skip
-- o anterior espera a próxima tentativa: adiantada, em vez de um job novo
UPDATE public.rwfw_jobs SET state = 'available', run_at = $round_now, scheduled_for = $at
 WHERE id = $last_job_id AND state = 'scheduled' AND retry_wait;
-- os enqueue_in(&tx, ..) do R19, com schedule e scheduled_for
UPDATE public.rwfw_schedules
   SET through = GREATEST(through, $round_now), next_at = $next,
       last_at = COALESCE($last_at, last_at), last_job_id = COALESCE($last_job_id, last_job_id),
       last_outcome = $outcome, last_new_at = COALESCE($new_at, last_new_at), handled_at = $round_now,
       missed = missed + $missed, skipped = skipped + $skipped, streak = $streak,
       failed_at = NULL, last_error = NULL
 WHERE name = $name AND through = $through;

-- o schedule:run: trava a linha (esperando, até o lock_timeout) antes de enfileirar, na mesma ordem da rodada
SELECT job, args FROM public.rwfw_schedules WHERE name = $name FOR UPDATE;
-- enqueue_in(&tx, ..) pelo nome do job e os args, pelo registro do inventory
UPDATE public.rwfw_schedules SET last_job_id = $id, last_at = $round_now, manual_at = $round_now
 WHERE name = $name;
```

A rodada nunca grava `definition`: quem a troca é o registro. Uma rodada que falha volta atrás e grava
`failed_at` e `last_error` num comando à parte, em autocommit, que pula a linha se outra instância a trava (o
`SKIP LOCKED` numa subconsulta, como a poda das linhas sem dono). Os comandos `schedule:*` que escrevem rodam
numa transação com `lock_timeout = '5s'`.

### 9. Definição que muda, pausa, config, linhas sem dono e relógio

- **A definição muda** quando o deploy troca o `every`, o `cron`, o fuso da entrada ou o `schedule.timezone`
  (um cron só de minutos sem fuso grava "UTC", então o primeiro `schedule.timezone` também muda a definição
  dele). As políticas e os args não fazem parte dela. A definição canônica é a expressão com os espaços
  normalizados e os `@` expandidos, com o nome IANA do fuso; uma mudança só de forma (`00` no lugar de `0`)
  conta como mudança, sem mal, pela regra abaixo.
  - **Vale no registro:** o worker que sobe com outra definição a grava com `defined_at = now`. A rodada de
    uma instância com a mesma definição da linha começa em `max(through, defined_at - 60 s)`: um horário
    passado da definição nova não é reposto, mas o que venceu no último minuto roda, e depois da primeira
    rodada o `Once` volta ao normal.
  - **Uma instância com outra definição** (o binário velho num deploy rolante, ou um worker de outro commit
    que fica de pé) começa em `max(through, now - 60 s)`: só dispara o que acabou de vencer, e nunca desfaz a
    troca. Num deploy rolante, o velho e o novo disparam cada um os seus horários, sem repetir. Só um horário
    de um binário que caia dentro do atraso de uma rodada do outro (normalmente ~100 ms) pode se perder,
    porque a marca dessa rodada passa por cima dele.
  - O `info` diz "schedule `x` changed: cron 0 3 * * * America/Sao_Paulo → cron 0 4 * * *
    America/Sao_Paulo". O pg-boss 12.40 e o Oban Pro fazem o mesmo: mudar a expressão não repõe o passado.
- **Pausa:** `rwfw schedule pause <nome> [--reason ..]` grava `paused_at`, e as rodadas e o laço pulam a linha.
  O `resume` limpa a pausa, põe `through = GREATEST(through, now)` e recalcula o `next_at` pela definição da
  linha, então o período pausado não é reposto. A pausa é operacional (um incidente, uma investigação) e mora
  no banco: some com o banco, com um `forget` ou com a limpeza das linhas sem dono.
- **Desligado por config:** `schedule.disabled: [nomes]` na config de um ambiente faz os processos dali
  registrarem a linha mas nunca a tratarem; o `list` mostra "disabled by config here", e o alarme a ignora. É
  o jeito durável de não rodar em homologação o que só vale em produção: um banco de homologação recriado não
  dispara nada antes de alguém pausar.
- **Schedule removido do código:** a linha fica, e o `schedule:list` a mostra como "not seen by a worker
  since ..". A manutenção de um worker apaga as linhas que ele não declara e que nenhum worker viu há 7 dias.
  O `seen_at` sobe no registro e uma vez por hora no laço. Um app desktop fechado por um mês não perde a
  linha: quem apaga é um worker que não a declara. `rwfw schedule forget <nome>` apaga antes, e recusa uma
  linha vista por um worker nas últimas 2 h.
- **Linha que some com o worker de pé** (um `forget`, um `DELETE` à mão, a limpeza feita por outro binário): o
  laço refaz o registro da que falta na vista, com um `info`, e ela recomeça do zero.
- **O relógio que volta:** a marca nunca anda para trás (`GREATEST`). Um `through` mais de `max(período, 5
  min)` à frente do `now` (o relógio do PC corrigido no desktop, um failover para um banco com o relógio
  atrasado) dá `warn` "the clock went back" e volta para o `now`, porque os horários entre os dois ainda não
  aconteceram. Abaixo disso, a instância espera o relógio alcançar a marca, o que não repete nada.

### 10. O agendador no worker

- **Papéis:** roda dentro do `Worker::start` quando o papel não é `web`, então nos papéis `worker` e `all`, no
  `process::serve`, no `attach_app` do desktop e num `main` próprio que suba o worker. **Nunca no papel
  `web`**, mesmo num `main` próprio que chame o `Worker::start`: é a lição dos 184. `schedule.enabled: false`
  o desliga num processo que roda jobs (um worker só de uma fila pesada, por exemplo). Sem schedule declarado,
  nada sobe.
- **Os schedules conferidos** ficam no `Jobs` (um `OnceLock` preenchido no `build`, depois dos módulos), de
  onde o worker, a manutenção, o vigia e o `app.schedule()` os leem.
- **O laço:**
  1. lê a vista das suas linhas e o horário do banco, e guarda a diferença para o relógio local (a do banco
     manda). Uma linha declarada que falta na vista é registrada de novo. Linhas pausadas e as de
     `schedule.disabled` ficam fora da conta;
  2. o `$due` de cada linha é o primeiro horário da sua definição depois do início do
     [item 9](#9-definição-que-muda-pausa-config-linhas-sem-dono-e-relógio): `max(through, defined_at - 60 s)`
     com a mesma definição, `max(through, now - 60 s)` com outra;
  3. trata os schedules com `$due <= now`, um por transação, pela conexão de controle do worker;
  4. uma rodada que não achou a linha (outra instância está no meio dela) olha de novo em `min(período, 1 s)`;
     o resto dorme até o próximo `$due` mais 50 ms, e no máximo 60 s, para ver pausas, linhas novas e o
     progresso das outras instâncias;
  5. uma vez por hora, sobe o `seen_at` das suas linhas;
  6. acorda antes no desligamento, e para no passo 1 dele (sem novas rodadas; a que está no meio termina,
     limitada pelo `statement_timeout`).
- **Erros:** uma rodada que falha volta atrás, grava `failed_at` e `last_error`, e a próxima tentativa daquele
  schedule espera 1, 2, 4… até 60 s, para um erro fixo não virar um laço quente. O `warn` sai na primeira falha
  de uma sequência e a cada 5 min; o `info` sai quando ela acaba. O estouro do `lock_timeout` ou do
  `statement_timeout` é uma falha como outra. A queda do banco para o worker inteiro, como no R19. No SQLite, a
  conexão única ocupada por uma transação longa do app pula a volta sem `warn`, como o heartbeat do R19.
- **Os erros do enqueue:** os que dependem só do valor (args grandes, chave longa, tipo sem registro) são
  conferidos no boot e não chegam à rodada. O freio de backlog do R19:
  - com `Overlap::Skip`, não vale para o agendador, como não vale para o `rwfw.dead_hook`: ele põe no máximo um
    job por schedule na fila, que não é o laço que o freio existe para parar;
  - com `Overlap::Allow`, a recusa desfaz a rodada e entra na espera dos erros; quando o freio solta, o `Once`
    dispara o horário mais recente.
- **Precisão:** o job entra em `available` em geral até ~100 ms depois do horário, e o aviso na transação
  acorda o worker na hora (R19). Um schedule de 1 s em três réplicas custa três leituras e três tentativas de
  trava por segundo, das quais uma escreve. No SQLite, cada rodada é uma escrita curta na conexão única do app,
  então um `every(1.seconds())` no desktop custa uma escrita por segundo; o guia diz.
- **Conexões:** o agendador usa o pool de controle do worker, que passa de 2 para 3 conexões no Postgres
  quando o app declara schedules, para uma rodada não atrasar o claim das filas. A conta de conexões do guia
  da fila muda nesse ponto. No SQLite, o controle é a conexão do app.
- **Nos testes,** o `Worker::start` ganha uma variante interna com a opção de subir o agendador. O
  `start_worker()` do `app.jobs()` não o sobe ([item 14](#14-os-testes-do-app-appschedule)); o core tem um
  `start_worker_with_scheduler()` escondido (`#[doc(hidden)]`, feature `testing`) para o teste do laço de
  verdade.

### 11. Observabilidade, alarmes e health

**Logs com alvo `rwfw::schedule`,** todo evento de um schedule com o campo `schedule.name`, e os da rodada com
`schedule.at` e os campos estáveis para o R32: `schedule.outcome`, `schedule.late_ms` (do horário ao enqueue) e
`schedule.missed`.

| Nível | Eventos |
|---|---|
| `debug` | disparo (`enqueued`, `duplicate`, `merged`, `throttled`), sobreposição depois da primeira de uma sequência, rodada só um pouco atrasada |
| `info` | agendador subiu (quantos schedules e a versão da tzdata), horários perdidos, a primeira sobreposição de uma sequência e o fim dela, a primeira recusa por `held_by_dead` de uma sequência, definição que mudou, linha registrada de novo, pausa, retomada, disparo manual, linha esquecida, fim de uma sequência de falhas |
| `warn` | rodada que falhou (a primeira de uma sequência e a cada 5 min), o freio de backlog com `Overlap::Allow` (idem), o relógio que voltou, um nome de `schedule.disabled` que ninguém declara, o alarme de schedule parado |
| `error` | o alarme de schedule atrasado |

**Os alarmes** ficam no vigia do R19, que roda em todo processo com jobs, de qualquer papel, fora da config de
teste. A cada volta, para os schedules que o binário declara, que não estão pausados nem desligados por config:

- **Atrasado (`error`):** o horário esperado, calculado pela definição do próprio binário sobre a marca (com a
  regra do [item 9](#9-definição-que-muda-pausa-config-linhas-sem-dono-e-relógio)), venceu há mais de 5 min.
  Um schedule declarado sem linha conta a partir de quando o processo acordou. A mensagem usa `handled_at` e
  `failed_at` para dizer o caso: ninguém roda o agendador (só papel `web`, `schedule.enabled: false`), as
  rodadas falham (com o erro), ou ninguém trata a linha há tanto tempo. O `next_at` gravado só serve para
  mostrar: ele é de quem tratou a linha por último, e mentiria depois de uma troca de definição ou de um
  `resume`.
- **Parado (`warn`):** o schedule não cria um job há mais de `max(3 intervalos, 1 h)` (o intervalo é a
  distância entre dois horários da definição), contando de `last_new_at` ou do `created_at`. Pega o que o
  alarme de atraso não vê, porque a marca avança: a sobreposição presa num job que não anda, um `HeldByDead`
  ou um `Duplicate` em toda rodada, e a tentativa adiantada de um job que não para de falhar. A mensagem diz
  o último desfecho e o job que segura.
- Os dois repetem a cada 5 min e só valem com o processo acordado há 5 min. O vigia guarda quando acordou e a
  hora da última volta no relógio do app: um salto de mais de 2 min entre duas voltas (o desktop que volta da
  suspensão) conta como acordar de novo, e o `travel` do teste os move. Eles pegam o caso do Solid Queue #763,
  em que os recorrentes pararam sem aviso.

**O `/health`** ganha `"scheduler": "running" | "failing" | "off"` dentro de `"jobs"`, sem consulta ao banco
(`failing` quando a última rodada de algum schedule falhou neste processo).

### 12. Comandos `schedule:*`

Rodam dentro do binário do app, como os `jobs:*` (`rwfw schedule ..` repassa a `<app> __rwfw schedule:..`).
O `__rwfw` não monta o app, então não vê o `RwfwApp::schedule` do `build_app`: os comandos trabalham sobre as
linhas, que guardam o job, os args, a definição e as políticas que o último worker registrou.

| Comando | O que faz |
|---|---|
| `rwfw schedule list` | por linha: o nome, o job, quando ("every 15m", ou a expressão e o fuso com o `describe()` do `croner`: "0 3 * * * America/Sao_Paulo (At 03:00)"), o próximo horário no fuso e em UTC, o último (horário, desfecho, job e estado dele), as políticas, `missed`, `skipped`, a pausa, a última falha, e há quanto tempo um worker a viu |
| `rwfw schedule show <nome>` | a linha inteira, os próximos 10 horários no fuso e em UTC (para conferir a mudança de horário de verão) e os últimos 5 jobs do schedule |
| `rwfw schedule run <nome>` | enfileira agora, com `scheduled_for` = agora; grava `last_job_id` e `manual_at`, sem mexer na marca nem no `last_outcome`; ignora a sobreposição, mas não o `unique` do tipo; vale num schedule pausado. Depois de uma queda, um `run` e o `Once` da volta rodam os dois; o guia diz |
| `rwfw schedule pause <nome> [--reason ..]`, `rwfw schedule resume <nome>` | o [item 9](#9-definição-que-muda-pausa-config-linhas-sem-dono-e-relógio) |
| `rwfw schedule forget <nome>` | apaga a linha de um schedule que nenhum worker viu nas últimas 2 h |

### 13. Configuração

```yaml
schedule:
  timezone: America/Sao_Paulo   # o fuso dos crons sem .tz(..); sem padrão
  enabled: true                 # false: o worker deste processo não roda o agendador
  disabled: []                  # nomes que este ambiente registra mas não dispara
```

A seção inteira é opcional, e uma que não se lê é erro, como a `jobs`. `disabled` aceita uma lista ou uma
string separada por vírgulas, para o `RWFW__SCHEDULE__DISABLED`. O `rwfw new` não põe o fuso: o primeiro cron
com hora pede a escolha, e a mensagem diz onde.

### 14. Os testes do app: `app.schedule()`

```rust
#[rwfw_macros::test]
async fn reconcile_runs_every_fifteen_minutes(app: TestApp) {
    app.freeze();
    let schedule = app.schedule();
    schedule.run_due().await.assert_nothing_fired();   // registra: conta a partir de agora
    schedule.travel_to_next("accounts.reconcile").await;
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
  mesmo código do laço, depois de registrar as linhas (sempre: o registro não muda nada numa linha que já
  existe). Uma linha nova começa no horário do relógio, e um `travel` depois faz os horários vencerem. Devolve
  o `Fired`: `assert_fired(nome)`, `assert_not_fired(nome)`, `assert_skipped(nome)` (sobreposição),
  `assert_advanced(nome)` (o retry adiantado), `assert_failed(nome)` (a rodada que voltou atrás, com o erro),
  `assert_nothing_fired()`, `missed(nome)`, `times(nome)`, `outcome(nome)` e os ids dos jobs.
- **`travel_to_next(nome)`** leva o relógio exatamente ao próximo horário do schedule depois da marca: o
  `Skip` de 60 s e os de 1 s ficam determinísticos.
- **`fire(nome)`** é o `schedule run`; **`upcoming(nome, n)`** dá os próximos `n` horários da definição depois
  do relógio, sem olhar a marca nem a pausa, e sem tocar no banco.
- **O relógio do teste corre** até o `freeze()`: com schedules abaixo de um minuto, o guia manda congelar,
  senão o tempo entre o registro e a rodada pode somar um horário perdido. Um `travel_back` para antes da marca
  faz a instância esperar o relógio alcançá-la.
- **O agendador nunca roda sozinho num teste:** o `start_worker()` não o sobe, porque o relógio do teste não
  move os timers do tokio. O teste anda o relógio e chama `run_due()`.
- Os alarmes vêm pelo `app.jobs().watch_once()`; um teste do alarme segura um único `TestJobs`, porque o vigia
  guarda quando acordou.
- O guia recomenda também testar o job direto (`app.jobs().perform(..)`), sem o agendador.

### 15. Dependências

- **`croner = { version = "~5.0.2", default-features = false, features = ["std", "jiff"] }`:** o parse com
  `Seconds::Disallowed`, `FixedTimeRule::NoWildcard` (que entrou na 5.0.1) e dia do mês OU dia da semana; o
  `describe()` do `schedule:list`. Fixado em `~5.0.2`, porque o `croner` teve dois majors em três meses e a
  5.0.2 mudou o parse; os casos do spike viram testes de regressão.
- **`jiff = { version = "1.1", features = ["tzdb-bundle-always"] }`:** o fuso e a busca dos horários, sempre
  pela tzdata embutida (`TimeZoneDatabase::bundled()`), que existe em toda plataforma (a imagem distroless, o
  Windows do desktop). O passo de release do `DISTRIBUTION.md` ganha `cargo update -p jiff-tzdb`.
- **A fronteira:** o agendador calcula em `jiff` e entrega `chrono::DateTime<Utc>` à fila, ao `ctx` e ao SQL.
  O resto do rwfw fica no `chrono`, porque o sea-orm e o sqlx ainda não têm `jiff`; tirar o `chrono` é outra
  decisão.
- O binário cresce ~0,7 MB.

### 16. O guia e o resto da documentação

- **`docs/SCHEDULE.md`, servido por `rwfw docs schedule`, em inglês:** declarar no `schedule.rs` e no
  `RwfwApp::schedule`, o nome e o que um renome faz; `every` contra `cron`; o fuso e o horário de verão com os
  exemplos do spike e as duas ressalvas; a marca e o que acontece com várias réplicas; perdidos e sobreposição
  com as tabelas; o job agendado (`ctx`, sem tenant, o `unscoped` com o R17, o fan-out por tenant e o fuso por
  tenant); mudar a definição, pausar, desligar por config e remover; os comandos; os alarmes; os testes; o que
  não fazer (um laço em `tokio::spawn` no `build_router`, que roda em toda réplica, no papel `web` e em todo
  teste).
- **`docs/JOBS.md`:** a seção "Periodic work, until the scheduler" vira um apontamento para o `SCHEDULE.md`,
  e o job que se reagenda fica só para intervalos que mudam com os dados (o próximo envio de um relatório que o
  usuário configurou). A conta de conexões ganha a terceira de controle.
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
- "schedule `accounts.reconcile`: every must be whole seconds, from 1s to under a day; for daily and longer,
  use cron(..).tz(..)";
- "schedule `accounts.reconcile`: tz goes with cron; every counts absolute time";
- "schedule `accounts.reconcile` gives neither every nor cron" e "gives both every and cron";
- "schedule `accounts.reconcile`: time zone `America/Sao_Pualo` is not in the tz database";
- "schedule `accounts.report_monthly` and `accounts.report` both lack a .name(..) for accounts::Report: name
  all but one";
- "schedule `accounts.report` is declared twice";
- "schedule name `rwfw.cleanup` is reserved for rwfw";
- "schedule `accounts.reconcile`: job `accounts::Reconcile` is not registered: use #[job] or register!";
- "schedule `accounts.reconcile`: its job args are 80 KB; the limit is 64 KB (jobs.max_args_bytes)";
- "schedule `accounts.hourly_report`: missed All needs overlap Allow, or the runs would skip each other";
- "schedule `accounts.hourly_report`: missed All needs a job without unique, debounce or throttle: with a
  fixed value, every run would hit the same key";
- "schedule `accounts.purge_tokens`: database.runtime_role is set, so the tenant tables have row-level
  security, and a scheduled job runs without a tenant: declare the job #[job(unscoped = \"..\")] and fan out
  to the tenants";
- "config `schedule` is invalid: <erro>";
- `warn`: "schedule.disabled lists `acounts.reconcile`, which no code declares";
- "the rwfw_schedules table is missing: run the app's `migrate` command" (também quando faltam as colunas
  novas da `rwfw_jobs`).

Nos comandos:

- "no schedule `acounts.reconcile`; `rwfw schedule list` shows them";
- "schedule `legacy.cleanup` was seen by a worker 12 min ago; it comes back at the next worker round: remove it
  from the code first".

No log (alvo `rwfw::schedule`):

- `info`: "scheduler started: 5 schedules, tzdata 2026f";
- `info`: "schedule `accounts.purge_tokens` missed 7 runs (04/12 03:00 to 10/12 03:00 America/Sao_Paulo);
  running the one for 11/12 03:00";
- `info`: "schedule `accounts.reconcile` skipped 14:30: job #1832 is still running; the next run waits for it";
- `info`: "schedule `accounts.reconcile` runs again: job #1832 finished; 3 runs were skipped";
- `info`: "schedule `accounts.reconcile`: job #1832 failed and waited for attempt 3; running it now for
  14:30" (a primeira de uma sequência; as seguintes no `debug`);
- `info`: "schedule `accounts.purge_tokens` changed: cron 0 3 * * * America/Sao_Paulo → cron 0 4 * * *
  America/Sao_Paulo";
- `info`: "schedule `accounts.reconcile`: job is held by dead job #1790 until 15:30 (after_dead)";
- `info`: "schedule `accounts.reconcile` was missing from rwfw_schedules; registered again from now";
- `warn`: "schedule `accounts.reconcile` round failed: <erro>; trying again in 4s";
- `warn`: "schedule `accounts.reconcile` could not enqueue for 14:30: <erro do freio>; trying again in 4s";
- `warn`: "schedule `accounts.reconcile`: the clock went back 3h (rwfw_schedules is ahead of now); starting
  again from now";
- `warn`: "schedule `accounts.reconcile` has not enqueued a job for 1h 12m: the last 5 runs were skipped, job
  #1832 has been running since 13:58";
- `error`: "schedule `accounts.purge_tokens` is late: its run for 03:00 has not happened for 12 min; no process
  runs the scheduler (a worker or all role with schedule.enabled)", e as variantes "its rounds fail: <erro>" e
  "no round has handled it since 02:51".

## Onde o código mora

- `crates/rwfw-core/src/schedule/`:
  - `mod.rs`: `Schedule`, `Entry`, `Missed`, `Overlap`, `Units`, as conferências do boot e a definição
    canônica;
  - `when.rs`: `every` e `cron` sobre o `croner` e o `jiff` (`TimeZoneDatabase::bundled()`), os horários num
    intervalo, o mais recente, a contagem com teto e o intervalo entre dois horários;
  - `scheduler.rs`: o laço, o registro, a rodada, a espera dos erros e o relógio que volta;
  - `admin.rs`: os `schedule:*`;
  - `driver/{mod,postgres,sqlite}.rs`, com um `dispatch!` próprio (o do R19 está preso a `jobs::driver`).
- `crates/rwfw-core/src/jobs/`:
  - `schedule` e `scheduled_for` no `Enqueue` (interno) e em todo insert: `insert`, `insert_many`,
    `debounce`, `throttle_merge` e `throttle_drop` do Postgres, `insert_sql` do SQLite; o `Merged` troca os
    dois;
  - no claim (`claim`, `claim_one`), no `Claimed`, no `ContextParts`, no `JobContext`, no `JobInfo`
    (`INFO_COLUMNS`) e no `jobs:show` (`SHOW_COLUMNS`);
  - o freio que o agendador pula com `Overlap::Skip`;
  - o agendador no `Worker::start` (com a variante interna e o pool de controle de 3); o
    `start_worker_with_scheduler()` escondido;
  - os alarmes e o "acordado desde" no `watch.rs`; a limpeza das linhas sem dono no `maintenance.rs`;
  - os schedules conferidos no `Jobs`;
  - o `is_missing_table` conhecendo a `rwfw_schedules` e as colunas novas.
- `crates/rwfw-core/src/module.rs`: `Module::schedule`. `app.rs`: `RwfwApp::schedule`, a coleta e a
  conferência no `build`, o `/health`.
- `crates/rwfw-core/src/command.rs`: o ramo dos `schedule:*`, ao lado dos `jobs:*`.
- `crates/rwfw-core/src/config.rs`: `ScheduleConfig`.
- `crates/rwfw-core/src/migrations/202612120001_create_rwfw_schedules{,.sqlite,.down,.down.sqlite}.sql` e o
  `core_migrations()`.
- `crates/rwfw-core/src/testing/`: `TestSchedule` e `Fired`.
- `crates/rwfw-cli`: `rwfw schedule` repassa ao app; o `new module` gera o `schedule.rs`; a skill
  `rwfw-schedule` (o tópico `schedule` do `rwfw docs` sai do arquivo novo).
- `crates/rwfw-app` (dogfood): um schedule `app.prune_sessions`, `every(1.hours())`, no `RwfwApp::schedule` do
  `build_app`, que apaga as `auth_sessions` e os `auth_oauth_login_states` vencidos: o logout apaga a sessão e
  o login apaga o estado que usou, mas os que vencem sem uso ficam. É o exemplo do guia.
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
- **Schedule guardado no banco como fonte (pg-boss).** A linha sobrevive ao código (o `unschedule` à mão da
  Vizzita), e dois binários disputam a definição. Aqui o banco guarda uma cópia, que o registro reescreve, e só
  os comandos a leem.
- **Os comandos montando o app para ver o `RwfwApp::schedule`.** Pediria mudar a assinatura do
  `command::run`, o que quebra os `main.rs` antigos, e o CLI e os workers podem ser de versões diferentes. A
  cópia na linha é o que os workers de fato usam.
- **A definição nova valendo na primeira rodada, e não no registro.** Um mensal cuja definição mudou ficaria
  sem o `Once` até a primeira rodada da definição nova, e um deploy no dia 1 perderia o ciclo.
- **`#[job(cron = "..")]` no próprio tipo.** Um tipo agendado com dois valores diferentes não cabe, e o horário
  às vezes depende da config. O `schedule.rs` deixa o que roda e quando juntos e à vista, como o ROADMAP
  previu.
- **Repor um job por horário perdido, por padrão.** É o que encheu a fila da Vizzita de limpezas inúteis; o
  pg-boss tirou o `all` antes de lançar. Fica como `Missed::All`, explícito e com teto.
- **Não repor nada, por padrão (como o ROADMAP dizia).** Um deploy de 40 s às 03:00 perde o diário do dia
  (GoodJob #1484). Fica como `Missed::Skip`.
- **UTC por padrão (Laravel, pg-boss, graphile-worker).** É o engano dos crons da Vizzita. A Laravel avisa que
  um cron com fuso "may run twice or even not run at all" na mudança de horário; o `croner` trata isso.
- **`every` de um dia ou mais.** Cai à meia-noite UTC, o mesmo engano; o `cron` com fuso diz a hora.
- **A pausa no banco como o jeito de desligar por ambiente.** Some com o banco, com um `forget` ou com a limpeza
  de 7 dias, e o schedule de produção dispara em homologação antes de alguém pausar de novo. Fica a pausa para
  incidentes e o `schedule.disabled` para ambientes.
- **O vigia registrando as linhas.** Escreveria do papel `web`, e de binários de versões diferentes; o alarme
  conta o schedule sem linha a partir de quando o processo acordou.
- **A tzdata do sistema.** Duas réplicas com tzdata diferente calculariam instantes diferentes para o mesmo
  texto, e um diário rodaria duas vezes; a embutida é a mesma em todas as réplicas de um binário.
- **`tokio-cron-scheduler` ou `apalis-cron`.** Rodam no processo, sem disparo único entre réplicas; o primeiro
  usa o `croner` 3 (antes das correções de horário de verão) com o `chrono-tz`, e o segundo o `cron` 0.17 ou o
  `jiff-cron`, um fork dele.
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
- **Concorrência por tenant** ("no máximo 2 rodando por tenant"): sem dono desde o "Fora do R19". **Chains e
  batches:** R28. **Painel:** R30, sobre a `rwfw_schedules`. **Métricas:** R32.
- **Schedules do core ligados em todo app:** o R21 e o R27 decidem ([Quem usa](#quem-usa)).
- **Notificar a Vizzita sobre o relógio do pg-boss no `api-cloud`:** não é aviso do rwfw. Vai como observação
  para o dono decidir.

## Release

0.1.0-alpha.21. **Nada quebra no código do app, mas a migration vem antes do binário novo:**

- a migration nova cria a `rwfw_schedules` e três colunas na `rwfw_jobs` no próximo `migrate`. Todo enqueue
  desta versão grava `schedule` e `scheduled_for`: até o `migrate`, todo enqueue falha (500 no request que
  enfileira) e o worker não sobe. O entrypoint do `rwfw new` migra no boot; quem roda com
  `RWFW_RUN_MIGRATIONS=0` ou migra num passo separado migra antes. (Corrigido em 13/12/2026, depois do
  release: a primeira versão deste texto dizia só "nada quebra".);
- `Module::schedule` tem corpo padrão; `RwfwApp::schedule`, `ctx.schedule()`, `ctx.scheduled_for()` e os
  campos novos do `JobInfo` são adições (os campos do `JobInfo` são `pub(crate)`, com getters);
- sem schedule declarado, nada sobe, e o `/health` só ganha um campo;
- o binário cresce ~0,7 MB (o `jiff` com a tzdata).

**No UPGRADING:**

1. rodar `migrate`;
2. trocar os laços em `tokio::spawn`, o job que se reagenda no `on_worker` e o `throttle_drop` de chave fixa
   por um `schedule.rs`. O app precisa do `main.rs` do R19, e um worker de pé;
3. pôr `schedule.timezone` na config se algum cron fala de hora, dia ou mês, e `schedule.disabled` na config
   dos ambientes que não devem disparar algum schedule;
4. com `database.runtime_role`, declarar os tipos agendados como `unscoped`;
5. conferir com `rwfw schedule list`, num ambiente com o banco.

**Avisos aos apps** (pela caixa do ai-memory, depois do item pronto na branch):

- **lettrebox** (app na alpha.3; os passos do R19 antes):
  - o `enqueue_periodic_jobs` sai do tick de 5 s e vira o `schedule.rs` do módulo `accounts`: `reconcile` a
    cada 15 min (a sobreposição pulada substitui a janela de 15 min e fecha a volta em 5 s depois de esgotar
    as tentativas); um `reverify_due` de hora em hora que enfileira um `reverify_domain` por domínio vencido,
    com `unique` pelo domínio e `after_dead`; o `reconcile_billing` a cada 15 min no `RwfwApp::schedule` do
    `build_app`, só com a chave do Stripe;
  - a reposição de 72 h dos eventos do Stripe continua no job; o `Missed::Once` cobre o deploy;
  - o tick de 5 s some do processo web.
- **api-broker:**
  - os quatro laços saem do `build_router` e do `router()`: o `Recuperador` em `every(30.seconds())`, a
    limpeza de veículos em `every(1.hours())`, a retenção de auditoria em `cron("0 4 * * *")` com o fuso (sem
    o reinício a cada deploy) e os pagamentos em `every(10.seconds())`;
  - a sobreposição pulada faz o papel das travas de processo: um passo de pagamentos lento não empilha ticks;
  - separar os seis passos de pagamentos em schedules próprios isola as chamadas lentas de um passo das dos
    outros;
  - com mais de uma réplica, cada horário roda uma vez;
  - o timer `vizzita-pagamentos-financeiro.timer` do host é Python e fica.
- **neodrive:** a limpeza do `pair_request` vencido pode entrar agora, como um `every(15.minutes())`.
- **Coffrebox:** a limpeza dos códigos de cadastro sai do request para um schedule de hora em hora; sessões e
  tokens vencidos e a retenção do `audit_events` ganham um cron diário com fuso.
- **portal do clia** (sem caixa; recebe pela main): a expiração do WIRED vira um `every(1.minutes())` que grava
  `expired`; a presença que fica `online` depois de um crash e os convites vencidos podem ir junto.

## Testes

**Core, sem banco:**

- `every`: os múltiplos de 1970, o horário seguinte e o mais recente, 1 s, `7.minutes()`, o teto de menos de
  um dia;
- `cron` com o `croner` e o `jiff`: os casos do spike como regressão (`30 2 * * *` e `30 1 * * *` em
  America/New_York em 08/03 e 01/11/2026, `0 0 * * *` em America/Sao_Paulo em 04/11/2018, `30 23 * * *` em
  16/02/2019, `*/15` nas duas mudanças, `30 1,13 * * *` com `NoWildcard`, OU entre dia do mês e dia da
  semana), as duas ressalvas (`30 23 30 * *` em America/Nuuk em 03/2024, `0 */6 * * *` contra
  `0 0,6,12,18 * * *` em America/Santiago), e a retomada dentro da hora repetida que não repete o fixo;
- a contagem com teto de 1000 num ano de `* * * * *`, e quanto tempo ela leva;
- as conferências do boot, uma por mensagem, a regra do nome (uma entrada por tipo sem `.name`) e a do fuso,
  campo por campo;
- a definição canônica (o fuso resolvido entra; as políticas e os args não; `@daily` e `0 0 * * *` dão o mesmo
  texto);
- `ScheduleConfig`: o padrão, a seção nula, a que não se lê, `disabled` como lista e como string;
- a tzdata embutida: o fuso de São Paulo com `TZDIR` apontando para um diretório vazio;
- `cargo check -p rwfw-core --target x86_64-pc-windows-gnu`.

**Core, nos dois bancos:**

- a migration e o down (a tabela, as colunas, o índice; um `migrate` depois do rollback os cria de novo), e as
  contagens do `tests/migration.rs`;
- o registro: linha nova com `through = agora`; linha velha só com `seen_at`, args e políticas; definição nova
  com `defined_at`; a linha que some é registrada de novo pelo laço;
- a rodada: um job por horário, com `schedule` e `scheduled_for`; nada antes do horário; `through` igual ao
  `now` da trava, e `next_at`;
- **uma rodada lenta não perde horário:** com uma transação de 3 s no meio, os horários que vencem depois do
  `now` dela saem na rodada seguinte;
- **um disparo por horário com instâncias concorrentes:** oito tarefas no Postgres e quatro no SQLite, cada uma
  com o seu pool, rodando a rodada do mesmo horário; um job por horário em 200 horários;
- perdidos: `Once`, `Skip` (dentro e fora dos 60 s) e `All { max }` depois de um `travel`, com a contagem e o
  nível do log;
- sobreposição: `Skip` com o anterior em `scheduled`, `available`, `running`, concluído, morto, cancelado e
  podado; o anterior esperando retry é adiantado (um job só, `scheduled_for` novo, as tentativas contam, e
  depois da última o horário seguinte cria outro); `Allow`; o `streak` e os dois `info`; um `Duplicate` com um job de handler não
  vira `last_job_id`; um `Merged` passa o job ao schedule;
- o freio de backlog: com `Overlap::Skip` o agendador passa; com `Allow` a rodada volta atrás e o `Once`
  dispara quando o freio solta;
- a definição que muda: o passado não é reposto, o horário do último minuto roda, o mensal com a definição
  trocada no dia 15 dispara no dia 1 seguinte depois de um deploy às 06:00, e dois binários alternando
  disparam cada um os seus horários sem repetir e sem desfazer a troca;
- pausa e retomada sem reposição e com `next_at` recalculado; `schedule.disabled`; `forget`; a limpeza das
  linhas sem dono depois de 7 dias, que poupa as declaradas;
- o relógio que volta: `through` à frente por mais de `max(período, 5 min)` volta ao `now` com o `warn`; por
  menos, a instância espera;
- a rodada que falha volta atrás (o job e a marca), grava `failed_at`, e a espera cresce;
- os alarmes, pelo `watch_once`: o atraso depois de 5 min (com linha e sem linha), nenhum antes de 5 min
  acordado, nenhum numa linha pausada ou desligada, nenhum depois de uma troca de definição ou de um `resume`;
  o parado com a sobreposição presa;
- `ctx.schedule()`, `ctx.scheduled_for()` e o `JobInfo`;
- os comandos `schedule:*`, com a saída, a partir das linhas (um schedule do `RwfwApp::schedule` aparece);
- o `app.schedule()`: `run_due`, `travel_to_next`, `fire`, `upcoming` e os asserts do `Fired`;
- a regra do `unscoped` com `database.runtime_role`.

**Só no Postgres:**

- o laço de verdade, com o relógio do sistema: um `every(1.seconds())` e três instâncias com o
  `start_worker_with_scheduler()` (uma no app, duas no `another_instance`) por ~3,5 s; um job por segundo, sem
  duplicata;
- o `$now` do relógio de teste chega a todo comando do agendador;
- a `rwfw_schedules` pode ter updates HOT: só a chave tem índice, e o `fillfactor = 50` está na tabela (pela
  estrutura, no catálogo, porque o `pg_stat_user_tables` chega atrasado e deixaria o teste instável);
- o `lock_timeout` da rodada: com a linha travada por outra transação por 10 s, o `schedule:run` falha em 5 s
  com a mensagem, e a rodada não espera (pula a linha).

**Processo (`crates/rwfw-app/tests/process.rs`, unix):**

- o binário no papel `all` registra o `app.prune_sessions` (a linha aparece), e no papel `web` não roda o
  agendador (`/health` com `"scheduler": "off"`);
- `__rwfw schedule:list` mostra o schedule, que vem do `build_app`.

**O resto:** o `scripts/smoke-template.sh`, com o `schedule.rs` vazio que o `new module` gera.

## Pronto quando

- `Schedule` com `job`, `every`, `cron`, `tz`, `name`, `missed` e `overlap`, o `Units`, o `Module::schedule`
  e o `RwfwApp::schedule` existem, e o boot confere tudo.
- O agendador roda no worker (papéis `worker` e `all`, desktop, `process::serve`; nunca `web`), dispara um job
  por horário com várias instâncias, trata perdidos, sobreposição, definição que muda, pausa, config, linhas
  sem dono e o relógio que volta, e para no desligamento.
- `ctx.schedule()`, `ctx.scheduled_for()`, os dois alarmes, o `/health`, os comandos `schedule:*` e o
  `app.schedule()` existem nos dois bancos.
- O `croner` e o `jiff` passam os casos de horário de verão, e o `cargo check` do Windows passa.
- SCHEDULE.md, `rwfw docs schedule`, a skill `rwfw-schedule`, JOBS, TESTING, MODULES, ARCHITECTURE,
  DISTRIBUTION, as skills, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
- O gate passa.
