# R17 — Escopo de tenant: RLS no Postgres por request

Status: aprovada em 10/12/2026, implementada e à espera do merge. A implementação mudou o que os testes no
Postgres pediram: as funções, o `FORCE` e o `unscoped` (veja [Achados](#achados)). Antes de escrevê-la,
quatro escolhas foram feitas:

- **sem escopo, a tabela protegida não mostra nada.** Ler sem dizer o tenant não acha linha, e gravar é
  recusado. O código que cruza tenants (admin, worker, webhook) pede isso por escrito. O app conecta com um
  papel de banco que não é superusuário, porque superusuário ignora RLS, e o boot recusa a configuração em que
  as políticas não valeriam. O harness de teste conecta do mesmo jeito, para o teste de isolamento valer;
- **a conexão com o escopo chega ao handler por um extractor, o `ScopedDb`.** Ele abre a transação do request
  no primeiro uso, com o escopo já posto. O fim do request dá commit ou rollback, e um `begin()` dentro dela
  vira savepoint. Fora do request (worker, CLI, webhook, `tokio::spawn`), `scope.begin(&db)` abre a
  transação com o escopo;
- **o escopo leva tenant, usuário e chaves do app:** `rwfw.tenant_id` e `rwfw.user_id`, os dois opcionais,
  mais chaves `app.*` que o app define. A política de cada tabela usa o que precisar, e o core dá funções SQL
  para ler cada valor;
- **o app diz de onde vem o tenant, e o rwfw não tem tabela de tenants.** O app registra um resolvedor, e o
  rwfw traz três prontos: parâmetro do caminho, header e usuário da sessão. Quem confere se o usuário pertence
  ao tenant é o app. Tabela de tenants, membros e papel por tenant ficam para o R33.

Item R17 do [ROADMAP](../ROADMAP.md), onda 2 (testes e dados). Depende do R14 (o harness, que passa a
conectar como o papel do app) e do R16 (o `set_config` vai com o tenant como parâmetro do `sql!`). O R33, o
R35 e o R36 dependem dele.

## O que acontece hoje

Lido no código do rwfw e dos apps em 10/12/2026.

1. **O rwfw não sabe o que é tenant.** O `AppState.db` é um pool, e os handlers usam `state.db` direto ou
   abrem a própria transação com `state.db.begin()`. O módulo só recusa `/api/{tenant}` como prefixo de API
   (`module.rs:115`).
2. **O app conecta como superusuário.** O compose que o `rwfw new` gera cria o banco com `POSTGRES_USER: rwfw`,
   e esse usuário é superusuário na imagem oficial do Postgres. O app e o harness de teste conectam com ele.
   Superusuário ignora RLS sempre, até com `FORCE`. Então ligar RLS hoje não protegeria nada, e o teste de
   isolamento passaria sem testar.
3. **O admin global atravessa tudo.** `CurrentUser::can` devolve `true` para qualquer permissão quando o
   usuário tem o papel `admin` (`auth.rs:89-94`).

**Nos apps (levantamento de 10/12/2026):**

| App | Tenant | De onde vem por request | Conecta como | Fora do request |
|---|---|---|---|---|
| Coffrebox | o cofre; um usuário em vários | caminho `/vaults/{vault_id}`, ou token de app ligado a um cofre | superusuário, dono das tabelas | CLI `rotate-account-key` |
| api-broker | o cliente M2M, e o condomínio que o api-cloud delega | JWT → `broker.clientes`; header `x-broker-contexto`, aceito só do api-cloud | `api_broker`, sem superusuário, dono das tabelas | laços de recuperação, retenção e pagamentos; `tokio::spawn` da consulta |
| lettrebox | a conta; um usuário em uma só | sessão → `account_members` | superusuário | worker de jobs, webhooks Stripe e NFSe, `/admin` |
| neodrive | o próprio usuário | header `x-device-token` → `device.user_id` | superusuário | nenhum |
| portal do clia | a organização; um usuário em uma só | sessão → membro, achado por e-mail; bearer de dispositivo; token compartilhado | superusuário | websockets por dispositivo |

- **Ninguém usa RLS.** O tenant vai à mão como parâmetro do SQL, resolvido dentro do handler ou do
  repositório, muitas vezes mais de uma vez por request. O api-cloud (NestJS, fora do rwfw) já usa: RLS com
  `current_setting('vizzita.tenant_id', true)` e `FORCE` em 12 tabelas.
- **Um `tenant_id` só não serve para todos.** No Coffrebox o acesso é "os cofres de que sou membro", que
  depende do usuário. No neodrive o tenant é o usuário. O api-broker precisa do par cliente e condomínio.
- **As colunas variam:** `vault_id`, `account_id`, `organization_id`, `cliente_id`, `condominio_id`,
  `conta_ref` (varchar). Algumas são nulas (`jobs.account_id` para job global, `access_tokens.vault_id`).
  Há tabelas globais misturadas (planos, caches, eventos do Stripe).
- **A checagem e a escrita rodam em conexões diferentes.** O `require_vault_role` do Coffrebox e o
  `access_context` do lettrebox leem no pool, e a escrita vem depois numa transação. O portal do clia não usa
  transação nenhuma.
- **Vazamentos achados.** No portal do clia:
  - o `delete_team` (`repository.rs:1763-1822`) carrega o time sem filtrar a organização, e os dois `DELETE`
    também não filtram. Dá para apagar o time de outra organização sabendo o UUID e o nome, quando o time não
    tem workspace;
  - o `has_role("admin")` libera qualquer workspace;
  - o `CLIA_SYNC_TOKEN` cai no literal `"clia-dev-sync"` quando falta e escreve na organização "padrão".

  O Coffrebox já achou e consertou um vazamento entre cofres (`tests/mutacao_de_outro_cofre.rs`).
- **Testes de isolamento:** fortes no Coffrebox e no lettrebox, parciais no api-broker, só no SQLite no
  neodrive e nenhum no clia.

**Verificado num Postgres 16 antes de escrever:**

- um login superusuário com a opção de conexão `role=x` age como `x`. O `current_user` é `x`, sem superusuário,
  e o RLS vale. O sqlx manda essa opção pela URL (`options`);
- com `ENABLE` e `FORCE`, sem escopo, a leitura volta vazia e o `INSERT` é recusado ("new row violates
  row-level security policy");
- `set_config(.., true)` vale até o fim da transação, inclusive num savepoint. Depois do commit, a mesma
  conexão lê `''`, não `NULL`, então as funções usam `nullif(.., '')`;
- `set_config('rwfw.unscoped', 'on', true)` no começo de um texto com vários comandos (o corpo de uma
  migration) vale para o texto todo e some depois;
- uma view criada por superusuário, sem `security_invoker`, mostra todas as linhas ao papel do app. A mesma
  view com `security_invoker = on` não mostra;
- uma constraint `UNIQUE` vê as linhas de todos os tenants: gravar um e-mail que outro tenant já tem dá
  "duplicate key";
- um tenant que não converte (`'abc'::uuid`) dá erro, e não passa calado.

## Quem usa

- **O dev do app:**
  - protege a tabela numa migration (`SELECT rwfw.protect('items', 'vault_id')`);
  - registra o resolvedor;
  - troca o `state.db` pelo `ScopedDb` nos handlers que tocam a tabela;
  - usa `Scope::begin` nos workers.

  Pode tirar o `WHERE vault_id = ..` que repetia em toda consulta. A adoção vai tabela por tabela: uma tabela
  sem RLS continua como hoje.
- **Os cinco apps:** cada aviso diz o caminho (seção Release).
- **O R33, o R35 e o R36:** o papel por tenant, o token por tenant e o SSO por organização partem do escopo
  e do resolvedor.

## O que muda

1. **O papel de execução: `database.runtime_role`.**

   ```yaml
   database:
     url: "postgres://rwfw:rwfw@localhost:54329/coffrebox"
     runtime_role: coffrebox_runtime
   ```

   - **O pool do app age como o papel.** Isso vale para o `state.db` e para o pool dos requests. Eles conectam
     pela URL e mandam a opção de conexão `role`, então cada conexão já nasce como o papel, sem um `SET` a cada
     uso. O `current_user` é o papel, e o `session_user` continua o login.
   - **As migrations e os comandos `migrate`, `rollback` e `status` continuam como o login,** que é o dono das
     tabelas. O `db::connect` não muda, e o `run_migrations` do app também não.
   - **Ao subir, no `rwfw migrate` e no harness, o rwfw, conectado como o login:**
     - cria o papel quando ele falta (`CREATE ROLE x NOLOGIN`), se o login puder. Senão, para e mostra o SQL
       que um admin do banco deve rodar;
     - confere que o login pode agir como o papel: o superusuário pode sempre, os outros precisam de
       `GRANT x TO login`. Quando não pode, para do mesmo jeito;
     - dá ao papel `USAGE` nos schemas do banco (todos menos `pg_*` e `information_schema`), `SELECT, INSERT,
       UPDATE, DELETE` nas tabelas e views deles e `USAGE, SELECT, UPDATE` nas sequências. Isso roda de novo a
       cada vez e cobre as tabelas novas.
   - **O papel não é dono de nada e não faz DDL:** não altera tabela, não desliga RLS e não apaga política.
   - **Sem `runtime_role`, nada muda:** o app conecta como hoje.
   - **Produção com dois logins.** A URL do app é o login de execução, e o `runtime_role` tem o mesmo nome. A
     troca vira nada, e os grants vêm do `rwfw migrate` rodado com a URL do dono.
   - **Contra o que isso protege.** Protege do filtro esquecido e do id de outro tenant no código. Não protege
     de quem executa SQL arbitrário:
     - com um login superusuário, um SQL injetado pode voltar a ele;
     - qualquer SQL pode chamar `set_config('rwfw.unscoped', ..)`.

     Injeção é assunto do R16. Em produção, o guia recomenda um login sem superusuário.
2. **Funções e políticas no banco.** Uma migration do core cria o schema `rwfw`, com:
   - **`rwfw.tenant_id()`, `rwfw.user_id()` e `rwfw.setting('app.x')`:** devolvem `text`, ou `NULL` quando o
     valor não foi posto;
   - **`rwfw.unscoped()`:** devolve `boolean`;
   - **`rwfw.protect(tabela, coluna)`:**
     - liga `ENABLE` e `FORCE ROW LEVEL SECURITY`;
     - cria a política `rwfw_tenant`, com `coluna = rwfw.tenant_id()::<tipo da coluna>` no `USING` e no
       `WITH CHECK`. O cast fica do lado da função, para o índice da coluna continuar valendo;
     - cria a política `rwfw_unscoped`, que libera tudo quando o escopo é `unscoped`. As políticas
       permissivas do Postgres somam com OR, então a política do app não repete esse caso;
     - roda de novo sem erro;
   - **`rwfw.enable(tabela)`:** o mesmo, sem `rwfw_tenant`. O app escreve a política dele. No Coffrebox, por
     exemplo, o acesso a um item depende de ser membro do cofre:

     ```sql
     SELECT rwfw.enable('items');
     CREATE POLICY membro ON items
       USING (vault_id = rwfw.tenant_id()::uuid OR EXISTS (
         SELECT 1 FROM vault_members m
         WHERE m.vault_id = items.vault_id
           AND m.user_id = rwfw.user_id()::uuid
           AND m.status = 'active'))
       WITH CHECK (vault_id = rwfw.tenant_id()::uuid OR EXISTS (
         SELECT 1 FROM vault_members m
         WHERE m.vault_id = items.vault_id
           AND m.user_id = rwfw.user_id()::uuid
           AND m.status = 'active'));
     ```

   - **`rwfw.unprotect(tabela)`:** desliga o RLS e tira as duas políticas do rwfw, para o `down` de uma
     migration (R15).

   A tabela pode ter schema (`'lettrebox.mailboxes'`). Uma linha com a coluna do tenant `NULL` só aparece sem
   escopo. As variáveis do Postgres são `rwfw.tenant_id`, `rwfw.user_id` e `rwfw.unscoped`. O ROADMAP falava
   em `app.tenant_id`: o prefixo `app.` fica para as chaves do app.

   No SQLite, a migration do core tem um `.sqlite.sql` que não faz nada. A migration do app que chama
   `rwfw.protect` precisa do próprio `.sqlite.sql`, sem a chamada.
3. **O `Scope`.**

   ```rust
   let scope = Scope::new()
       .tenant(conta_id)
       .user(usuario.id)
       .set("app.condominio", condominio);
   let tudo = Scope::unscoped("worker: claim jobs");
   ```

   - **Valores:** cada um entra como texto, pelo `Display` (o `Uuid` sai no formato que o Postgres lê).
     `tenant` e `user` são opcionais.
   - **Chaves do app:** o `set` aceita só `app.` seguido de `[a-z0-9_]`. Uma chave fora disso entra em
     pânico com uma mensagem, como uma rota mal escrita. Assim o app não mexe em `rwfw.*` nem em variáveis do
     próprio Postgres.
   - **Leitura:** `scope.tenant_id()`, `scope.user_id()`, `scope.get("app.x")` e `scope.is_unscoped()`.
   - **`Scope::unscoped(motivo)`:** pede um `&'static str` com o motivo. Ele vai para o log (`debug`, alvo
     `rwfw::scope`) a cada transação aberta assim, e dá para achar todos os usos com grep.
   - **Tipo:** o `Scope` é `Clone`, `Send` e `Sync`. O `Debug` mostra o tenant, o usuário e os nomes das
     chaves do app, sem os valores delas.
4. **O resolvedor: `RwfwApp::scope(..)`.**

   ```rust
   RwfwApp::new(config)
       .scope(scope::from_path::<Uuid>("vault_id").check(membro_do_cofre))
   ```

   ```rust
   async fn membro_do_cofre(check: TenantCheck<Uuid>) -> Result<bool, AppError> {
       let Some(usuario) = check.user else { return Ok(false) };
       let db = Scope::new().user(usuario.id).begin(&check.state.db).await?;
       let membro = sql!("SELECT 1 FROM vault_members
                          WHERE vault_id = {check.tenant} AND user_id = {usuario.id}
                            AND status = 'active'")
           .optional(&db)
           .await?;
       Ok(membro.is_some())
   }
   ```

   - **`scope::from_path::<T>(nome).check(f)`:** o tenant vem do parâmetro da rota.
     - Uma rota sem o parâmetro dá escopo sem tenant, só com o usuário.
     - Um parâmetro que não converte em `T` dá 404.
     - O `check` que devolve `false` dá 404: para quem não é membro, o tenant não existe, e é o mesmo que o
       RLS mostraria.
     - Um `Err` do `check` sai como está.
   - **`scope::from_header::<T>(nome).check(f)`:** o mesmo, com um header. O header ausente dá escopo sem
     tenant, e um header que não converte dá 400.
   - **`scope::from_user(f)`:** a função recebe o usuário logado e devolve o tenant dele (`Option<T>`). Serve
     a quem tem um tenant por usuário, como o lettrebox e o clia. A própria busca já é a checagem. Sem usuário
     logado, o escopo fica sem tenant.
   - **A checagem não pode ser esquecida.** Sem `.check(..)`, o `from_path` e o `from_header` não compilam no
     `.scope(..)`, com a mensagem "the tenant from the path needs `.check(..)`".
   - **O usuário entra sozinho:** os três põem `rwfw.user_id` quando há usuário na sessão.
   - **Sem resolvedor registrado,** o escopo tem só o usuário da sessão, ou nada.
   - **Resolvedor próprio:** o app implementa `ScopeResolver`, com
     `async fn resolve(&self, auth: &mut Authorize<'_>) -> Result<Scope, AppError>`. É o mesmo `Authorize` do
     `#[input(authorize = ..)]`, que ganha `header(nome)`. O api-broker, por exemplo, lê o `Autenticado` que o
     middleware dele põe nas extensions.
   - **Admin:** o resolvedor confere a permissão de plataforma e devolve `Scope::unscoped("admin")` nas rotas
     de admin. O papel `admin` do rwfw sozinho não atravessa tenants no banco.
   - **Quando roda:** uma vez por request, na primeira vez que algo pede o escopo (o `ScopedDb`, o extractor
     `Scope` ou o `auth.db()`). O resultado fica nas extensions. Uma rota que não pede nada não paga nada.
5. **O `ScopedDb`.**

   ```rust
   async fn mostrar(db: ScopedDb, Path((_, id)): Path<(Uuid, Uuid)>) -> Result<Html<String>, AppError> {
       let item = sql!("SELECT * FROM items WHERE id = {id}")
           .optional(&db)
           .await?
           .ok_or_else(|| AppError::NotFound("item".into()))?;
       // ...
   }
   ```

   - **Funciona onde o `state.db` funciona:** implementa `ConnectionTrait` e `TransactionTrait` do sea-orm,
     então serve ao `sql!`, às entities e aos repositórios que já recebem `C: ConnectionTrait`.
   - **A transação do request:** abre na primeira consulta, com o escopo posto num só comando
     (`SELECT set_config(..), set_config(..)`). É uma por request, e os clones do `ScopedDb` dividem a mesma.
   - **`db.begin()` vira savepoint:** o rollback dele desfaz só o que veio depois.
   - **No fim do request:**
     - **commit** quando o handler terminou sem erro, inclusive um 4xx devolvido como `Ok`;
     - **rollback** quando o handler devolveu `Err(AppError)`, a resposta é 5xx ou o handler entrou em
       pânico;
     - **se o commit falha,** a resposta vira 500, para o cliente não achar que gravou.
   - **`db.commit()` e `db.rollback()` no meio do handler** fecham o que já foi feito, e a próxima consulta
     abre outra transação com o mesmo escopo. Serve para gravar uma tentativa errada e depois devolver o
     erro.
   - **`db.scope()`** devolve o `Scope`, para um `tokio::spawn` levar um clone.
   - **Fora do request:** usado depois que o request acabou (dentro de um `spawn`, por exemplo), o
     `ScopedDb` falha com uma mensagem que aponta o `scope.begin`.
   - **Pool próprio:** as transações de request usam um pool separado, com `database.scope_connections`
     conexões (por padrão, o mesmo número de `max_connections`). Assim, um handler que segura a transação e
     chama algo que usa o `state.db` não fica esperando por uma conexão que ele mesmo prende. Escrever pelo
     `state.db` numa linha que a transação do request travou continua esperando, e o guia avisa.
   - **O extractor `Scope`** lê o escopo do request sem abrir transação.
   - **`Authorize::db()`** devolve o `ScopedDb` do request, para o `#[input(check = ..)]` do R13 ver as
     linhas do tenant.
6. **Fora do request: `Scope::begin`.**

   ```rust
   // worker do lettrebox
   let tx = Scope::unscoped("worker: claim jobs").begin(&state.db).await?;
   let jobs = claim_pending_jobs(&tx).await?;
   tx.commit().await?;
   for job in jobs {
       let tx = Scope::new().tenant(job.account_id).begin(&state.db).await?;
       run(&job, &tx).await?;
       tx.commit().await?;
   }
   ```

   - **`scope.begin(&db)`** devolve a `DatabaseTransaction` do sea-orm com o escopo posto. Largar sem commit dá
     rollback, como no `db.begin()`. O nome segue o `db.begin()`.
   - **Trabalho que sai do request:** `let scope = db.scope().clone();` antes do `tokio::spawn`, e
     `scope.begin(&state.db)` dentro dele. O tenant não viaja escondido num task-local.
   - **Webhook:** o resolvedor dá escopo vazio, porque não há sessão. O handler acha a conta com `unscoped`
     e segue com o escopo dela.
   - **CLI:** o mesmo que o worker.
7. **O boot recusa o que desligaria as políticas.** No Postgres, quando o banco tem alguma tabela com RLS ou
   com política, o `build`, depois de conectar o pool do app, para com uma mensagem em quatro casos:
   - o papel do app é superusuário ou tem `BYPASSRLS`;
   - uma tabela com RLS não tem `FORCE`, e o papel do app é dono dela ou herda do dono;
   - uma tabela tem política, mas o RLS está desligado, então a política não vale;
   - uma view lê uma tabela com RLS e não tem `security_invoker`, então roda como o dono dela.

   Um app sem tabela protegida sobe como hoje, até conectado como superusuário.
8. **A recusa do RLS vira 404.** O `From<DbErr>` do `AppError` reconhece a recusa do Postgres ("new row
   violates row-level security policy") e devolve `NotFound`. O log ganha um `warn` com a tabela e com quais
   partes do escopo estavam postas, sem os valores. `UPDATE` e `DELETE` de linha invisível não dão erro: mexem
   em 0 linhas, como um id que não existe.
9. **Migrations rodam sem escopo.** No Postgres, o corpo de cada migration começa com
   `set_config('rwfw.unscoped', 'on', true)`. Um backfill numa tabela protegida funciona também quando o
   login não é superusuário, e a variável some no fim do corpo.
10. **SQLite.** O SQLite não tem RLS, então:
    - não há funções nem políticas;
    - o resolvedor roda e nega como no Postgres;
    - o `ScopedDb` não abre transação por request. O pool do SQLite tem uma conexão só, e segurá-la travaria os
      outros requests e o código do rwfw que usa o `state.db` no meio. Cada comando faz commit sozinho, como
      hoje, e o `db.begin()` abre uma transação de verdade;
    - o `Scope::begin` é um `begin` comum.

    A garantia de isolamento pelo banco é só do Postgres, e o guia diz isso com essas palavras.
11. **Testes.**
    - **O harness conecta o app como o papel do config.** O template é migrado como o login e ganha os grants,
      e o clone herda os dois. A checagem do boot roda no teste.
    - **`rwfw_core::testing::assert_tenant_tables_protected(&db, colunas, excecoes)`** falha, com uma linha
      por achado:
      - para cada tabela que tem uma das colunas de tenant (`&["vault_id"]`) e não tem RLS com `FORCE` e ao
        menos uma política;
      - para cada view materializada que lê uma tabela protegida. RLS não vale para o conteúdo dela.

      Cada exceção vem com o motivo: `&[("audit_events", "append-only, lida só pelo dono")]`. No SQLite, o
      assert não faz nada.
    - **O teste de request passa pelo mesmo caminho da produção:** sessão, resolvedor e transação.
12. **O `rwfw new`** põe `runtime_role: <banco>_runtime` no config dos apps com Postgres. O compose não muda:
    o login `rwfw` cria o papel ao subir.
13. **Guia `docs/TENANCY.md`** (`rwfw docs tenancy`), em inglês:
    - o papel de execução e contra o que ele protege;
    - `protect`, `enable` e política própria;
    - os resolvedores;
    - as regras da transação do request;
    - worker, `spawn`, CLI e webhook;
    - admin com `unscoped`;
    - o SQLite;
    - os testes e o assert.

    **Cuidados:**
    - `UNIQUE` por tenant (`(account_id, email)`), senão o "duplicate key" diz que o valor existe em outro
      tenant;
    - FK composta com o tenant (`(vault_id, item_id)`), porque a checagem da FK ignora RLS;
    - views com `security_invoker`;
    - views materializadas;
    - funções `SECURITY DEFINER`;
    - linhas com tenant nulo;
    - índice na coluna do tenant;
    - `DEFAULT (rwfw.tenant_id())::uuid` na coluna, opcional;
    - o PgBouncer em modo de transação não passa a opção `role`: use um login que já é o papel.

    **Antes e depois** de cada padrão dos apps:
    - o `require_vault_role` do Coffrebox;
    - o `access_context` do lettrebox;
    - o `workspace_access_condition` do clia;
    - o `x-broker-contexto` do api-broker;
    - o `x-device-token` do neodrive.

    O `MODULES.md`, o `AUTH.md`, o `TESTING.md` e as skills `rwfw-module` e `rwfw-scaffold` apontam para ele.

## Mensagens

Ao subir:

- "the app connects to Postgres as `rwfw`, a superuser, and superusers ignore row-level security, so `items`
  and `item_versions` would be open to every tenant; set `database.runtime_role` (docs/TENANCY.md)";
- "the app's role `x` has BYPASSRLS, which ignores row-level security on `items`; use a role without it";
- "table `items` has row-level security without FORCE, and the app's role `coffrebox_runtime` owns it, so
  the policies do not apply; use `rwfw.protect`/`rwfw.enable`, or `ALTER TABLE items FORCE ROW LEVEL
  SECURITY`";
- "table `items` has policies, but row-level security is off, so they do not apply; `ALTER TABLE items
  ENABLE ROW LEVEL SECURITY`, or use `rwfw.protect`";
- "view `item_totals` reads `items`, which has row-level security, but runs as its owner; `ALTER VIEW
  item_totals SET (security_invoker = on)`";
- "role `api_broker_runtime` does not exist and `api_broker` cannot create it; run as a database admin:
  `CREATE ROLE api_broker_runtime NOLOGIN; GRANT api_broker_runtime TO api_broker;`";
- "`api_broker` cannot act as `api_broker_runtime`; run as a database admin: `GRANT api_broker_runtime TO
  api_broker;`".

Na compilação:

- "the tenant from the path needs `.check(..)`: check it against the user before it reaches the database"
  (e o mesmo para o header).

Na execução:

- `Scope::set` com chave errada: "Scope::set: `condominio` is not an app key; app keys look like
  `app.condominio`";
- `ScopedDb` numa rota fora do `build`: "ScopedDb needs the scope layer that RwfwApp::build adds; this route
  was added outside it";
- `ScopedDb` depois do request: "the request's scope ended; for work that outlives the request, clone
  `db.scope()` and call `scope.begin(&state.db)` (docs/TENANCY.md)";
- `auth.db()` dentro do resolvedor: "a scope resolver cannot use the request's ScopedDb, which depends on
  it; open `Scope::begin` with the scope the check needs";
- a recusa do RLS, no log (`warn`): "write refused by row-level security on `items` (scope: tenant set,
  user set)";
- tabela sem grant: "permission denied for table `x`: the app's role gets its grants at startup and on `rwfw
  migrate`; a table created outside the migrations needs one of them again".

No assert dos testes, uma linha por achado: "table `invoices` has column `account_id` but no row-level
security; protect it with `SELECT rwfw.protect('invoices', 'account_id')` in a migration, or list it as an
exception with a reason".

## Onde o código mora

- `crates/rwfw-core/src/scope/`:
  - `mod.rs`: `Scope`, chaves, `begin`;
  - `resolver.rs`: `ScopeResolver`, `from_path`, `from_header`, `from_user`, `TenantCheck`;
  - `request.rs`: `ScopedDb`, o extractor `Scope` e o layer do commit e rollback;
  - `role.rs`: o papel e os grants;
  - `check.rs`: a checagem do boot.
- `crates/rwfw-core/src/migrations/`: a migration do schema `rwfw`, com o `.sqlite.sql` vazio.
- `crates/rwfw-core/src/db.rs`: a conexão com a opção `role`. O `connect` de hoje não muda.
- `crates/rwfw-core/src/app.rs`:
  - `RwfwApp::scope`;
  - o pool dos requests;
  - o layer, dentro do layer da sessão;
  - o papel e a checagem no `build`.

  O `AppState` ganha um campo. Ninguém monta o `AppState` à mão, nem no rwfw nem nos cinco apps.
- `crates/rwfw-core/src/config.rs`: `runtime_role` e `scope_connections`.
- `crates/rwfw-core/src/input.rs`: `Authorize::header` e `Authorize::db`.
- `crates/rwfw-core/src/error.rs`:
  - a recusa do RLS vira `NotFound`;
  - a resposta de um `AppError` leva uma marca que o layer lê para dar rollback.
- `crates/rwfw-core/src/migration/mod.rs`: o `unscoped` no corpo, no Postgres.
- `crates/rwfw-core/src/command.rs`: o `migrate` prepara o papel depois de migrar.
- `crates/rwfw-core/src/testing/`: o harness com o papel e o `assert_tenant_tables_protected`.
- `crates/rwfw-cli`: o `runtime_role` no config do `rwfw new` e o guia `tenancy` no `rwfw docs`.
- `docs/TENANCY.md`, `MODULES.md`, `AUTH.md`, `TESTING.md`, as skills, CHANGELOG, UPGRADING e ROADMAP.

## Alternativas descartadas

- **Sem escopo, ver tudo, como hoje.** O RLS valeria só dentro da transação com escopo, que trocaria de papel
  com `SET LOCAL ROLE`. Esquecer o escopo continuaria vazando, e o R17 existe para isso não depender de
  lembrar.
- **Só o bloco explícito, sem extractor.** É mais visível, mas cada handler fica mais longo, e o padrão
  "checa no pool, escreve na transação" dos apps continua.
- **Só o `tenant_id`.** O Coffrebox, o neodrive e o api-broker teriam de encaixar o modelo deles nele.
- **Tabela de tenants no mod-auth agora.** Adianta o R33, e cada app teria de trocar o modelo dele por esse.
- **Filtro na camada do app,** como o guard do Prisma no api-cloud ou um filtro nas entities do sea-orm. Não
  cobre o SQL cru do `sql!`, que todos os apps usam, e as tabelas sem a coluna pedem join.
- **O tenant num task-local, como o `Clock`.** O `tokio::spawn` perderia o valor sem aviso, e o banco precisa
  dele por transação de qualquer jeito. O `Scope` explícito mostra onde ele passa.
- **`set_config(.., false)` de sessão ao pegar a conexão do pool.** Se a limpeza falhar, o tenant passa ao
  próximo request. O valor local some sozinho no fim da transação, e isso foi verificado.
- **Políticas `TO <papel>`, como no Loreful.** Poriam nas migrations o nome do papel, que muda por app e por
  ambiente. `FORCE`, políticas para todos e a política `rwfw_unscoped` dão o mesmo sem o nome.
- **Transação por request também no SQLite.** Com uma conexão só, ela seguraria todos os requests e travaria
  o código que usa o `state.db` no meio.
- **Banco por tenant,** como o Laravel Rust. Seriam N migrations e N pools, e o admin entre tenants ficaria
  difícil. Os apps dividem tabelas.

## Fora do R17

- Tabela de tenants, membros, troca de tenant e papel por tenant (R33); token por tenant (R35); SSO por
  organização (R36).
- Separar admin da plataforma de admin do tenant no `CurrentUser::can` (R33). O R17 só garante que o papel
  `admin` não atravessa tenants no banco sem o resolvedor dizer `unscoped`.
- Escopo nos canais e no broadcaster do SSE (R18 e R33).
- Banco ou schema por tenant.
- Isolamento no SQLite.
- Migrar os apps e consertar os achados do clia: os avisos apontam o caminho.
- Mexer na coluna do tenant (`DEFAULT`, `NOT NULL`): o `rwfw.protect` só liga o RLS e as políticas.

## Release

0.1.0-alpha.18. Nada quebra para um app que não define `runtime_role` e não protege tabela. Duas coisas
mudam para todos:

- a migration nova do core cria o schema `rwfw` no próximo migrate;
- a recusa do RLS vira 404. Antes seria 500, e nenhum app tem RLS hoje.

**No UPGRADING:**

1. rodar as migrations, que criam o schema `rwfw` e as funções;
2. pôr `runtime_role` no config. O rwfw cria o papel e dá os grants ao subir. Com um login sem
   superusuário, o admin do banco cria o papel, e a mensagem do boot diz o SQL;
3. proteger as tabelas aos poucos:
   - uma migration com `rwfw.protect`;
   - o resolvedor;
   - o `ScopedDb` nos handlers que tocam a tabela;
   - o `Scope::begin` nos workers;
   - o `assert_tenant_tables_protected` num teste;
4. quem testa no SQLite: o isolamento pelo banco só se testa no Postgres.

**Avisos aos apps, pela inbox do ai-memory:**

- **Coffrebox:**
  - o tenant é o cofre, e o usuário tem vários. O resolvedor é `from_path::<Uuid>("vault_id").check(..)`
    mais o token de app, que já traz o cofre, então é um resolvedor próprio;
  - a política é por membro, com `rwfw.user_id()`, como no exemplo do item 2;
  - o `require_vault_role` vira o `check`, e o "checa no pool, escreve na transação" some com o `ScopedDb`;
  - `access_tokens.vault_id` e `audit_events.vault_id` são nulos;
  - o `rotate-account-key` usa `unscoped`;
  - conecta como superusuário, então precisa do `runtime_role`.
- **api-broker:**
  - o login já não é superusuário, mas é dono das tabelas e não cria papel (`NOCREATEROLE`). O papel de
    execução vem do script de init, com o `GRANT` ao `api_broker`;
  - as chaves são `app.cliente` e `app.condominio`;
  - os laços de fundo leem com `unscoped` e trabalham com o escopo da linha;
  - o `tokio::spawn` da orquestração leva o `Scope`;
  - os estados próprios usam `Scope::begin(&db)`;
  - os caches globais ficam sem proteção;
  - o `SET LOCAL` de timeout continua.
- **lettrebox:**
  - é o caso direto: `from_user` com `account_members`, e `rwfw.protect` nas 12 tabelas com `account_id`;
  - os jobs globais têm `account_id` nulo: o worker reivindica com `unscoped` e roda cada job com o escopo
    dele;
  - o `/admin` usa `unscoped` depois de conferir `accounts.platform_admin`;
  - os webhooks acham a conta com `unscoped`;
  - conecta como superusuário.
- **neodrive:**
  - o tenant é o usuário: um resolvedor próprio pelo `x-device-token` põe `rwfw.user_id`;
  - as políticas olham `provider_account_ref.user_id`, e `node` e `change_log` chegam a ela por `EXISTS`;
  - os testes rodam no SQLite e não testam as políticas, então precisa de um teste no Postgres para isso;
  - conecta como superusuário.
- **portal do clia:** não tem inbox; recebe pela main. Antes do R17, três achados:
  - o `delete_team` apaga o time de outra organização (`repository.rs:1763-1822`);
  - o `has_role("admin")` libera qualquer workspace;
  - o `CLIA_SYNC_TOKEN` tem valor padrão no código.

  E dois pontos que pesam na adoção:
  - a organização é achada por e-mail, com um `UPDATE` a cada leitura;
  - não há transação nem teste de isolamento.

  Com o R17: `from_user`, `rwfw.protect` em `organization_id`, e políticas por `EXISTS` nas tabelas que
  chegam à organização pelo workspace ou pelo card.

## Testes

**Core, sem banco:**

- o `Scope`: construção, chaves válidas e inválidas e o `Debug` sem os valores das chaves do app;
- `trybuild`: `from_path` e `from_header` sem `.check` não compilam, com a mensagem.

**Core, no Postgres:**

- **papel:**
  - é criado e ganha os grants;
  - o pool do app roda como ele, e o login continua o `session_user`;
  - as migrations rodam como o login;
  - as mensagens de papel ausente e de login que não pode agir como ele;
- **boot:** cada um dos quatro casos recusa com a mensagem, e um app sem tabela protegida sobe como
  superusuário;
- **`rwfw.protect`:**
  - com colunas `uuid`, `text`, `varchar` e `bigint`;
  - o plano usa o índice da coluna;
  - roda de novo sem erro;
  - o `rwfw.unprotect` desfaz;
- **isolamento:**
  - sem escopo, a leitura volta vazia, e o `INSERT` vira 404 com o `warn`;
  - o tenant A não lê, não altera e não apaga as linhas de B, nem grava com o id de B;
  - uma política própria com `rwfw.user_id()` (membro, como no Coffrebox) e outra com `rwfw.setting('app.x')`;
  - `unscoped` vê tudo, e o motivo vai para o log;
- **resolvedores:**
  - `from_path` com membro, sem ser membro (404), com o parâmetro inválido (404) e numa rota sem o
    parâmetro;
  - `from_header`, `from_user`, um resolvedor próprio e nenhum resolvedor (só o usuário);
- **transação do request:**
  - commit no `Ok`, inclusive num `Ok` com 4xx;
  - rollback no `Err`, no 5xx e no pânico;
  - o commit que falha vira 500;
  - `db.commit()` no meio, e o `begin()` dentro como savepoint;
  - o `ScopedDb` depois do request falha com a mensagem, e o `scope.clone().begin()` dentro do `spawn`
    funciona;
- **nada vaza entre requests:** com o pool de uma conexão, um request depois de outro não vê o tenant do
  anterior;
- **sem travar:** com `max_connections` e `scope_connections` em 1, requests simultâneos que misturam o
  `ScopedDb` e o `state.db` terminam;
- **`Authorize::db()`** no `#[input(check = ..)]` vê as linhas do tenant;
- **migration:** um backfill numa tabela protegida, com um login dono sem superusuário, passa;
- **o assert:** acha a tabela sem RLS, sem `FORCE` e sem política, e a view materializada; aceita a
  exceção com motivo.

**Core, no SQLite:**

- a migration do core passa;
- o resolvedor nega;
- o `ScopedDb` grava sem transação por request, e o `db.begin()` funciona;
- o `Scope::begin` funciona;
- o assert não faz nada.

**O que já existe continua passando:** a suíte inteira nos dois bancos, agora com o app de teste rodando como
o papel, mais o e2e e o smoke. O app que o `rwfw new` gera sobe com o `runtime_role`.

## Pronto quando

- O `runtime_role` funciona:
  - o pool do app age como o papel;
  - as migrations rodam como o login;
  - o papel é criado e ganha os grants;
  - o boot recusa os quatro casos.
- O schema `rwfw` tem as funções, o `protect`, o `enable` e o `unprotect`, e o SQLite segue sem eles.
- O `Scope`, os três resolvedores prontos e o próprio, o `ScopedDb`, com as regras de commit e rollback e o
  pool próprio, e o `Scope::begin` com `unscoped` e motivo existem.
- A recusa do RLS vira 404, e as migrations rodam sem escopo.
- O harness conecta como o papel, e o `assert_tenant_tables_protected` existe.
- O `rwfw new` põe o `runtime_role` no config.
- O guia `rwfw docs tenancy`, as skills, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

Do que apareceu durante a implementação, em 10/12/2026. Os três primeiros mudam o desenho aprovado. O
guia `docs/TENANCY.md` descreve o que ficou.

- **As funções ficam em `public`, com o prefixo `rwfw_`, e não num schema `rwfw`:** `rwfw_protect`,
  `rwfw_enable`, `rwfw_unprotect`, `rwfw_tenant_id()`, `rwfw_user_id()` e `rwfw_setting(..)`. O login de
  dev de todo app se chama `rwfw`, e o `search_path` padrão começa por `"$user"`. Com o schema `rwfw`
  criado, as tabelas das migrations seguintes iam para ele, e o papel de execução, que procura em
  `public`, não as achava.
- **`Scope::unscoped` troca de papel, em vez de ligar um setting.** A política `rwfw_unscoped` com
  `rwfw.unscoped() = on` somava com a do tenant por OR, e o plano virava seq scan: o índice da coluna do
  tenant deixava de servir, o que um teste da própria spec pegou. Agora a política `rwfw_unscoped` vale
  só para um papel (`TO <papel>`), e as consultas dos outros papéis nem a veem. O `Scope::unscoped` faz
  `set_config('role', <papel>, true)` na mesma instrução dos outros settings, e o `current_user` mostra o
  papel. O setting `rwfw.unscoped`, a função `rwfw.unscoped()` e a constante `UNSCOPED_SETTING` saíram.
  - O papel é `<login das migrations>_unscoped` (`rwfw_unscoped` em dev), gravado por uma função
    `rwfw_unscoped_role()` que a migration do core cria. Com um nome só no servidor, o login de um app
    poderia conectar no banco de outro app e virar esse papel, que tem os grants lá.
  - O `rwfw_enable` cria o papel (`NOLOGIN NOINHERIT`), a política e o grant da tabela. Um login sem
    `CREATEROLE` para ali, com o SQL para o admin.
  - O `prepare` dá ao papel os mesmos grants do papel de execução e deixa o login e o papel de execução
    trocarem para ele sem herdar as linhas (`WITH INHERIT FALSE, SET TRUE` no Postgres 16; antes do 16,
    um grant comum só a um papel `NOINHERIT`). O que não consegue conceder vira um `warn`, porque só o
    `unscoped` precisa.
  - O boot recusa um papel de execução que herda o papel do `unscoped`.
  - O papel de execução que o rwfw cria passa a ser `NOINHERIT`.
- **Sem `FORCE`** (decidido na entrevista de 10/12/2026). Com `FORCE`, o dono das tabelas também fica
  sob as políticas. Um backfill rodado por um login dono que não é superusuário, como o do api-broker,
  não veria linha nenhuma, e o `UPDATE` afetaria 0 linhas sem erro. Sem `FORCE`, o dono (o login das
  migrations) passa pelas políticas, como é o padrão do Postgres, e o papel de execução, que não é dono,
  fica sob elas. Por isso:
  - as migrations rodam sem nenhum setting, e o item 9 (o `set_config('rwfw.unscoped', ..)` no corpo
    de cada migration) saiu;
  - a recusa do boot é "o papel do app é dono da tabela ou herda do dono", com ou sem `FORCE`;
  - o assert deixou de acusar "sem `FORCE`".
- **Os grants valem também para as tabelas que vêm depois:** o `prepare` roda `ALTER DEFAULT PRIVILEGES`
  em cada schema. Sem isso, uma tabela que um teste ou uma migration cria depois do boot ficava sem grant
  até o próximo boot.
- **A migration do core ganhou um `down`,** que apaga as funções. Uma política que ainda lê uma delas
  barra o `down`, como deve. Os testes de migration contam uma migration a mais do core.
- **O `config/test.yaml` da raiz** põe `runtime_role: rwfw_test_runtime`, então toda a suíte do framework
  no Postgres roda como o papel. Ela passou assim sem mudar nenhum teste.
- **O `TestApp::builder().config("database.max_connections", n)` passa a valer** sobre o padrão de 4 do
  harness, que antes o sobrescrevia. Os testes de "sem travar" precisam de 1.
- **A mensagem de compilação sem `.check`** é "`FromPath<Uuid>` does not resolve a scope", com o rótulo
  "a tenant from the path or a header needs `.check(..)`", em vez do texto da spec.
- **`TenantCheck` e `UserLookup` têm campos públicos** (`tenant`, `user`, `state`), e não métodos: o
  exemplo do item 4 foi corrigido para `check.user` e `check.state.db`.
- **`rwfw_core::scope::Rollback`** é público: é o marcador que o `AppError` põe na resposta para o
  `ScopedDb` dar rollback. Um handler que monta a resposta de erro à mão pode pô-lo também.
- **Um pânico no handler** não passa pela resposta: o unwind larga a transação, e o sea-orm faz o
  rollback no drop. O teste confere que a linha não fica.
- **Postgres 15 ou mais novo** para o `security_invoker` que a recusa da view sugere. O resto funciona
  desde o 13.
