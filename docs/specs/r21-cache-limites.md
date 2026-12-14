# R21 — Cache, limites de taxa e orçamento de chamadas de saída, no Postgres

Status: pronta em 14/12/2026, saiu na 0.1.0-alpha.22. A revisão independente do orçamento achou e corrigiu,
antes do merge, a vaga presa quando a tarefa caía no meio do `finish`, o circuito que encurtava a pausa do
provedor, a devolução tardia de uma sonda vencida que encerrava a próxima e o `settle` que esperava a linha
travada sem prazo. A revisão dos guias achou mais dois: o probe do `/health` contava como cliente sem endereço
e avisava a cada deploy (agora não conta nem avisa), e um `RWFW__SECRET_KEY` vazio escondia o
`RWFW_SECRET_KEY` (agora para o boot). Dez escolhas foram feitas antes de escrevê-la:

- **as tabelas são LOGGED, e o commit assíncrono vale só nas gravações quentes** (o cache, os limites, a taxa e
  as vagas dos orçamentos). O ROADMAP previa `UNLOGGED`, mas uma tabela assim é esvaziada num crash, num
  failover e (no Neon) a cada reinício do compute, e não vai para a réplica. No spike, uma gravação LOGGED com
  `set_config('synchronous_commit', 'off', true)` no próprio comando fez 32 mil/s, contra 7 mil/s com o commit
  normal. Um crash perde só as últimas gravações, nunca a tabela. O estado durável dos orçamentos (reserva,
  acerto, pausa, disjuntor) grava com o commit síncrono;
- **o cache local de cada instância só tem prazo.** `state.cache.local()` guarda em memória o que vem de fora
  (JWKS, discovery do OIDC, preço do Stripe) e não é invalidado entre instâncias. A invalidação pelo barramento
  fica fora do R21;
- **o IP do cliente vem do `X-Forwarded-For` lido da direita, e loopback e redes privadas são proxies
  confiáveis por padrão**, como no Rails. `server.trusted_proxies` troca a lista. Quando o cliente não pode ser
  determinado, os limites por IP contam numa chave comum e mais frouxa, com um aviso;
- **o mod-auth passa a limitar login, cadastro e SSO, ligado por padrão.** No login, a trava estrita é por
  e-mail e IP juntos (5 tentativas em 15 min), e um teto frouxo por e-mail (100 por hora) segura o ataque
  distribuído. Assim ninguém tranca a conta de outra pessoa de um IP só. A config muda os números ou desliga;
- **o orçamento de saída é completo**: taxa (GCRA), pausa compartilhada pelo `Retry-After` do provedor, peso por
  chamada, disjuntor compartilhado com sonda, concorrência entre instâncias com lease renovado, e teto de custo
  por dia ou por mês num livro durável, que reserva antes da chamada e falha fechado;
- **os limites usam só o GCRA**: "N por período, com rajada B", uma linha por chave e o `Retry-After` exato. A
  cota de calendário ("12 por dia, zera à meia-noite") continua no app;
- **o login deixa de dizer, pelo tempo da resposta, quais e-mails têm conta**: o mod-auth confere um hash falso
  quando o e-mail não existe ou a conta não tem senha;
- **o cadastro continua dizendo se o e-mail já tem conta, mas com custo**: cada envio conta no limite por IP, a
  validação ao vivo do e-mail ganha um limite próprio, e a AUTH registra o vazamento;
- **o limitador antigo fica uma alpha depreciado.** O `security.rate_limit` continua valendo na alpha.22, já
  sobre o limitador novo, com o IP certo e o `Retry-After`, e um aviso no boot; o `RateLimiter` e o
  `rate_limit_middleware` ficam como estão, com `#[deprecated]`. Os três saem na alpha.23.

A spec passou por uma revisão adversarial antes de ir para a aprovação. Foram três leituras: os fatos (2
pontos que bloqueavam, 8 importantes, 19 menores), o encaixe no código (3, 11, 14) e os casos de falha
(2, 25, 13). Os sete pontos que bloqueavam eram cinco problemas, alguns achados por duas leituras:
- a trava só por e-mail deixava qualquer um trancar qualquer conta;
- o ramo `INSERT` dos UPSERTs não conferia nada: a primeira reserva do dia passava acima do teto, e um peso
  acima da rajada numa chave nova passava;
- um nome com ponto não chegava à config pela variável de ambiente nem pelo override;
- o `?` não convertia a recusa do orçamento na espera do job (os impls conflitavam);
- o discovery do OIDC guardado em JSON perdia o JWKS e derrubava o SSO.

Entre os importantes estavam:
- a corrida do "conferir antes, contar depois";
- o pool de conexões, sem prazo;
- o IPv4 mapeado em IPv6 e as formas do `X-Forwarded-For`;
- o `.stale`, que o `quick_cache` não faz como descrito;
- o acerto depois do vencimento da reserva;
- a devolução tardia da taxa;
- o lease que vence com a chamada em andamento;
- o `acquire` cancelado no meio.

O que a revisão achou já está no texto. As duas escolhas de política (a trava do login e o cadastro) foram
feitas com ela.

Item R21 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o relógio dos
testes) e usa o R19 (a espera do job que aguarda orçamento) e o R20 (a regra do fuso). O R31, o R34 e o R35
dependem dele.

## O que acontece hoje

Lido no código do rwfw (`main` em 2d5ea75) e dos apps em 13/12/2026. O levantamento dos apps, a pesquisa dos
sistemas maduros, a dos crates, o mapa do código, o spike e as três revisões estão em `~/trabalho/rwfw/r21/` e
`~/trabalho/rwfw/r21-spike/` (fora do repositório).

1. **O rwfw não tem cache.** Nenhum tipo, nenhuma tabela. O `reqwest` está no `Cargo.toml` do core sem uso no
   `src`.
2. **O único limitador** (`crates/rwfw-core/src/rate_limit.rs`) é um log deslizante por processo, um
   `HashMap<String, Vec<Instant>>` atrás de um `Mutex`, ligado por `security.rate_limit.enabled` (desligado por
   padrão, `config.rs:125-131`) e montado em `app.rs:483-494`, só para caminhos que começam com `/auth/`
   (`rate_limit.rs:65-69`):
   - a chave é o primeiro item do `X-Forwarded-For` (`:71-79`). Sem proxy, o cliente escreve o cabeçalho
     inteiro. Atrás do nginx com `$proxy_add_x_forwarded_for`, que acrescenta à direita, o primeiro item é o
     que o cliente mandou. Nos dois casos, um cliente que manda um valor diferente a cada pedido nunca é
     barrado. O Traefik, no padrão, apaga o cabeçalho de quem não é confiável antes de acrescentar o par, e aí
     o primeiro item é o certo;
   - sem o cabeçalho, todos caem na chave `"unknown"`. Sem proxy, 10 pedidos a `/auth/*` por minuto (o GET das
     páginas e a validação ao vivo contam) valem para o mundo inteiro, e um atacante tranca o login de todos;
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
   `use_cases/login_user.rs` → `strategies/local.rs:26-55`). E o login diz, pelo tempo, quais e-mails têm
   conta:
   - um e-mail inexistente e uma conta sem senha (só SSO) saem antes do `verify_password` (o Argon2 de
     `Argon2::default()`, `auth.rs:104-116`), e a resposta chega dezenas de milissegundos antes;
   - a mensagem é a mesma nos três casos. O `LoginUserUseCase` troca todo erro da estratégia por "Invalid email
     or password" (`use_cases/login_user.rs:42-48`), inclusive um erro do banco;
   - o Argon2 roda síncrono na thread do runtime.
6. **O OIDC busca o discovery e o JWKS do provedor a cada login.** `provider_metadata` é o `discover_async` do
   openidconnect, que busca os dois documentos. Ele roda no start e no callback (`strategies/oidc.rs:23-24,
   67-68, 227-232`), e o logout busca o discovery de novo (`:141-160`). São cinco GETs por login e logout, sem
   cache, e o `reqwest::Client` do mod-auth não tem prazo (`:234-238`).
7. **O `RWFW_SECRET_KEY` não chega ao `secret_key`.** A doc (`docs/REACTIVE.md:47`) e as mensagens
   (`config.rs:680, 688`) citam essa variável, mas a config entra por
   `Environment::with_prefix("RWFW").separator("__")` (`config.rs:486-488`). No `config` 0.14.1 isso só lê
   `RWFW__SECRET_KEY` (`env.rs:239-268`). Nenhum app define nenhuma das duas em produção.
8. **O R18, o R19 e o R20 deixaram pontas para cá:**
   - a invalidação do cache local pelo barramento (`r18-barramento.md:133`), agora fora do R21;
   - "o job consulta o limitador e faz `snooze` quando ele recusa" (`r19-fila.md:1834-1836`);
   - a poda do cache como schedule do core (`r20-agendador.md:124`).

   O `throttle` do R19 espaça o `run_at` de um tipo de job (um por período por chave, `rwfw_job_throttles`),
   não conta chamadas e não vale fora de um job.
9. **A manutenção só roda onde há worker com jobs registrados** (`jobs/worker.rs:66-71`,
   `jobs/registry.rs:158-161`). Um job ou schedule do core deixaria o registry não vazio em todo app: ligaria o
   worker e o vigia e acionaria o `refuse_without_worker` (`app.rs:580-591`) de quem usa `build()` sem
   `process::run`. O `maintain` recebe só o `Jobs` e a conexão (`jobs/maintenance.rs:162-170`).
10. **Uma migration do core pendente só aparece quando quebra.** Na alpha.21, até o `migrate`, todo enqueue
    falhou com `column "schedule" of relation "rwfw_jobs" does not exist`. O boot só confere a `rwfw_flash`
    (`app.rs:302-308`).

### Verificado

- **O GCRA num comando, no Postgres 16.15** (`rwfw-db-1`, banco descartável, peso 1): uma chave quente a 100/s
  com rajada 10, oito clientes por 10 s, aceitou **1008 em 9,98 s**, os 10 da rajada mais 998, sem falha.
  - Em mil chaves com o commit assíncrono no comando: 34 mil/s, 0,23 ms, 99,96% dos updates HOT, 120 kB de
    tabela (`fillfactor` 70, sem índice em `tat`).
  - O peso (`hit_n`) e o `retry_after` no `RETURNING` não foram medidos e entram nos testes.
- **O commit assíncrono num comando só.** `INSERT … SELECT … FROM (SELECT set_config('synchronous_commit',
  'off', true)) s ON CONFLICT …` fez 32,5 mil/s. O commit normal fez 7,3 mil/s, e o `BEGIN; SET LOCAL; INSERT;
  COMMIT` (quatro idas ao banco) fez 18,5 mil/s.
  - Em autocommit, a configuração some depois do comando (o `SHOW` volta `on`).
  - **Dentro de uma transação aberta, ela vale até o `COMMIT`**: por isso o cache e os limites nunca rodam na
    transação de quem chama.
  - Um CTE que ninguém referencia não roda; no `FROM`, o `set_config` roda.
  - Na escrita de 500 B do cache, a forma por comando fez 62% da UNLOGGED (32,5 mil/s contra 52,7 mil/s; a
    LOGGED com o commit assíncrono na sessão fez 53,2 mil/s). No limite, as duas empatam (34,4 contra 34,7
    mil/s).
  - Desligar o commit síncrono na sessão de um pool próprio seria mais rápido, mas vazaria para outras
    conexões com um PgBouncer em modo transação. 32 mil/s sobram para os apps.
- **A leitura do cache por PK** com `expires_at > statement_timestamp()`: 46,8 mil/s, 0,17 ms.
- **A conta do GCRA em Rust** bateu com o `governor` nas 20.000 chegadas aleatórias do spike dos crates (a
  decisão e o `retry_after`). A mesma conta, com peso 1, bateu no SQLite 3.50 com uma referência em Python.
- **Nenhum cache em memória aceita um relógio injetado.** No spike, o moka devolveu uma entrada de prazo 60 s
  2 min depois da gravação no relógio falso. O `Clock::mock` dele é `#[cfg(test)]` (a issue #522 e o PR #594
  estão abertos). O prazo passa a ser um dado da entrada (`expires_at` lido do `Clock` do rwfw).
- **O `quick_cache` 0.8.** O spike mediu o `remember` sem `.stale`: com 50 tarefas concorrentes, uma carga; com o
  relógio além do prazo, exatamente mais uma. A leitura da fonte mostrou três limites:
  - o `EntryAction::ReplaceWithGuard` tira a entrada durante a recarga (`shard.rs:1456-1492`), e quem chega
    espera a carga;
  - uma carga que falha passa para o próximo da fila (`sync_placeholder.rs:412-438`), e são N cargas em série;
  - um valor maior que a capacidade de um shard sai calado (`shard.rs:1229-1236`).

  Por isso o `.stale` e a carga única são do rwfw, e o `quick_cache` só guarda e despeja (seção 5).
- **Todos os apps compilam com Rust estável 1.98** (`rust:1-bookworm`, `dtolnay/rust-toolchain@stable`; o
  api-broker e o neodrive fixam 1.98). O `quick_cache` 0.8 pede 1.95.

## Quem usa

O levantamento completo está em `~/trabalho/rwfw/r21/pesquisa-apps.md`. Todos os apps rodam uma instância
hoje; a api-cloud da Vizzita (Node) planeja duas e depois três.

- **Contadores em Postgres escritos à mão.**
  - Três são um `INSERT … ON CONFLICT … WHERE n < max RETURNING`: o código de cadastro do Coffrebox
    (`codigo_de_cadastro.rs:270-279`), a cota diária por cliente do api-broker (`persistence/usage.rs:275`) e o
    OTP de assembleia do Node (`limite-compartilhado.ts:67-75`).
  - O cadastro do lettrebox é uma janela fixa com `CASE`, que conta também as recusas, e o Rust compara depois
    (`accounts/src/repository.rs:3346-3381`).
  - O lettrebox e o Node conferem várias dimensões de uma vez (IP, e-mail, conta). O lettrebox guarda IP e
    e-mail em claro.
- **IP do cliente.**
  - O Coffrebox tem o modelo a copiar: proxies em CIDR por `COFFREBOX_TRUSTED_PROXIES` e o XFF lido da direita
    (`api/src/ip_do_cliente.rs`), e o IPv6 agrupado por /64 (`api/src/rate_limit.rs:48-58`).
  - O Connect do api-broker confia numa lista de IPs exatos e lê o `X-Real-IP` (`connect_raspberry.rs:29,
    75-85, 200-207`), com o mesmo /64.
  - O lettrebox caiu para o `ConnectInfo` depois que o gate de segurança achou o XFF forjável.
- **Login sem limite.** Lettrebox, clia e neodrive deixam o `security.rate_limit` desligado. O Coffrebox tem um
  limitador próprio em memória com 18 escopos, que conta por instância. Nele, o 2FA conta só as falhas e trava
  a conta por 15 min.
- **Cache.**
  - O api-broker guarda o JWKS do IdP em memória por 300 s.
  - O lettrebox consulta o preço no Stripe a cada uso e guarda uma cópia numa coluna (`billing/src/
    plan_amount.rs:9-30`).
  - O mod-auth não guarda o discovery do OIDC.
  - O Node só tem `Map` com prazo, de 200 a 4096 entradas (um sem teto), sem invalidação entre instâncias.
  - O cache **pago** do api-broker (`broker.consultas_cache`) é uma tabela LOGGED e cifrada. Tem prazo fresco,
    prazo vencido e prazo negativo por recurso, e carga única entre réplicas por advisory lock. Dado caro ou
    durável fica na tabela do app, não no cache do framework.
- **Orçamento de saída.**
  - O Asaas do api-broker tem 1000 chamadas por hora no Postgres para todas as réplicas. Um 429 ou 403 com
    `Retry-After`/`RateLimit-Reset` grava um `bloqueado_ate` compartilhado (`pagamentos/src/politica.rs:5-31`,
    `asaas/mod.rs:101-143`).
  - Os documentos e veículos do api-broker têm teto de gasto diário e mensal em micros, reservado antes do
    HTTP (`broker_core/src/persistence/usage.rs:213-293`).
  - O Photon do Node tem 500 por dia no global e 20 por condomínio, devolvidos no rollback.
  - O Stalwart do lettrebox, a FIPE e as fontes grátis do api-broker ignoram o `Retry-After`.
  - Ninguém tem disjuntor. O custo de LLM no Node só é gravado depois da chamada.
- **Lição do incidente de 04/09/2026 da Vizzita:** um balde de 6/min passou a valer no `stream-auth`, o
  MediaMTX leu o 429 como falha de autenticação e nenhum stream do DEV abriu. Um limite só vale onde foi
  declarado.

## O que muda

### 1. O IP do cliente

```rust
use rwfw_core::client_ip::{ClientIp, Source};

async fn handler(ip: ClientIp) -> String {
    match ip.key() {
        Some(key) => format!("{} (chave {key})", ip.addr()),
        None => format!("cliente desconhecido ({:?})", ip.source()),
    }
}
```

**A leitura.** `ClientIp` é um extrator. Ele parte do endereço do socket (`ConnectInfo<SocketAddr>`).
- Todo endereço, o do socket e cada item do cabeçalho, passa por `IpAddr::to_canonical()`. Assim
  `::ffff:10.0.0.1` é `10.0.0.1` na conferência das faixas e na chave. Sem isso, um app que escuta em `::` (Fly.io,
  Railway) não reconheceria o próprio proxy, e todo cliente IPv4 cairia na mesma chave `::/64`.
- **Socket não confiável:** ele é o cliente (`Source::Socket`), e os cabeçalhos são ignorados. Se o pedido
  trouxe `X-Forwarded-For`, sai um `warn` uma vez por processo. É o sinal de um proxy de IP público (Cloudflare,
  um LB) que precisa entrar em `server.trusted_proxies`.
- **Socket confiável:** o extrator lê **todas** as linhas `X-Forwarded-For` do pedido, na ordem, juntas por
  vírgula. O `option forwardfor` do HAProxy acrescenta uma linha nova em vez de concatenar, e ler só a primeira
  devolveria o valor forjado.
  - Os itens são lidos da direita para a esquerda. Cada item aceita `ip`, `ip:porta`, `[ipv6]` e
    `[ipv6]:porta` (o Azure e a RFC 7239 escrevem assim).
  - Os itens confiáveis são pulados, e o primeiro que não é confiável é o cliente (`Source::Forwarded`).
- **Cliente desconhecido** (`Source::Unknown`, e `ip.key()` é `None`) em quatro casos:
  - não há socket;
  - o socket é confiável e não mandou o cabeçalho;
  - todos os itens são confiáveis;
  - o item onde estaria o cliente não é um endereço (`unknown`, lixo).

  O `ip.addr()` é então o último salto conhecido (o proxy), ou `0.0.0.0` sem socket. Um item inválido nunca
  faz o IP do proxy virar o do cliente.

**Os proxies confiáveis.**
- **Por padrão:** `127.0.0.0/8`, `::1`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`,
  `fc00::/7` e `fe80::/10` (a lista do Rails). Atrás do Traefik do Coolify, na rede do Docker, funciona sem
  configurar.
- **Onde o padrão erra:**
  - um cliente que fala direto com o app por uma rede privada consegue forjar o cabeçalho;
  - um NAT que parece proxy (Docker sem root, o `docker-proxy` acessado por IPv6, Kubernetes com
    `externalTrafficPolicy: Cluster`) não acrescenta cabeçalho nenhum. Aí o cliente fica desconhecido, e um
    `warn` uma vez por processo pede o `server.trusted_proxies` explícito.

  A doc (DISTRIBUTION e LIMITS) descreve os dois casos.
- **`server.trusted_proxies`** troca a lista inteira:
  - aceita uma lista ou um texto separado por vírgulas, como o `schedule.disabled` do R20
    (`RWFW__SERVER__TRUSTED_PROXIES=10.0.0.0/8,172.16.0.0/12`);
  - `[]` ou o texto vazio não confiam em ninguém. O boot recusa um item que não é IP nem CIDR;
  - quem lê é um leitor próprio, `AppConfig::trusted_proxies()`, que lê só essa chave. O `ServerConfig { host,
    port }` não muda: o `AppConfig::for_test`, o harness legado e a config de um app Tauri não têm a seção
    `server`, e um erro no campo novo não pode derrubar o `server()` (que, em erro, sobe calado em
    `0.0.0.0:3000`).
- **Só o `X-Forwarded-For` é lido**, nem o `X-Real-IP` nem o `Forwarded` (RFC 7239). O Traefik manda o
  `X-Forwarded-For` por padrão, e o nginx manda quando configurado (`proxy_set_header X-Forwarded-For
  $proxy_add_x_forwarded_for;`, uma linha que a DISTRIBUTION mostra). Um proxy que só manda o `X-Real-IP` (o do
  Connect do api-broker) precisa passar a mandar o XFF.

**A chave.** `ip.key()` devolve o IPv4 como está e agrupa o IPv6 por `limits.ipv6_prefix` (de 32 a 128, padrão
**56**). Um /64 costuma ser de um aparelho, mas um cliente costuma receber um /56 ou um /48 (o túnel do Hurricane
Electric dá um /48 de graça, uma VPC da AWS dá um /56). O express-rate-limit agrupa por /56 pelo mesmo motivo.

**Onde o extrator acha o cliente.** Um middleware do `build_app` lê o cliente uma vez por pedido e o põe nas
extensões, junto com o `Limiter`. O extrator e o `limits::layer` leem dali, e as contagens do `/health` são por
pedido. Isso funciona também no
`route_layer` de um módulo, cujo `Router<AppState>` não tem estado antes do `build_app`. Um router de fora do
`RwfwApp`, sem a extensão, responde 500 com a mensagem.

**`/health`** ganha `"client_ip": {"socket": n, "forwarded": n, "unknown": n}`, as contagens desde o boot. É
assim que o passo 2 do UPGRADING se confere.

**Sem proxy por perto.** O `rwfw-tauri` passa a servir com `into_make_service_with_connect_info`, e o
`TestApp::serve` também, os dois por `client_ip::direct(router)`, que marca o pedido. Os dois usam a lista
vazia quando a config não diz outra, porque o webview ou o
navegador em `127.0.0.1` é o próprio cliente. O `TestRequest` ganha `.from_ip(..)`, com `192.0.2.10`
(TEST-NET-1, não confiável) por padrão.

### 2. Declarar limites e orçamentos

Os limites e os orçamentos se declaram no código, como os schedules: cada um tem um nome único, e o boot confere
tudo.

```rust
// crates/modules/billing/src/limits.rs
use rwfw_core::limits::Limits;
use rwfw_core::schedule::Units;

pub fn declare(l: &mut Limits) {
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
        crate::limits::declare(l);
    }
}
```

- `Module::limits(&self, &mut Limits)` tem corpo vazio por padrão; `RwfwApp::limits(|l| ..)` declara no app. O
  `rwfw new module` gera um `src/limits.rs` com `pub fn declare(_l: &mut Limits) {}` e a chamada no `lib.rs`,
  como o `schedule::declare` do R20.
- **Nome:**
  - de 1 a 100 bytes, em segmentos `[a-z0-9_]+` separados por `.` (`auth.login.ip`);
  - nenhum segmento pode ser igual a um campo da config (a lista está na seção 13). Sem `-`, porque o nome
    precisa caber numa variável de ambiente;
  - é único entre limites e orçamentos. O prefixo `rwfw.` é do core, e o `auth.` é do mod-auth. Um nome
    repetido para o boot, com os dois módulos na mensagem.
- **Números:** limite de 1 a 1.000.000 e período de 1 s a 30 dias, com no máximo 1.000.000 por segundo. A
  rajada vai de 1 ao limite; o padrão é o próprio limite nos limites de taxa e 1 nos orçamentos.
- **Config por nome:** `limits.rates.<nome>` e `limits.budgets.<nome>` mudam os números de um declarado ou o
  desligam (`enabled: false`).
  - O crate `config` quebra toda chave em cada `.`, no ambiente e no override (`path/parser.rs:15-25`); só o
    YAML guarda a chave literal. Por isso a leitura **achata** os mapas aninhados de volta em nomes com ponto: um
    nó cujas chaves são todas campos é um limite, e o caminho até ele é o nome.
  - Assim, três formas dão o mesmo resultado: `"auth.login.ip": {enabled: false}` no YAML,
    `auth: {login: {ip: {enabled: false}}}` no YAML, e `RWFW__LIMITS__RATES__AUTH__LOGIN__IP__ENABLED=false` ou
    `TestAppBuilder::config("limits.rates.auth.login.ip.enabled", false)`.
  - Se o mesmo campo do mesmo nome aparece nas duas formas, vale a aninhada, que é a do ambiente e do override.
  - Um nó que mistura campos e nomes para o boot. Um nome na config que nenhum código declara também para o
    boot, o que pega o erro de digitação. Essa regra vale só no `build_app`; os comandos não a aplicam.
- Um limite desligado deixa tudo passar. Um orçamento desligado também, sem gravar nada.
- `state.limits.rate("x")` e `state.budgets.get("x")` com um nome que ninguém declarou é erro de programação:
  panic com a mensagem, que o primeiro teste mostra.

### 3. Limites de taxa

```rust
async fn export(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    state.limits.rate("billing.export.user").hit(&user.id.to_string()).await?;   // 429 quando passa
    // ...
}
```

**A API** (`Rate`, de `state.limits.rate(nome)`):

| método | faz |
|---|---|
| `hit(key)` | consome uma vaga: `Ok(Hit)` ou `Err(Limited)` |
| `hit_n(key, n)` | consome `n` (peso); `n` acima da rajada é recusado sem ir ao banco |
| `hit_ip(&ClientIp)` | `hit` pela `ip.key()`; o cliente desconhecido conta na chave comum (abaixo) |
| `check(key)` | só olha: `Err(Limited)` se um `hit` agora seria recusado, sem gastar |
| `reset(key)` | esquece a chave, inclusive a recusa guardada nesta instância |
| `Hit::undo()` | devolve este consumo, só a parte que ainda está à frente do relógio |

- **`Limited`** tem `name()` e `retry_after() -> Option<Duration>`:
  - `None` quer dizer que o pedido nunca passa (peso acima da rajada). Sai um `warn`, e o 429 não leva
    `Retry-After`;
  - o `?` vira `AppError::TooManyRequests`, que responde 429 em JSON com `Retry-After` em segundos arredondados
    para cima. Isso vale também quando o `Limited` chega dentro de um `anyhow::Error`, porque o
    `From<anyhow::Error>` do `AppError` passa a ser escrito à mão e procura o `Limited` na cadeia;
  - num job, o worker acha o `Limited` no erro e o job espera (seção 6).
- **Consumir antes, devolver no sucesso.** Um limite que conta tentativas consome antes de tentar (`hit`), e o
  sucesso faz `reset` ou `undo`. O padrão "conferir antes e contar depois da falha" deixa passar N tentativas
  em paralelo, porque nenhuma falha foi gravada quando as N conferem (o rate-limiter-flexible #374 deixou passar
  176 de 200). A doc mostra só o padrão certo. Um erro de infraestrutura, que não é tentativa, faz `undo`.
- **O `undo`** devolve `min(n·T, max(tat_tomado − agora, 0))`, onde `tat_tomado` é o `tat` que este `hit`
  gravou. Uma devolução que chega tarde, depois de outro ter consumido, não apaga a vaga dele.
- **Cliente desconhecido.** O `hit_ip` com `ip.key()` em `None` conta na chave `?` do mesmo limite, com o limite
  e a rajada multiplicados por 30 (20 por minuto viram 600). Sai um `warn` uma vez por processo, com a causa:
  sem socket ("serve with rwfw_core::process::run"), proxy confiável sem o cabeçalho, ou item inválido. Assim uma
  config esquecida não vira um balde de 20 por minuto para o mundo inteiro, nem passe livre.
- **Várias dimensões** (IP e e-mail): uma chamada por limite, cada um com seu nome. Dois limites nunca dividem
  uma chave, porque o nome faz parte dela. Isso evita a contagem dobrada do Rails #52957 e do Laravel #51967.
- **Chave sensível.** `.sensitive()` na declaração guarda a chave como HMAC-SHA256, em base64url, com uma
  subchave derivada do segredo do app (`HMAC(secret_key, "rwfw.limits")`, para não reaproveitar a chave que
  assina os tokens reativos).
  - O `secret_key` é lido direto, sem a derivação que os componentes reativos fazem em dev e teste.
  - Sem `secret_key`, a chave guardada é o SHA-256 do nome mais a chave. Isso é pseudônimo: uma lista de
    e-mails reverte um dump. O boot dá um `warn` em produção quando há limite sensível e não há segredo.
  - O loader passa a aceitar também o `RWFW_SECRET_KEY`, que a doc sempre citou (ver "O que acontece hoje",
    7). As duas variáveis com valores diferentes param o boot.
  - Trocar o segredo zera os contadores sensíveis. Num deploy rolante com dois segredos, a contagem se divide
    entre duas chaves. A doc diz isso.
- **Chave longa:** uma chave vazia é panic. Uma chave de mais de 200 bytes, ou que começa com `#`, é guardada
  como `#` mais o SHA-256 em base64url da chave inteira. A forma resumida nunca colide com uma chave guardada
  como está.
- **Rota inteira:** `limits::layer("api.ip", By::Ip)` é uma camada para `route_layer`, com `By::Ip` (o
  `hit_ip`) ou `By::User` (o id do `CurrentUser`; o anônimo cai no IP).
  - Conta todo pedido que chega à rota, menos a validação ao vivo (`precognition::is_precognitive`), e responde
    o 429 antes do handler.
  - Lê o `Limiter` das extensões do pedido (seção 1), então funciona no `route_layer` de um módulo.
- **O GCRA:** "N por período P, rajada B" dá o intervalo `T = P/N`. Cada chave guarda só o instante teórico da
  próxima vaga (`tat`).
  - Um `hit` de peso `n` passa se `max(tat, agora) + n·T ≤ agora + B·T`, e então `tat ← max(tat, agora) + n·T`.
  - Recusado, a espera é `tat + n·T − B·T − agora`.
  - Uma chave com `tat ≤ agora` equivale a uma chave ausente.
  - Uma chave nova passa pela mesma conta, porque o ramo `INSERT` do UPSERT também confere (seção 9).
- **Drivers** (`limits.driver`):
  - `database`: a tabela `rwfw_rate_limits`, entre todas as instâncias;
  - `memory`: por instância. Cada limite tem o seu mapa, com até `limits.memory_keys` chaves (100.000 por
    limite). Quando enche, só sai chave com `tat ≤ agora`, que equivale a ausente. Se todas estão ativas, vale a
    política do limite: `Fail::Closed` recusa a chave nova, `Fail::Open` deixa passar sem guardar. Uma chave
    ativa nunca é despejada, porque num limite de segurança despejar é falhar aberto, e um nome não despeja o
    outro;
  - `auto`: `database` no Postgres e `memory` no SQLite, onde uma gravação por pedido brigaria pela trava única
    do arquivo.
- **Recusa em memória:** depois de uma recusa do banco, a instância guarda `(nome, chave) → agora +
  min(retry_after, 5 s)`, pelo `clock::now()`, até 10.000 entradas. Até lá recusa sem ir ao banco: uma
  enxurrada numa chave barrada custa no máximo uma gravação a cada 5 s por instância. O `reset` limpa a entrada
  local; as outras instâncias soltam em até 5 s.
- **Banco fora** (inclusive um prazo estourado, seção 7):
  - `.on_error(Fail::Open)`, o padrão, conta em memória enquanto o banco não responde. Cada instância conta do
    zero, ou seja, até N vezes o limite. Sai um `warn` a cada 60 s;
  - `Fail::Closed` recusa com um `Limited` de motivo `Unavailable`, que responde 503 com `Retry-After: 1`.

### 4. O mod-auth

**Limites ligados por padrão**, declarados no `Module::limits` do mod-auth. Todos são `.sensitive()`, porque
IP é dado pessoal na LGPD:

| nome | conta | padrão | banco fora |
|---|---|---|---|
| `auth.login.ip` | todo `POST /auth/login` que passa a validação do formulário, pelo `ClientIp` | 20 por minuto | `Open` |
| `auth.login.email_ip` | cada tentativa, por e-mail em minúsculas e `ip.key()` juntos | 5 por 15 min | `Closed` |
| `auth.login.email` | cada tentativa, pelo e-mail em minúsculas | 100 por hora | `Closed` |
| `auth.register.ip` | todo `POST /auth/register`, antes da validação do formulário | 10 por 15 min | `Open` |
| `auth.register.check.ip` | a validação ao vivo do campo e-mail (`Precognition`) | 60 por minuto | `Open` |
| `auth.sso.ip` | o start de `/auth/sso/*` e o callback com `state` inválido | 30 por minuto | `Open` |

**O login:**
1. a validação do formulário (`#[input]`);
2. `hit_ip` no `auth.login.ip`;
3. `hit` no `auth.login.email_ip` e no `auth.login.email`, **antes** de conferir a senha. A vaga é tomada no
   UPSERT, então 50 tentativas simultâneas no mesmo e-mail conferem a senha no máximo 5 vezes;
4. a conferência da senha, fora do runtime (abaixo);
5. senha certa: `reset` do `email_ip` e `undo` do `email`, e o sucesso não conta no teto. Senha errada: as
   vagas ficam tomadas. Erro de infraestrutura: `undo` dos dois e 500.

Para isso a estratégia local passa a devolver um erro com tipo, `InvalidCredentials` ou `Infra`. Só o primeiro
vira "Invalid email or password" e conta; hoje até um erro do banco vira essa mensagem.

**O efeito.** De um IP só, o atacante tem 5 tentativas a cada 15 min por conta, e 20 por minuto no total. A
dona da conta, vinda de outro IP, não é barrada pelo que esse IP fez. Para trancá-la de qualquer lugar, o
atacante precisa de 100 tentativas por hora vindas de 20 IPs ou mais (cada IP faz no máximo 20 por hora numa
conta). O mesmo teto segura a adivinhação distribuída numa conta: 100 palpites por hora. Com o IP desconhecido,
a chave do `email_ip` leva `?` no lugar do IP, com o limite multiplicado por 30, e o teto por e-mail continua
valendo.

**A recusa.**
- O handler devolve `AppError::TooManyRequests` com o erro no campo `email`: "Too many sign-in attempts. Try
  again in N minutes.", ou em segundos quando falta menos de um minuto, sempre arredondado para cima.
- O `TooManyRequests` aceita erros de campo opcionais. Com eles, a resposta é o 429 com `Retry-After` e a
  extensão `ValidationFailed`. A camada das props compartilhadas já transforma isso num 303 de volta à página
  para um formulário (`view/shared.rs:150-173`), como a senha errada, e deixa o 429 JSON para os outros pedidos.
- Um limite `Closed` com o banco fora responde 503, e a página mostra "Sign-in is temporarily unavailable. Try
  again in a moment."

**O cadastro.**
- O `auth.register.ip` é contado por um extrator do mod-auth posto antes do `#[input]` na assinatura do
  handler. Ele conta todo envio, inclusive o formulário que não valida. Hoje o `email_is_free` responde dentro
  do extrator do formulário, antes do handler, e um `hit` no handler nunca rodaria para um e-mail já
  cadastrado. Recusado, devolve o `TooManyRequests` com o erro no campo `email`, e o formulário volta à página
  como no login. Um `limits::layer` responderia o 429 em JSON, que é o certo para uma API, mas não para um
  formulário de página. O pedido de validação ao vivo passa por esse extrator sem contar.
- A validação ao vivo do e-mail conta no `auth.register.check.ip`, dentro do `check` `email_is_free`. O
  `Authorize` dá acesso ao estado e às partes do pedido, e um `Err(AppError::TooManyRequests)` ali vira a
  resposta pelo `answer` (`input.rs:233-235`).
- O cadastro continua respondendo "Email already taken". A AUTH diz que o cadastro revela se um e-mail tem
  conta, e o limite só lhe dá custo.

**A enumeração pelo login.** Um e-mail sem conta e uma conta sem senha conferem a senha contra um hash Argon2
falso, uma constante PHC no binário com os parâmetros do `Argon2::default()`. Os três casos fazem o mesmo
trabalho e respondem "Invalid email or password". Sobram duas diferenças:
- a consulta que acha ou não a linha, de microssegundos, abaixo do ruído da rede;
- um usuário cujo hash foi feito com outros parâmetros.

**O Argon2 sai do runtime.** `rwfw_core::auth::verify_password_async` e `hash_password_async` rodam em
`spawn_blocking`, atrás de um semáforo do tamanho do número de CPUs. Com mais de 4 × CPUs esperando, respondem
`AppError::Unavailable` (503, `Retry-After: 1`) em vez de enfileirar sem fim. Cada conferência aloca 19 MiB e
leva dezenas de ms, e o hash falso estende esse custo a qualquer e-mail. As funções síncronas continuam.

**O OIDC.**
- O `provider_metadata` guarda o par (`CoreProviderMetadata`, `CoreJsonWebKeySet`) em
  `state.cache.local()`, com prazo de 1 h e `.stale(24.hours())`, e ao ler aplica `metadata.set_jwks(jwks)`.
  Guardado sozinho, o metadata voltaria com o JWKS vazio, porque o campo é `#[serde(skip)]` no openidconnect
  (`discovery/mod.rs:65-66`). Assim, um IdP fora do ar por um momento não derruba o login de quem já tinha os
  documentos.
- **A troca de chave do IdP.** Se a verificação do `id_token` no callback falha por um `kid` desconhecido ou
  pela assinatura, o mod-auth faz `forget` da entrada e busca de novo, uma vez. Isso acontece no máximo uma vez
  a cada 60 s por provedor, como fazem os clientes de JWKS. Sem isso, uma rotação no Keycloak derrubaria o SSO
  por até 25 h.
- O `reqwest::Client` do mod-auth ganha prazo de 10 s, e 5 s para conectar.
- `authorization_url` e `exchange_code` recebem o `&Cache`, e o stub `oidc_disabled.rs` muda junto.
- O `auth.sso.ip` recusado volta ao login com `with_error`, como os outros erros do SSO
  (`routes/sso/[provider]/start.rs:28-36`). O callback não é limitado de saída, porque o `code` do IdP é de uso
  único e se perderia; ele só conta um `state` inválido.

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
    .stale(1.hours())       // o vencido serve enquanto um recarrega, e quando a carga falha
    .await?;
```

**A API** (`Cache`, em `state.cache`; o mesmo tipo em `state.cache.local()`):

| método | faz |
|---|---|
| `get::<T>(key)` | `Option<T>`; vencido, ausente, ilegível ou banco fora é `None` |
| `put(key, &value, ttl)` | grava com prazo |
| `remember(key, ttl, \|\| async { .. })` | lê, ou carrega, grava e devolve; `.stale(d)` e `.load_timeout(d)` opcionais |
| `forget(key)` | invalida a chave |
| `forget_prefix(prefix)` | apaga as chaves que começam com o prefixo |
| `for_tenant(&scope)` | um `Cache` com as chaves do tenant do `Scope` |
| `local()` | o cache em memória desta instância, com a mesma API |

- **O prazo é obrigatório** e vai até `cache.max_ttl_secs` (30 dias por padrão); acima, é cortado, com um
  `debug`. Não existe entrada eterna: toda linha vence e sai.
- **`remember`** recebe uma carga que devolve `Result<T, E>`, com `E: Into<anyhow::Error>`, e devolve
  `anyhow::Result<T>`. O `?` funciona no handler e no job.
- **A carga é uma só por chave em cada instância.** As tarefas que pedem a mesma chave durante a carga esperam
  por ela e recebem o mesmo valor, ou o mesmo erro:
  - quem carregou recebe o próprio erro, e quem esperava recebe um `cache::LoadFailed` com a mensagem;
  - é uma tentativa por onda, não uma por tarefa em série;
  - a carga tem prazo (`.load_timeout(d)`, 30 s por padrão), e estourar o prazo é erro para todos;
  - um `Err` não grava nada.

  Entre instâncias, cada uma pode carregar uma vez por vencimento. Quem precisa de uma carga só entre réplicas
  (o dado pago) guarda na própria tabela, como o api-broker. O prazo que o `remember` grava é o `ttl` menos até
  10%, sorteado, para que as instâncias que carregaram juntas não vençam juntas. Com o relógio controlado do
  teste, não há sorteio.
- **`.stale(d)`:** a entrada vive `ttl + d`. Sem `.stale`, vencido é ausente.
  - Depois do `ttl`, a primeira tarefa da instância recarrega e espera a carga. As outras recebem o valor
    vencido na hora.
  - Se a carga falha, o vencido fica, quem recarregava também o recebe, com um `warn`, e ninguém recarrega
    durante `min(ttl/10, 30 s)`. Com o IdP fora do ar, isso dá uma tentativa por intervalo, não uma por pedido.
  - O `quick_cache` guarda um `Arc` do rwfw com o valor, os dois prazos e o estado da recarga. O
    `ReplaceWithGuard` dele não serve: tira a entrada durante a carga.
- **`Option<T>` é um valor como outro:** o `None` fica guardado pelo prazo (o cache negativo). Para um prazo
  menor no `None`, `get` e `put` à mão.
- **Os valores** vão em JSON (`serde_json`).
  - Um deploy rolante lê o valor da versão anterior: campo novo vem do `#[serde(default)]`, campo que sobra é
    ignorado.
  - Um valor que não lê mais como `T` é ausente (um `debug` com o tipo, sem a chave), e o `remember` grava por
    cima. Durante um deploy rolante com tipos incompatíveis, as duas versões gravam uma por cima da outra até o
    fim do deploy.
  - Um campo renomeado com `#[serde(default)]` é lido como o valor padrão, sem erro (um preço a 0). Quem muda o
    tipo ou o significado de um campo muda a chave (`"stripe:price:v2:pro"`). A doc diz isso.
- **Tamanho:** acima de `cache.max_value_kb` (1 MB por padrão), o valor não é gravado, com um `debug`, e o
  `remember` o devolve assim mesmo. Um valor de 50 MB não vai para o TOAST nem segura a linha.
- **As chaves:**
  - de 1 a 200 bytes, como estão. Acima disso, ou começando com `#`, vira `#` mais o SHA-256 da chave inteira,
    como nos limites. Uma chave vazia é panic;
  - o `forget_prefix` só encontra chaves guardadas como estão. A doc diz isso;
  - por padrão a chave é do app inteiro (tenant `''`). `for_tenant(&scope)` põe o tenant do `Scope` na coluna
    `tenant_id`, e dois tenants nunca leem a chave um do outro;
  - um `Scope` sem tenant (um job sem tenant, um contexto administrativo) no `for_tenant` é panic, para que o
    valor não caia no espaço global. A doc avisa: o que depende do tenant vai pelo `for_tenant`.
- **A invalidação.** O `forget` grava uma lápide curta, uma linha sem valor que vive 2 × o prazo de carga,
  em vez de apagar.
  - O `put` de um `remember` só grava se a carga começou depois da última gravação da chave (`written_at`).
    Uma carga lenta que começou antes do `forget` não grava o valor velho por cima, que é a falha clássica do
    cache-aside. O api-broker faz o mesmo com `WHERE obtido_em <= EXCLUDED.obtido_em`.
  - No `memory` e no `local()`, o `forget` marca as cargas em andamento daquela chave como descartáveis: elas
    devolvem o valor a quem pediu, sem guardar.
  - O `forget_prefix` apaga sem lápide, e a doc diz que uma carga em andamento pode regravar o valor velho. O
    `put` à mão grava sempre.
- **Depois do commit.** Num handler que muda dados na transação do pedido (`ScopedDb`), o `forget` vem depois
  de `db.commit().await?` (`scope/request.rs:239`). O commit do pedido só acontece na camada, depois do
  handler, e um `forget` antes dele deixa outro pedido recarregar o valor velho. A carga lê por `state.db`,
  nunca pela transação do pedido, que pode fazer rollback. A doc e a skill mostram os dois.
- **Nunca na transação de quem chama:** o cache tem um pool próprio (seção 7). Um `put` antes de um rollback
  fica gravado: grave depois do commit.
- **Erro do banco é ausente.** `get` devolve `None`, e `put` e `forget` não fazem nada, com um `warn` a cada
  60 s. O app nunca recebe erro do cache. Um `forget` que falha deixa o valor velho até o prazo, e o `warn` diz
  isso. Com o banco fora, o `remember` guarda o valor carregado na memória da instância pelo prazo (dentro do
  `cache.memory_mb`), para que um banco fora não transforme cada pedido numa carga.
- **Drivers** (`cache.driver`):
  - `database`: a tabela `rwfw_cache`, compartilhada;
  - `memory`: por instância, até `cache.memory_mb` (64 MB por padrão);
  - `auto`: `database` no Postgres e `memory` no SQLite;
  - o `local()` é sempre memória, até `cache.local_mb` (64 MB).

  A memória é um `quick_cache`, com peso por entrada igual a chave + valor + 96 bytes. Assim, 100 mil entradas
  `null` cabem no que o teto promete. O número de shards é fixado para que um shard comporte o
  `cache.max_value_kb`; senão, um valor acima de ~1/(4 × núcleos) do teto sumiria calado.
- **O que não vai para o cache:** dado pago ou que não se recalcula (vai numa tabela do app), sessão, e o que
  precisa ser invalidado em todas as instâncias ao mesmo tempo com o driver `memory` ou o `local()`.

**A limpeza.** Uma linha vencida nunca é lida, porque a leitura confere `expires_at`; a limpeza só devolve o
espaço.
- **Por gravação:** a cada 50 gravações, em média, a instância varre um lote de 500 linhas em ordem de chave, a
  partir de onde parou, e apaga as vencidas. A condição de vencida vai no `WHERE` de fora do `DELETE`, que a
  trava da linha confere de novo; assim, uma linha regravada entre a leitura e o `DELETE` fica.
- O `id` serial e o índice em `expires_at` ficam de fora: um índice numa coluna que muda a cada gravação mata
  o update HOT e inchou a tabela de 352 kB para 20 MB no benchmark da pesquisa.
- **No `maintain` do worker:** um lote por rodada para cada tabela, a partir do cursor, com orçamento próprio de
  2 s; a purga da fila continua com os 10 s dela. O `Jobs` passa a receber os handles do cache, dos limites e
  dos orçamentos, montados antes dele. Um app sem worker limpa pelas gravações. Nenhum job nem schedule do core
  é registrado.
- O mesmo vale para a `rwfw_rate_limits`, onde uma linha com `tat` passado equivale a uma ausente.
- `rwfw cache prune` varre tudo de uma vez.

### 6. O orçamento de chamadas de saída

```rust
use rwfw_core::budget::Outcome;

async fn cobrar(state: &AppState, http: &reqwest::Client, pedido: &Pedido) -> anyhow::Result<Cobranca> {
    let permit = state
        .budgets
        .get("asaas")
        .acquire()
        .cost(estimativa(pedido))      // obrigatório: o orçamento tem teto de custo
        .await?;                       // Err(Refused): pausa, disjuntor, taxa, vagas, teto ou banco
    let resposta = http.post(URL).json(pedido).send().await;
    let outcome = match &resposta {
        Ok(r) => Outcome::from_parts(r.status(), r.headers()),
        Err(_) => Outcome::Failed,     // timeout, conexão
    };
    permit.spent(custo_real(&resposta)).finish(outcome).await;   // antes de qualquer `?` na resposta
    Ok(resposta?.error_for_status()?.json().await?)
}
```

**Declaração** (`l.budget(nome)` no `Module::limits`). Cada controle é opcional, e um orçamento sem nenhum é
recusado no boot:

| controle | faz | onde fica |
|---|---|---|
| `.rate(n, período)`, `.burst(b)` | GCRA, com rajada padrão 1 (espaça as chamadas) | `rwfw_budgets.tat` |
| pausa, `.default_pause(d)`, `.max_pause(d)` | um `Outcome::RetryAfter(d)` pausa o orçamento para todas as instâncias; `d` vai até `max_pause` (15 min por padrão) | `rwfw_budgets.paused_until` |
| `.circuit(n, dentro, por)` | `n` falhas seguidas dentro de `dentro` pausam por `por`; depois da pausa, uma sonda | `rwfw_budgets.failures`, `probe_until` |
| `.concurrency(n)`, `.lease(d)` | até `n` permissões ao mesmo tempo entre instâncias, cada uma com lease (2 min por padrão), renovado enquanto a permissão vive | `rwfw_budget_slots` |
| `.spend_per_day(x)` ou `.spend_per_month(x)`, `.tz(..)`, `.reserve_for(d)` | teto de custo no dia ou no mês do fuso; a reserva vive `reserve_for` (1 h por padrão) | `rwfw_budget_spend` e `rwfw_budget_reservations` |

- O teto de custo fala de dia ou de mês, então segue a regra do R20 para o cron: exige `.tz(..)` ou
  `schedule.timezone`, e o boot recusa sem eles. `.tz("UTC")` escolhe o UTC.
- **A sonda do disjuntor.** Quando a pausa do disjuntor acaba, o primeiro `acquire` vira a sonda: só ele passa
  até chegar o resultado dele, ou até o lease. `Ok` fecha o disjuntor. `Failed` abre de novo por `por`. Sem
  isso, todos os que esperavam voltariam juntos contra um provedor que talvez ainda não tenha se recuperado.

**A permissão.** `acquire()` devolve um construtor:
- `.cost(x)`: a estimativa a reservar. É obrigatória num orçamento com teto: o `acquire` sem ela é panic, com a
  mensagem. Com estimativa 0, as chamadas em andamento quando o teto é cruzado passariam todas;
- `.weight(n)`: quantas vagas da taxa, 1 por padrão;
- `.partition(key)`;
- `.max_wait(d)`.

Ele passa pelos controles nesta ordem:
0. **Sem ir ao banco:** peso acima da rajada, ou custo acima do teto, é `Refused` com motivo `Impossible`. É
   erro de programação.
1. **Um `SELECT` da linha do orçamento** (pausa, sonda, taxa), sem gravar. Uma recusa aqui não toma nada, e o
   caminho comum da recusa não paga um fsync.
2. **A vaga de concorrência:** a primeira livre ou com lease vencido, com `SKIP LOCKED`. Se faltam linhas
   (apagadas à mão, perdidas num crash, `n` que subiu), o `acquire` cria as que faltam e tenta de novo, uma vez.
3. **A reserva de custo**, num comando só, com o commit síncrono. Entra se `gasto + reservado + estimativa ≤
   teto` e `gasto + reservado < teto`. O ramo do `INSERT` confere o mesmo, então a primeira reserva do período
   não passa acima do teto.
4. **A taxa e a pausa**, num UPSERT que só toma a vaga da taxa se o orçamento não está pausado nem em sonda
   alheia. A taxa vem por último: assim, no `acquire`, ela nunca precisa ser devolvida.

Uma recusa nos passos 2 a 4 desfaz com exatidão o que os anteriores tomaram: a vaga pelo `holder`, a reserva
pelo `id`. **O `acquire` é seguro contra cancelamento.** Ele cria um guarda antes do primeiro passo e registra
nele o que toma. Se o futuro é descartado antes de virar `Permit` (um `timeout` em volta, o cliente que fecha
a conexão), uma tarefa de fundo desfaz tudo. Sem isso, a vaga ficaria presa até o lease, e a reserva até
vencer.

**O `Permit`.**
- Guarda o `Clock` do `acquire`.
- Com concorrência declarada, renova o lease em segundo plano a cada `lease/3`, enquanto existe, como o
  heartbeat do R19. A renovação e a liberação conferem o `holder`.
- Se o lease se perdeu, a renovação para, e o `finish` dá um `warn` ("the lease of budget `x` expired before
  finish") em vez de liberar a vaga de outro. A doc pede um `.lease(d)` maior que o timeout do cliente HTTP.

O `Permit` termina com `finish(outcome)`:
- `Outcome::Ok`: zera as falhas seguidas e, se era a sonda, fecha o disjuntor (`info`);
- `Outcome::Failed`: conta uma falha; na `n`-ésima dentro da janela, pausa por `por`, com um `warn`;
- `Outcome::RetryAfter(d)`: `paused_until = max(paused_until, agora + min(d, max_pause))`, para todas as
  instâncias, com um `warn`. Se `d` foi cortado, o `warn` diz isso;
- `.spent(x)` antes do `finish` acerta o custo real pela linha da reserva, que sai devolvendo o valor ainda
  reservado: `reserved −= valor` e `spent += x`. Se a reserva já venceu e foi cobrada pela estimativa, só a
  diferença `max(x − estimativa, 0)` soma no período dela, com um `warn`. Sem `.spent`, vale a estimativa;
- o acerto pode passar do teto em até (custo real − estimativa), e o `acquire` seguinte é recusado. A doc diz
  isso. Um teto que baixa no meio do período vale na próxima reserva, e as reservas já feitas seguem;
- o `finish` devolve a vaga de concorrência.

**`Outcome::from_parts(status, headers)`** decide pela resposta:
- 429 é `RetryAfter`, pelo cabeçalho ou, sem ele, pelo `default_pause` (60 s);
- 503 com `Retry-After` é `RetryAfter`. Um 503 sem o cabeçalho é `Failed`: é o LB do provedor com um backend
  ruim, transitório, e pausar o orçamento inteiro por ele seria exagero;
- 500, 502 e 504 são `Failed`; o resto é `Ok`.

O `rwfw_core::budget::retry_after(&headers)` lê o cabeçalho à parte, em segundos ou em data HTTP. Um provedor
que sinaliza de outro jeito (o Asaas com 403 e `RateLimit-Reset`) usa o `Outcome::RetryAfter(d)` à mão, como a
doc mostra.

**Os outros fins.**
- **`permit.cancel()`:** a chamada não aconteceu. Devolve a vaga de concorrência e a reserva (se ainda
  existe; se não, não devolve nada). Da taxa, devolve só a parte que ainda está à frente do relógio, como o
  `Hit::undo`, para que uma devolução tardia não apague a vaga de quem veio depois.
- **Soltar o `Permit` sem `finish`** cobra a estimativa e solta a vaga, numa tarefa de fundo com o `Clock` do
  `acquire` (`Handle::try_current()`; sem runtime, o lease e a reserva vencem sozinhos). Não mexe no disjuntor:
  contar como `Ok` zeraria as falhas a cada erro de rede que sai por um `?`. Sai um `debug`. A doc mostra o
  `finish` antes de qualquer `?` na resposta.
- **Um processo que morre** com permissões abertas perde as vagas até o lease vencer. As reservas são cobradas
  pela estimativa quando vencem: o teto falha fechado.

**`Refused`** tem `reason()` e `retry_at()`:

| motivo | `retry_at` |
|---|---|
| `Paused`, `Circuit` | o fim da pausa ou da sonda |
| `Rate` | a próxima vaga |
| `Concurrency` | `agora + duração média das permissões × recusas recentes / n`, ±50%, entre 1 s e 60 s (medido na instância) |
| `Spend` | o início do próximo dia ou mês no fuso, mais 0 a 5 min sorteados |
| `Unavailable` | nenhum (banco fora) |
| `Impossible` | nenhum (peso acima da rajada, custo acima do teto) |

Num job, a recusa por `Rate` ganha ainda `+ sorteio(0, T × k)`, onde `k` é o número de recusas recentes do
orçamento nesta instância, até 5 min. Assim, 500 jobs recusados voltam espalhados ao longo da taxa, em vez de
todos no mesmo instante, com 499 recusados de novo.

**No job.** O worker procura o `Refused` (e o `Limited`) na cadeia do erro, com `downcast_ref`, que atravessa o
`.context()`. O `?` de uma função `anyhow::Result`, ou o `From` genérico do `JobError` (`jobs/mod.rs:740`),
transforma a recusa num erro comum, e um `From<Refused> for JobError` próprio não compila (E0119). Por motivo:
- `Paused`, `Circuit`, `Rate`, `Concurrency`, `Spend`, e o `Limited` com `retry_after`: o job volta para a fila
  em `retry_at`, **sem gastar tentativa e sem contar nos `max_snoozes`**. O backoff crescente do GoodJob levou
  uma espera de 5 s a 3 h (#1353). É o caminho `back_later(.., give_back)` que já existe;
- `Unavailable`: erro comum, que gasta tentativa e segue o backoff;
- `Impossible`, e o `Limited` sem `retry_after`: `fatal`, com o motivo.

`JobError::wait_until(at)` também existe à mão. Cada espera soma na coluna `waits` do job. Passando de
`jobs.max_waits` (10.000), o job morre com o motivo, para que uma espera que nunca passa não vire um laço sem fim
nem fique sem alarme.

**No request.**
- `.max_wait(d)`: na taxa, o `acquire` toma a vaga futura se ela cai dentro de `d`, dorme no próprio processo
  até ela e segue sem tomar de novo. Na pausa, no disjuntor e na concorrência, dorme até o `retry_at` se ele
  cai dentro de `d` e tenta de novo, até `d`. O teto, o banco fora e o impossível não esperam.
- Sem `max_wait`, ou passando dele, o `?` responde 503 com `Retry-After` (`AppError::Unavailable`). O
  `Impossible` responde 500.
- No relógio controlado dos testes, o `acquire` nunca dorme: devolve a recusa.

**Partição e mais de um orçamento.**
- `.partition(key)` dá a cada chave (o tenant, o condomínio) uma linha própria de cada controle.
- Para um teto por tenant e outro global, dois orçamentos. `state.budgets.acquire_all([..])` ordena os
  orçamentos pelo nome, toma nessa ordem e, se um recusa, cancela os anteriores. Com `max_wait`, solta o que
  tomou antes de esperar, para que dois `acquire_all` em ordens diferentes não segurem uma vaga cada um
  esperando a outra.
- O `Permits` tem `spent`, `finish` e `cancel`, que valem para todos. `permits.into_vec()` entrega cada
  `Permit`, para quando o resultado de um não vale para o outro (um 429 do limite por tenant não deve pausar o
  global).

**Banco fora:** o orçamento falha fechado (`Unavailable`). É a escolha certa para dinheiro e cota externa; quem
prefere chamar sem orçamento trata o `Unavailable`.

**Durabilidade.**
- O commit assíncrono vale só na taxa e nas vagas. Um crash perde a tomada de algumas vagas, ou seja, deixa
  passar algumas chamadas a mais.
- A reserva, o acerto, o `cancel`, a pausa e o disjuntor gravam com `set_config('synchronous_commit', 'on',
  true)` explícito no comando. Assim continuam síncronos mesmo num banco com `ALTER DATABASE … SET
  synchronous_commit = off`.
- Um commit síncrono posterior leva junto os assíncronos anteriores, porque o WAL é sequencial.

**Os números** vêm da declaração e mudam pela config (`limits.budgets.asaas.rate: 2000`). A concorrência vale
pela config de cada instância: num deploy rolante, uma pode usar `slot < 2` e a outra `slot < 4`.

### 7. Conexões, prazos e o banco fora

- **Um pool próprio.** O cache, os limites e os orçamentos usam um pool só deles:
  - no Postgres, `database.service_connections`, 4 por padrão, aberto na primeira vez que é usado, feito
    pelo mesmo `pools::make` do worker (o mesmo papel e as mesmas opções);
  - o código do app nunca recebe esse pool. Um `BEGIN` ou um `SET` que o app deixe numa conexão do pool dele
    não chega ao cache, e uma chave quente esgota este pool, não o do app;
  - num pool compartilhado, 16 pedidos dentro de `state.db.begin()` chamando o cache seguravam uma conexão cada
    e pediam outra, e ninguém andava até o timeout de 8 s;
  - são até 4 conexões a mais por instância. O mod-auth as abre no primeiro login.
- **Um prazo por operação.**
  - `lock_timeout` de 200 ms no mesmo `FROM` do `set_config` do commit;
  - prazo total de 1 s no cache e nos limites, e de 5 s nos orçamentos, com `lock_timeout` de 1 s;
  - passar do prazo é uma falha do banco. "Erro do banco é ausente" só ajuda se o erro chega rápido; sem prazo,
    cada `hit` esperaria os 8 s do pool;
  - **o pool frio** (o primeiro uso, ou depois de as conexões vencerem por ociosidade) tem 5 s, porque precisa
    abrir a conexão. Um banco carregado, ou um Neon que acorda, leva mais de 1 s para aceitá-la, e com o prazo
    curto o primeiro login depois do deploy cairia na memória. Visto na implementação: com duas suítes do
    Postgres ao mesmo tempo, o `ConnectionAcquire(Timeout)` de 1 s derrubava os limites para a memória.
- **Um disjuntor local.** Depois de uma falha, o serviço não tenta o banco por 5 s:
  - o cache dá ausente;
  - os limites seguem o `Fail` de cada um;
  - os orçamentos dão `Unavailable`.

  O `/health` mostra esse estado.
- **SQLite.** Os serviços usam o pool do app (uma conexão), como o worker, sob o mesmo prazo de 1 s. Uma
  conexão própria seria outro banco no `sqlite::memory:` dos testes, e a trava de escrita é do arquivo, então
  ela não resolveria tudo:
  - um orçamento (sempre no banco), ou um cache ou limite com `driver: database`, chamado dentro de uma
    transação que já gravou, espera 1 s e falha;
  - a doc e a skill dizem: no SQLite, nunca dentro de uma transação de escrita;
  - o `auto` do cache e dos limites é `memory` no SQLite.
- **Tabela ausente** (o `migrate` não rodou):
  - o cache dá ausente;
  - os limites seguem o `Fail`, e por isso o login do mod-auth responde 503 até o `migrate`;
  - os orçamentos dão `Unavailable`.

  Cada um com o `warn` "the table rwfw_x is missing: run `migrate`" (seção 16).

### 8. O esquema

Uma migration do core, `202612140001_create_rwfw_cache_and_limits`, com as versões Postgres e SQLite e o down.
- No Postgres, `public.` explícito, como as tabelas da fila e do agendador.
- Nenhuma tabela tem RLS. A `rwfw_cache`, a única com `tenant_id`, entra na lista de isenções do
  `assert_tenant_tables_protected` (`QUEUE_TABLES`, `testing/tenant_guard.rs:46`, que passa a ter 4 nomes).
- Os grants do `runtime_role` e do papel sem escopo vêm sozinhos (`scope/role.rs:221-238`). Como não há
  `TRUNCATE`, o `clear` é `DELETE`.

```sql
CREATE TABLE public.rwfw_cache (
    tenant_id   TEXT COLLATE "C" NOT NULL DEFAULT '',
    key         TEXT COLLATE "C" NOT NULL,
    value       BYTEA,                     -- NULL: a lápide do forget
    written_at  TIMESTAMPTZ NOT NULL,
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
    tat          TIMESTAMPTZ NOT NULL DEFAULT 'epoch',
    allowed      BOOLEAN NOT NULL DEFAULT TRUE,
    paused_until TIMESTAMPTZ,
    pause_reason TEXT,                      -- 'retry_after' ou 'circuit'
    probe_until  TIMESTAMPTZ,               -- a sonda do disjuntor
    failures     INTEGER NOT NULL DEFAULT 0,
    failed_at    TIMESTAMPTZ,               -- o início da janela das falhas
    PRIMARY KEY (name, partition)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_slots (
    name        TEXT COLLATE "C" NOT NULL,
    partition   TEXT COLLATE "C" NOT NULL DEFAULT '',
    slot        INTEGER NOT NULL,
    holder      UUID,
    lease_until TIMESTAMPTZ NOT NULL DEFAULT 'epoch',
    PRIMARY KEY (name, partition, slot)
) WITH (fillfactor = 70);

CREATE TABLE public.rwfw_budget_spend (
    name         TEXT COLLATE "C" NOT NULL,
    partition    TEXT COLLATE "C" NOT NULL DEFAULT '',
    period_start DATE NOT NULL,             -- o dia, ou o dia 1 do mês, no fuso do orçamento
    spent        BIGINT NOT NULL DEFAULT 0 CHECK (spent >= 0),
    reserved     BIGINT NOT NULL DEFAULT 0 CHECK (reserved >= 0),
    cap          BIGINT NOT NULL,           -- o teto da última reserva, para os comandos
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

ALTER TABLE public.rwfw_jobs ADD COLUMN waits INTEGER NOT NULL DEFAULT 0;
```

- Só as chaves primárias têm índice nas quatro tabelas quentes, e nenhuma coluna indexada muda num update: os
  updates podem ser HOT.
- "Há muito tempo" é `'epoch'` (1970), e `0` no SQLite: o `'-infinity'` não vira `DateTime` no sqlx, e o
  menor `i64` estouraria a conta do GCRA.
- O `COLLATE "C"` põe as chaves em ordem de bytes, que é a ordem da faixa do `forget_prefix` (seção 9).
- As `CHECK` do gasto tornam visível um erro de programação no acerto, como uma devolução em dobro.
- **A coluna `waits`** só é gravada pelo caminho da espera do worker; o enqueue não a escreve. É a lição da
  alpha.21: um binário novo com o esquema velho só falha ao esperar, nunca ao enfileirar.
- **No SQLite**, as mesmas tabelas, com três diferenças:
  - os instantes em `INTEGER` de **microssegundos** desde 1970, para que a conta do GCRA fique em inteiros
    sem arredondar o `T` a zero (com 1.000.000 por segundo, `T` é 1 µs);
  - o `DATE` é texto `AAAA-MM-DD`;
  - sem `COLLATE "C"` nem `fillfactor`. O `BINARY` do SQLite já compara bytes.

  É uma exceção à convenção do `Sql::time` (texto RFC 3339 com ms, `sql/mod.rs:60-65`), que a spec registra pelo
  motivo da conta.
- A `rwfw_budget_spend` guarda 400 dias. O `maintain` apaga os períodos mais velhos, as vagas livres e as
  linhas de `rwfw_budgets` de partições paradas há 7 dias (sem pausa, sem falha, `tat` passado). Sem worker,
  essas tabelas só crescem com as partições novas, e `rwfw limits prune` as limpa.

### 9. O SQL

**O instante.** `{now}` é `COALESCE($clock::timestamptz, statement_timestamp())`: o relógio do teste quando
está controlado, senão a hora do banco, uma só para todas as instâncias. É o mesmo regime da fila
(`jobs/driver/postgres.rs:15-18`). O `now()` não serve, porque fica parado no início de uma transação longa.

**O commit e a trava.** `{async}` é o `FROM (SELECT set_config('synchronous_commit', 'off', true),
set_config('lock_timeout', '200ms', true)) s`, e `{sync}` o mesmo com `'on'` (e `'1s'` nos orçamentos). Os
intervalos vão por `make_interval(secs => $x::float8)`, como na fila (`jobs/driver/postgres.rs:733-738`). O
`sql!` não liga `interval`.

**O `hit`** (`$t` é o intervalo `T` em segundos, `$n` o peso, `$b` a rajada):

```sql
INSERT INTO public.rwfw_rate_limits AS r (name, key, tat, allowed)
SELECT $1, $2, {now} + make_interval(secs => $n * $t), TRUE {async}
WHERE $n <= $b                                             -- o ramo do INSERT também confere
ON CONFLICT (name, key) DO UPDATE SET
  allowed = GREATEST(r.tat, {now}) + make_interval(secs => $n * $t) <= {now} + make_interval(secs => $b * $t),
  tat = CASE WHEN GREATEST(r.tat, {now}) + make_interval(secs => $n * $t)
                  <= {now} + make_interval(secs => $b * $t)
             THEN GREATEST(r.tat, {now}) + make_interval(secs => $n * $t) ELSE r.tat END
RETURNING allowed, tat, GREATEST(tat + make_interval(secs => ($n - $b) * $t) - {now}, INTERVAL '0') AS retry_after;
```

- O predicado do `ON CONFLICT … DO UPDATE` só filtra o update, nunca o insert. Por isso o insert leva o próprio
  `WHERE`; zero linhas devolvidas é recusa. O Rust recusa `n > b` antes, e o `WHERE` é a defesa.
- O `SET` lê a linha antiga, e a trava da linha do `ON CONFLICT` serializa os `hit` de uma chave. O `RETURNING`
  devolve a versão que este comando gravou, ou seja, a decisão dele.
- Toda chamada, aceita ou recusada, atualiza a linha: a recusa grava `allowed = false` com o mesmo `tat`, em
  update HOT. A recusa em memória poupa as repetições.
- O `check` é um `SELECT` com a mesma conta, sem gravar. O `reset` é um `DELETE`. O `undo` é
  `tat = tat − make_interval(secs => LEAST($n * $t, GREATEST(EXTRACT(EPOCH FROM $tat_tomado - {now}), 0)))`.
- No SQLite, o `INSERT … SELECT … ON CONFLICT` precisa de um `WHERE` antes do `ON CONFLICT`, que aqui já existe
  (`jobs/driver/sqlite.rs:1-5`).

**O cache:**
- o `get` devolve sempre uma linha, com a hora do banco, que vira o início da carga do `remember`:
  `SELECT {now}, c.value, c.fresh_until > {now} FROM (SELECT 1) one LEFT JOIN public.rwfw_cache c ON
  c.tenant_id = $1 AND c.key = $2 AND c.expires_at > {now}`. Um `value` nulo (lápide) é ausente;
- o `put` é um `INSERT … SELECT … {async} ON CONFLICT (tenant_id, key) DO UPDATE SET value, written_at =
  {now}, fresh_until, expires_at`. O do `remember` leva ainda `WHERE rwfw_cache.written_at < $inicio_da_carga`;
- o `forget` é o mesmo UPSERT com `value = NULL` e prazo de 2 × o prazo de carga;
- o `forget_prefix` é `DELETE … WHERE tenant_id = $1 AND key >= $p AND key < $p_seguinte`. O `$p_seguinte` é o
  prefixo com o último byte incrementado, calculado em Rust. É uma faixa indexável nos dois bancos, que não
  precisa de escape. O `LIKE` ignoraria maiúsculas no SQLite e não usaria o índice num plano genérico do
  Postgres;
- a varredura: `DELETE … WHERE (tenant_id, key) IN (SELECT … WHERE (tenant_id, key) > $cursor ORDER BY 1, 2
  LIMIT 500) AND expires_at <= {now}`.

**O orçamento:**
- **a leitura** do passo 1 é um `SELECT` da linha `(name, partition)`, com a conta do GCRA, a pausa e a sonda;
- **a vaga:** `UPDATE … SET holder = $id, lease_until = {now} + $lease {async} WHERE (name, partition,
  slot) = (SELECT … WHERE slot < $n AND lease_until <= {now} ORDER BY slot LIMIT 1 FOR UPDATE SKIP LOCKED)
  RETURNING slot`. Sem linha: `SELECT count(*)` e, se faltam, `INSERT … SELECT generate_series(0, $n − 1) …
  ON CONFLICT DO NOTHING`, e tenta de novo. A renovação e a liberação levam `AND holder = $id`;
- **a reserva**, num comando só, com `{sync}`:

  ```sql
  WITH take AS (
    INSERT INTO public.rwfw_budget_spend AS s (name, partition, period_start, spent, reserved, cap)
    SELECT $1, $2, $period, 0, $x, $cap {sync}
    WHERE $x <= $cap
    ON CONFLICT (name, partition, period_start) DO UPDATE SET reserved = s.reserved + $x, cap = $cap
      WHERE s.spent + s.reserved + $x <= $cap AND s.spent + s.reserved < $cap
    RETURNING 1)
  INSERT INTO public.rwfw_budget_reservations (id, name, partition, period_start, amount, expires_at)
  SELECT $id, $1, $2, $period, $x, $now + $reserve_for FROM take
  RETURNING id;
  ```

- **o acerto:** `WITH r AS (DELETE FROM rwfw_budget_reservations WHERE id = $id RETURNING amount,
  period_start) UPDATE rwfw_budget_spend SET reserved = reserved − r.amount, spent = spent + $x FROM r WHERE …`.
  Sem linha em `r`, um segundo comando soma `GREATEST($x − $estimativa, 0)` no período da reserva;
- **a cobrança das reservas vencidas:** `WITH d AS (DELETE … WHERE expires_at <= $now RETURNING …)` e um
  `UPDATE` do gasto com a soma por período. Mover de `reserved` para `spent` não muda a soma, então o teto não
  depende de quando isso roda. Roda no `maintain` e a cada ~50 reservas;
- **a ordem das travas** é sempre a reserva antes do gasto. O acerto e a cobrança seguem essa ordem, e a
  reserva só trava o gasto, porque a linha de reserva que ela insere é nova. Um 40P01 (deadlock) é repetido uma
  vez;
- **a taxa e a pausa** (passo 4) são o UPSERT do GCRA sobre a `rwfw_budgets`. A condição soma
  `(paused_until IS NULL OR paused_until <= {now})` e a sonda. Quando a pausa que acabou era do disjuntor, o
  mesmo comando grava `probe_until = {now} + $lease`. O comando devolve `allowed`, `tat`, `paused_until` e
  `probe_until`;
- **o `finish`, a pausa e o disjuntor** são `UPDATE`s curtos na linha do orçamento, com `{sync}`.

### 10. Tempo

- O driver `database` usa o `{now}` acima; o `memory` e o `local()` usam `clock::now()`. Nos dois casos, o
  `travel` do teste move os prazos, as janelas e as pausas.
- **O período do teto** é calculado em Rust, com o tzdata embutido (o do R20), a partir do relógio do app
  (`clock::now()`). Esse mesmo instante vai como `$now` na reserva e no acerto: uma fonte só para o livro.
  - Instâncias com relógios a segundos de distância podem pôr uma reserva feita na virada do dia no dia
    vizinho, e isso é aceito.
  - A meia-noite que não existe (o horário de verão que começa às 00:00) segue a regra do R20.
- O `statement_timestamp()` marca a chegada do comando, antes da espera pela trava da linha. A decisão fica mais
  conservadora. Quando quem segurava a trava apagou a linha (a varredura, um `reset`), a vaga é posta um pouco
  no passado, o que é aceitável.
- Nenhum `Instant` e nenhum timer do tokio decide prazo. O `max_wait` dorme pelo `tokio::time::sleep` só com o
  relógio do sistema; no relógio controlado, devolve a recusa.
- O `Permit`, o guarda do `acquire`, a renovação do lease e a varredura disparada por gravação levam o `Clock`
  de quem os criou (`Clock::scope`). Num teste que fez `travel`, eles usam o relógio do teste, não a hora do
  sistema.

### 11. Observabilidade, `/health` e logs

- Logs nos targets `rwfw::cache`, `rwfw::limits` e `rwfw::budget`, com os campos `limit.name` e `budget.name`.
  **Nenhum log leva a chave** de um limite nem de uma entrada do cache: uma chave costuma conter e-mail, IP ou
  id.
- **`warn`:**
  - o banco que falha, no máximo um a cada 60 s por serviço;
  - a tabela ausente;
  - a pausa por `Retry-After`, e o corte pelo `max_pause`;
  - o disjuntor que abre;
  - a reserva recusada pelo teto, uma vez por período e orçamento;
  - o acerto depois do vencimento;
  - o lease perdido;
  - a carga do `.stale` que falhou;
  - o cliente desconhecido e o XFF ignorado, uma vez por processo cada;
  - o limite sensível sem `secret_key` em produção.
- **`info`:** o disjuntor que fecha (a sonda que deu `Ok`).
- **`debug`:**
  - cada recusa de limite (um `info` por recusa inundaria o log num ataque);
  - o valor que não lê, o valor grande demais e o prazo cortado;
  - o `Permit` solto sem `finish`.
- **`/health`** ganha:
  - `"client_ip": {"socket": n, "forwarded": n, "unknown": n}`;
  - `"cache": {"driver": "database", "failing": false}`;
  - `"limits": {"driver": "database", "failing": false}`;
  - `"budgets": {"failing": false}`.

  Tudo é lido de estado em memória, sem consulta ao banco. `failing` é verdadeiro enquanto o disjuntor local do
  serviço está aberto (seção 7).
- **WAL.** Uma gravação LOGGED por pedido (um `limits::layer` numa rota pública, a camada depreciada em todo
  `/auth/*`) gera WAL contínuo: arquivamento, PITR, banda da réplica e, numa publicação `FOR ALL TABLES` (CDC),
  um evento por pedido. A doc lista as seis tabelas a tirar de uma publicação.

### 12. Comandos

No padrão do `rwfw jobs` e do `rwfw schedule` (`__rwfw cache:x`):

| comando | faz |
|---|---|
| `rwfw cache clear [--prefix P] [--tenant T]` | apaga do driver `database` |
| `rwfw cache prune` | varre e apaga as vencidas |
| `rwfw limits show [<nome>]` | os nomes com chaves na tabela, quantas ativas e quantas barradas |
| `rwfw limits reset <nome> [<chave>]` | apaga uma chave, ou todas do limite |
| `rwfw limits prune` | varre a `rwfw_rate_limits` e as tabelas dos orçamentos |
| `rwfw budgets show <nome> [--partition P]` | a pausa, as falhas, a sonda, as vagas ocupadas e o gasto do período atual e do anterior, com o teto |
| `rwfw budgets resume <nome> [--partition P]` | tira a pausa e zera as falhas |

- **Os comandos leem as tabelas, não as declarações.** Eles rodam antes de o app ser montado
  (`process.rs:117-131`), e os limites declarados no `RwfwApp::limits` só existem no `build_app` do app.
  - O `reset <nome> <chave>` calcula todas as formas que a chave pode ter: como está, resumida e com o HMAC
    pelo `secret_key` da config. E apaga as que achar.
  - O `budgets show` mostra o teto pela coluna `cap`, gravada a cada reserva.
- Com o driver `memory` (o `auto` no SQLite), o comando avisa que não alcança o processo vivo.
- Os arquivos: `cache/admin.rs`, `limits/admin.rs` e `budget/admin.rs`, com o `COMMANDS` de cada um.

### 13. Configuração

```yaml
server:
  trusted_proxies: ["10.0.0.0/8", "172.16.0.0/12"]   # troca a lista padrão; [] ou "" não confia em ninguém

database:
  service_connections: 4   # o pool do cache, dos limites e dos orçamentos (Postgres)

cache:
  driver: auto             # auto | memory | database
  memory_mb: 64            # teto do driver memory
  local_mb: 64             # teto do cache.local()
  max_ttl_secs: 2592000    # 30 dias
  max_value_kb: 1024

limits:
  driver: auto             # auto | memory | database (os limites de taxa; os orçamentos são sempre do banco)
  memory_keys: 100000      # por limite
  ipv6_prefix: 56
  rates:
    "auth.login.ip": { limit: 50 }           # muda só o que diz
    auth:
      register:
        ip: { enabled: false }               # o mesmo que "auth.register.ip": { enabled: false }
  budgets:
    asaas: { rate: 2000, period_secs: 3600, concurrency: 2, spend_per_day: 80000000 }

jobs:
  max_waits: 10000
```

- `cache` e `limits` seguem o padrão das seções do R18 ao R20: opcionais, `deny_unknown_fields`, conferidas no
  boot com a chave na mensagem.
- **Os campos**, que nenhum segmento de nome pode repetir:
  - de um limite: `enabled`, `limit`, `period_secs`, `burst`;
  - de um orçamento: `enabled`, `rate`, `period_secs`, `burst`, `concurrency`, `lease_secs`,
    `circuit_failures`, `circuit_within_secs`, `circuit_open_secs`, `spend_per_day`, `spend_per_month`, `tz`,
    `reserve_for_secs`, `default_pause_secs`, `max_pause_secs`.
- `database.service_connections` segue o `database.scope_connections`: opcional, só Postgres.
- `limits.driver: database` no SQLite é aceito (um app desktop que prefere os limites persistidos), com o aviso
  da seção 7.
- `security.rate_limit` continua lido como hoje, depreciado (seção 15).

### 14. Os testes do app

```rust
#[rwfw_macros::test]
async fn five_failures_lock_the_email_only_from_that_address(app: TestApp) {
    seed_user(&app, "ana@example.com").await;
    let wrong = [("email", "ana@example.com"), ("password", "errada-1f3a")];
    let right = [("email", "ana@example.com"), ("password", PASSWORD)];
    for _ in 0..5 {
        app.post("/auth/login").from_ip("203.0.113.7").from("/auth/login").form(&wrong).await;
    }
    // do IP do atacante, nem a senha certa entra
    app.post("/auth/login").from_ip("203.0.113.7").from("/auth/login").form(&right).await
        .assert_redirect("/auth/login")
        .assert_errors(&["email"]);
    // de outro IP, a dona entra
    app.post("/auth/login").from_ip("198.51.100.4").from("/auth/login").form(&right).await
        .assert_redirect("/");
    app.travel(chrono::Duration::minutes(15));
    app.post("/auth/login").from_ip("203.0.113.7").from("/auth/login").form(&right).await
        .assert_redirect("/");
}

#[rwfw_macros::test]
async fn price_is_cached_for_an_hour(app: TestApp) {
    app.get("/plans").await;
    app.cache().assert_cached("stripe:price:pro").await;
    app.travel(chrono::Duration::minutes(61));
    app.cache().assert_not_cached("stripe:price:pro").await;
}
```

- `TestRequest::from_ip(ip)` põe o `ConnectInfo`; o padrão é `192.0.2.10`. Com `.from_ip("10.0.0.1")` e o
  cabeçalho `X-Forwarded-For`, o teste exercita o proxy.
- **Os helpers:**
  - `app.cache()`: `get_raw`, `assert_cached`, `assert_not_cached`, `clear`;
  - `app.limits()`: `assert_limited(nome, chave)`, `assert_not_limited`, `reset_all`;
  - `app.budgets()`: `show(nome)` (pausa, falhas, vagas, gasto), `pause(nome, d)` e `assert_paused`.
- Cada teste tem o próprio banco, então os contadores não vazam entre testes (o Rails #53172 não zerava). O
  driver `memory` é por app, e cada teste tem o seu app.
- `another_instance(..)` mostra que o limite e o orçamento valem entre instâncias (só no Postgres).
- `TestAppBuilder::config("limits.rates.auth.login.ip.enabled", false)` desliga um limite num teste, pelo
  achatamento da seção 2.
- **O harness legado** (`crates/rwfw-app/tests/common`, `spawn_with`) põe `limits.driver: memory`, com um
  limitador novo a cada app. O banco dele é persistente entre execuções e o relógio é o do sistema. Sem isso,
  dois testes quebrariam numa segunda execução: o `rate_limited_responses_carry_security_headers`
  (`assets_and_csrf.rs:114-160`) e o que erra a senha de um e-mail fixo (`e2e.rs:1537-1560`).
- **As suítes dos apps:** o `TestRequest` usa `192.0.2.10` em todo pedido, e o `TestApp::serve` com navegador
  usa `127.0.0.1`. Uma suíte que faz mais de 20 logins por minuto, ou erra a senha de um mesmo e-mail 5 vezes
  em 15 min, bate nos limites. O UPGRADING mostra o `config(.., false)` e o `from_ip`.

### 15. O limitador antigo

- Com `security.rate_limit.enabled: true`, o boot declara o limite `rwfw.security.auth` com `max_requests` por
  `window_secs` (rajada igual ao limite).
  - Ele é montado no lugar da camada de hoje, só em `/auth/*`, pelo `hit_ip`, com o 429 em JSON e o
    `Retry-After`. O boot avisa uma vez (`warn`, mensagem em [Mensagens](#mensagens)).
  - `max_requests: 0` ou `window_secs: 0`, que hoje sobem, viram 1, com um `warn`.
- **A semântica muda**, e o UPGRADING diz isso:
  - o log deslizante deixava passar N em qualquer janela, e o GCRA com rajada N deixa até 2N − 1 na primeira;
  - a contagem passa de "por instância" a "entre todas";
  - o 429 em JSON aparece também no `GET /auth/login` do navegador.
- `RateLimiter` e `rate_limit_middleware` ganham `#[deprecated(since = "0.1.0-alpha.22")]` e não mudam. O
  próprio `rate_limit.rs` leva `#[allow(deprecated)]`. Quem os usa direto (o Connect do api-broker) migra para o
  `limits::layer`. Um app com `-D warnings` no clippy precisa de `#[allow(deprecated)]` até migrar, e o
  UPGRADING mostra onde.
- O scaffold do `rwfw new app` deixa de gerar o bloco `security.rate_limit` (`new_app/mod.rs:1163-1166,
  1487-1490`).
- Os três saem na alpha.23. Nela, o boot recusa um `security.rate_limit` na config com a mensagem da troca, em
  vez de ignorá-lo calado pelo `security()` frouxo.

### 16. Migration pendente

A lição da alpha.21: um app que serve a versão nova antes do `migrate` deve saber o porquê.
- **No boot**, o `build_app` lê a `rwfw_migrations` e compara com o `core_migrations()`. Se falta alguma, sai um
  `error` com as que faltam e o efeito: "core migrations pending ({list}): run `migrate` before serving this
  version". A conferência da `rwfw_flash` (`app.rs:302-308`) vira um caso dela.
- **No enqueue**, o erro do banco "column … of relation rwfw_jobs does not exist" (ou a tabela ausente) vira
  "the rwfw_jobs table is older than this rwfw: run `migrate`", no 500 e no log. A recusa do worker ao subir
  diz o mesmo.
- **As tabelas do R21** ausentes seguem a seção 7.

### 17. Dependências

- `quick_cache = { version = "~0.8.0", default-features = false, features = ["custom-hasher"] }`.
  - Para o rwfw-core, traz um crate novo, o `foldhash` 0.2. O `equivalent` e o `hashbrown` 0.17 já estão na
    árvore, este pelo `indexmap`.
  - Sem o `parking_lot` (nele, a 0.13; a árvore tem a 0.12), as travas são as da std. Os callbacks que o rwfw
    passa (o peso) não chamam código do app e não entram em panic, o que evita envenenar um shard.
  - O 0.7 tem a mesma API com MSRV 1.85, mas todos os apps já estão no 1.98, e o 0.8 é a linha mantida. Os
    crates do rwfw passam a declarar `rust-version = "1.95"`.
- `httpdate = "1"` vira dependência direta (já vem pelo hyper), para o `Retry-After` em data HTTP.
- `serde_json`, `sha2`, `hmac` e `uuid` já estão no workspace.
- As faixas de IP são conferidas à mão, uma máscara por prefixo. O `ipnet` está na árvore pelo hyper-util, mas a
  conta é de 30 linhas, e é uma escolha, não economia de crate.
- **Descartados:**
  - moka: relógio não injetável, e ~5 s a mais no build limpo do rwfw;
  - tower_governor: relógio fixo. O governor aceita relógio injetado, mas traz 6 crates e um quinto
    `hashbrown` por uma conta de ~60 linhas que bate com a nossa;
  - runlimit-postgres: lê o relógio do banco sem override;
  - postcard e rmp posicional: trocam valores calados quando a struct muda;
  - bincode: sem manutenção, RUSTSEC-2025-0141.

### 18. O guia e o resto da documentação

- `docs/CACHE.md` (`rwfw docs cache`) e `docs/LIMITS.md` (`rwfw docs limits`: o IP do cliente, os limites, o
  mod-auth, os orçamentos), em inglês, com symlink em `crates/rwfw-core/docs/` e os nomes no teste da lista de
  tópicos.
- **Skills** `rwfw-cache` e `rwfw-limits`, registradas no `SKILLS`, sem número de versão (o teste de
  `agents.rs:307-327` recusa). O `block.md` ganha a regra: "A cache, a rate limit or an outbound budget goes
  through `state.cache` / `state.limits` / `state.budgets`, never a static `HashMap`."
- **O resto:**
  - AUTH: os limites ligados, a config, a enumeração pelo login, o cadastro que revela e-mails, NAT de escola e
    CGNAT;
  - TESTING: os helpers e o `from_ip`;
  - JOBS: a espera por orçamento, `waits` e `max_waits`;
  - MODULES: o `limits.rs`;
  - ARCHITECTURE: a camada antiga sai da lista de camadas na alpha.23;
  - DISTRIBUTION: os proxies confiáveis, a linha do nginx, o Docker sem root e o Kubernetes, e as tabelas fora
    de uma publicação;
  - REACTIVE: o `RWFW_SECRET_KEY` e o `RWFW__SECRET_KEY`;
  - CHANGELOG, UPGRADING e ROADMAP.

## Mensagens

**Boot:**
- `rate limit \`{name}\` is declared twice (modules \`{a}\` and \`{b}\`)`
- `rate limit \`{name}\`: the name must be 1 to 100 bytes of dot-separated [a-z0-9_] segments`
- `rate limit \`{name}\`: the segment \`{segment}\` is a config field name; rename it`
- `rate limit \`{name}\`: the limit must be 1 to 1000000, the period 1 s to 30 days, the burst 1 to the limit,
  and at most 1000000 per second`
- `budget \`{name}\`: declare at least one of rate, concurrency, circuit or spend`
- `budget \`{name}\`: a spend limit needs a time zone: add .tz(..) or set schedule.timezone (.tz("UTC") for UTC)`
- `budget \`{name}\`: unknown time zone \`{tz}\``
- `limits.rates.{name}: no rate limit with this name is declared (declared: {list})`
- `limits.rates.{path}: mixes field names and limit names`
- `server.trusted_proxies: \`{item}\` is not an IP address or a CIDR range`
- `RWFW_SECRET_KEY and RWFW__SECRET_KEY are both set, with different values`
- `rate limit \`{name}\` is sensitive but secret_key is not set: its keys are plain SHA-256, which a list of
  emails reverses; set RWFW_SECRET_KEY` (`warn`, produção)
- `core migrations pending ({list}): run \`migrate\` before serving this version` (`error`)
- `security.rate_limit is deprecated and goes away in 0.1.0-alpha.23: mod-auth now limits sign-in by itself
  (auth.login.*); for other routes, declare a limit (rwfw docs limits)` (`warn`)

**Pedido e job:**
- 429: `{"error": "Too many requests. Try again in {n} s."}` com `Retry-After: {n}`
- 503: `{"error": "The service is busy. Try again in {n} s."}` com `Retry-After: {n}` (sem `retry_at`, sem o
  cabeçalho nem o número)
- login: `Too many sign-in attempts. Try again in {n} minutes.` (ou `{n} seconds`)
- login com o banco fora: `Sign-in is temporarily unavailable. Try again in a moment.`
- panic: `rate limit \`{name}\` is not declared: declare it in a module's \`limits\` or in \`RwfwApp::limits\``
- panic: `budget \`{name}\` has a spend limit: acquire() needs .cost(estimate)`
- panic: `cache: for_tenant needs a scope with a tenant`
- `JobError::wait_until` no histórico do job: `waiting for budget \`{name}\` until {t} ({reason})`
- job morto: `waited {n} times for budget \`{name}\` (jobs.max_waits)`
- enqueue: `the rwfw_jobs table is older than this rwfw: run \`migrate\``

**Logs:**
- `rate limit \`{name}\`: the database failed ({error}); counting in memory until it answers`
- `rate limit \`{name}\`: the client address is unknown ({cause}); such requests share one key`
- `X-Forwarded-For from {peer} ignored: the peer is not a trusted proxy (server.trusted_proxies)`
- `the peer {peer} is a trusted proxy but sent no X-Forwarded-For; if it is a NAT, every client shares one key:
  set server.trusted_proxies`
- `cache: the database failed ({error}); reads are misses and writes are dropped until it answers`
- `the table {table} is missing: run \`migrate\``
- `budget \`{name}\` paused until {t}: the provider answered {status} (Retry-After {d})`
- `budget \`{name}\`: Retry-After {d} cut to max_pause {m}`
- `budget \`{name}\`: circuit open for {d} after {n} failures in a row`
- `budget \`{name}\`: spend limit reached for {period} ({spent} of {limit})`
- `budget \`{name}\`: settled {x} after the reservation expired; charged the difference`
- `the lease of budget \`{name}\` expired before finish`
- `cache: the stored value does not decode as {type}; treating it as a miss`

## Onde o código mora

- `crates/rwfw-core/src/client_ip.rs`: o extrator, a leitura do XFF, a lista padrão, o agrupamento do IPv6, as
  contagens do `/health`.
- `crates/rwfw-core/src/limits/`:
  - `mod.rs`: a declaração `Limits`, o `Limiter` de `state.limits`, o `Rate`, o `Hit`, o `Limited` e a config
    com o achatamento;
  - `gcra.rs`: a conta em Rust;
  - `memory.rs` e `database.rs` (o mesmo SQL nos dois bancos, com os desvios por backend);
  - `layer.rs`: o `limits::layer` e a camada do `security.rate_limit`;
  - `admin.rs`.
- `crates/rwfw-core/src/budget/`: `mod.rs` (`Budgets`, `Budget`, `Permit`, `Permits`, `Outcome`, `Refused`, o
  guarda do `acquire`), `postgres.rs`, `sqlite.rs`, `admin.rs`.
- `crates/rwfw-core/src/cache/`: `mod.rs` (`Cache`, `Remember`, as chaves, a config), `flight.rs` (a carga
  única e o `.stale`), `memory.rs`, `postgres.rs`, `sqlite.rs`, `sweep.rs`, `admin.rs`.
- `crates/rwfw-core/src/services.rs`: o pool próprio, os prazos, o disjuntor local dos três serviços e o
  `{now}`, os instantes e os intervalos nos dois bancos.
- **No core:**
  - o `AppState` ganha `pub cache`, `pub limits` e `pub budgets`, montados no `build_app` logo depois do `Bus`;
    o `Jobs` recebe os três para o `maintain`;
  - o `AppError` ganha `TooManyRequests` (com erros de campo opcionais) e `Unavailable`, passa a
    `#[non_exhaustive]` e ganha um `From<anyhow::Error>` escrito à mão, mais `From<Limited>` e `From<Refused>`;
  - o `JobError` ganha `wait_until`, e o worker, a busca do `Refused` e do `Limited` no erro
    (`jobs/run.rs:567-569`);
  - o `auth.rs` ganha `verify_password_async` e `hash_password_async`;
  - o `config.rs` ganha `trusted_proxies()`, o `RWFW_SECRET_KEY` e `service_connections`.
- As migrations: `crates/rwfw-core/src/migrations/202612140001_create_rwfw_cache_and_limits*.sql`.
- O `maintain` (`jobs/maintenance.rs`) ganha os lotes do cache, dos limites e dos orçamentos.
- Os helpers em `crates/rwfw-core/src/testing/{cache,limits,budgets}.rs` e o `from_ip` em `testing/request.rs`.
- **No mod-auth:**
  - o `limits.rs`, o login, o cadastro e o SSO;
  - o erro com tipo da estratégia e o hash falso em `strategies/local.rs`;
  - o cache, a troca de chave e o prazo do cliente HTTP em `strategies/oidc.rs` e no stub `oidc_disabled.rs`.
- Os comandos em `crates/rwfw-core/src/command.rs` e no `main.rs` do CLI. O `limits.rs` gerado em
  `crates/rwfw-cli/src/commands/new_module.rs`.

## Alternativas descartadas

- **UNLOGGED** (o ROADMAP): zera no crash, no failover e no reinício do Neon, e não vai para a réplica. A LOGGED
  com commit assíncrono por comando iguala a UNLOGGED no limite e faz 62% dela na escrita do cache, o que sobra
  para os apps. O mantenedor do Solid Cache recusa UNLOGGED como padrão pelo mesmo motivo (#101).
- **Commit assíncrono por sessão num pool próprio:** 53 mil/s em vez de 32 mil/s, mas um `SET` de sessão vaza
  para as conexões de outros clientes atrás de um PgBouncer em modo transação.
- **Trava só por e-mail** (o rascunho): deixava qualquer pessoa trancar qualquer conta com 20 pedidos por hora.
- **Conferir antes e contar depois da falha:** deixa passar N tentativas em paralelo.
- **Cookie de dispositivo** (OWASP): fecharia também o trancamento distribuído, mas pede cookie, chave de
  assinatura e rotação. Fica para depois.
- **Fechar a enumeração no cadastro** (responder igual e mandar e-mail ao dono): muda a experiência e depende
  do e-mail (R22). Por ora, o limite dá custo e a AUTH registra.
- **O `ReplaceWithGuard` do quick_cache para o `.stale`:** tira a entrada durante a recarga, e quem chega espera.
- **Janela fixa:** deixa passar 2× na virada e só sabe dizer "o fim da janela" no `Retry-After`. A cota de
  calendário fica no app.
- **Log deslizante:** uma linha por pedido.
- **Invalidar o cache local pelo barramento:** nenhum app precisa hoje. As transações que publicam fazem commit
  uma por vez no servidor (`docs/BUS.md:411-414`), e uma lacuna esvazia tudo.
- **Cache por pedido sempre ligado** (o `LocalCache` do Rails): pouco ganho sem um caso.
- **Trava entre instâncias no `remember`** (advisory lock): prende uma conexão durante a carga. O dado caro fica
  na tabela do app, como no api-broker.
- **Despejo FIFO por `id` com `max_entries`** (Solid Cache): pede a coluna e o índice e despeja chave quente. O
  prazo obrigatório com teto já limita a tabela.
- **Índice em `expires_at`:** mata o HOT (0% contra 100%) e incha a tabela.
- **Orçamento dentro do fetch da fila** (Oban Pro, BullMQ): prende o R21 ao R19 e não cobre o request. Fica para
  quando a medição mostrar o laço do GoodJob #838.
- **Cabeçalhos `RateLimit`/`RateLimit-Policy`:** o draft-12 ainda muda; o `Retry-After` é o estável.
- **Exigir `secret_key` para a chave sensível:** quebraria o boot de quem não o define. Sem ele, a chave é um
  pseudônimo, e o boot avisa em produção.
- **Uma chave aleatória no banco no lugar do `secret_key`:** vai junto no mesmo dump que ela deveria proteger.
- **Um job ou schedule do core para a limpeza:** ligaria o worker em todo app.

## Fora do R21

- Invalidação do cache local pelo barramento; cache por pedido; trava de carga entre instâncias.
- Cota de calendário; `RateLimit-*`; limite por usuário com espera crescente (o Keycloak).
- Orçamento no fetch da fila; equidade com rodízio entre partições.
- Cookie de dispositivo no login; um cadastro que não revela e-mails; refazer o hash Argon2 no login quando os
  parâmetros mudaram (`needs_rehash`).
- Um segundo nível por prefixo IPv6 mais largo (/48) nos limites do mod-auth.
- Um painel dos limites e orçamentos (R30).
- O cache de HTTP (`ETag`, 304), que é do app.

## Release

0.1.0-alpha.22. **O que muda para quem sobe:**

- **A migration nova** cria seis tabelas e a coluna `rwfw_jobs.waits`. Ela vem antes do binário novo, pela regra
  da alpha.21. Sem ela, o login do mod-auth responde 503 (os limites por e-mail falham fechado), o cache não
  guarda nada e os orçamentos recusam. O boot diz quais migrations faltam.
- **O mod-auth passa a limitar:**
  - o login: 20 por minuto por IP, 5 tentativas em 15 min por e-mail e IP, 100 por hora por e-mail;
  - o cadastro: 10 em 15 min por IP, e 60 por minuto na validação ao vivo do e-mail;
  - o SSO: 30 por minuto por IP.

  Atrás de um proxy fora das redes privadas, sem `server.trusted_proxies`, todos dividem o IP do proxy. O
  UPGRADING manda conferir pelo `/health`.
- **As suítes de teste** que fazem muitos logins batem nos limites: o UPGRADING mostra o `config` e o `from_ip`.
- **O `RWFW_SECRET_KEY` passa a ser lido.** Um app que o definia esperando que valesse passa a assinar os tokens
  reativos com ele, e os tokens de antes deixam de valer (um recarregamento de página).
- **O `AppError`** ganha duas variantes e passa a `#[non_exhaustive]`: um `match` exaustivo precisa de um `_`.
- **O `security.rate_limit`** passa a contar pelo IP real, entre as instâncias e pelo GCRA, e a responder JSON
  com `Retry-After`.
- **O `#[deprecated]`** do `RateLimiter` quebra um build com `-D warnings`.
- **`rust-version = "1.95"`.**

**No UPGRADING:**

1. rodar `migrate` antes de a versão nova servir;
2. conferir o proxy: o `/health` mostra `client_ip.unknown` crescendo, ou os logs mostram o XFF ignorado.
   Atrás de um proxy com IP público, pôr `server.trusted_proxies`. Atrás do nginx, a linha do XFF;
3. servir com o `main.rs` do `process::run`, que passa o socket. Sem ele, todo cliente é desconhecido;
4. ajustar ou desligar os limites do mod-auth em `limits.rates`, se os padrões não servem;
5. ajustar as suítes de teste;
6. trocar o `security.rate_limit` pelos limites do mod-auth ou por `limits::layer`, e o `RateLimiter` direto por
   um limite declarado: os três saem na alpha.23. Até lá, `#[allow(deprecated)]` onde o clippy reclamar;
7. trocar os `HashMap` com prazo, os contadores `ON CONFLICT` e os `bloqueado_ate` próprios pelo
   `state.cache`, pelos limites e pelos orçamentos, onde servirem.

**Avisos aos apps** (pela caixa do ai-memory, depois do item pronto):

- **lettrebox:**
  - os `signup_rate_limits` viram limites declarados (IP e e-mail sensível), e o login ganha limite;
  - o Stalwart passa a respeitar o `Retry-After` por um orçamento;
  - o preço do Stripe, consultado a cada uso, pode ir para o cache, trocando a consulta fresca por um prazo.
- **api-broker:**
  - o `RateLimiter` do Connect vira `limits::layer`. Para usar o `ClientIp`, o proxy dele passa a mandar o XFF
    em vez do `X-Real-IP`;
  - o Asaas (1000/h e `bloqueado_ate`) pode migrar para um `budget`, e o `limite_excedido` passa a mandar
    `Retry-After`;
  - os tetos em micros dos documentos e veículos podem ir para o teto de custo;
  - o JWKS pode ir para o `cache.local()`;
  - o dashboard perde o `security.rate_limit` na alpha.23, e a cópia do auth não ganha os limites do mod-auth.
- **Coffrebox:**
  - o limitador em memória com 18 escopos passa a contar entre instâncias pelo banco;
  - o 2FA consome a vaga antes de conferir o código e devolve no acerto;
  - o `ip_do_cliente` pode dar lugar ao `ClientIp`;
  - o 429 ganha `Retry-After`.
- **neodrive:** o login ganha limite. O `touch_device` a cada pedido pode virar um `put` no cache (gravar uma vez
  por minuto).
- **portal do clia** (pela main): o login ganha limite. O polling do device flow pode ganhar um limite por
  `device_code` (o `slow_down` do RFC 8628).

## Testes

**Core, sem banco:**
- **O GCRA em Rust** contra uma referência: 20.000 chegadas aleatórias, a decisão e o `retry_after`. Também o
  peso, o peso acima da rajada, a chave vencida igual à ausente, e o `undo` tardio, que com rajada 1 não deixa
  duas vagas dentro de `T`.
- **O `ClientIp`:**
  - o socket confiável e o não confiável, proxies em sequência, duas linhas de XFF;
  - as quatro formas de item (`ip`, `ip:porta`, `[v6]`, `[v6]:porta`) e o item inválido (desconhecido, não o
    proxy);
  - o socket `::ffff:10.0.0.1` confiável, e a chave de `::ffff:203.0.113.7` igual a `203.0.113.7`;
  - o IPv6 por /56 e por /64, a lista padrão, a lista vazia por `[]` e por texto, e o socket ausente.
- **O boot e a config:**
  - as conferências do boot, uma por mensagem;
  - a config por nome nas três formas (YAML com aspas, YAML aninhado, override e ambiente), o nó misturado e o
    nome desconhecido;
  - o segmento igual a um campo; o `RWFW_SECRET_KEY` e o conflito com o `RWFW__SECRET_KEY`.
- **As chaves:** a longa e a que começa com `#` resumidas, a vazia em panic, a sensível com e sem `secret_key`
  e com a subchave.
- **`Outcome::from_parts`:** o 503 com e sem `Retry-After`, o 429 sem cabeçalho e o corte pelo `max_pause`. O
  `retry_after` com segundos, as três formas de data HTTP e lixo.
- **O cache em memória:**
  - o prazo pelo `clock`, o peso com chave e custo fixo, e 100 mil entradas `null` dentro do teto;
  - o despejo, o valor grande, o `forget_prefix` pela faixa e o valor que não lê;
  - **a carga única:** 50 tarefas, uma carga. Com uma carga que falha, as 50 recebem o erro de uma tentativa
    só;
  - **o `.stale`:** com uma carga lenta, os outros recebem o vencido na hora; com uma carga que falha, o
    vencido fica e ninguém recarrega durante o intervalo;
  - o `load_timeout`, e o `forget` durante uma carga, que não guarda o valor.
- **O `memory` dos limites:** cheio de chaves ativas, segue o `Fail` e nunca despeja uma chave ativa; um nome
  não despeja o outro.
- `cargo check -p rwfw-core --target x86_64-pc-windows-gnu`.

**Core, nos dois bancos:**
- a migration e o down, e as contagens do `tests/migration.rs`;
- **o `hit` pelo driver `database`:**
  - o limite, a rajada, o `retry_after` e o `travel`;
  - `hit_n(b + 1)` numa chave nova é recusado;
  - **concorrência:** oito tarefas no Postgres e quatro no SQLite, cada uma com seu pool, numa chave a 100/s
    por 3 s, aceitam exatamente `B + N·t` (o resultado do spike);
- o `check` não grava; o `reset` limpa a recusa local; a recusa em memória dura no máximo 5 s; o `Fail::Open`
  com o banco fechado conta em memória; o `Fail::Closed` responde `Unavailable`;
- **o cache `database`:**
  - `get`, `put`, `remember`, `forget`, `forget_prefix` e `for_tenant`, e o `for_tenant` sem tenant em panic;
  - o prazo pelo `$now`, o `stale`, o `remember` com 50 tarefas numa carga, a carga que falha sem gravar, o
    valor ilegível e a varredura;
  - **a lápide:** uma carga que começou antes do `forget` não grava por cima;
  - o banco fora: o `remember` guarda na memória da instância e não carrega a cada pedido;
- **o orçamento:**
  - cada controle sozinho e juntos, na ordem; a recusa desfaz exatamente o que os anteriores tomaram; o
    impossível não vai ao banco;
  - a pausa pelo `RetryAfter` vista por outra instância; o disjuntor abre, a sonda passa uma só, e a sonda
    fecha ou reabre;
  - o `cancel` antes e depois do vencimento da reserva; o `Permit` solto, que não mexe no disjuntor;
  - **o lease:** renovado enquanto o `Permit` vive; perdido, o `finish` tardio não libera a vaga do novo dono;
  - **o `acquire` cancelado** em cada passo não deixa vaga nem reserva presa;
  - **a reserva:** a primeira do dia acima do teto é recusada; o acerto depois do vencimento soma só a
    diferença; o `CHECK (reserved >= 0)` nunca dispara;
  - o teto no fim do dia no fuso; a concorrência que baixa; as vagas que faltam, recriadas; as partições;
  - o `acquire_all` em ordens diferentes sem segurar vagas cruzadas; o banco fora é `Unavailable`;
  - **concorrência:** com `.concurrency(2)`, 16 tarefas nunca têm mais de 2 permissões ao mesmo tempo. Com
    `.spend_per_day(100)` e estimativas de 7, o gasto mais o reservado nunca passa de 100;
- **o job:**
  - o `Refused` vira espera, sem tentativa e sem `snoozes`, inclusive atravessando uma função `anyhow::Result`
    com `.context()`;
  - o `Limited` também; o `Unavailable` gasta tentativa; o `Impossible` é `fatal`;
  - o `max_waits` mata o job; 500 jobs recusados por `Rate` voltam espalhados;
- **o request:** `max_wait` com o relógio do sistema espera e passa; no relógio controlado, devolve a recusa;
  o 503; o `Refused` e o `Limited` atravessando uma função `anyhow::Result` viram 503 e 429;
- o `maintain`: os lotes do cache e dos limites, a cobrança das reservas, os períodos velhos e as partições
  paradas;
- os comandos, com a saída; o `limits reset` com a chave sensível;
- os helpers `app.cache()`, `app.limits()`, `app.budgets()` e o `from_ip`;
- **a migration pendente:** o `error` do boot e a mensagem do enqueue com a coluna ausente.

**Só no Postgres:**
- o limite e o orçamento valem entre instâncias (`another_instance`);
- as tabelas quentes podem ter updates HOT: só a PK tem índice, e o `fillfactor` está no catálogo;
- o cache, os limites e os orçamentos nunca usam o pool do app. Um `put` dentro de uma transação que faz
  rollback fica gravado, e o `synchronous_commit` da transação de quem chama continua `on`;
- o `put` grava com o commit assíncrono, e o `SHOW synchronous_commit` da conexão volta `on` depois;
- a reserva e o acerto gravam com o commit síncrono, mesmo com `ALTER DATABASE … SET synchronous_commit = off`;
- o `lock_timeout`: uma chave travada por outra transação dá falha em ~200 ms, não em 8 s.

**mod-auth (no rwfw-app):**
- **os seis limites ligados por padrão:**
  - 5 falhas de um IP barram o e-mail só desse IP; a dona entra de outro IP; o teto por e-mail barra de
    qualquer IP; o login certo devolve as vagas;
  - 50 tentativas simultâneas com a senha errada fazem no máximo 5 conferências de senha;
  - um erro de banco na estratégia não conta e responde 500;
  - o cadastro conta o formulário inválido, e a validação ao vivo do e-mail conta no próprio limite;
  - o SSO conta o start e o `state` inválido;
  - desligar pelo override e pelo ambiente; a resposta 303 com o erro no formulário e 429 no JSON;
- **a enumeração:** o mesmo erro para e-mail sem conta, conta sem senha e senha errada, e o hash conferido nos
  três. O teste confere pela contagem de chamadas, atrás de uma feature `testing` do mod-auth, e não pelo
  tempo, que deixaria o teste instável;
- **o Argon2 fora do runtime:** com o semáforo cheio, a resposta é 503;
- **o OIDC:**
  - o callback com um `id_token` RS256 assinado pelo `MockIdp`, com JWKS de verdade, lido duas vezes pelo
    cache;
  - o discovery e o JWKS buscados uma vez em dois logins;
  - a troca de chave do IdP refaz a busca uma vez, e só uma a cada 60 s;
- o `security.rate_limit` depreciado: o aviso, o limite pelo IP real, o 429 com `Retry-After`, e o 0 que vira 1.

**Processo:** o `/health` com `client_ip`, `cache`, `limits` e `budgets`; o `rwfw-tauri` serve com o
`ConnectInfo` e com a lista vazia.

**O resto:**
- o `scripts/smoke-template.sh`, com o `limits.rs` vazio que o `new module` gera;
- o harness legado com o driver `memory`, rodando duas vezes seguidas;
- a correção do aviso `Conflict::Tenant` no build só SQLite (`jobs/driver/mod.rs:83`), pendente do R19.

## Pronto quando

- `ClientIp`, `server.trusted_proxies` e o `from_ip` existem, com as formas do XFF, o endereço mapeado e o
  cliente desconhecido. O rwfw-tauri e o `TestApp::serve` passam o socket.
- `Limits`, `Module::limits`, `RwfwApp::limits` e `state.limits` existem, com `hit`, `hit_n`, `hit_ip`,
  `check`, `reset` e `undo`. Também o `limits::layer`, os drivers `memory` e `database`, e a config por nome nas
  três formas. O boot confere tudo.
- `state.cache` existe, com `get`, `put`, `remember`, `forget`, `forget_prefix`, `for_tenant`, `local()`,
  `.stale` e `.load_timeout`, nos drivers `memory` e `database`, com a carga única, a lápide e a varredura.
- `state.budgets` existe, com a taxa, a pausa, o disjuntor com sonda, a concorrência com lease renovado e o teto
  de custo. Também o `Permit` seguro contra cancelamento, o `acquire_all`, a espera no job com `max_waits` e o
  503.
- O cache, os limites e os orçamentos usam um pool próprio, com prazos e disjuntor local.
- O mod-auth limita login (por e-mail e IP, com teto por e-mail), cadastro e SSO por padrão. Ele não deixa
  enumerar e-mails pelo tempo do login, confere senhas fora do runtime e guarda o discovery e o JWKS no cache
  local, com a troca de chave.
- O `RWFW_SECRET_KEY` é lido, e o boot avisa da migration do core pendente.
- O `security.rate_limit` e o `RateLimiter` estão depreciados e funcionando.
- `/health`, os logs, os comandos e os helpers de teste existem nos dois bancos.
- CACHE.md, LIMITS.md, as skills, AUTH, TESTING, JOBS, MODULES, ARCHITECTURE, DISTRIBUTION, REACTIVE,
  CHANGELOG, UPGRADING e ROADMAP estão atualizados.
- O gate passa.
