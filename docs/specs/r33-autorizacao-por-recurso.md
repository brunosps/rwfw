# R33 — Autorização por recurso

Status: rascunho de 24/12/2026, antes da revisão adversarial. A versão-alvo é a próxima alpha depois do R38, ou
junto com ele. Depende do R17 (RBAC global e tenancy), que está pronto. A spec é curta, por escolha do Bruno: o
detalhe fica no código e nos testes.

Os levantamentos estão em `~/trabalho/rwfw/r33/`: `pesquisa-codigo.md`, `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`.

## Em uma página

```rust
use rwfw_core::authz::{self, Authz, Memberships, Policy, Resource};

// Os papéis e as ações são enums do app. O banco guarda o nome em snake_case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum ProjectRole { Manager, Author, Reviewer, Viewer }

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum ProjectAction { View, Comment, Publish, Manage }

impl Resource for Project {
    const KIND: &'static str = "project";
    const TABLE: &'static str = "projects"; // a coluna do id é `id`
    type Id = Uuid;
    fn id(&self) -> Uuid { self.id }
}

impl Policy for Project {
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View; // quem não pode isto recebe 404, não 403

    // A matriz: papel → ação. Em código, versionada e testada.
    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        use {ProjectAction::*, ProjectRole::*};
        match action {
            View => true,
            Comment => role != Viewer,
            Publish => matches!(role, Manager | Author),
            Manage => role == Manager,
        }
    }

    // Opcional: um corte que não depende do papel e só vale com o recurso carregado.
    fn refine(&self, action: ProjectAction, allowed: bool) -> bool {
        allowed && (action == ProjectAction::View || !self.archived)
    }
}

// Os vínculos ficam na tabela do app, declarada no boot. Ninguém migra dados.
RwfwApp::new(config)
    .resource::<Project>(
        Memberships::table("project_roles")
            .resource("project_id").user("user_id").role("papel")
            .groups("group_id", Memberships::groups("group_members", "group_id", "user_id")),
    )
    .child::<Prototype>()                          // checa pelo projeto, pela coluna `project_id`
    .resource::<Vault>(Memberships::framework())   // para quem não tem tabela: `rwfw_memberships`

// No handler:
async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Html<String>, AppError> {
    let project = Project::find(&db, id).await?;
    authz.require(&project, ProjectAction::Publish).await?; // 404 se não vê, 403 se vê mas não pode
    // ...
}

// Na lista, o filtro vira SQL, sem N+1:
let visible = authz.filter::<Project>("p", ProjectAction::View);
let rows = sql!("SELECT p.* FROM projects p WHERE {visible} ORDER BY p.name").all(&db).await?;

// No #[input], só pelo papel:
#[input(authorize = can(ProjectAction::Comment, on = Project, id = "project"))]

// No canal:
channels.channel("projects.{id}", rules::can_on::<Project>(ProjectAction::View, "id"));

// No template, o handler passa `authz.access(&project).await?` como `access`:
{% if access.can("publish") %}<button>Publicar</button>{% endif %}
```

- **Um jeito de perguntar.** A mesma API vale no handler, no `#[input]`, no canal, no socket, no job e no template.
  O framework tira a checagem e o filtro SQL da mesma declaração, então os dois concordam. O studio hoje escreve
  as duas coisas à mão e as compara em teste.
- **O que fica no código e o que fica no banco.** Os papéis e a matriz papel → ação são código. O banco guarda só
  quem tem qual papel em qual recurso, na tabela que o app já tem.
- **Os cortes de estado** (projeto arquivado, pedido fechado) vão no `refine`, que só roda com o recurso
  carregado. O filtro SQL cobre o papel, e o corte de estado de uma lista vai no `WHERE` do app.
- **O `admin` global não passa** nas checagens por recurso, a menos que o tipo declare `const ADMIN_PASSES: bool =
  true`. O `can("x")` global do R17 continua igual.
- **Esquecer de checar** é pego por `.verify_authorized()` num grupo de rotas.

## Escolhas do Bruno (24/12/2026)

1. Os vínculos ficam na tabela do app, declarada. O framework gera dela a checagem e o filtro SQL, e traz uma tabela
   pronta para quem não tem. Os grupos entram.
2. Os papéis e a matriz papel → ação ficam no código. O papel criado em tempo de execução fica para depois.
3. O esquecimento é pego por um `.verify_authorized()` opcional por grupo de rotas: o teste falha e a produção grava
   um erro no log.
4. O `admin` global não passa nas checagens por recurso, salvo onde o tipo declarar que passa.

## O que acontece hoje

- O RBAC do R17 é só global. As quatro tabelas `auth_*` não têm tenant nem recurso, e `CurrentUser::can(&str)` não
  recebe recurso (`auth.rs:128`). O `admin` passa em qualquer `can()`.
- O `#[input]` aceita `anyone`, `authenticated`, `can("x")` ou uma função própria (`macros/input.rs:103-143`). Um
  papel por recurso só cabe na função própria, com uma consulta escrita à mão. Os GET e os DELETE, que não têm
  `#[input]`, checam no handler, e o blog repete a checagem nos dois lugares.
- O canal decide pelo `Listen`, que não vê o `Scope`. O job só tem o id do usuário em `ctx.scope().user_id()`. O
  template só tem `auth.roles` e `auth.permissions`.
- Dar ou tirar um papel não avisa os canais. O `recheck_user` existe (`streams/mod.rs:64-92`), mas ninguém o chama.
- Nos apps:
  - O clia studio tem `Principal`, `Acesso`, `pode` e `filtro_*` à mão (`crates/dominio/src/acl.rs`). O próprio
    código diz que espera o R33 para trocar o miolo.
  - O Coffrebox tem papel por cofre em `vault_members`, checado no handler.
  - O TripHost, o lettrebox e o clia-wks têm só papel global, de conta ou de organização.

## Tipos

- **`Principal`** é `#[non_exhaustive]` e tem dois casos: `Anonymous` e `User(Uuid)`. O R35 acrescenta `Token`.
  - Sai do `CurrentUser` admitido do request. O `PendingUser` vira `Anonymous`.
  - `CurrentUser` não muda.
- **`Resource`** declara `KIND`, `TABLE`, `ID_COLUMN` (padrão `"id"`), `type Id` e `fn id(&self)`.
  - O `KIND` é único no app, e o boot recusa dois iguais.
  - `Id` é `Uuid`, `i64` ou `String`, guardado no `rwfw_memberships` como texto.
- **`Policy: Resource`** tem:
  - `type Role: authz::Role` e `type Action: authz::Action`;
  - `const VIEW: Action`;
  - `const ADMIN_PASSES: bool = false`;
  - `fn allows(Role, Action) -> bool`;
  - `fn refine(&self, Action, bool) -> bool`, cujo padrão devolve o que recebeu.
- **`#[derive(authz::Role)]` e `#[derive(authz::Action)]`** geram `ALL`, `name()` em snake_case (ou
  `#[authz(name = "...")]`) e `from_name()`.
  - Um nome no banco que não é papel conhecido é ignorado, com um `warn!` por nome e por processo. Ele nunca vira
    permissão.
- **`Child: Resource`** declara `type Parent: Resource` e `const PARENT_COLUMN`.
  - Um filho não tem vínculos. Ele checa pelo papel no pai, com o `Policy` do pai.
  - A cadeia é de qualquer altura, fixa no código. Cada nível vira uma subconsulta no filtro.
  - Um ciclo é recusado no boot.

## Vínculos declarados

- `Memberships::table(name)`:
  - colunas obrigatórias: `.resource(col)`, `.user(col)` e `.role(col)`;
  - `.groups(col, Memberships::groups(table, group_col, user_col))` é opcional: a linha com o grupo vale para cada
    membro;
  - `.tenant(col)` é opcional: só documenta. A RLS da tabela do app continua sendo a que filtra.
- O papel de uma pessoa num recurso é a união das linhas dela e das linhas dos grupos dela. A pergunta é
  `allows(r, ação)` para algum `r` da união.
- O boot confere que a tabela e as colunas existem, como o `check_columns` do auth faz, e recusa o app com uma
  mensagem que diz qual falta.
- **`Memberships::framework()`** usa `rwfw_memberships`:
  - colunas: `tenant_id`, `resource_kind`, `resource_id`, `user_id`, `role` e `created_at`;
  - chave única: `(resource_kind, resource_id, user_id, role)`;
  - a migration é do core, para Postgres e SQLite;
  - a tabela fica sob `rwfw_protect('rwfw_memberships', 'tenant_id')`, e o tenant vem do `Scope`.
  - Sem grupos no R33.
- **Dar e tirar.**
  - Na tabela do framework, `authz::grant(&db, user, &recurso, papel)` e `authz::revoke(..)` avisam os canais na
    mesma transação.
  - Na tabela do app, o app grava como sempre e chama:
    - `authz::user_changed(&db, user)` para um usuário;
    - `authz::group_changed::<P>(&db, group)`, que avisa cada membro, lidos pela tabela de grupos declarada.
  - Os três publicam o `recheck_user` que já existe.

## Checar

Todas as formas abaixo partem de um `Authz`, que é o principal, a conexão e um cache que vive só no request.

- **`Authz` como extractor.** Ele usa o `ScopedDb` do request. No job, `ctx.authz()` usa o `ctx.db()`. No socket,
  `call.authz()`. No `#[input]` e no canal, `auth.authz()` e `listen.authz(scope)`. O canal não tem `Scope`, então
  o app passa o tenant.
- **Por papel:**
  - `authz.require(&r, ação)` devolve `Result<(), AppError>`. É 404 se o principal não pode `VIEW` e 403 se pode.
    O `refine` roda.
  - `authz.can(&r, ação)` devolve `bool`.
  - `authz.require_id::<P>(id, ação)` checa sem o recurso carregado, só pelo papel, sem `refine`. É o que o
    `#[input]` e o canal usam. Um filho sobe a cadeia pelas colunas declaradas.
- **Para a tela:** `authz.roles(&r)` devolve a união dos papéis. `authz.access(&r)` devolve um `Access<P>` com
  `can(ação)` em memória, que implementa o `Object` do minijinja para o template.
- **Para listas:**
  - `authz.filter::<P>(alias, ação)` devolve um `Sql`: um `EXISTS (..)` contra a tabela de vínculos e as junções
    da cadeia. Com `ADMIN_PASSES` e o admin, vira `TRUE`. Com o anônimo, vira `FALSE`.
  - `authz.can_many::<P>(&ids, ação)` faz uma consulta só, para uma lista que já veio de outro lugar.
- **Cache.** Os papéis de `(principal, KIND, id raiz)` e os grupos do principal são lidos uma vez por request,
  quando são usados pela primeira vez. Nada é guardado entre requests. Um `grant` ou `revoke` pelo mesmo `Authz`
  limpa o cache.
- **O `admin` global** conta como usuário comum, salvo com `ADMIN_PASSES`.

## Pontos de checagem

- **`#[input]`:** a forma nova é `authorize = can(Acao::X, on = Tipo, id = "param")`. Ela lê o parâmetro da rota e
  chama `require_id`. O 404 e o 403 seguem a regra acima. As quatro formas de hoje não mudam.
- **Canal:** `rules::can_on::<P>(ação, "param")` lê o parâmetro do canal. Hoje o canal só conhece o usuário. A
  forma pronta usa o tenant do próprio parâmetro quando o tipo declara `.tenant(..)`, e senão nenhum. A regra
  própria usa `listen.authz(scope)`. A revalidação é a de hoje: o `recheck_secs` e os avisos do `user_changed`.
- **Socket:** `call.authz()`, para a rota checar a cada chamada.
- **Job:** `ctx.authz()` reconstrói o `Principal::User` do escopo e checa com os papéis do momento da execução, não
  os do momento em que o job foi enfileirado.
- **Template:** o `Access` passado pelo handler. O template decide só o que mostrar. A barreira é o handler.
- **Tenant:** `from_path::<T>(name).member::<R>()` e `from_header::<T>(..).member::<R>()` são um atalho para o
  `check` do resolver: é membro quem tem qualquer papel em `R` com `id = tenant`. Isso dá papel por organização ao
  clia-wks e ao lettrebox. O resolver roda antes do `ScopedDb` e lê por `Scope::new().tenant(t).user(u)
  .begin(&state.db)`, como o TENANCY.md já manda.

## Esquecer de checar

- `Router::verify_authorized()`, ou `.verify_authorized()` num módulo, liga a marca para as rotas daquele grupo.
- **Conta como checado:**
  - qualquer método do `Authz`, inclusive `authz.skip("motivo")`, que diz que a rota é pública;
  - um `#[input]` com `anyone`, `can("x")` ou `can(.., on = ..)`;
  - uma regra própria que chama o `Authz`.
- **`authenticated` sozinho não conta.** Ele diz quem é, não o que pode, e é o caso que o studio tem hoje.
- **A resposta.** Só uma resposta abaixo de 400 conta como esquecimento. Uma recusa não conta.
  - No `TestApp`, a resposta vira 500, com o corpo `rwfw: <método> <rota> answered without authorizing
    (verify_authorized)`, e o teste falha.
  - Fora de teste, o framework grava um `error!` uma vez por rota e por processo, com target `rwfw::authz`, e a
    resposta sai como estava.

## Migrations

- Do core: `rwfw_memberships`, para Postgres e SQLite, com o índice `(user_id, resource_kind)`.
  - No Postgres, a tabela fica sob `rwfw_protect`.
  - O `tenant_guard` dos testes a reconhece.
- Nenhuma tabela `auth_*` muda.

## Harness

- `app.grant(user, &recurso, papel)` usa a tabela do framework. Para a tabela do app, o teste insere a linha.
- `authz::testing::matrix::<P>()` devolve a matriz papel × ação como texto, para um snapshot no teste do app.
- `authz::testing::assert_filter_matches::<P>(&app, users, ação)` compara, para cada usuário, o `filter` contra o
  `require_id` em todas as linhas da tabela. Pega um `refine` que deveria ter ido também para o `WHERE`.
- O `Authz` tem um contador de consultas, e um teste afirma que uma lista com o filtro faz uma consulta só.

## CLI

- `rwfw authz roles <kind> <id>` lista quem tem qual papel, nas duas formas de vínculo.
- `rwfw authz grant|revoke <kind> <id> <email> <role>` funciona só na tabela do framework, e a tabela do app
  recusa com uma mensagem.

## Mensagens

- 404 e 403 usam os textos que já existem. O R38 os traduz.
- O boot recusa com mensagens que dizem o tipo e a coluna:
  - um `KIND` repetido;
  - uma tabela ou coluna que falta;
  - um ciclo de pais;
  - um filho cujo pai não foi registrado.

## Fora do R33

- O papel criado em tempo de execução e a matriz editável.
- A negação explícita (`forbid`).
- O mapeamento entre papéis de tipos diferentes (por exemplo, administrador da organização vira gestor do projeto).
  O app faz isso no `refine`, ou dá o papel de verdade.
- Os grupos na tabela do framework.
- O cache entre requests.
- A RLS por papel.
- O painel web.
- O token como principal (R35), o link mágico e o convidado de fora (R34).
- Trocar o trait `AuthService` do `rwfw-shared`, que ninguém usa.

## Release (UPGRADING)

Tudo é aditivo: nenhum app precisa mudar.
- A migration do `rwfw_memberships` roda sozinha.
- Quem tem a própria camada, como o studio, troca o miolo de `pode` e de `filtro_*` pelo `Authz` e apaga a
  comparação entre os dois.
- O UPGRADING dá o passo a passo do studio e do Coffrebox.

## Testes

- **Matriz e união:** pessoa e grupo, papel desconhecido no banco, anônimo, admin com e sem `ADMIN_PASSES`.
- **404 e 403:** pelos dois caminhos, `require` e `require_id`.
- **Filho:** cadeia de dois e de três níveis, nos três usos (checagem, filtro e `can_many`).
- **O filtro concorda com a checagem:** `assert_filter_matches` no Postgres com RLS ligada e no SQLite.
- **Cache:** uma consulta por recurso por request, e o `grant` pelo mesmo `Authz` limpa.
- **`#[input]` com `on =`:** o parâmetro que falta, o id que não existe (404) e o papel sem a ação (403).
- **Canal:** `can_on` e a revalidação depois de `revoke`, `user_changed` e `group_changed`.
- **Job:** a checagem usa o papel do momento da execução.
- **`verify_authorized`:** a rota que esquece falha no teste. Contam o `skip`, o `anyone` e o `can(..)`, e o
  `authenticated` sozinho não conta.
- **Boot:** cada recusa da seção de mensagens.
- **Tenant:** `member::<R>()` no resolver, com 404 para quem não é membro.

## Etapas

0. **Esqueleto (eu).** Os traits, os tipos, os derives (vazios) e as assinaturas, com `todo!()`, num branch. Sobre
   ele as três etapas seguintes correm em paralelo.
1. **A, o núcleo.** O `Authz`, a geração das consultas (checagem, filtro, `can_many`, cadeia de pais), o cache, o
   404/403, o `admin`, o `rwfw_memberships` com `grant` e `revoke`, os avisos aos canais, as recusas do boot e os
   derives.
2. **B, os pontos de checagem.** O `#[input]` com `on =`, `rules::can_on`, `listen.authz`, `call.authz`,
   `ctx.authz`, o `Access` no template, o `member::<R>()` dos resolvers e o `verify_authorized`.
3. **C, o resto.** O harness, a CLI, o demo (projetos com papéis e um filho), o `docs/AUTH.md` (seção nova), a skill
   `rwfw-auth`, o CHANGELOG e o UPGRADING.

Eu reviso o diff de cada etapa. O gate é o de sempre: SQLite, Postgres, e2e, smoke, vendor, fmt e clippy.

## Pronto quando

- O demo mostra os quatro papéis num projeto e num filho. A lista vem filtrada, e o botão aparece pelo `Access`.
- Uma rota sem checagem dentro de `verify_authorized` falha no teste.
- `assert_filter_matches` passa no Postgres e no SQLite.
- O gate passa.
