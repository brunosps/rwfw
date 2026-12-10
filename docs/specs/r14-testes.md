Status: ✅ pronto em 08/12/2026, na branch `feat/r14-test`; saiu na 0.1.0-alpha.14 (09/12/2026). A tag
0.1.0-alpha.13 não foi ao crates.io por causa do achado 18. A spec foi aprovada no mesmo dia. Antes de escrevê-la, três escolhas foram feitas:

- cada teste tem o próprio banco: um clone de um template migrado no Postgres, uma cópia de arquivo no SQLite;
- o relógio é um por app de teste, e não um do processo;
- as factories (`#[derive(Factory)]`) saem do R14 e viram o item R14a.

O que mudou no caminho está em "Achados", no fim.

Item R14 do [ROADMAP](../ROADMAP.md), onda 2. Ele pede o `#[rwfw::test]` com o app em memória, banco isolado por
teste, relógio controlável, asserts de HTML e de turbo-stream e testes em paralelo. Não existe crate `rwfw`, então
o atributo é `rwfw_macros::test`, como o `rwfw_macros::input` do R12.

## O que acontece hoje

Lido no código do rwfw e dos apps em 08/12/2026.

1. **Cada app montou o próprio harness, e todos fazem as mesmas cinco coisas:**
   - sobem o banco e rodam as migrations;
   - fazem login;
   - lidam com o CSRF;
   - leem o corpo da resposta;
   - voltam a data no SQL para testar expiração.
2. **Ninguém tem asserts de HTML nem de turbo-stream.** Os testes procuram texto com `contains` no corpo. Uma
   mudança de classe ou de ordem quebra o teste, e um texto que aparece em outro lugar da página o faz passar.
3. **O isolamento do banco varia de app para app:**

   | App | Banco no teste |
   |---|---|
   | Coffrebox | um Postgres do testcontainers por teste |
   | lettrebox | testcontainers por teste, ligado por `LETTREBOX_IT`, com `CREATE SCHEMA` |
   | neodrive | SQLite `:memory:`, embora a produção seja só Postgres |
   | api-broker | um arquivo SQLite por teste, ou um Postgres compartilhado sem isolamento (`BROKER_TEST_DATABASE_URL`) |
   | rwfw-app | um banco por processo, compartilhado pelos testes; e-mails únicos com um contador para não colidir |

4. **O tempo é falsificado à mão:**
   - o Coffrebox volta datas no SQL e espera o TOTP virar com `sleep`;
   - o api-broker escreveu o próprio `trait Relogio`, com um `Clock(AtomicI64)` no teste.

   No core do rwfw, a sessão de login e o flash leem `chrono::Utc::now()` por `sql::now_iso` e
   `sql::now_plus_seconds_iso`, e os repositórios do mod-blog e do mod-auth chamam `Utc::now()` direto.
5. **O código de apoio se repete:**
   - o Coffrebox escreveu o helper de cookie cinco vezes;
   - o lettrebox tem quatro fakes de `MailBackend`;
   - o neodrive duplicou o harness;
   - o api-broker escreveu cinco vezes o servidor HTTP de stub.
6. **O config no teste mexe no processo.** O Coffrebox usa `unsafe set_var`, o neodrive tem um `ENV_LOCK`, e o
   e-mail em memória do Coffrebox passa por um config global.
7. **O próprio rwfw:**
   - o `tests/common` do rwfw-app sobe um servidor TCP de verdade por teste e fala com ele pelo reqwest, com
     cookie store;
   - o `rwfw-core/tests/input.rs` monta o `RwfwApp` e chama com `oneshot`;
   - nenhum dos dois controla o relógio.
8. **Todo app de teste liga o watcher de arquivos.** O `is_development()` lê o `RWFW_ENV` do processo, que no
   `cargo test` não está definido. Cada `build_router` de teste sobe o watcher do livereload.
9. **O app gerado não traz teste.** O `rwfw new` não gera `tests/`, nem `config/test.yaml`, nem
   dev-dependencies de teste.

## Quem usa

- **Coffrebox, lettrebox, neodrive e api-broker:** trocam o harness próprio pelo do rwfw aos poucos, teste por
  teste. Os dois que usam testcontainers deixam de precisar de Docker por teste.
- **Portal do clia:** quase não tem testes e começa por aqui.
- **O app gerado:** o `rwfw new` passa a trazer um teste de exemplo que roda com `cargo test`.
- **O próprio rwfw:** os testes de blog, auth e frames do rwfw-app e o `input.rs` do core passam para o harness.
- **R17, R18, R19 e R21:** dependem do R14 no roadmap. Os testes de fila, barramento, cache e tenant usam o banco
  por teste e o relógio.

## O que muda

### 1. O teste

```rust
use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn a_post_without_title_goes_back_with_the_error(app: TestApp) {
    app.sign_in_admin().await;

    app.post("/blog/posts")
        .form(&[("title", ""), ("body", "Some text")])
        .from("/blog/posts/create")
        .await
        .assert_redirect("/blog/posts/create")
        .assert_errors(&["title"])
        .follow()
        .await
        .assert_ok()
        .assert_select("[data-precognition-error-for=title]:not([hidden])");

    app.assert_database_count("blog_posts", 0).await;
}
```

- **O atributo.** O `#[rwfw_macros::test]` vira um `#[test]` comum que monta um runtime do tokio. O runtime é
  `current_thread`; `#[rwfw_macros::test(flavor = "multi_thread")]` troca.
- **Com `app: TestApp`,** o atributo monta o app antes do corpo (item 2) e roda o corpo dentro do relógio do app
  (item 4).
- **Sem parâmetro,** o atributo só monta o runtime, como o `#[tokio::test]`.
- **Retorno.** A fn devolve `()` ou `Result<(), E>` com `E: Debug`. Um `Err` falha o teste com o erro.
- **Em paralelo.** Cada teste tem o próprio app, banco e relógio, então o `cargo test` roda todos em paralelo sem
  `serial` nem contador de e-mail.

### 2. De onde vem o app

- **Padrão.** O atributo chama `TestApp::boot(<crate>::build_router, <crate>::run_migrations)`. Essas duas fns já
  existem no `lib.rs` do rwfw-app e de todo app gerado pelo `rwfw new`, com as assinaturas
  `async fn(AppConfig) -> anyhow::Result<Router>` e `async fn(&AppConfig) -> anyhow::Result<MigrationReport>`.
- **O `<crate>`.** O atributo lê o nome do pacote na hora da expansão (`CARGO_PKG_NAME`, com `-` trocado por `_`):
  - num teste em `tests/`, é a lib do pacote;
  - num `#[cfg(test)]` dentro da própria lib, é `crate`.
- **Fábrica própria.** `#[rwfw_macros::test(app = caminho::da::fn)]` chama a fn em vez do padrão. Ela é
  `async fn() -> TestApp` e usa o builder:

  ```rust
  pub async fn with_rate_limit() -> TestApp {
      TestApp::builder()
          .config("security.rate_limit.enabled", true)
          .config("security.rate_limit.max_requests", 3)
          .boot(my_app::build_router, my_app::run_migrations)
          .await
  }
  ```

- **Config.** O harness monta o config do teste assim:
  - lê `config/default` e `config/test` da pasta do pacote (`CARGO_MANIFEST_DIR`), e não da pasta atual;
  - aplica as variáveis `RWFW__*`, para o CI poder trocar uma chave;
  - não lê o `.env`, que é do desenvolvimento;
  - aplica os `.config(chave, valor)` do builder;
  - põe `env: test`, `database.url` com o banco do teste (item 3) e `database.max_connections: 4`.

  Nada disso mexe nas variáveis do processo.
- **Sem o atributo.** `TestApp::boot` e o builder funcionam num `#[tokio::test]` qualquer. A diferença é que o
  corpo do teste não roda dentro do relógio do app; as chamadas pelo `TestApp` rodam.

### 3. Um banco por teste

- **Qual servidor.** O primeiro que houver:
  1. `RWFW_TEST_DATABASE_URL`, que o gate do rwfw já usa;
  2. o `database.url` de `config/default` e `config/test`;
  3. SQLite.

  Uma URL de Postgres sem o driver, ou nenhuma URL sem o driver do SQLite, falha com uma mensagem que diz qual
  feature ligar.

#### Postgres: clone de um template

- **O template.** Na primeira vez que um processo de teste precisa de banco, ele:
  - garante o banco `<banco>_tpl`, onde `<banco>` é o nome do banco da URL;
  - roda o `run_migrations` do app nele.

  Isso acontece sob um advisory lock do Postgres. Dois processos de teste ao mesmo tempo, como no `cargo nextest`,
  esperam um pelo outro.
- **Template velho.** O harness recria o template do zero quando:
  - a migração falha, por exemplo por checksum diferente de uma migration editada;
  - o ledger do template tem uma migration que o código não tem mais.

  Se a migração falhar de novo no template novo, o teste falha com o erro dela.
- **O clone.** Cada teste roda `CREATE DATABASE <banco>_t<hora>_<pid>_<n> TEMPLATE <banco>_tpl`. Os clones de um
  processo são criados um de cada vez, porque o Postgres recusa o `TEMPLATE` enquanto outra sessão usa o template.
- **No fim do teste.** O `Drop` do `TestApp` fecha os pools e roda `DROP DATABASE … WITH (FORCE)`. O `Drop` roda
  também quando o teste entra em pânico.
  - `RWFW_TEST_KEEP_DB=1` mantém o banco e imprime o nome, para olhar depois.
- **Sobras.** Um teste morto por Ctrl-C deixa o clone. Na partida, o processo apaga os clones com mais de 24
  horas, pela hora que vai no nome.
- **O que o servidor precisa:**
  - Postgres 13 ou mais novo, por causa do `WITH (FORCE)`;
  - um usuário com `CREATEDB`. O `rwfw` do `compose.dev.yaml` é superusuário.
- **Custo, medido no Postgres 16 do `compose.dev.yaml` com um template de 30 tabelas:**
  - o clone levou de 50 a 90 ms, e o drop, uns 40 ms;
  - o `STRATEGY FILE_COPY`, que era o padrão antes do Postgres 15, levou de 300 a 500 ms por clone;
  - o harness usa o padrão do servidor. O guia recomenda o Postgres 15 ou mais novo.
- **O banco da URL nunca é tocado.** O harness só cria e apaga `<banco>_tpl` e `<banco>_t…`. Uma URL que aponta
  para o banco de desenvolvimento não perde dados.
- **Banco da URL inexistente.** O harness conecta no banco `postgres` do mesmo servidor para criar o template.

#### SQLite: cópia de um arquivo

- **O template.** Um arquivo por processo, na pasta temporária, migrado uma vez. Depois da migração, o harness roda
  o checkpoint do WAL para o arquivo ficar completo.
- **A cópia.** Cada teste copia o template para um arquivo seu e conecta nele.
- **No fim do teste.** O `Drop` apaga o arquivo. `RWFW_TEST_KEEP_DB=1` mantém e imprime o caminho.
- **O caminho da URL é ignorado.** Com SQLite, o harness sempre usa a pasta temporária.
- **Sobras.** Na partida, o processo apaga as pastas de processos que já terminaram.

#### Pool

- **O app abre o pool dele.** O `build_router` conecta com o `database.url` do config.
- **`app.db()` abre outro pool** no mesmo banco, para os asserts e para o teste preparar dados.
  - No SQLite, o WAL e o `busy_timeout` cuidam das duas conexões.
- **Tamanho.** O pool do Postgres passa a ler `database.max_connections`, que continua 16 por padrão. O harness
  usa 4, para dezenas de testes em paralelo não estourarem o `max_connections` do servidor.

### 4. O relógio

```rust
#[rwfw_macros::test]
async fn the_session_expires_after_its_ttl(app: TestApp) {
    app.sign_in_admin().await;
    app.get("/blog/posts/create").await.assert_ok();

    app.travel(chrono::Duration::hours(25));

    app.get("/blog/posts/create").await.assert_redirect("/auth/login");
}
```

- **`rwfw_core::clock::now()`** devolve a hora do relógio atual. Fora de um teste, é a hora do sistema.
- **O relógio atual** é um task-local, o `Clock`:
  - `Clock::current()` devolve o relógio atual, ou o do sistema fora de um escopo;
  - `clock.scope(fut)` roda um future com aquele relógio.
- **No app:**
  - o `AppState` ganha o campo `clock`, preenchido no `build` com o `Clock::current()`;
  - uma camada do core abre o escopo do `state.clock` em cada pedido.

  Em produção é o relógio do sistema. No teste, o harness monta o app dentro do relógio do teste, e cada pedido
  daquele app vê só aquele relógio.
- **No teste:**
  - `app.travel(dur)` avança, ou volta com duração negativa;
  - `app.travel_to(instante)` vai para um instante;
  - `app.freeze()` para o relógio na hora atual dele;
  - `app.travel_back()` volta para a hora do sistema;
  - `app.now()` devolve a hora do relógio do app.

  O relógio de teste anda junto com o do sistema até ser congelado. Um `travel` muda o deslocamento.
- **Quem passa a ler o relógio:**
  - `sql::now_iso` e `sql::now_plus_seconds_iso`, que cobrem a sessão de login e o flash;
  - os repositórios do mod-blog e do mod-auth (`created_at`, `updated_at`, a expiração do OAuth);
  - o código que o `rwfw new` e o `rwfw generate scaffold` geram.
- **O que o relógio não alcança:**
  - `chrono::Utc::now()` chamado direto. O guia diz para usar `rwfw_core::clock::now()`;
  - `NOW()` e `CURRENT_TIMESTAMP` no SQL;
  - um `tokio::spawn` que não leva o relógio. Quem tem o `state` usa `state.clock.scope(fut)` ao criar a tarefa;
  - código que mede tempo com `Instant`, como o rate limit.

### 5. Pedidos em memória

- **Sem servidor.** O `TestApp` guarda o `Router` e chama com `oneshot`. O pedido passa por todas as camadas,
  inclusive CSRF, rate limit, precognition e props compartilhadas, como num servidor de verdade.
- **Os métodos:**
  - `app.get`, `post`, `put`, `patch` e `delete` devolvem um `TestRequest`;
  - o `TestRequest` vira future com `.await` (`IntoFuture`) e devolve um `TestResponse`.
- **O `TestRequest`:**
  - `.form(&campos)` e `.json(&valor)` montam o corpo e o `Content-Type`;
  - `.header(nome, valor)` põe um header;
  - `.from("/página")` põe o `Referer`, que a volta com erro do R12 usa;
  - `.turbo_frame("id")` põe o `Turbo-Frame`;
  - `.accept_turbo_stream()` põe o `Accept` do turbo-stream;
  - `.without_csrf()` não manda o token.
- **Cookies.** O `TestApp` tem um jar simples:
  - guarda o `Set-Cookie` de toda resposta;
  - apaga o cookie que vem com `Max-Age=0` ou `Expires` no passado;
  - manda tudo no pedido seguinte;
  - ignora `Path`, `Domain` e `Secure`, porque o app de teste tem um host só.

  `app.cookie(nome)` lê um cookie, e `app.set_cookie(nome, valor)` põe um.
- **CSRF automático.** Num POST, PUT, PATCH ou DELETE, o `TestApp` põe no jar um `rwfw_csrf`, se não houver, e
  manda o mesmo valor no `X-CSRF-Token`. Assim, o teste não precisa abrir a página antes para pegar o token. Com
  `.without_csrf()`, o pedido sai sem o header e o CSRF responde 403.
- **Host.** O pedido vai com `Host: localhost`.
- **Login:**
  - `app.sign_in(user_id)` cria a sessão com o `auth::create_session` do core e põe o `rwfw_session` no jar;
  - `app.sign_in_admin()` garante um admin com `auth::ensure_admin_user`, faz o login e devolve o id. O banco é
    do teste, então o e-mail é sempre o mesmo;
  - `app.sign_out()` tira a sessão do jar e apaga a linha.

  Um usuário comum vem do código do app ou do SQL até o R14a trazer as factories.
- **Servidor de verdade.** `app.serve().await` sobe o mesmo app numa porta livre e devolve a URL, para:
  - o e2e com o navegador;
  - SSE, que nunca termina e não cabe na leitura do corpo inteiro;
  - um cliente que só fala TCP.

  O servidor para quando o `TestApp` é solto.
- **Stub.** `rwfw_core::testing::serve(router)` sobe qualquer `Router` numa porta livre. É o servidor de stub que
  o api-broker escreveu cinco vezes e o `MockIdp` do rwfw-app.

### 6. Asserts

Os asserts do `TestResponse` consomem e devolvem a resposta, para encadear. Todos levam `#[track_caller]`, e a
falha aponta para a linha do teste.

- **Status:**
  - `assert_status(código)`;
  - `assert_ok()` (200), `assert_no_content()` (204), `assert_forbidden()` (403), `assert_not_found()` (404) e
    `assert_unprocessable()` (422).
- **Redirect:**
  - `assert_redirect(caminho)` aceita 301, 302, 303, 307 e 308, com o `Location` igual ao caminho, relativo ou
    com o host do teste;
  - `follow().await` faz o GET do `Location` com o jar.
- **Corpo:**
  - `text()`, `bytes()` e `header(nome)` leem a resposta;
  - `assert_header(nome, valor)`;
  - `assert_see(trecho)` e `assert_dont_see(trecho)` procuram no HTML cru;
  - `assert_see_text(trecho)` procura no texto, sem as tags, com as entidades decodificadas e os espaços
    juntados;
  - `assert_see_in_order(&[trechos])`.
- **Seletor CSS,** com o crate `scraper`:
  - `assert_select(css)` exige pelo menos um elemento;
  - `assert_select_count(css, n)`;
  - `assert_select_text(css, trecho)`;
  - `select(css)` devolve uma lista de `Node`, com `text()`, `html()` e `attr(nome)`, sem expor os tipos do
    `scraper`.
- **Turbo-stream:**
  - `assert_turbo_stream(ação, alvo)` confere o `Content-Type` do turbo-stream e um
    `<turbo-stream action="…" target="…">`;
  - `turbo_stream(ação, alvo)` devolve o `Node` do `<template>` de dentro, para os asserts de seletor.
- **Erros e flash do R12:**
  - `assert_errors(&[campos])` confere os campos com erro;
    - numa volta com erro, lê a linha pendente da `rwfw_flash` sem consumi-la;
    - num 422 JSON, lê o `errors` do corpo;
  - `assert_no_errors()`;
  - `assert_flash(tipo, mensagem)`, também pela linha pendente.
- **JSON:**
  - `json::<T>()` desserializa;
  - `assert_json(ponteiro, valor)` usa o ponteiro do `serde_json`, como `/errors/title/0`.
- **Banco, no `TestApp`:**
  - `app.assert_database_has(tabela, json!({...}))` e `app.assert_database_missing(tabela, json!({...}))`;
  - `app.assert_database_count(tabela, n)`;
  - as colunas viram identificadores entre aspas, e os valores vão como parâmetros. String, número, bool e null
    funcionam nos dois bancos.
- **A mensagem de falha** mostra o status, o `Location`, o `Content-Type` e os primeiros 2.000 caracteres do
  corpo. Num assert de seletor, mostra também o seletor e quantos elementos achou.

### 7. Ambiente de teste

- O `AppConfig` passa a ler a chave `env`, quando existe, antes do `RWFW_ENV` do processo. `is_development()` e
  `is_test()` olham essa chave.
- O harness põe `env: test`, e o `build` não sobe o watcher do livereload em cada app de teste.
- Fora do harness, nada muda: sem a chave `env`, vale o `RWFW_ENV` como hoje.

### 8. No app

- **Feature.** O suporte mora em `rwfw_core::testing`, atrás da feature `testing`, que traz o `scraper`. O app
  liga a feature só nos testes:

  ```toml
  [dev-dependencies]
  rwfw-core = { version = "…", features = ["testing"] }
  ```

  O `rwfw-macros` e o `tokio` já são dependências do app gerado.
- **`rwfw new`:**
  - escreve `config/test.yaml`: no app Postgres, `postgres://rwfw:rwfw@localhost:54329/<banco>_test`; no app
    SQLite, nada de banco, porque o padrão já é SQLite;
  - põe a dev-dependency acima;
  - gera `tests/home.rs` com um teste da página inicial, e, no exemplo blog, testes de criar post e da volta com
    erro;
  - o `AGENTS.md` gerado cita a skill `rwfw-testing`.
- **Smoke.** O `scripts/smoke-template.sh` roda o `cargo test` do app gerado.

### 9. O próprio rwfw

- **rwfw-app.** Os testes `blog.rs` (que tem os turbo-streams), `auth.rs` e `frames.rs` passam para o
  `#[rwfw_macros::test]`:
  - o `auth.rs` ganha os testes de expiração da sessão e do flash com o relógio, no lugar de voltar datas no SQL;
  - o `MockIdp` passa a usar o `testing::serve`;
  - os outros arquivos continuam no `tests/common` e passam quando forem mexidos;
  - o e2e continua no servidor de verdade.
- **rwfw-core.** O `tests/input.rs` passa para o harness com uma fábrica própria, porque o core não tem
  `build_router`. Um `tests/testing.rs` novo testa o harness.

### 10. Guia, skill e agentes

- **`docs/TESTING.md`** (novo, em inglês). Cobre:
  - o atributo e a fábrica;
  - o banco por teste, com o que o Postgres precisa e o `RWFW_TEST_KEEP_DB`;
  - o relógio e o que ele não alcança;
  - os pedidos e os asserts;
  - o `serve`.

  Entra no `rwfw docs` pelo link em `crates/rwfw-core/docs/`.
- **`docs/FRONTEND.md`:** a seção "Testing" aponta para o guia novo.
- **Skill `rwfw-testing`** (nova): "teste de rota é `#[rwfw_macros::test]` com `TestApp`; hora é
  `rwfw_core::clock::now()`, nunca `Utc::now()`; nada de `set_var` nem de banco compartilhado".
- **CHANGELOG e UPGRADING.**

## Onde o código mora

- `crates/rwfw-core/src/clock.rs` (novo): o `Clock`, o task-local, o `now()` e a camada do pedido.
- `crates/rwfw-core/src/testing/` (novo, feature `testing`):
  - `mod.rs`: o `TestApp`, o builder e o `serve`;
  - `database.rs`: o template e o clone do Postgres, a cópia do SQLite e as sobras;
  - `request.rs`: o `TestRequest`, o jar e o CSRF;
  - `response.rs`: o `TestResponse`, os asserts e o `Node`.
- `crates/rwfw-core/src/app.rs`: o campo `clock` no `AppState` e a camada.
- `crates/rwfw-core/src/sql.rs`: `now_iso` e `now_plus_seconds_iso` pelo relógio.
- `crates/rwfw-core/src/config.rs`: a chave `env`, o config do teste e o `database.max_connections`.
- `crates/rwfw-core/src/db.rs`: o tamanho do pool pelo config.
- `crates/rwfw-macros/src/test.rs` (novo): o atributo.
- Módulos blog e auth: `clock::now()` nos repositórios.
- `rwfw-cli`: o `config/test.yaml`, a dev-dependency, os testes de exemplo, o `clock::now()` no código gerado e o
  `AGENTS.md`.
- `crates/rwfw-cli/agent-files/skills/rwfw-testing/` (nova).

## Alternativas descartadas

- **Uma transação por teste, desfeita no fim, como o `refresh_database` do Laravel Rust.** O app teria de usar a
  conexão da transação, mas o `build_router` abre o pool dele. Um app que trabalha com mais de uma conexão também
  quebra: `SKIP LOCKED`, advisory lock, tarefa em segundo plano, transação própria. O lettrebox e o api-broker
  usam tudo isso.
- **Bancos numerados com `TRUNCATE` entre testes.** É mais rápido que clonar, mas o harness teria de saber as
  tabelas e zerar as sequences. Também esbarra nos triggers do api-broker que proíbem `DELETE` nas tabelas
  imutáveis.
- **Um schema por teste, como o lettrebox.** Depende do `search_path` de cada conexão. Quebra no app com mais de
  um schema, como o api-broker, e na migration que escreve o nome do schema.
- **testcontainers por teste, como o Coffrebox e o lettrebox.** Leva segundos por teste e exige Docker no CI. O
  clone leva menos de 100 ms no mesmo servidor (item 3).
- **Migrations em cada banco de teste, sem template.** Cada teste pagaria todas as migrations. O template paga
  uma vez por processo.
- **SQLite `:memory:`, como o neodrive.** Dois pools não enxergam o mesmo banco em memória, e um app que roda em
  Postgres na produção deixa passar o erro que só o Postgres dá.
- **Um relógio do processo, como o do Laravel Rust.** Os testes rodam em paralelo, e um `travel` mudaria a hora
  dos outros.
- **Relógio só pelo `state`, sem task-local.** O `sql::now_iso` é chamado pela sessão e pelo flash, longe do
  `state`. Cada repositório teria de receber o relógio.
- **Servidor TCP em todo teste, como o `tests/common` de hoje.** É mais lento, ocupa porta e precisa do reqwest
  com cookie store. Continua disponível pelo `app.serve()` para quem precisa.
- **Factories no R14.** Saem para o R14a, por decisão desta rodada.

## Fora do R14

- **Factories (`#[derive(Factory)]`):** R14a. O scaffold só ganha teste gerado junto com as factories, porque o
  teste precisa criar registros.
- **Fakes de e-mail, fila, storage, eventos e HTTP:** entram com cada serviço (R19, R22 e os outros), como diz
  o roadmap.
  - Nota posterior: os eventos chegaram no R18, com o barramento (`state.bus`), e sem fake. Os testes usam o
    driver de verdade do banco do teste (LISTEN/NOTIFY no Postgres, memória no SQLite) e um gravador do que
    ele entrega, o `app.bus()` (`TestBus`), mais o `app.another_instance(..)` para duas instâncias. Veja a
    [spec do R18](r18-barramento.md), item 9, e o `TESTING.md`.
- **Tempo do Postgres (`NOW()`) e `Instant`:** o relógio não chega neles.
- **Lint contra `Utc::now()`:** o guia mostra o `disallowed-methods` do clippy, mas o app gerado não liga.
- **Teste de navegador:** o e2e com chromiumoxide continua como está. Não entra uma API de navegador.
- **Passar todos os testes do rwfw:** só os do item 9. O resto passa quando for mexido.
- **Converter os testes dos apps:** entra nos avisos da release.
- **Snapshot de HTML:** fica para quando um app pedir.

## Release

Nada quebra:

- o `testing` é uma feature nova e desligada por padrão;
- o `AppState` ganha um campo público. Ele já tem um campo privado, então nenhum app o monta por literal;
- fora do teste, `clock::now()` é a hora do sistema, e `sql::now_iso` devolve o mesmo de hoje;
- a chave `env` e o `database.max_connections` são opcionais.

**Para um app existente começar:**

1. pôr a dev-dependency do `rwfw-core` com a feature `testing`;
2. escrever o `config/test.yaml`, se o app roda em Postgres;
3. escrever o primeiro teste com `#[rwfw_macros::test]`;
4. trocar `chrono::Utc::now()` por `rwfw_core::clock::now()` onde o teste precisa controlar a hora.

O UPGRADING traz os trechos.

**Avisos aos apps, pela inbox do ai-memory:**

- Coffrebox e lettrebox: o clone substitui o testcontainers por teste;
- api-broker: o `Clock` substitui o `Relogio`, e o `testing::serve` substitui os stubs;
- neodrive: o teste pode rodar em Postgres;
- todos: o `clock::now()` e o `CREATEDB` do usuário de teste.

## Testes

**Core, unitários:**

- relógio:
  - `now()` fora de escopo é a hora do sistema;
  - `travel`, `travel_to`, `freeze` e `travel_back`;
  - dois escopos em paralelo não se veem;
- jar:
  - `Set-Cookie` com `Max-Age=0` e com `Expires` no passado apagam;
  - vários `Set-Cookie` numa resposta;
- `Location` relativo e absoluto no `assert_redirect`;
- texto sem tags e com entidades no `assert_see_text`;
- leitura do `database.url` na ordem do item 3, com e sem `RWFW_TEST_DATABASE_URL`.

**Integração** (`rwfw-core/tests/testing.rs`, no SQLite e no Postgres):

- dois testes gravam a mesma linha e não se veem;
- o clone some no fim, e fica com `RWFW_TEST_KEEP_DB=1`;
- um teste em pânico também apaga o clone;
- uma migration nova é aplicada no template; uma migration editada recria o template;
- o CSRF automático passa, e o `.without_csrf()` leva 403;
- a sessão expira com `travel`, e o flash vence com `travel`;
- o `travel` de um teste não muda a hora do outro, com os dois rodando ao mesmo tempo;
- `assert_turbo_stream` numa resposta de stream do rwfw-app;
- `assert_errors` numa volta com erro e num 422 JSON;
- `assert_database_has` com uuid, bool e null nos dois bancos;
- o `app.serve()` responde pelo reqwest;
- o app de teste não sobe o watcher.

**Macro (trybuild):**

- com e sem `app: TestApp`, com `app = fn` e com `flavor`;
- retorno `Result`;
- uma chave desconhecida não compila;
- uma fn que não é `async` não compila.

**Geradores:** o app gerado, nos dois bancos, passa no `cargo test` dentro do smoke.

**Gate:** SQLite, Postgres, e2e, smoke, clippy sem aviso novo nos arquivos mexidos, `cargo fmt --check`.

## Pronto quando

- Um teste com `#[rwfw_macros::test]` recebe o app em memória, com banco próprio e relógio próprio, e roda em
  paralelo com os outros.
- O banco do teste é um clone do template no Postgres e uma cópia de arquivo no SQLite, e some no fim.
- `app.travel` faz a sessão e o flash expirarem sem mexer no SQL.
- O CSRF e o login não precisam de código no teste.
- Os asserts de status, redirect, HTML, seletor, turbo-stream, erros, flash, JSON e banco funcionam.
- O app gerado traz `config/test.yaml` e um teste que passa.
- Os testes de blog, auth e frames do rwfw-app e o `input.rs` do core usam o harness.
- O guia, a skill, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

1. **A hora exata pede `freeze()` antes de `travel_to()`.**
   - O relógio controlado anda com a hora do sistema até ser congelado.
   - Com `travel_to` e depois `freeze`, sobram alguns microssegundos entre as duas chamadas. O teste do
     `created_at` do blog falhou assim.
   - O guia manda congelar primeiro.
2. **Uma sessão criada antes de um `travel_to` distante já venceu lá.** O teste do `created_at` viaja para 2030 e
   só então faz login. O guia avisa.
3. **O config do teste vem da pasta mais próxima que tem `config/`.**
   - O item 2 dizia a pasta do pacote. Num app gerado, o `config/` fica na raiz do workspace e o teste roda em
     `crates/app`, que não tem `config/`.
   - O harness sobe a partir do pacote do teste até achar a pasta.
4. **O `MockIdp` usa o `testing::serve_with`, e não o `testing::serve`.**
   - O documento de discovery do OIDC traz a URL do próprio servidor, que só existe depois do bind.
   - O `serve_with(|url| router)` recebe a URL antes de montar o router.
5. **O template do SQLite é montado num arquivo à parte e trocado de uma vez.**
   - Dois testes do mesmo processo que montavam o template ao mesmo tempo gravavam no mesmo arquivo, e um deles
     via "no such table".
   - Agora o template é montado em `tpl_<h>.build.db`, copiado com `VACUUM INTO` para `tpl_<h>.fresh.db` e
     renomeado para `tpl_<h>.db`.
   - O `forget_template` dos testes esquece um template só, o do teste que muda as migrations.
6. **Um `migrate` que não cria a `rwfw_migrations` derrubava o boot no Postgres.**
   - A leitura do ledger falhava.
   - Sem a tabela, o ledger agora conta como vazio.
   - O `input.rs` testa um app sem migrations e pegou o caso.
7. **O `assert_redirect` aceitava outro host.**
   - `http://localhost:3000/x` e `http://localhost.evil.test/x` passavam como caminho.
   - Agora depois de `localhost` só vale `/`, `?` ou nada.
8. **O arquivo SQLite guardado com `RWFW_TEST_KEEP_DB` sumia no processo seguinte.**
   - A varredura apaga a pasta de processo morto, e o `cargo test` roda um processo por arquivo de teste.
   - A pasta do arquivo guardado ganha a marca `KEPT`, e a varredura a deixa por um dia, como faz com o clone
     do Postgres.
   - O `RWFW_TEST_KEEP_DB` foi testado à mão nos dois bancos. Num teste automático, a variável mudaria os outros
     testes que rodam junto.
9. **Os testes de auth procuravam o texto "Sign out", que é um `title`.**
   - O teste do hash guardado passava sem verificar nada.
   - Agora eles usam o seletor `button[title="Sign out"]`.
10. **O blog gerado já traz dois posts nas migrations, e o corpo pede 20 caracteres.**
    - Os testes de exemplo do `rwfw new` conferem o post pelo valor (`assert_database_has` pelo título,
      `assert_database_missing` pelo resumo), e não pela contagem.
    - O exemplo shop também ganhou dois testes: o catálogo é público, e o admin pede login.
11. **O smoke testa dois apps:** o app Postgres de sempre e um app SQLite novo, que só roda o `cargo test` e usa o
    mesmo `CARGO_TARGET_DIR`. É o "nos dois bancos" da seção Testes.
12. **Os testes do core que usam o harness pedem a feature `testing` (`required-features`).** O
    `cargo test --workspace` do CI roda os dois assim mesmo, porque a dev-dependency do rwfw-app liga a feature no
    workspace.
13. **O caso do trybuild não depende da feature.** Ele declara um `struct TestApp` local, porque o erro que testa
    vem da macro, antes dos tipos.
14. **A regra do clippy funciona com o caminho do re-export.** O `chrono::Utc::now` em `disallowed-methods` pegou a
    chamada num app gerado (Rust 1.98). Ela fica no guia e no UPGRADING; o app gerado não a liga, como diz "Fora
    do R14".
15. **Os asserts de erro e de flash são síncronos.**
    - Quando a resposta põe o cookie do flash, o harness lê a linha do `rwfw_flash` na hora, sem tirá-la.
    - A página seguinte ainda recebe os erros.
16. **O `rwfw new module` punha a dependência do módulo nos `[dev-dependencies]`.**
    - Ele acrescentava a linha no fim do `Cargo.toml` do app, e o fim agora é a tabela `[dev-dependencies]` que o
      item 8 criou. O app não compilava (`can't find crate for mod_billing`), e o smoke pegou.
    - O mesmo valeria para um app antigo que seguisse o UPGRADING, e para o scaffold num módulo com
      `[dev-dependencies]`.
    - Os dois comandos agora põem a linha no fim da tabela `[dependencies]` (`commands/manifest.rs`).
17. **O cadastro chamado direto não checava a senha (veio da alpha.12, corrigido aqui).**
    - No R13, as regras do cadastro saíram do `RegisterUserUseCase` e ficaram só no `#[input]`, que roda pela
      rota `/auth/register`.
    - Um seed ou uma tela de admin que chamasse o caso de uso criava usuário com qualquer senha.
    - O `execute` volta a chamar `input.validate()`, que com o `must_match` cobre também a confirmação. Pela
      rota, a validação roda duas vezes; ela não consulta o banco.
    - O teste `the_register_use_case_checks_the_rules_on_its_own` chama o caso de uso direto e falha sem a
      correção.
18. **Worktrees do mesmo app dividiam o template no Postgres (corrigido na alpha.14).**
    - O nome do template vinha do banco da URL e do tipo do `run_migrations`, iguais em todo checkout do app.
    - Um worktree sem uma migration nova refazia o template sem ela. Outro worktree que testava ao mesmo tempo
      seguia clonando o template já preparado pelo seu processo e via "tabela não existe".
    - Agora a pasta do pacote de teste entra no nome, e cada checkout tem o seu template. No mesmo checkout, as
      rodadas seguidas continuam aproveitando o template.
    - O último uso fica no `COMMENT ON DATABASE` do template. A varredura apaga os templates parados há 7 dias,
      como os de um worktree removido; um template sem o comentário, feito pela alpha.13, ganha um e começa a
      contar.
    - O teste `each_checkout_of_an_app_has_its_own_template` simula dois checkouts com migrations diferentes e
      falha sem a correção.
    - Achado depois da tag 0.1.0-alpha.13 e antes da publicação no crates.io. A alpha.13 ficou só como tag, e o
      R14 saiu na alpha.14.
19. **Um teste do `input.rs` falhava por acaso em 1,5% das rodadas.**
    - Ele conferia que o cookie do flash não continha o e-mail enviado, `bad`.
    - O cookie é um token de 64 caracteres hexadecimais, que às vezes contém `bad`. O defeito já existia antes do
      R14 e caiu no gate do Postgres da alpha.14.
    - O e-mail do teste passou a ser `not-an-email`, que não cabe num token hexadecimal.
