# R33 — Autorização por recurso

Status: reescrita em 24/12/2026 depois da revisão adversarial, e aprovada pelo Bruno no mesmo dia. Depende do R17 (RBAC
global e tenancy), que está pronto. A spec é curta, por escolha do Bruno: o detalhe fica no código e nos testes.

Os levantamentos estão em `~/trabalho/rwfw/r33/`: `pesquisa-codigo.md`, `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`. As revisões estão em `revisao-fatos.md`, `revisao-codigo.md`,
`revisao-falhas.md` e `revisao-studio.md`, e as 34 resoluções em `resolucoes.md`.

## Em uma página

```rust
use rwfw_core::authz::{self, Authz, Denied, Load, Memberships, Parent, Policy, Resource, Who};

// Os papéis e as ações são enums do app. O banco guarda o nome em snake_case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Role)]
pub enum ProjectRole { Manager, Author, Developer, Viewer }

#[derive(Clone, Copy, Debug, PartialEq, Eq, authz::Action)]
pub enum ProjectAction { View, Comment, Publish, Manage }

impl Resource for Project {
    const KIND: &'static str = "project";
    const TABLE: &'static str = "projects";
    type Id = Uuid;
    fn id(&self) -> Uuid { self.id }
}

impl Policy for Project {
    type Root = Self; // a raiz é quem guarda os vínculos
    type Role = ProjectRole;
    type Action = ProjectAction;
    const VIEW: ProjectAction = ProjectAction::View; // quem não pode isto recebe 404, não 403

    fn allows(role: ProjectRole, action: ProjectAction) -> bool {
        use {ProjectAction::*, ProjectRole::*};
        match action {
            View => true,
            Comment => role != Viewer,
            Publish => matches!(role, Manager | Author),
            Manage => role == Manager,
        }
    }

    // Só restringe. Roda quando o papel já permitiu, com o recurso carregado.
    fn refine(&self, _who: &Who<ProjectRole>, action: ProjectAction) -> Result<(), Denied> {
        if self.archived && action != ProjectAction::View {
            return Err(Denied::conflict("projeto_arquivado", "O projeto está arquivado."));
        }
        Ok(())
    }
}

impl Load for Project { async fn load(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Self>, AppError> { .. } }

// O filho tem a própria Policy, com os papéis lidos no pai.
impl Policy for Prototype {
    type Root = Project;
    type Role = ProjectRole;
    type Action = PrototypeAction;
    const VIEW: PrototypeAction = PrototypeAction::View;
    const PARENT: Option<Parent> = Some(Parent::of::<Project>("project_id"));
    fn allows(role: ProjectRole, action: PrototypeAction) -> bool { .. } // o Developer não vê o rascunho: 404
}

// Os vínculos ficam na tabela do app, declarada no boot. Ninguém migra dados.
RwfwApp::new(config)
    .resource::<Project>(
        Memberships::table("project_roles")
            .resource("project_id").user("user_id").role("papel")
            .groups("group_id", Memberships::groups("group_members", "group_id", "user_id"))
            .active("status", &["active"])
            .inherit::<Org>("org_id", |r| matches!(r, OrgRole::Owner | OrgRole::Admin).then_some(ProjectRole::Manager)),
    )
    .resource::<Prototype>(Memberships::root())   // os vínculos são os da raiz
    .resource::<Vault>(Memberships::framework())  // para quem não tem tabela: `rwfw_memberships`

// No handler: carrega e checa numa vez só. Ausente e proibido dão o mesmo 404.
async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Html<String>, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::Publish).await?;
    // ...
}

// Na lista, o filtro vira SQL, sem N+1:
let visible = authz.filter::<Project>("p", ProjectAction::View);
let rows = sql!("SELECT p.* FROM projects p WHERE {visible} ORDER BY p.name").all(&db).await?;

// No #[input] e no canal, por id. Carrega a linha e roda o refine:
#[input(authorize = can_on(ProjectAction::Comment, Project, "project"))]
channels.channel("projects.{id}", rules::can_on::<Project>(ProjectAction::View, "id"));

// No template, `access` é um mapa serializado, `authz.access(&db, &project).await?`:
{% if access.can.publish %}<button>Publicar</button>{% else %}<span>{{ access.why.publish }}</span>{% endif %}
```

- **Um jeito de perguntar.** A mesma regra vale no handler, no `#[input]`, no canal, no socket, no job e no template.
  - O papel sai da declaração, e o framework gera dela a checagem e o filtro SQL.
  - Os cortes que não são de papel ficam no `refine`, e a metade SQL deles no `refine_sql`.
  - O `assert_filter_matches` compara as duas coisas linha a linha.
- **O que fica no código e o que fica no banco.** Os papéis, as ações e a matriz são código. O banco guarda só quem tem
  qual papel, na tabela que o app já tem.
- **O admin.** O `admin` global não passa nas checagens por recurso, salvo onde o tipo diz que passa
  (`admin_passes`). O `can("x")` global do R17 continua igual.
- **Esquecer de checar.** É pego por `.verify_authorized()` num grupo de rotas.
- **A conexão é sempre explícita.** Quem está numa transação a passa.

## Escolhas do Bruno (24/12/2026)

1. Os vínculos ficam na tabela do app, declarada. O framework gera dela a checagem e o filtro SQL, e traz uma tabela
   pronta para quem não tem. Os grupos entram.
2. Os papéis e a matriz papel → ação ficam no código. O papel criado em tempo de execução fica para depois.
3. O esquecimento é pego por um `.verify_authorized()` opcional por grupo de rotas: o teste falha e a produção grava
   um erro no log.
4. O `admin` global não passa nas checagens por recurso, salvo onde o tipo declarar que passa.

## O que acontece hoje

- O RBAC do R17 é só global.
  - As quatro tabelas do RBAC não têm tenant nem recurso.
  - `CurrentUser::can(&str)` não recebe recurso (`auth.rs:128`), e o `admin` passa em qualquer `can()`.
- O `#[input]` aceita `anyone`, `authenticated`, `can("x")` ou uma função própria (`macros/input.rs:103-143`). Um
  papel por recurso só cabe na função própria, com uma consulta à mão. Os GET e os DELETE checam no handler.
- O que cada ponto vê:
  - o canal decide pelo `Listen`, que não tem `Scope` nem conexão;
  - o job tem só o id do usuário em texto (`ctx.scope().user_id()`);
  - o template tem `auth.user`, `auth.roles` e `auth.permissions`.
- Dar ou tirar um papel não avisa os canais. O `recheck_user(bus, db, user)` existe (`streams/mod.rs:63-84`), mas
  nada em produção o chama.
- Nos apps:
  - O clia studio tem `Principal`, `Acesso`, `pode` e `filtro_*` à mão (`crates/dominio/src/acl.rs`), comparados por
    teste.
  - O Coffrebox tem papel por cofre em `vault_members`, com `status` ativo ou removido, checado no handler.
  - O TripHost, o lettrebox e o clia-wks têm só papel global, de conta ou de organização.

## Tipos

- **`Principal`** é `#[non_exhaustive]` e tem dois casos: `Anonymous` e `User { id, admin }`.
  - No request, sai do `CurrentUser` admitido, e o `PendingUser` vira `Anonymous`.
  - No job e no socket, sai de `find_user_by_id` mais `admit`. Um usuário que não existe mais, ou um texto que não é
    `Uuid`, vira `Anonymous`, com um `warn!`.
  - O R35 acrescenta o `Token`, com papéis próprios e alcance. Por isso a leitura de papéis fica atrás de uma função
    interna que um principal pode responder sozinho.
- **`Resource`** tem:
  - `KIND`, que é único no app; o boot recusa dois iguais;
  - `TABLE` e `ID_COLUMN`, cujo padrão é `"id"`;
  - `type Id: AuthzId`;
  - `fn id(&self)`;
  - `fn tenant(&self) -> Option<String>`, com padrão `None`, usado só pela tabela do framework.
- **`AuthzId`** é um trait selado, implementado para `Uuid`, `i32`, `i64` e `String`.
- **`Policy: Resource`** tem:
  - `type Root: Policy<Role = Self::Role>`;
  - `type Role` e `type Action`;
  - `const VIEW`;
  - `const PARENT: Option<Parent>`, com padrão `None`;
  - `fn allows(Role, Action) -> bool`;
  - `fn admin_passes(Action) -> bool`, com padrão `false`;
  - `fn refine(&self, &Who<Role>, Action) -> Result<(), Denied>`, com padrão `Ok`;
  - `fn refine_sql(&Who<Role>, Action, alias) -> Option<Sql>`, com padrão `None`.
- **`Parent::of::<P>("coluna")`** liga o filho ao pai pela coluna da tabela do filho.
  - A cadeia pode ter qualquer altura e termina no `Root`, o que o boot confere, junto com ciclos e pais não
    registrados.
  - Cada nível vira uma subconsulta.
  - A raiz é quem guarda os vínculos, e o filho declara `Memberships::root()`.
- **`Who<Role>`** traz o principal, os papéis da união e o `admin`. O `refine` é puro: não usa o banco e só restringe,
  porque roda depois que o papel permitiu.
- **`Denied`**:
  - traz status, código e frase;
  - tem os atalhos `forbidden`, `not_found` e `conflict`;
  - vira um `AppError` com o código, que o R38 leva ao JSON e à página.
- **`Load: Policy`** tem `async fn load(db, id) -> Result<Option<Self>, AppError>`. As formas por id (`find`,
  `require_id`, `can_on` e `member`) só compilam para `P: Load`, e sempre rodam o `refine`.
- **Os derives `authz::Role` e `authz::Action`** geram `ALL`, `name()` (em snake_case, ou `#[authz(name = "..")]`) e
  `from_name()`, só para enums sem dados.
  - Um nome no banco que não é papel conhecido nunca vira permissão. Ele dá um `warn!` por nome e por processo.
  - O boot confere que `allows(r, a)` implica `allows(r, VIEW)`.

## Vínculos declarados

- `Memberships::table(nome)` pede `.resource(col)`, `.user(col)` e `.role(col)`. Os opcionais:
  - `.groups(col, Memberships::groups(tabela, col_grupo, col_usuario))`: a linha com o grupo vale para cada membro
    dele;
  - `.active(col, &[valores])` e `.until(col)`, que é `NULL` ou futuro: entram em todas as consultas, inclusive na
    herança e no `member`;
  - `.kind(col, "project")`, para uma tabela com vários tipos de recurso;
  - `.inherit::<Up>(col, fn(Up::Role) -> Option<Role>)`, um nível só: os papéis no recurso são os dele mais os que vêm
    de cima, na checagem e no filtro.
- **Colunas.** Uma linha com `user_id` ou `group_id` nulo é aceita, e o `NULL` nunca casa. O papel de uma pessoa é a
  união das linhas dela, dos grupos dela e da herança.
- **Nomes.** Os nomes são `&'static str`, validados (`[A-Za-z_][A-Za-z0-9_]*`, com `schema.` opcional) e citados por
  um `Sql::ident` público novo.
- **O boot**, depois das migrations:
  - confere que as tabelas e as colunas existem e que os tipos casam com o `Id` e com o parâmetro do usuário;
  - recusa o app com uma mensagem que diz o tipo e a coluna;
  - no Postgres, avisa quando falta um índice que comece pela coluna do usuário ou do recurso.
- **Tipos.** Um papel que é enum nativo é comparado por `CAST(.. AS TEXT)`.
- **`Memberships::framework()` usa `rwfw_memberships`:**
  - colunas: `tenant_id TEXT NOT NULL DEFAULT ''`, `resource_kind`, `resource_id TEXT`, `user_id`, `role` e
    `created_at`;
  - chave única: `(tenant_id, resource_kind, resource_id, user_id, role)`;
  - não tem RLS, como as outras `rwfw_*`, e entra nas exceções do `tenant_guard`;
  - toda consulta leva `tenant_id = $t` explícito: na checagem, o tenant do recurso; no filtro, o do escopo ou `''`;
  - o `resource_id` é texto canônico: `Uuid` sem hífens e em minúsculas (`replace(col::text,'-','')` no Postgres,
    `lower(hex(col))` no SQLite), inteiro por `CAST`, `String` como está;
  - não tem grupos no R33.
- **Dar, tirar e avisar** são métodos do `Authz`, que tem o bus:
  - `authz.grant(&db, user, &r, papel) -> bool` e `authz.revoke(..) -> bool` dizem se mudou, só funcionam na tabela do
    framework e gravam o tenant do recurso, nunca o do escopo;
  - `authz.changed(&db, Change::User(u) | Change::Group(g))` é para quem grava na própria tabela;
  - um grupo com mais de 500 membros publica `recheck_all`, e um menor publica um `recheck_user` por membro; sem nenhum
    membro publica `recheck_all`. Quem saiu do grupo não está mais na lista: o app avisa essa pessoa com `Change::User`;
  - no Postgres o aviso sai com o commit; no SQLite não é atômico com a escrita;
  - `authz.forget(&db, &r)` apaga os vínculos de um recurso apagado na tabela do framework.

## Checar

Todo método recebe a conexão, `&impl ConnectionTrait`, e pode ser o `ScopedDb`, uma transação aberta ou a conexão do
resolver.

- **De onde vem o `Authz`:**
  - no handler, do extractor `Authz`;
  - no `#[input]`, de `auth.authz()`;
  - no canal, de `listen.authz()`;
  - no socket, de `call.authz()`;
  - no job, de `ctx.authz()`.
- **Por recurso:**
  - `authz.find::<P: Load>(&db, id, ação) -> Result<P, AppError>` carrega e checa. É a forma recomendada.
  - `authz.require(&db, &r, ação)` faz o mesmo com o recurso já carregado.
  - `authz.require_id::<P: Load>(&db, id, ação)` é o `find` que não devolve o recurso.
  - `authz.can(&db, &r, ação) -> bool` é `#[must_use]`.
- **As respostas:**
  - quem não pode `VIEW` recebe 404, igual para o ausente;
  - quem vê mas não pode agir recebe 403;
  - quem pode pelo papel e foi barrado pelo `refine` recebe o `Denied` dele, com seu status, código e frase;
  - o `Anonymous` recebe a resposta de "não autenticado" de hoje (login no navegador, 401 na API), e o pendente recebe
    o `pending_refusal`.
- **Para a tela:**
  - `authz.roles(&db, &r)` dá a união dos papéis;
  - `authz.access(&db, &r)` dá o mapa serializado `{ roles: [..], can: { <ação>: bool }, why: { <ação>: frase } }`,
    já com o `refine`;
  - `authz.access_many(&db, &linhas)` faz uma consulta para os botões de uma tabela.
- **Para listas:**
  - `authz.filter::<P>(alias, ação)` dá um `Sql` entre parênteses: `alias.coluna IN (SELECT .. )`, uma subconsulta
    sem correlação lida uma vez, que inclui os grupos, a herança, o vínculo ativo, a cadeia de pais e o
    `refine_sql`;
  - o anônimo dá `1=0`, e o admin com `admin_passes` dá `1=1`;
  - o `alias` é `&'static str` validado, e os aliases internos são `rwfw_m0`, `rwfw_m1` e assim por diante;
  - `authz.can_many::<P>(&db, &ids, ação) -> HashSet<Id>` roda em lotes de 500.
- **Cache.** Os papéis de `(principal, KIND, id raiz)`, a subida da cadeia e os grupos do principal ficam numa extensão
  do request, compartilhada por todos os `Authz` dele.
  - `grant`, `revoke` e `changed` limpam o cache.
  - `authz.fresh()` lê sem cache, para reler dentro da transação que já travou a linha.
  - O `ctx.authz()` e o `call.authz()` nascem vazios.
  - Nada fica guardado entre requests.
- **Tipo não registrado.** Dá `AppError::Internal` com o nome do tipo, e panic no `TestApp`.

## Pontos de checagem

- **`#[input]`:** `authorize = can_on(Acao::X, Tipo, "param")` lê o parâmetro da rota pelo nome. Ele faz `require_id`
  com o `refine`, e um parâmetro que falta ou não converte dá 404.
  - Para o anônimo é `Ok(false)` (login ou 401).
  - Quem não vê recebe `Err(NotFound)`, quem vê mas não pode recebe `Ok(false)` (403), e quem é barrado pelo `refine`
    recebe o `Denied`.
  - As quatro formas de hoje não mudam.
- **Canal:** `rules::can_on::<P>(ação, "param")` e `.tenant("param")` abrem um `Scope` curto, com o usuário e o
  tenant, e checam por id.
  - Fica fora do cache de 30 s das regras `Custom`, por uma marca nova no `RuleKind`, para que um revoke valha na
    próxima abertura.
  - Um erro de consulta nega, porque a regra do authz falha fechada.
  - A revalidação é a de hoje: o `recheck_secs` e os avisos do `changed`.
- **Socket:** `call.authz()`, para a rota checar a cada chamada.
- **Job:** `ctx.authz()` checa com os papéis da hora da execução. Uma recusa é falha definitiva, sem retry.
- **Template:** usa o `access`. O template decide só o que mostrar, e a barreira é o handler.
- **Tenant:** `from_path::<T>(name).member::<R>()` e `from_header` são o `require_id::<R>(t, R::VIEW)` num escopo com o
  tenant `t`. Exigem papel conhecido, vínculo ativo e o `refine`. Isso dá papel por organização ao clia-wks e ao
  lettrebox.
- **Checar o recurso sobre o qual se age.** O filho sobe pela própria cadeia, não pelo pai da rota. O guia mostra o
  IDOR de checar `{project}` e agir sobre `{prototype}`.

## Esquecer de checar

- `.verify_authorized()` num `Router<AppState>` ou num módulo vale para as rotas adicionadas antes dele, o que o guia
  diz. O `map_router` não o tem.
- A camada põe um `Arc<AtomicBool>` nas extensões do request.
  - **Marcam:** `find`, `require`, `require_id`, `can`, `filter`, `skip("motivo")` e o `#[input]` com `anyone`,
    `can("x")` ou `can_on`.
  - **Não marcam:** `roles`, `access` e `authenticated`.
- **Não contam como esquecimento:**
  - uma resposta com status 400 ou acima, ou com a extensão `Refused`, que o `AppError` 4xx, o redirect de login e o
    `pending_refusal` põem;
  - status 101 e 304;
  - HEAD e OPTIONS;
  - as rotas `/__rwfw`, `/assets`, `/vendor` e `/health`.
- **A resposta.** A camada lê `state.config.is_test_harness()`.
  - No `TestApp`, a resposta vira 500, com o corpo `rwfw: <método> <rota> answered without authorizing
    (verify_authorized)`.
  - Fora dele, grava um `error!` por rota (`MatchedPath`, com teto de 1000), com target `rwfw::authz`.
  - Com `authz.verify: enforce`, a produção também responde 500.

## Migrations

- Do core: `rwfw_memberships`, para Postgres e SQLite, com o índice `(user_id, resource_kind)`.
- Nenhuma tabela `auth_*` muda.

## Harness

- `app.grant(user, &recurso, papel)` usa a tabela do framework. Para a tabela do app, o teste insere a linha e chama
  `changed`.
- `authz::testing::matrix::<P>()` dá a matriz papel × ação com os nomes, para um snapshot. Uma variante renomeada
  quebra o teste do app.
- `authz::testing::assert_filter_matches::<P>(&app, users, ação)` compara o `filter` com o `find` (carregado, com o
  `refine`) em todas as linhas, para cada usuário. Pega um `refine` sem o `refine_sql` que lhe corresponde.
- Um contador de consultas no `Authz` sustenta os testes de "uma consulta".

## CLI

- `rwfw authz roles <kind> <id> [--tenant t]` lista os papéis, nas duas formas de vínculo.
- `rwfw authz grant|revoke <kind> <id> <email> <role> [--tenant t]` funciona só na tabela do framework. O e-mail é
  normalizado como no login. É irmão do `rwfw rbac`.

## Fora do R33

- O papel criado em tempo de execução e a matriz editável.
- O `forbid`.
- A herança de mais de um nível, e a hierarquia por dados com auto-referência (o comentário que responde a
  comentário).
- Os grupos na tabela do framework.
- O cache entre requests e a RLS por papel.
- O painel web, o inventário `rwfw authz routes`, os triggers de `NOTIFY` e a cobertura automática dos parâmetros de
  rota contra IDOR.
- O id no corpo do `#[input]`, que se resolve com `check =` e `authz.require`.
- O token e o link do pedido (R35 e R34).
- O `AuthService` do `rwfw-shared`, que ninguém usa.

## Release (UPGRADING)

Tudo é aditivo: a migration do `rwfw_memberships` roda sozinha e nenhum app precisa mudar. O passo a passo para quem
adota:

- **clia studio.**
  - Migra o papel do projeto (com os grupos), a herança da organização (Titular e Administrador), os cortes de estado
    e de vínculo (pelo `refine` e pelo `refine_sql`) e os 404 dos filhos.
  - Os `filtro_*` à mão viram o `filter`, e a comparação vira o `assert_filter_matches`.
  - Fica com ele, até o R35 e o R34: o token, o alcance do token restrito e o link do pedido.
- **Coffrebox.**
  - Está na alpha.7 e sobe antes.
  - Declara `vault_members` com `.active("status", &["active"])`. O papel `admin` dele é um papel do cofre, não o
    `admin` global.
  - A checagem não trava a linha. Quem serializa com `travar_cofre_na_versao` trava primeiro e checa com
    `fresh()` dentro da transação.

## Testes

- **Matriz e união:** pessoa, grupo, herança, vínculo inativo e expirado, papel desconhecido, anônimo, admin com e sem
  `admin_passes`, e o `VIEW` implicado.
- **404, 403 e `Denied`:** pelo `find`, pelo `require` e pelo `require_id`. O ausente e o proibido têm o mesmo corpo.
- **Filho:** cadeia de dois e de três níveis, com a `Policy` própria (o rascunho dá 404 ao Developer), na checagem, no
  filtro e no `can_many`.
- **O filtro concorda com a checagem:** `assert_filter_matches` com `refine` e `refine_sql`, no Postgres com RLS ligada
  e no SQLite, com `Id` `Uuid` e inteiro.
- **Tabela do framework:**
  - o isolamento com o mesmo `resource_id` em dois tenants;
  - o criador do recurso sem tenant no escopo, no Postgres;
  - o `forget`.
- **Cache:** uma consulta por raiz por request; `grant` e `changed` limpam; `fresh()` relê.
- **`#[input]` com `can_on`:** o parâmetro que falta, o id que não existe, o anônimo, o papel sem a ação e o `refine`
  que barra.
- **Canal:** o `can_on`, o revoke sem conexão aberta seguido de reabertura, e o erro de consulta que nega.
- **Job:** o papel da hora da execução, o usuário apagado e a recusa definitiva.
- **`verify_authorized`:**
  - a rota que esquece falha;
  - marcam o `skip`, o `anyone`, o `can("x")` e o `can_on`;
  - o `authenticated` sozinho não marca;
  - o anônimo redirecionado não é esquecimento.
- **Boot:**
  - cada recusa: `KIND` repetido, tabela, coluna, tipo, ciclo, pai não registrado e `VIEW` não implicado;
  - o aviso de índice.
- **Tenant:** `member::<R>()` com 404 para quem não é membro e para quem foi removido.
- **SQLite:** a checagem dentro de uma transação aberta pelo handler não trava.

## Etapas

0. **Esqueleto (eu).** Os traits, os tipos, os derives (vazios), o `Sql::ident` e as assinaturas, com `todo!()`, num
   branch. As etapas A, B e C correm em paralelo sobre ele.
1. **A, o núcleo.** A geração das consultas (checagem, filtro, `can_many`, cadeia, herança, ativo e tipos), o cache, as
   respostas, o `admin`, o `rwfw_memberships`, `grant`, `revoke`, `changed` e `forget`, as recusas do boot e os
   derives.
2. **B, os pontos de checagem.** O `#[input]` com `can_on`, os `rules::can_on` com a marca de cache, o `listen.authz`,
   o `call.authz`, o `ctx.authz` com a falha definitiva, o `access` e o `access_many`, o `member::<R>()` e o
   `verify_authorized`.
3. **C, o resto.** O harness, a CLI, o demo (organização, projetos, um filho, grupos e a medida do filtro com 50
   projetos), o `docs/AUTH.md`, a skill `rwfw-auth`, o CHANGELOG e o UPGRADING.

Eu reviso o diff de cada etapa. O gate é o de sempre: SQLite, Postgres, e2e, smoke, vendor, fmt e clippy.

## Pronto quando

- O demo mostra os papéis num projeto e num filho, a herança da organização e um projeto arquivado. A lista vem
  filtrada, e o botão e o motivo vêm do `access`.
- Uma rota sem checagem dentro de `verify_authorized` falha no teste.
- `assert_filter_matches` passa no Postgres e no SQLite.
- O gate passa.
