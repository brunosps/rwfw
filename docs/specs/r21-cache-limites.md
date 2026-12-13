# R21 — Cache, limites de taxa e orçamento de chamadas de saída, no Postgres

Status: rascunho em 13/12/2026, para a revisão adversarial e a aprovação. Oito escolhas foram feitas antes de
escrevê-la:

- **as tabelas são LOGGED, com o commit assíncrono só nas gravações do cache e dos limites.** O ROADMAP previa
  `UNLOGGED`, mas uma tabela assim é esvaziada num crash, num failover e (no Neon) a cada reinício do compute, e
  não vai para a réplica. No spike, uma gravação LOGGED com `set_config('synchronous_commit', 'off', true)` no
  próprio comando fez 32 mil/s, contra 7 mil/s com o commit normal. Um crash perde só as últimas gravações,
  nunca a tabela;
- **o cache local de cada instância só tem prazo.** `state.cache.local()` guarda em memória o que vem de fora
  (JWKS, discovery do OIDC, preço do Stripe) e não é invalidado entre instâncias. A invalidação pelo barramento
  fica fora do R21;
- **o IP do cliente vem do `X-Forwarded-For` lido da direita, e loopback e redes privadas são proxies
  confiáveis por padrão**, como no Rails. `server.trusted_proxies` troca a lista;
- **o mod-auth passa a limitar login, cadastro e SSO, ligado por padrão**: por IP e, no login, por e-mail
  contando só as falhas. A config muda os números ou desliga;
- **o orçamento de saída é completo**: taxa (GCRA em modo reserva), pausa compartilhada pelo `Retry-After` do
  provedor, peso por chamada, disjuntor compartilhado, concorrência entre instâncias com lease e teto de custo
  por dia ou por mês num livro durável, que reserva antes da chamada e falha fechado;
- **os limites usam só o GCRA**: "N por período, com rajada B", uma linha por chave e o `Retry-After` exato. A
  cota de calendário ("12 por dia, zera à meia-noite") continua no app;
- **o login deixa de dizer, pelo tempo da resposta, quais e-mails têm conta**: o mod-auth confere um hash falso
  quando o e-mail não existe;
- **o limitador antigo fica uma alpha depreciado.** O `security.rate_limit` continua valendo na alpha.22, já
  sobre o limitador novo, com o IP certo e o `Retry-After`, e um aviso no boot; o `RateLimiter` e o
  `rate_limit_middleware` ficam como estão, com `#[deprecated]`. Os três saem na alpha.23.

Item R21 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o relógio dos
testes) e usa o R19 (o `snooze` exato do job que espera orçamento) e o R20 (a regra do fuso). O R31, o R34 e o
R35 dependem dele.

## O que acontece hoje

Lido no código do rwfw (`main` em c13f8d1) e dos apps em 13/12/2026. O levantamento dos apps, a pesquisa dos
sistemas maduros, a dos crates, o mapa do código e o spike estão em `~/trabalho/rwfw/r21/` e
`~/trabalho/rwfw/r21-spike/` (fora do repositório).

1. **O rwfw não tem cache.** Nenhum tipo, nenhuma tabela. O `reqwest` está no `Cargo.toml` do core sem uso no
   `src`.
2. **O único limitador** (`crates/rwfw-core/src/rate_limit.rs`) é um log deslizante por processo, um
   `HashMap<String, Vec<Instant>>` atrás de um `Mutex`, ligado por `security.rate_limit.enabled` (desligado por
   padrão, `config.rs:125-131`) e montado em `app.rs:483-494`, só para caminhos que começam com `/auth/`
   (`rate_limit.rs:65-69`):
   - a chave é o primeiro item do `X-Forwarded-For` (`:71-79`). Os proxies comuns (nginx
     `$proxy_add_x_forwarded_for`, Traefik do Coolify) acrescentam à direita, então o primeiro item é o que o
     cliente escreveu. Um cliente que manda um valor diferente a cada pedido nunca é barrado;
   - sem o cabeçalho, todos caem na chave `"unknown"`: sem proxy, 10 logins por minuto valem para o mundo
     inteiro, e um atacante tranca o login de todos;
   - as chaves nunca saem do mapa (`:42-45` só esvaziam o `Vec` da chave consultada). Com o XFF aleatório, a
     memória cresce sem teto;
   - usa `Instant`, que o `travel` dos testes não move (`docs/TESTING.md:270`);
   - o 429 sai em texto, sem `Retry-After` (`:81-86`);
   - é `pub mod` (`lib.rs:27`): `RateLimiter::new/check` e `rate_limit_middleware` são API pública. O api-broker
     usa o `RateLimiter` como teto global de 3000/min na rota do Connect (`app/connect_raspberry.rs:31-84`).
3. **A config do `security` é frouxa.** `AppConfig::security()` faz `unwrap_or_default()` (`config.rs:636-640`):
   uma chave com erro de digitação é ignorada, e um tipo errado volta a seção inteira ao padrão, o que desliga o
   limitador sem aviso. As seções `bus`, `jobs` e `schedule` são estritas (`deny_unknown_fields`) e conferidas no
   boot, com a chave na mensagem.
4. **Ninguém lê o endereço do socket.** O `process::serve` monta o router com
   `into_make_service_with_connect_info::<SocketAddr>()` (`process.rs:215`), mas nada extrai o `ConnectInfo`. O
   `rwfw-tauri` (`lib.rs:138`), o `TestApp::serve` e o `TestRequest` (`testing/request.rs:150-158`) não o
   fornecem. Não há `client_ip`, `trusted_proxies`, `X-Real-IP` nem `Forwarded` em lugar nenhum.
5. **O mod-auth não limita nada.** Não conta tentativas nem trava conta (`routes/login.rs:38-59` →
   `use_cases/login_user.rs` → `strategies/local.rs:26-55`). E o login diz quais e-mails têm conta:
   - um e-mail inexistente sai antes do `verify_password` (Argon2), então a resposta é medida em microssegundos
     contra dezenas de milissegundos;
   - a conta sem senha (só SSO) responde "User does not have a password (OAuth only)", diferente do "Invalid
     email or password" (`local.rs:36-45`).
6. **O OIDC busca o discovery do provedor a cada login.** `provider_metadata` roda no start e no callback
   (`strategies/oidc.rs:23-24, 67-68, 227-232`), e o logout busca o documento de novo (`:141-160`), sem cache.
7. **O R18, o R19 e o R20 deixaram pontas para cá:** a invalidação do cache local pelo barramento
   (`r18-barramento.md:133`, agora fora do R21), "o job consulta o limitador e faz `snooze` quando ele recusa"
   (`r19-fila.md:1834-1836`) e a poda do cache como schedule do core (`r20-agendador.md:124`). O `throttle` do
   R19 espaça o `run_at` de um tipo de job (um por período por chave, `rwfw_job_throttles`), não conta chamadas e
   não vale fora de um job.
8. **A manutenção só roda onde há worker com jobs registrados** (`jobs/worker.rs:66-71`,
   `jobs/registry.rs:158-161`). Um job ou schedule do core deixaria o registry não vazio em todo app: ligaria o
   worker e o vigia e acionaria o `refuse_without_worker` (`app.rs:580-591`) de quem usa `build()` sem
   `process::run`.

### Verificado

- **O GCRA num comando, no Postgres 16.15** (`rwfw-db-1`, banco descartável): uma chave quente a 100/s com
  rajada 10, oito clientes por 10 s, aceitou **1008 em 9,98 s**, os 10 da rajada mais 998, sem falha. Em mil
  chaves com o commit assíncrono no comando: 34 mil/s, 0,23 ms, 99,96% dos updates HOT, 120 kB de tabela
  (`fillfactor` 70, sem índice em `tat`).
- **O commit assíncrono num comando só:** `INSERT … SELECT … FROM (SELECT set_config('synchronous_commit',
  'off', true)) s ON CONFLICT …` fez 32,5 mil/s contra 7,3 mil/s do commit normal e 18,5 mil/s do
  `BEGIN; SET LOCAL; INSERT; COMMIT` (quatro idas ao banco). Em autocommit a configuração some depois do
  comando (`SHOW` volta `on`). **Dentro de uma transação aberta ela vale até o `COMMIT`**: o cache e os limites
  nunca rodam na transação de quem chama. O subselect com o `set_config` só roda se estiver no `FROM`.
- **A leitura do cache por PK** com `expires_at > statement_timestamp()`: 46,8 mil/s, 0,17 ms.
- **A conta do GCRA em Rust** bateu com o `governor` nas 20.000 chegadas aleatórias do spike dos crates (a
  decisão e o `retry_after`), e o mesmo UPSERT no SQLite 3.50 bateu com uma referência em Python.
- **Nenhum cache em memória aceita um relógio injetado.** No spike, o moka devolveu a entrada 2 min depois do
  prazo de 60 s no relógio falso (o `Clock::mock` dele é `#[cfg(test)]`; issues #522 e #594 abertas). O prazo
  passa a ser um dado da entrada (`expires_at` lido do `Clock` do rwfw), e o `quick_cache` 0.8 decide no
  `entry_async` entre manter e recarregar: 50 tarefas concorrentes fizeram uma carga só, e avançar o relógio
  além do prazo fez exatamente mais uma.
- **Todos os apps compilam com Rust estável 1.98** (`rust:1-bookworm`, `dtolnay/rust-toolchain@stable`; o
  api-broker e o neodrive fixam 1.98). O `quick_cache` 0.8 pede 1.95.

## Quem usa

O levantamento completo está em `~/trabalho/rwfw/r21/pesquisa-apps.md`. Todos os apps rodam uma instância
hoje; a api-cloud da Vizzita (Node) planeja duas e depois três.

- **O mesmo contador em Postgres foi escrito quatro vezes**, um `INSERT … ON CONFLICT … WHERE n < max RETURNING`:
  o cadastro do lettrebox (`accounts/src/repository.rs:3338-3383`), o código de cadastro do Coffrebox
  (`codigo_de_cadastro.rs:241-296`), a cota diária por cliente do api-broker (`persistence/usage.rs:153-275`) e
  o OTP de assembleia do Node (`limite-compartilhado.ts:53-79`). O lettrebox e o Node conferem várias dimensões
  de uma vez (IP, e-mail, conta); o lettrebox guarda IP e e-mail em claro.
- **IP do cliente:** o Coffrebox tem o modelo a copiar (proxies em CIDR, XFF lido da direita, IPv6 por /64,
  `api/src/ip_do_cliente.rs`); o api-broker faz o mesmo à mão no Connect, e o lettrebox caiu para o
  `ConnectInfo` depois que o gate de segurança achou o XFF forjável.
- **Login sem limite:** lettrebox, clia e neodrive deixam o `security.rate_limit` desligado. O Coffrebox tem um
  limitador próprio em memória com 15 escopos (o 2FA conta só falhas e trava a conta por 15 min), que conta por
  instância.
- **Cache:** o JWKS do IdP no api-broker (em memória, 300 s), o preço do Stripe no lettrebox (uma coluna
  conferida a cada uso), o discovery do OIDC no mod-auth (sem cache), e no Node só `Map` com prazo, de 200 a
  500 entradas, sem invalidação entre instâncias. O cache **pago** do api-broker (`broker.consultas_cache`) é
  uma tabela LOGGED, cifrada, com prazo fresco, prazo vencido e prazo negativo por recurso, e single-flight
  entre réplicas por advisory lock: dado caro ou durável fica na tabela do app, não no cache do framework.
- **Orçamento de saída:** o Asaas do api-broker tem 1000 chamadas por hora no Postgres para todas as réplicas,
  e um 429 ou 403 com `Retry-After`/`RateLimit-Reset` grava um `bloqueado_ate` compartilhado
  (`pagamentos/src/politica.rs:5-31`, `asaas/mod.rs:101-143`). O gasto em dinheiro tem teto diário e mensal em
  micros, reservado antes do HTTP (`usage.rs:213-293`). O Photon do Node tem 500 por dia no global e 20 por
  condomínio, devolvidos no rollback. O Stalwart do lettrebox, a FIPE e as fontes grátis do api-broker ignoram
  o `Retry-After`. Ninguém tem disjuntor. O custo de LLM no Node só é gravado depois da chamada.
- **Lição do incidente de 04/09/2026 da Vizzita:** um balde de 6/min passou a valer no `stream-auth`, o
  MediaMTX leu o 429 como falha de autenticação e nenhum stream do DEV abriu. Um limite só vale onde foi
  declarado.

## O que muda

### 1. O IP do cliente

```rust
use rwfw_core::client_ip::ClientIp;

async fn handler(ip: ClientIp) -> String {
    format!("{} (chave {})", ip.addr(), ip.key())
}
```

- `ClientIp` é um extrator. Ele parte do endereço do socket (`ConnectInfo<SocketAddr>`). Se o socket é um proxy
  confiável, lê o `X-Forwarded-For` **da direita para a esquerda** e para no primeiro endereço que não é um
  proxy confiável. Se o socket não é confiável, os cabeçalhos são ignorados. Um item que não é um IP para a
  leitura e fica o último válido.
- **Proxies confiáveis por padrão:** `127.0.0.0/8`, `::1`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
  `169.254.0.0/16`, `fc00::/7` e `fe80::/10` (a lista do Rails). Atrás do Traefik do Coolify, na rede do Docker,
  funciona sem configurar. Um cliente que fala direto com o app por uma rede privada consegue forjar o
  cabeçalho; a doc diz isso.
- `server.trusted_proxies` troca a lista inteira (`[]` não confia em ninguém). O boot recusa um item que não é IP
  nem CIDR. O `X-Real-IP` e o `Forwarded` (RFC 7239) não são lidos: um só cabeçalho, o que todo proxy manda.
- `ip.key()` agrupa o IPv6 por /64 (`limits.ipv6_prefix`, de 32 a 128) e devolve o IPv4 como está. É a chave
  dos limites por IP, porque um /64 inteiro costuma ser de um cliente só.
- **Sem socket** (o `rwfw-tauri` e um router chamado sem o `ConnectInfo`): o extrator devolve
  `ClientIp::unknown()` (`0.0.0.0`), e o limite por IP conta todos juntos, como hoje. O `rwfw-tauri` passa a
  servir com `into_make_service_with_connect_info`, o `TestApp::serve` também, e o `TestRequest` ganha
  `.from_ip(..)`, com `192.0.2.10` (TEST-NET-1, não confiável) por padrão.

### 2. Declarar limites e orçamentos

Os limites e os orçamentos se declaram no código, como os schedules: cada um tem um nome único, e o boot confere
tudo.

```rust
// crates/modules/billing/src/limits.rs
use rwfw_core::limits::{Limits, Fail};
use rwfw_core::schedule::Units;

pub fn limits(l: &mut Limits) {
    l.rate("billing.webhook.ip", 600, 1.minutes());               // 600 por minuto por IP
    l.rate("billing.export.user", 5, 1.hours()).burst(2);          // rajada de 2, depois 1 a cada 12 min
    l.budget("asaas")
        .rate(1000, 1.hours())                                     // 1000 por hora entre todas as instâncias
        .burst(20)
        .concurrency(4)                                            // até 4 chamadas ao mesmo tempo
        .circuit(5, 1.minutes(), 30.seconds())                     // 5 falhas seguidas em 1 min: pausa 30 s
        .spend_per_day(50_000_000)                                 // teto de custo no dia, em unidades do app
        .tz("America/Sao_Paulo");
}

// crates/modules/billing/src/lib.rs
impl Module for BillingModule {
    fn limits(&self, l: &mut Limits) {
        crate::limits::limits(l);
    }
}
```

- `Module::limits(&self, &mut Limits)` tem corpo vazio por padrão; `RwfwApp::limits(|l| ..)` declara no app. O
  `rwfw new module` gera um `src/limits.rs` vazio.
- **Nome:** de 1 a 100 bytes em `[a-z0-9._-]`, único entre limites e orçamentos. O prefixo `rwfw.` é do core,
  e o `auth.` é do mod-auth. Um nome repetido para o boot, com os dois módulos na mensagem.
- **Números:** limite de 1 a 1.000.000, período de 1 s a 30 dias, rajada de 1 ao limite.
- **Config por nome:** `limits.rates.<nome>` e `limits.budgets.<nome>` mudam os números de um declarado ou o
  desligam (`enabled: false`). Um nome na config que nenhum código declara para o boot (pega o erro de
  digitação). Um limite desligado deixa tudo passar; um orçamento desligado também, sem gravar nada.
- `state.limits.rate("x")` e `state.budgets.get("x")` com um nome que ninguém declarou é erro de programação:
  panic com a mensagem, que o primeiro teste mostra.

### 3. Limites de taxa

```rust
use rwfw_core::client_ip::ClientIp;
use rwfw_core::limits::Limited;

async fn export(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    state.limits.rate("billing.export.user").hit(&user.id.to_string()).await?;   // 429 quando passa
    // ...
}
```

**A API** (`Rate`, de `state.limits.rate(nome)`):

| método | faz |
|---|---|
| `hit(key)` | consome uma vaga; `Err(Limited)` quando não há |
| `hit_n(key, n)` | consome `n` (peso); `n` acima da rajada é sempre recusado |
| `check(key)` | só olha: `Err(Limited)` se um `hit` agora seria recusado, sem gastar |
| `reset(key)` | esquece a chave (o login certo zera as falhas do e-mail) |

- `Limited` tem `retry_after()` (a espera exata até a próxima vaga) e `name()`. Vira `AppError::TooManyRequests`
  pelo `?`, que responde 429 em JSON com `Retry-After` em segundos arredondados para cima. Um handler de
  formulário pode tratar à mão (o mod-auth volta à página de login com a mensagem).
- **Contar só as falhas:** `check` antes, `hit` depois de uma falha, `reset` depois de um sucesso. É o que o
  mod-auth faz com o e-mail.
- **Várias dimensões** (IP e e-mail): uma chamada por limite, cada um com seu nome. Dois limites nunca dividem
  uma chave (o nome faz parte dela), o que evita a contagem dobrada do Rails #52957 e do Laravel #51967.
- **Chave sensível:** `.sensitive()` na declaração guarda a chave como HMAC-SHA256 com o `secret_key` do app, em
  base64url. Sem `secret_key` (dev, testes, ou produção sem `RWFW_SECRET_KEY`), guarda o SHA-256 da chave com o
  nome do limite. Nunca guarda o e-mail em claro.
- **Chave longa:** acima de 200 bytes, os primeiros 100 mais `:` e o SHA-256 em hex do resto.
- **Rota inteira:** `limits::layer("api.ip", By::Ip)` é uma camada para `route_layer`, com `By::Ip` (o
  `ClientIp::key`) ou `By::User` (o id do `CurrentUser`; anônimo cai no IP). Ela conta todo pedido que chega à
  rota e responde o 429 antes do handler.
- **O GCRA:** "N por período P, rajada B" dá o intervalo `T = P/N`. Cada chave guarda só o instante teórico da
  próxima vaga (`tat`). Um `hit` de peso `n` passa se `max(tat, agora) + n·T ≤ agora + B·T` e então
  `tat ← max(tat, agora) + n·T`. Recusado, a espera é `tat + n·T − B·T − agora`. Uma chave com `tat ≤ agora`
  equivale a uma chave ausente. A rajada padrão é o próprio limite (os N de uma vez, depois um a cada `T`).
- **Drivers** (`limits.driver`): `database` (a tabela `rwfw_rate_limits`, entre todas as instâncias), `memory`
  (por instância, até `limits.memory_keys` chaves, 100.000 por padrão; uma chave despejada volta zerada) e
  `auto`, que é `database` no Postgres e `memory` no SQLite, onde uma gravação por pedido brigaria pela trava
  única do arquivo.
- **Recusa em memória:** depois de uma recusa do banco, a instância guarda `(nome, chave) → até quando` (até
  10.000 chaves) e recusa sem ir ao banco até lá. Uma enxurrada numa chave barrada não vira uma gravação por
  pedido.
- **Banco fora:** `.on_error(Fail::Open)` (o padrão) conta em memória enquanto o banco não responde, com um
  `warn` a cada 60 s; `Fail::Closed` recusa com `retry_after` de 1 s.

### 4. O mod-auth

**Limites ligados por padrão**, declarados no `Module::limits` do mod-auth:

| nome | conta | padrão |
|---|---|---|
| `auth.login.ip` | todo `POST /auth/login`, pelo `ClientIp::key` | 20 por minuto |
| `auth.login.email` | só as falhas, pelo e-mail em minúsculas, `.sensitive()` | 5 por 15 min, rajada 5 |
| `auth.register.ip` | todo `POST /auth/register` que não é validação ao vivo | 10 por 15 min |
| `auth.sso.ip` | o start e o callback de `/auth/sso/*` | 30 por minuto |

- O login: `hit` do IP; `check` do e-mail; confere a senha; na falha, `hit` do e-mail; no sucesso, `reset` do
  e-mail. Recusado, volta à página de login com o erro "Too many sign-in attempts. Try again in N minutes." no
  campo do e-mail, como a senha errada (o 303 do `#[input]`), e o pedido JSON recebe o 429 com
  `Retry-After`.
- A validação ao vivo (`Precognition: true`) não conta: um cadastro gastava ~6 dos 10 por minuto
  (`docs/AUTH.md:88-92`).
- Os quatro se mudam ou se desligam pela config (`limits.rates."auth.login.ip".limit: 50`, ou
  `enabled: false`).
- **Enumeração:** um e-mail sem conta e uma conta sem senha conferem a senha contra um hash Argon2 fixo,
  calculado uma vez no boot, e respondem o mesmo "Invalid email or password". O tempo da resposta fica igual
  nos três casos.
- **Discovery do OIDC no cache local:** `provider_metadata` e o discovery do logout passam pelo
  `state.cache.local().remember(..)`, com prazo de 1 h e `.stale(24.hours())`: um IdP fora do ar por um momento
  não derruba o login de quem já tinha o documento.

### 5. O cache

```rust
use rwfw_core::schedule::Units;

let price: Price = state
    .cache
    .remember("stripe:price:pro", 1.hours(), || async { stripe.price("pro").await })
    .await?;

let jwks: Jwks = state
    .cache
    .local()
    .remember("idp:jwks", 5.minutes(), || fetch_jwks(&http))
    .stale(1.hours())       // vencido serve enquanto um recarrega, e quando a carga falha
    .await?;
```

**A API** (`Cache`, em `state.cache`; o mesmo tipo em `state.cache.local()`):

| método | faz |
|---|---|
| `get::<T>(key)` | `Option<T>`; vencido, ausente, ilegível ou banco fora é `None` |
| `put(key, &value, ttl)` | grava com prazo |
| `remember(key, ttl, \|\| async { .. })` | lê, ou carrega, grava e devolve; `.stale(d)` opcional |
| `forget(key)` | apaga a chave |
| `forget_prefix(prefix)` | apaga as chaves que começam com o prefixo |
| `for_tenant(&scope)` | um `Cache` com as chaves do tenant do `Scope` |
| `local()` | o cache em memória desta instância, com a mesma API |

- **O prazo é obrigatório** e vai até `cache.max_ttl_secs` (30 dias por padrão); acima, é cortado, com um
  `debug`. Não existe entrada eterna: toda linha vence e sai.
- **`remember`** devolve o `Result<T, E>` da carga. A carga roda uma vez por chave em cada instância: as tarefas
  que pedem a mesma chave durante a carga esperam por ela e recebem o mesmo valor (uma trava por chave, como o
  api-broker faz). Entre instâncias, cada uma pode carregar uma vez por vencimento; quem precisa de uma carga só
  entre réplicas (o dado pago) guarda na própria tabela, como o api-broker. Um `Err` da carga não grava nada.
- **`.stale(d)`:** a entrada vive `ttl + d`. Depois do `ttl`, a primeira tarefa da instância recarrega e as
  outras recebem o valor vencido na hora; se a carga falha, quem recarregava também recebe o vencido, com um
  `warn`. Sem `.stale`, vencido é ausente.
- **`Option<T>` é um valor como outro:** o `None` fica guardado pelo prazo (o cache negativo). Para um prazo
  menor no `None`, `get` e `put` à mão.
- **Os valores** vão em JSON (`serde_json`): um deploy rolante lê o valor da versão anterior, campo novo vem do
  `#[serde(default)]`, campo que sobra é ignorado. Um valor que não lê mais como `T` é ausente (um `debug` com a
  chave e o tipo), e o `remember` grava por cima. Quem muda o significado de um campo muda a chave
  (`"stripe:price:v2:pro"`).
- **As chaves** são texto, de 1 a 250 bytes depois do prefixo do tenant; acima de 200, os primeiros 100 mais
  `:` e o SHA-256 do resto. Por padrão a chave é do app inteiro (tenant `''`); `for_tenant(&scope)` põe o tenant
  do `Scope` na coluna `tenant_id`, e dois tenants nunca leem a chave um do outro. A doc avisa: o que depende do
  tenant vai pelo `for_tenant`.
- **Nunca na transação de quem chama:** toda operação pega uma conexão do pool do app e roda em autocommit. Um
  `put` antes de um rollback fica gravado: grave depois do commit. Uma operação dentro de uma transação aberta
  levaria o commit assíncrono para a transação inteira, e por isso o cache não aceita conexão de fora.
- **Erro do banco é ausente:** `get` devolve `None`, `put` e `forget` não fazem nada, com um `warn` a cada 60 s.
  O app nunca recebe erro do cache. Um `forget` que falha deixa o valor velho até o prazo: o `warn` diz isso.
- **Drivers** (`cache.driver`): `database` (a tabela `rwfw_cache`, compartilhada), `memory` (por instância, até
  `cache.memory_mb`, 64 MB por padrão) e `auto`, que é `database` no Postgres e `memory` no SQLite. O
  `local()` é sempre memória, até `cache.local_mb` (64 MB). A memória é um `quick_cache` com peso em bytes (o
  JSON): uma entrada vencida ocupa peso até ser despejada ou varrida.
- **O que não ir para o cache:** dado pago ou que não se recalcula (vai numa tabela do app), sessão, e o que
  precisa ser invalidado em todas as instâncias ao mesmo tempo com o driver `memory` ou o `local()`.

**A limpeza.** Uma linha vencida nunca é lida (a leitura confere `expires_at`); a limpeza só devolve o espaço.
- A cada 50 gravações, em média, a instância varre um lote de 500 linhas em ordem de chave a partir de onde
  parou e apaga as vencidas. O `id` serial e o índice em `expires_at` ficam de fora: o índice numa coluna que
  muda a cada gravação mata o update HOT e inchou a tabela de 352 kB para 20 MB no benchmark da pesquisa.
- O `maintain` do worker varre a tabela inteira a cada rodada, em lotes, dentro do orçamento de tempo que já
  existe. Um app sem worker limpa pelas gravações. Nenhum job nem schedule do core é registrado.
- O mesmo vale para a `rwfw_rate_limits`, onde uma linha com `tat` passado equivale a uma ausente.
- `rwfw cache prune` varre tudo de uma vez.

### 6. O orçamento de chamadas de saída

```rust
use rwfw_core::budget::Outcome;

async fn cobrar(state: &AppState, pedido: &Pedido) -> anyhow::Result<()> {
    let permit = state
        .budgets
        .get("asaas")
        .acquire()
        .cost(estimativa(pedido))            // reserva no teto do dia
        .await?;                             // Err(Refused): pausa, taxa, vagas, teto ou banco
    let resposta = http.post(url).json(pedido).send().await;
    let outcome = match &resposta {
        Ok(r) => Outcome::from_parts(r.status(), r.headers()),   // 429/503 pausam; 5xx falham
        Err(_) => Outcome::Failed,                                 // timeout, conexão
    };
    permit.spent(custo_real(&resposta)).finish(outcome).await;
    // ...
}
```

**Declaração** (`l.budget(nome)` no `Module::limits`): cada controle é opcional, e um orçamento sem nenhum é
recusado no boot.

| controle | faz | onde fica |
|---|---|---|
| `.rate(n, período)`, `.burst(b)` | GCRA em modo reserva; rajada padrão 1 (espaça as chamadas) | `rwfw_budgets.tat` |
| pausa | um `Outcome::RetryAfter(d)` pausa o orçamento para todas as instâncias | `rwfw_budgets.paused_until` |
| `.circuit(n, dentro, por)` | `n` falhas seguidas dentro de `dentro` pausam por `por`; um sucesso zera | `rwfw_budgets.failures` |
| `.concurrency(n)`, `.lease(d)` | até `n` permissões ao mesmo tempo entre instâncias, cada uma com lease (2 min por padrão) | `rwfw_budget_slots` |
| `.spend_per_day(x)` ou `.spend_per_month(x)`, `.tz(..)` | teto de custo no dia ou no mês do fuso (padrão `schedule.timezone`, senão UTC) | `rwfw_budget_spend` e `rwfw_budget_reservations` |

**A permissão.** `acquire()` devolve um construtor com `.cost(x)` (a estimativa a reservar, 0 por padrão),
`.weight(n)` (quantas vagas da taxa, 1 por padrão), `.partition(key)` e `.max_wait(d)`. Ele passa pelos
controles nesta ordem, e o primeiro que recusa devolve `Err(Refused)` e desfaz o que os anteriores tomaram:

1. a pausa (`paused_until > agora` recusa até lá);
2. a taxa (o GCRA com o peso);
3. a vaga de concorrência (a primeira livre ou com lease vencido, com `SKIP LOCKED`);
4. a reserva de custo, numa transação com commit síncrono: o vencido das reservas abandonadas é cobrado, e a
   reserva só entra se `gasto + reservado + estimativa ≤ teto`.

O `Permit` termina com `finish(outcome)`:
- `Outcome::Ok`: zera as falhas seguidas;
- `Outcome::Failed`: conta uma falha; na `n`-ésima dentro da janela, pausa por `por`, com um `warn`;
- `Outcome::RetryAfter(d)`: `paused_until = max(paused_until, agora + d)`, com `d` até 24 h, para todas as
  instâncias, com um `warn`;
- `.spent(x)` antes do `finish` acerta o custo real: a reserva sai, e o gasto soma `x` (sem `.spent`, soma a
  estimativa);
- o `finish` devolve a vaga de concorrência.

`Outcome::from_parts(status, headers)` decide pela resposta: 429 e 503 são `RetryAfter` (o cabeçalho em segundos
ou data HTTP, lido pelo `httpdate`; sem cabeçalho, 60 s); 500, 502 e 504 são `Failed`; o resto é `Ok`. O
`rwfw_core::budget::retry_after(&headers)` lê o cabeçalho à parte.

- **`permit.cancel()`**: a chamada não aconteceu. Devolve a vaga de concorrência, a reserva e a vaga da taxa.
- **Soltar o `Permit` sem `finish`** conta como `Ok` com o custo estimado, numa tarefa de fundo: nunca devolve o
  que pode ter sido gasto. Um processo que morre com permissões abertas perde as vagas até o lease vencer, e as
  reservas são cobradas pela estimativa quando vencem (1 h depois, `.reserve_for(d)` muda): o teto falha fechado.
- **`Refused`** tem `reason()` (`Paused`, `Circuit`, `Rate`, `Concurrency`, `Spend`, `Unavailable`) e
  `retry_at()`: o fim da pausa, a próxima vaga da taxa, 1 s com jitter para a concorrência, o início do próximo
  dia ou mês para o teto, e nenhum para o banco fora.
- **No job:** `?` converte o `Refused` em `JobError::wait_until(retry_at)`: o job volta para a fila naquele
  instante **sem gastar tentativa e sem contar nos `max_snoozes`** (o backoff crescente do GoodJob levou uma
  espera de 5 s a 3 h, #1353). `Unavailable` vira um erro comum, que gasta tentativa e segue o backoff.
- **No request:** `.max_wait(d)` espera, se a recusa vence dentro de `d` (nunca o teto nem o banco fora), e tenta
  de novo. Sem `max_wait`, ou passando dele, o `?` responde 503 com `Retry-After` (`AppError::Unavailable`). No
  relógio controlado dos testes o `acquire` nunca dorme: devolve a recusa.
- **Partição:** `.partition(key)` dá a cada chave (o tenant, o condomínio) uma linha própria de cada controle.
  Para um teto por tenant e outro global, dois orçamentos: `state.budgets.acquire_all([por_tenant, global])`
  toma na ordem e, se o segundo recusa, cancela o primeiro. O `Permits` tem o mesmo `spent`/`finish`/`cancel`.
- **Banco fora:** o orçamento falha fechado (`Unavailable`). É a escolha certa para dinheiro e cota externa; quem
  prefere chamar sem orçamento trata o `Unavailable`.
- **Os números** vêm da declaração e mudam pela config (`limits.budgets.asaas.rate: 2000`). Um teto que baixa no
  meio do dia vale na próxima reserva; uma concorrência que baixa vale para as vagas que abrirem (`slot < n`).

### 7. O esquema

Uma migration do core, `202612140001_create_rwfw_cache_and_limits`, com as versões Postgres e SQLite e o down.
No Postgres, `public.` explícito como nas outras tabelas do core; nenhuma tem RLS, e o `rwfw_cache` entra na
lista de isenções do `assert_tenant_tables_protected` (`testing/tenant_guard.rs:46`). Os grants do
`runtime_role` e do papel sem escopo vêm sozinhos (`scope/role.rs:221-238`); como não há `TRUNCATE`, o `clear`
é `DELETE`.

```sql
CREATE TABLE public.rwfw_cache (
    tenant_id   TEXT COLLATE "C" NOT NULL DEFAULT '',
    key         TEXT COLLATE "C" NOT NULL,
    value       BYTEA NOT NULL,
    fresh_until TIMESTAMPTZ NOT NULL,      -- o prazo do put/remember
    expires_at  TIMESTAMPTZ NOT NULL,      -- fresh_until + stale
    PRIMARY KEY (tenant_id, key)
) WITH (fillfactor = 80);

CREATE TABLE public.rwfw_rate_limits (
    name    TEXT COLLATE "C" NOT NULL,
    key     TEXT COLLATE "C" NOT NULL,
    tat     TIMESTAMPTZ NOT NULL,
    allowed BOOLEAN NOT NULL DEFAULT TRUE,  -- a decisão do último comando (dispensa o RETURNING old do PG 18)
    PRIMARY KEY (name, key)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budgets (
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    tat          TIMESTAMPTZ NOT NULL DEFAULT '-infinity',
    allowed      BOOLEAN NOT NULL DEFAULT TRUE,
    paused_until TIMESTAMPTZ,
    pause_reason TEXT,                      -- 'retry_after' ou 'circuit'
    failures     INTEGER NOT NULL DEFAULT 0,
    failed_at    TIMESTAMPTZ,
    PRIMARY KEY (name, partition)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_slots (
    name        TEXT COLLATE "C" NOT NULL,
    partition   TEXT COLLATE "C" NOT NULL DEFAULT '',
    slot        INTEGER NOT NULL,
    holder      UUID,
    lease_until TIMESTAMPTZ NOT NULL DEFAULT '-infinity',
    PRIMARY KEY (name, partition, slot)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_spend (
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    period_start DATE NOT NULL,             -- o dia, ou o dia 1 do mês, no fuso do orçamento
    spent        BIGINT NOT NULL DEFAULT 0,
    reserved     BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (name, partition, period_start)
);

CREATE TABLE public.rwfw_budget_reservations (
    id           UUID PRIMARY KEY,
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    period_start DATE NOT NULL,
    amount       BIGINT NOT NULL,
    expires_at   TIMESTAMPTZ NOT NULL
);
CREATE INDEX rwfw_budget_reservations_due ON public.rwfw_budget_reservations (name, partition, expires_at);
```

- Só as chaves primárias têm índice nas quatro tabelas quentes, e nenhuma coluna indexada muda num update:
  os updates podem ser HOT. As colunas `COLLATE "C"` deixam o `forget_prefix` usar a PK com `LIKE 'x%'`.
- No SQLite, as mesmas tabelas, com os instantes em `INTEGER` de milissegundos desde 1970 (a conta do GCRA fica
  em inteiros, como no spike) e o `DATE` em texto `AAAA-MM-DD`.
- A `rwfw_budget_spend` guarda 400 dias; o `maintain` apaga os períodos mais velhos.

### 8. O SQL

`{now}` é `COALESCE($clock::timestamptz, statement_timestamp())`: o relógio do teste quando está controlado, senão
a hora do banco, uma só para todas as instâncias (o mesmo regime da fila, `jobs/driver/postgres.rs:15-18`). O
`now()` não serve, porque fica parado no início de uma transação longa. `{async}` é o `FROM (SELECT
set_config('synchronous_commit', 'off', true)) s`, só no cache, nos limites e no estado dos orçamentos.

**O `hit`** (`$t` é o intervalo `T`, `$n` o peso, `$b` a rajada):

```sql
INSERT INTO public.rwfw_rate_limits AS r (name, key, tat, allowed)
SELECT $1, $2, {now} + $n * $t, TRUE {async}
ON CONFLICT (name, key) DO UPDATE SET
  allowed = GREATEST(r.tat, {now}) + $n * $t <= {now} + $b * $t,
  tat = CASE WHEN GREATEST(r.tat, {now}) + $n * $t <= {now} + $b * $t
             THEN GREATEST(r.tat, {now}) + $n * $t ELSE r.tat END
RETURNING allowed, GREATEST(tat + $n * $t - $b * $t - {now}, INTERVAL '0') AS retry_after;
```

O `SET` lê a linha antiga, e o `ON CONFLICT` trava a linha mesmo quando recusa: os `hit` de uma chave são
serializados no banco. O `check` é um `SELECT` com a mesma conta, sem gravar; o `reset` é um `DELETE`.

**O cache:** o `put` é um `INSERT … SELECT … {async} ON CONFLICT (tenant_id, key) DO UPDATE SET value, fresh_until,
expires_at`; o `get` é `SELECT value, fresh_until > {now} FROM … WHERE tenant_id = $1 AND key = $2 AND
expires_at > {now}`; o `forget_prefix` é `DELETE … WHERE tenant_id = $1 AND key LIKE $2 || '%'` com o prefixo
escapado; a varredura lê 500 chaves em ordem a partir do cursor e apaga as vencidas no mesmo comando.

**O orçamento:**
- a pausa e a taxa vão num comando só sobre a `rwfw_budgets`: o mesmo UPSERT do GCRA, que só toma a vaga se
  `paused_until` é nulo ou passado, e devolve `paused_until`, `allowed` e a espera;
- a vaga: `INSERT … SELECT generate_series(0, $n - 1) ON CONFLICT DO NOTHING` na primeira vez de cada
  `(nome, partição)` e quando `n` sobe; depois `UPDATE … SET holder = $id, lease_until = {now} + $lease WHERE
  (name, partition, slot) = (SELECT … WHERE slot < $n AND lease_until <= {now} ORDER BY slot LIMIT 1 FOR
  UPDATE SKIP LOCKED) RETURNING slot`;
- a reserva, numa transação com o commit síncrono do servidor: cobra as reservas vencidas da chave (apaga e move
  o valor de `reserved` para `spent`), faz o UPSERT do período com `reserved = reserved + $x WHERE spent +
  reserved + $x <= $teto`, e insere a reserva. Nenhuma linha atualizada é recusa;
- o `finish`, o `cancel` e a pausa são comandos curtos sobre as mesmas linhas, e a devolução da vaga da taxa é
  `tat = tat - $n * $t`.

### 9. Tempo

- O driver `database` usa o `{now}` acima; o `memory` e o `local()` usam `clock::now()`. Nos dois casos o
  `travel` do teste move os prazos, as janelas e as pausas.
- Nenhum `Instant` e nenhum timer do tokio decide prazo. O `max_wait` do orçamento dorme pelo
  `tokio::time::sleep` só com o relógio do sistema; no relógio controlado devolve a recusa.
- Uma tarefa de fundo sem `Clock::scope` usa a hora do sistema, como já diz o `clock.rs`.

### 10. Observabilidade, `/health` e logs

- Logs nos targets `rwfw::cache`, `rwfw::limits` e `rwfw::budget`, com os campos `limit.name`, `budget.name` e
  `cache.key` quando houver.
- **`warn`:** o banco que falha (no máximo um a cada 60 s por serviço); a pausa por `Retry-After`; o disjuntor
  que abre; a reserva recusada pelo teto, uma vez por período e orçamento; a carga do `.stale` que falhou.
- **`info`:** o disjuntor que fecha (o primeiro `Ok` depois de uma pausa por falhas).
- **`debug`:** cada recusa de limite (um `info` por recusa inundaria o log num ataque); o valor que não lê; o
  prazo cortado.
- `/health` ganha `"cache": {"driver": "database"}` e `"limits": {"driver": "database", "failing": false}`, lidos
  de estado em memória, sem consulta ao banco. `failing` é verdadeiro enquanto o banco falha para os limites.

### 11. Comandos

No padrão do `rwfw jobs` e do `rwfw schedule` (`__rwfw cache:x`):

| comando | faz |
|---|---|
| `rwfw cache clear [--prefix P] [--tenant T]` | apaga do driver `database` |
| `rwfw cache prune` | varre e apaga as vencidas |
| `rwfw limits list` | os limites e orçamentos declarados, com os números efetivos e o que a config mudou |
| `rwfw limits reset <nome> [<chave>]` | apaga uma chave, ou todas do limite |
| `rwfw budget show <nome> [--partition P]` | a pausa, as falhas, as vagas ocupadas e o gasto do período |
| `rwfw budget resume <nome> [--partition P]` | tira a pausa e zera as falhas |

### 12. Configuração

```yaml
server:
  trusted_proxies: ["10.0.0.0/8", "172.16.0.0/12"]   # troca a lista padrão; [] não confia em ninguém

cache:
  driver: auto          # auto | memory | database
  memory_mb: 64         # teto do driver memory
  local_mb: 64          # teto do cache.local()
  max_ttl_secs: 2592000 # 30 dias

limits:
  driver: auto          # auto | memory | database (os limites de taxa; os orçamentos são sempre do banco)
  memory_keys: 100000
  ipv6_prefix: 64
  rates:
    auth.login.ip: { limit: 50 }              # muda só o que diz
    auth.register.ip: { enabled: false }
  budgets:
    asaas: { rate: 2000, period_secs: 3600, concurrency: 2, spend: 80000000 }
```

- `cache` e `limits` seguem o padrão das seções do R18 ao R20: opcionais, `deny_unknown_fields`, conferidas no
  boot com a chave na mensagem. `server.trusted_proxies` é opcional; ausente, vale a lista padrão.
- `limits.driver: database` no SQLite é aceito (um app desktop que prefere os limites persistidos).
- `security.rate_limit` continua lido como hoje, depreciado (ver 14).

### 13. Os testes do app

```rust
#[rwfw_macros::test]
async fn login_locks_after_five_failures(app: TestApp) {
    for _ in 0..5 {
        app.post("/auth/login").from_ip("203.0.113.7").form(&wrong).send().await;
    }
    app.post("/auth/login").from_ip("203.0.113.8").form(&right).send().await
        .assert_redirect_contains("/auth/login");   // o e-mail está barrado, de qualquer IP
    app.limits().assert_limited("auth.login.email", "ana@example.com").await;
    app.travel(15.minutes());
    app.post("/auth/login").form(&right).send().await.assert_redirect_contains("/home");
}

#[rwfw_macros::test]
async fn price_is_cached_for_an_hour(app: TestApp) {
    app.get("/plans").send().await;
    app.cache().assert_cached("stripe:price:pro").await;
    app.travel(61.minutes());
    app.cache().assert_not_cached("stripe:price:pro").await;
}
```

- `TestRequest::from_ip(ip)` põe o `ConnectInfo`; o padrão é `192.0.2.10`. Com `.from_ip("10.0.0.1")` e o
  cabeçalho `X-Forwarded-For`, o teste exercita o proxy.
- `app.cache()`: `get_raw`, `assert_cached`, `assert_not_cached`, `clear`. `app.limits()`: `assert_limited`,
  `assert_not_limited`, `reset_all`. `app.budgets()`: `show(nome)` (pausa, falhas, vagas, gasto), `pause(nome,
  d)` e `assert_paused`.
- Cada teste tem o próprio banco, então os contadores não vazam entre testes (o Rails #53172 não zerava). O
  driver `memory` é por app, e cada teste tem o seu app.
- `another_instance(..)` mostra que o limite e o orçamento valem entre instâncias (só no Postgres).
- `TestAppBuilder::config("limits.rates.auth.login.ip.enabled", false)` desliga um limite num teste.

### 14. O limitador antigo

- Com `security.rate_limit.enabled: true`, o boot declara o limite `rwfw.security.auth` com `max_requests` por
  `window_secs` (rajada igual ao limite) e o monta no lugar da camada de hoje, só em `/auth/*`, pelo
  `ClientIp::key`, com o 429 em JSON e o `Retry-After`. O boot avisa uma vez (`warn`, mensagem em
  [Mensagens](#mensagens)).
- `RateLimiter` e `rate_limit_middleware` ganham `#[deprecated(since = "0.1.0-alpha.22")]` e não mudam: quem os
  usa direto (o Connect do api-broker) migra para `limits::layer`.
- Os três saem na alpha.23.

### 15. Dependências

- `quick_cache = { version = "~0.8.0", default-features = false, features = ["custom-hasher"] }`: um crate novo
  (`equivalent`, `foldhash` e `hashbrown` 0.17 já estão na árvore). Os crates do rwfw declaram
  `rust-version = "1.95"`.
- `httpdate = "1"` vira dependência direta (já vem pelo hyper), para o `Retry-After` em data HTTP.
- `serde_json`, `sha2` e `hmac` já estão no workspace. As faixas de IP são conferidas à mão (uma máscara por
  prefixo), sem o `ipnet`.
- Descartados: moka (relógio não injetável, 4 crates, ~14 s de build limpo), governor e tower_governor (relógio
  próprio, 6 crates por uma conta de ~60 linhas), runlimit-postgres (lê o relógio do banco sem override),
  postcard e rmp (trocam valores calados quando a struct muda), bincode (sem manutenção, RUSTSEC-2025-0141).

### 16. O guia e o resto da documentação

- `docs/CACHE.md` (`rwfw docs cache`) e `docs/LIMITS.md` (`rwfw docs limits`: o IP do cliente, os limites, o
  mod-auth, os orçamentos), em inglês, com symlink em `crates/rwfw-core/docs/` e os nomes no teste da lista de
  tópicos.
- Skills `rwfw-cache` e `rwfw-limits`, registradas no `SKILLS`; `block.md` ganha a regra: "A cache, a rate limit
  or an outbound budget goes through `state.cache` / `state.limits` / `state.budgets`, never a static
  `HashMap`."
- AUTH (os limites ligados, a config, a enumeração), TESTING (os helpers, o `from_ip`), JOBS (o
  `JobError::wait_until` e o orçamento), MODULES (o `limits.rs`), ARCHITECTURE (a camada antiga sai da lista de
  camadas na alpha.23), DISTRIBUTION (os proxies confiáveis no deploy), CHANGELOG, UPGRADING e ROADMAP.

## Mensagens

**Boot:**
- `rate limit \`{name}\` is declared twice (modules \`{a}\` and \`{b}\`)`
- `rate limit \`{name}\`: the name must be 1 to 100 bytes of [a-z0-9._-]`
- `rate limit \`{name}\`: the limit must be 1 to 1000000, the period 1 s to 30 days, and the burst 1 to the limit`
- `budget \`{name}\`: declare at least one of rate, concurrency, circuit or spend`
- `budget \`{name}\`: unknown time zone \`{tz}\``
- `limits.rates.{name}: no rate limit with this name is declared (declared: {list})`
- `server.trusted_proxies: \`{item}\` is not an IP address or a CIDR range`
- `security.rate_limit is deprecated and goes away in 0.1.0-alpha.23: mod-auth now limits sign-in by itself
  (auth.login.ip, auth.login.email); for other routes, declare a limit (rwfw docs limits)` (`warn`)

**Pedido e job:**
- 429: `{"error": "Too many requests. Try again in {n} s."}` com `Retry-After: {n}`
- 503: `{"error": "The service is busy. Try again in {n} s."}` com `Retry-After: {n}` (sem `retry_at`, sem o
  cabeçalho)
- login: `Too many sign-in attempts. Try again in {n} minutes.`
- panic: `rate limit \`{name}\` is not declared: declare it in a module's \`limits\` or in \`RwfwApp::limits\``
- `JobError::wait_until` no histórico do job: `waiting for budget \`{name}\` until {t} ({reason})`

**Logs:**
- `rate limit \`{name}\`: the database failed ({error}); counting in memory until it answers`
- `cache: the database failed ({error}); reads are misses and writes are dropped until it answers`
- `budget \`{name}\` paused until {t}: the provider answered {status} (Retry-After {d})`
- `budget \`{name}\`: circuit open for {d} after {n} failures in a row`
- `budget \`{name}\`: spend limit reached for {period} ({spent} of {limit})`
- `cache \`{key}\`: the stored value does not decode as {type}; treating it as a miss`

## Onde o código mora

- `crates/rwfw-core/src/client_ip.rs`: o extrator, a lista padrão, o agrupamento do IPv6.
- `crates/rwfw-core/src/limits/`: `mod.rs` (a declaração `Limits`, o `Limiter` de `state.limits`, o `Rate`, o
  `Limited`, a config), `gcra.rs` (a conta em Rust), `memory.rs`, `postgres.rs`, `sqlite.rs`, `layer.rs` (o
  `limits::layer` e a camada do `security.rate_limit`).
- `crates/rwfw-core/src/budget/`: `mod.rs` (`Budgets`, `Budget`, `Permit`, `Permits`, `Outcome`, `Refused`),
  `postgres.rs`, `sqlite.rs`.
- `crates/rwfw-core/src/cache/`: `mod.rs` (`Cache`, `Remember`, chaves, config), `memory.rs`, `postgres.rs`,
  `sqlite.rs`, `sweep.rs`.
- `AppState` ganha `pub cache`, `pub limits` e `pub budgets`, montados em `build_app` logo depois do `Bus`. O
  `AppError` ganha `TooManyRequests` e `Unavailable` e passa a `#[non_exhaustive]`. O `JobError` ganha
  `wait_until`.
- As migrations em `crates/rwfw-core/src/migrations/202612140001_create_rwfw_cache_and_limits*.sql`.
- O `maintain` (`jobs/maintenance.rs`) ganha a varredura do cache e dos limites, as reservas vencidas e os
  períodos velhos.
- Os helpers em `crates/rwfw-core/src/testing/{cache,limits}.rs` e o `from_ip` em `testing/request.rs`.
- O mod-auth: o `limits.rs`, o login, o cadastro, o SSO, o hash fixo em `strategies/local.rs` e o discovery em
  `strategies/oidc.rs`.
- Os comandos em `crates/rwfw-core/src/command.rs` e no `main.rs` do CLI.

## Alternativas descartadas

- **UNLOGGED** (o ROADMAP): zera no crash, no failover e no reinício do Neon, e não vai para a réplica. A
  LOGGED com commit assíncrono por comando chega perto na vazão. O mantenedor do Solid Cache recusa UNLOGGED
  como padrão pelo mesmo motivo (#101).
- **Janela fixa:** deixa passar 2× na virada e só sabe dizer "o fim da janela" no `Retry-After`. A cota de
  calendário fica no app.
- **Log deslizante:** uma linha por pedido.
- **Invalidar o cache local pelo barramento:** nenhum app precisa hoje; cada NOTIFY serializa os commits do
  servidor (`docs/BUS.md:409-424`), e uma lacuna esvazia tudo.
- **Cache por pedido sempre ligado** (o `LocalCache` do Rails): pouco ganho sem um caso.
- **Trava entre instâncias no `remember`** (advisory lock): prende uma conexão durante a carga; o dado caro fica
  na tabela do app, como no api-broker.
- **Despejo FIFO por `id` com `max_entries`** (Solid Cache): pede a coluna e o índice, despeja chave quente, e o
  prazo obrigatório com teto já limita a tabela.
- **Índice em `expires_at`:** mata o HOT (0% contra 100%) e incha a tabela.
- **Orçamento dentro do fetch da fila** (Oban Pro, BullMQ): prende o R21 ao R19 e não cobre o request. Fica para
  quando a medição mostrar o laço do GoodJob #838.
- **Cabeçalhos `RateLimit`/`RateLimit-Policy`:** o draft-12 ainda muda; o `Retry-After` é o estável.
- **Exigir `RWFW_SECRET_KEY` para a chave sensível:** quebraria o boot de quem não o define; o SHA-256 com o
  nome do limite já tira o e-mail em claro.
- **Um job ou schedule do core para a limpeza:** ligaria o worker em todo app.

## Fora do R21

- Invalidação do cache local pelo barramento; cache por pedido; trava de carga entre instâncias.
- Cota de calendário; `RateLimit-*`; limite por usuário com espera crescente (o Keycloak).
- Orçamento no fetch da fila; equidade com rodízio entre partições.
- Um painel dos limites e orçamentos (R30).
- O cache de HTTP (`ETag`, 304), que é do app.

## Release

0.1.0-alpha.22. **O que muda para quem sobe:**

- a migration nova cria seis tabelas no próximo `migrate`;
- **o mod-auth passa a limitar** login (20/min por IP, 5 falhas em 15 min por e-mail), cadastro (10 em 15 min por
  IP) e SSO (30/min por IP). Atrás de um proxy fora das redes privadas, sem `server.trusted_proxies`, todos
  dividem o IP do proxy e o limite por IP fica apertado: o UPGRADING manda conferir;
- a conta só de SSO que tenta a senha passa a receber "Invalid email or password";
- `AppError` ganha duas variantes e passa a `#[non_exhaustive]`: um `match` exaustivo precisa de um `_`;
- `security.rate_limit` passa a contar pelo IP real e a responder JSON com `Retry-After`;
- `rust-version = "1.95"`.

**No UPGRADING:**

1. rodar `migrate`;
2. conferir o proxy: atrás de um proxy com IP público, pôr `server.trusted_proxies`; conferir com um log do
   `ClientIp` em produção;
3. ajustar ou desligar os limites do mod-auth em `limits.rates`, se os padrões não servem;
4. trocar o `security.rate_limit` por `limits::layer` ou pelos limites do mod-auth, e o `RateLimiter` direto por
   um limite declarado: os três saem na alpha.23;
5. trocar os `HashMap` com prazo, os contadores `ON CONFLICT` e os `bloqueado_ate` próprios pelo
   `state.cache`, pelos limites e pelos orçamentos, onde servirem.

**Avisos aos apps** (pela caixa do ai-memory, depois do item pronto):

- **lettrebox:** os `signup_rate_limits` viram limites declarados (IP e e-mail sensível); o login ganha limite;
  o Stalwart passa a respeitar o `Retry-After` por um orçamento; o preço do Stripe pode ir para o cache.
- **api-broker:** o `RateLimiter` do Connect vira `limits::layer`; o orçamento do Asaas (1000/h, `bloqueado_ate`,
  tetos em micros) pode migrar para um `budget`, e o `limite_excedido` passa a mandar `Retry-After`; o JWKS pode
  ir para o `cache.local()`; o dashboard perde o `security.rate_limit` na alpha.23; a cópia do auth não ganha os
  limites do mod-auth.
- **Coffrebox:** o limitador em memória com 15 escopos passa a contar entre instâncias pelo banco; o 2FA conta
  falhas com `check`/`hit`/`reset`; o `ip_do_cliente` pode dar lugar ao `ClientIp`; o 429 ganha `Retry-After`.
- **neodrive:** o login ganha limite; o `touch_device` a cada pedido pode virar um `hit` sem efeito ou um
  `put` no cache (gravar uma vez por minuto).
- **portal do clia** (pela main): o login ganha limite; o polling do device flow pode ganhar um limite por
  `device_code` (o `slow_down` do RFC 8628).

## Testes

**Core, sem banco:**
- o GCRA em Rust contra uma referência: 20.000 chegadas aleatórias, a decisão e o `retry_after`; peso; peso acima
  da rajada; a chave vencida equivale à ausente;
- o `ClientIp`: socket confiável e não confiável, XFF com proxies em sequência, item inválido, IPv6 /64 e /56, a
  lista padrão, `trusted_proxies: []`, sem socket;
- as conferências do boot, uma por mensagem; a config por nome (mudar, desligar, nome desconhecido);
- as chaves: longa com hash, sensível com e sem `secret_key`;
- `Outcome::from_parts` e o `retry_after` com segundos, as três formas de data HTTP e lixo;
- o cache em memória: prazo pelo `clock`, `stale`, peso, despejo, `forget_prefix`, valor que não lê;
- `cargo check -p rwfw-core --target x86_64-pc-windows-gnu`.

**Core, nos dois bancos:**
- a migration e o down, e as contagens do `tests/migration.rs`;
- o `hit` pelo driver `database`: o limite, a rajada, o `retry_after`, o `travel`; **concorrência**: oito tarefas
  no Postgres e quatro no SQLite, cada uma com seu pool, numa chave a 100/s por 3 s, aceitam exatamente
  `B + N·t` (o resultado do spike);
- `check` não grava; `reset`; o bloqueio em memória depois da recusa; `Fail::Open` com o banco fechado conta em
  memória; `Fail::Closed` recusa;
- o cache `database`: `get`/`put`/`remember`/`forget`/`forget_prefix`/`for_tenant`, o prazo pelo `$now`, o
  `stale`, o `remember` com 50 tarefas faz uma carga, a carga que falha não grava, o valor ilegível, a varredura;
- **o cache não entra na transação de quem chama**: um `put` dentro de uma transação que faz rollback fica
  gravado, e o `synchronous_commit` da transação de quem chama continua `on`;
- o orçamento: cada controle sozinho e juntos, na ordem; a recusa desfaz o que os anteriores tomaram; a pausa
  pelo `RetryAfter` vista por outra instância; o disjuntor abre e fecha; o `cancel`; o `Permit` solto; o lease
  vencido; a reserva abandonada cobrada; o teto no fim do dia no fuso; a concorrência que baixa; as partições;
  `acquire_all`; o banco fora é `Unavailable`; **concorrência**: com `.concurrency(2)`, 16 tarefas nunca têm mais
  de 2 permissões ao mesmo tempo, e com `.spend_per_day(100)` e estimativas de 7 o gasto mais o reservado nunca
  passa de 100;
- o job: `Refused` vira `wait_until`, sem tentativa e sem `snoozes`; `Unavailable` gasta tentativa;
- o request: `max_wait` com o relógio do sistema espera e passa; no controlado devolve a recusa; o 503;
- o `maintain`: varre o cache e os limites, cobra as reservas, apaga os períodos velhos;
- os comandos, com a saída;
- os helpers `app.cache()`, `app.limits()`, `app.budgets()` e o `from_ip`.

**Só no Postgres:**
- o limite e o orçamento valem entre instâncias (`another_instance`);
- as tabelas quentes podem ter updates HOT: só a PK tem índice e o `fillfactor` está no catálogo;
- o `put` grava com o commit assíncrono e o `SHOW synchronous_commit` da conexão volta `on` depois;
- a reserva de custo grava com o commit síncrono.

**mod-auth (no rwfw-app):**
- os quatro limites ligados por padrão, por IP e por e-mail; o login certo zera as falhas; o e-mail barrado de
  qualquer IP; a validação ao vivo não conta; desligar pela config;
- a enumeração: o mesmo erro para e-mail sem conta, conta sem senha e senha errada, e o hash conferido nos três
  (pela contagem de chamadas, não pelo tempo, que deixaria o teste instável);
- o discovery do OIDC buscado uma vez em dois logins (um servidor de discovery falso que conta os pedidos);
- o `security.rate_limit` depreciado: o aviso, o limite pelo IP real, o 429 com `Retry-After`.

**Processo:** o `/health` com `cache` e `limits`; o `rwfw-tauri` serve com o `ConnectInfo`.

**O resto:** o `scripts/smoke-template.sh`, com o `limits.rs` vazio que o `new module` gera; a correção do aviso
`Conflict::Tenant` no build só SQLite (`jobs/driver/mod.rs:83`), pendente do R19.

## Pronto quando

- `ClientIp`, `server.trusted_proxies` e o `from_ip` existem, e o rwfw-tauri e o `TestApp::serve` passam o
  socket.
- `Limits`, `Module::limits`, `RwfwApp::limits`, `state.limits` com `hit`/`hit_n`/`check`/`reset`, o
  `limits::layer`, os drivers `memory` e `database` e a config por nome existem, e o boot confere tudo.
- `state.cache` com `get`/`put`/`remember`/`forget`/`forget_prefix`/`for_tenant`/`local()` e `.stale`, nos
  drivers `memory` e `database`, com a varredura.
- `state.budgets` com a taxa, a pausa, o disjuntor, a concorrência e o teto de custo, o `Permit`, o
  `acquire_all`, o `JobError::wait_until` e o 503.
- O mod-auth limita login, cadastro e SSO por padrão, não deixa enumerar e-mails pelo tempo nem pela mensagem, e
  guarda o discovery no cache local.
- O `security.rate_limit` e o `RateLimiter` estão depreciados e funcionando.
- `/health`, os logs, os comandos e os helpers de teste existem nos dois bancos.
- CACHE.md, LIMITS.md, as skills, AUTH, TESTING, JOBS, MODULES, ARCHITECTURE, DISTRIBUTION, CHANGELOG,
  UPGRADING e ROADMAP estão atualizados.
- O gate passa.
