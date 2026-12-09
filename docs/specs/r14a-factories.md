Status: aprovada em 09/12/2026 e implementada na branch `feat/r14a-factories`, à espera do merge. Antes de
escrevê-la, quatro escolhas foram feitas:

- o derive vai numa struct própria da factory, que aponta uma entidade sea-orm ou uma tabela. O model de
  produção não muda;
- as factories moram em `src/factories/` do módulo, atrás de uma feature `testing` do módulo, e não entram no
  binário de produção;
- os dados de exemplo vêm do crate `fake`, reexportado pelo rwfw, com uma semente por teste;
- o scaffold passa a seguir o `docs/MODULES.md` (tabela com prefixo, sem schema, migration do SQLite), para o
  teste gerado rodar nos dois bancos.

Item R14a do [ROADMAP](../ROADMAP.md), onda 2: `#[derive(Factory)]` com estados, sequências e relações; o
scaffold gera a factory e o teste do recurso. Depende do R14, que saiu na 0.1.0-alpha.14.

## O que acontece hoje

Lido no código do rwfw e dos apps em 09/12/2026.

1. **O registro de um teste vem do HTTP, de SQL cru ou de um helper do próprio arquivo:**
   - no rwfw-app, o `blog.rs` cria post pelo `POST /blog/posts` em 4 testes, e o `e2e.rs` em 2, quando o
     assunto do teste é outro (editar, apagar, stream);
   - o `auth.rs` do rwfw-app cria usuário com o `ensure_admin_user`, em 7 lugares, então todo usuário de teste é
     admin;
   - para ter um usuário sem permissão, o `create_post_needs_the_permission` entra como admin, sai e cadastra
     outro pelo `/auth/register`;
   - o lettrebox tem `seed_billing_account`, `insert_verified_domain`, `insert_mailbox` e outros, com 17
     `INSERT INTO` nos testes;
   - cada helper recebe os campos de que o autor precisou na hora. Nenhum preenche sozinho o que o teste não
     disse.
2. **Os apps gravam com SQL cru:**
   - o Coffrebox, o lettrebox e o neodrive não têm entidade sea-orm e gravam com
     `Statement::from_sql_and_values`;
   - o api-broker tem 3 entidades, e o portal do clia tem 1;
   - fora isso, entidade sea-orm só existe no scaffold, nos exemplos do `rwfw new` e no mod-blog.
3. **O scaffold não gera teste.** O `rwfw generate scaffold` gera model, migration, repositório, casos de uso,
   rotas e templates. O R14 deixou o teste do recurso para cá, porque ele precisa criar registros.
4. **O scaffold quebra no SQLite:**
   - a migration gerada começa com `CREATE SCHEMA` e usa `SERIAL` e `TIMESTAMPTZ ... DEFAULT NOW()`;
   - a entidade tem `schema_name = "<módulo>"`;
   - num app SQLite, a migration falha, e o model aponta para um banco anexado que não existe.

   O `docs/MODULES.md` manda o contrário: tabela com o prefixo do módulo (`blog_posts`), no schema padrão. Os
   exemplos do `rwfw new` e os módulos do rwfw seguem o guia; só o scaffold não. O smoke não pegou porque só gera
   scaffold no app Postgres.
5. **O `rwfw new` copia os templates do scaffold para `.rwfw/templates/`** do app, e o gerador prefere a cópia.
   Um app que já existe continua gerando com os templates dele.

## Quem usa

- **O app gerado:** o scaffold passa a trazer a factory e um teste que passa no `cargo test`, nos dois bancos.
- **rwfw-app e mod-blog:** os testes que criam post ou usuário só para chegar no assunto passam a usar factory.
- **lettrebox, Coffrebox e neodrive:** uma factory de tabela (`table = "..."`) troca os helpers de `INSERT`,
  sem precisar de entidade sea-orm.
- **api-broker e portal do clia:** factory de entidade nas tabelas que têm entidade, e de tabela no resto.
- **R17 (tenant), R19 (fila) e os itens seguintes:** os testes deles criam registros com factory.

## O que muda

### 1. A factory

```rust
// crates/modules/blog/src/factories/post.rs
use rwfw_core::testing::fake::faker::lorem::en::{Paragraph, Sentence};
use rwfw_core::testing::{Factory, UserFactory};
use uuid::Uuid;

use crate::models::post::Post;

#[derive(Clone, Debug, Factory)]
#[factory(model = Post, timestamps)]
pub struct PostFactory {
    #[factory(fake = Sentence(2..5))]
    pub title: String,
    #[factory(fake = Paragraph(1..3))]
    pub body: String,
    #[factory(belongs_to = UserFactory)]
    pub author_id: Uuid,
    #[factory(default = true)]
    pub published: bool,
}

impl PostFactoryBuilder {
    /// A post that is not published yet.
    pub fn draft(self) -> Self {
        self.published(false)
    }
}
```

No teste:

```rust
use mod_blog::factories::PostFactory;
use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn the_index_lists_the_posts(app: TestApp) {
    let posts = PostFactory::new().create_many(&app, 3).await;
    let draft = PostFactory::new().title("Rascunho").draft().create(&app).await;

    app.sign_in_admin().await;
    app.get("/blog/posts")
        .await
        .assert_see_text(&posts[0].title)
        .assert_see_text(&draft.title);
}
```

- **O `create`** grava a linha e devolve o model (`Post`), lido de volta do banco. O `id` e o que o banco
  preencheu vêm junto.
- **As colunas que a factory não tem** ficam com o default do banco, como o `id` serial.
- **O derive e o trait** vêm juntos de `rwfw_core::testing::Factory`, como o `serde::Serialize`. O core passa a
  reexportar o derive do `rwfw-macros` na feature `testing`.

### 2. O derive

**Atributos da struct.** A struct leva `model` ou `table`, nunca os dois:

- **`model = Tipo`:** uma entidade sea-orm, o `Model` do `DeriveEntityModel` ou o alias dele.
  - A tabela e o schema vêm da entidade.
  - O `create` grava pelo `ActiveModel` e devolve o `Model`.
  - O compilador confere que cada campo da factory existe no model com o mesmo tipo.
- **`table = "schema.tabela"`:** uma tabela sem entidade.
  - O `create` faz `INSERT ... RETURNING *` e devolve uma `Row`, lida com `row.get::<T>("coluna")`.
  - Com `returns = Tipo`, que implementa o `FromQueryResult` do sea-orm, o `create` devolve esse tipo.
- **`timestamps`:** preenche `created_at` e `updated_at` com o `rwfw_core::clock::now()`, a hora do teste. Sem
  ele, as duas colunas ficam com o default do banco. Esse default é a hora do servidor e não anda com
  `app.travel`.

**Atributos do campo:**

- **`default = expr`:** uma expressão Rust. Ela pode usar o `n`, o número da linha na sequência da factory, que
  é um `u64` e começa em 1 em cada teste.
- **`fake`:** um valor do `fake` para o tipo do campo, pelo `Faker`.
- **`fake = expr`:** um faker do crate, como `Sentence(2..5)`, `SafeEmail()` ou o `Name()` de `pt_br`.
- **`belongs_to = Factory`:** o campo é a chave de outro registro. Sem valor dado, a factory cria o pai com
  `Factory::new()` e usa o `id` dele; `key = campo` troca o `id`. O pai precisa ser uma factory com `model` ou
  `returns`.
- **Sem atributo:** o `Default::default()` do tipo, como `""`, `0`, `false` ou `None`.

Um campo único, como e-mail ou slug, usa o `n`: `#[factory(default = format!("user{n}@example.test"))]`. O
`fake` pode repetir um valor; o `n` não repete.

### 3. O builder

O derive gera o `PostFactory::new()`, que devolve um `PostFactoryBuilder`:

- **Um setter por campo,** como `.title("Oi")`. O valor vale para todas as linhas da chamada.
- **`.state(|p: &mut PostFactory| ...)`** muda a linha depois dos defaults. Os setters e os `state` valem na
  ordem em que foram chamados. Um campo que depende de outro, como o slug do título, é um `state`.
- **`.sequence(|p, i| ...)`** é um `state` que recebe o índice da linha nesta chamada (0, 1, 2…), para alternar
  valores: `.sequence(|p, i| p.published = i % 2 == 0)`.
- **Um estado com nome** é um método que o app escreve no builder, como o `draft()` do item 1.
- **Gravar e montar:**
  - `.create(&app)` grava uma linha;
  - `.create_many(&app, n)` grava `n` linhas e devolve um `Vec`;
  - `.make(&app)` monta a linha sem gravar nada e devolve a `PostFactory`, para mandar num formulário ou
    comparar. Um `belongs_to` sem valor fica com o `Default` do tipo.
- **Uma falha é pânico** na linha do teste (`#[track_caller]`), com a factory, a tabela e o erro do banco, como
  nos asserts do R14.

O `n` é por factory e por teste. O primeiro post de todo teste é o `n = 1`, e o `make` também gasta um número.

### 4. Dados falsos e a semente

- O `rwfw_core::testing::fake` reexporta o crate `fake` 5.x, com as features `chrono` e `uuid`. O app não
  declara o crate.
- Cada `TestApp` tem um gerador com semente:
  - a semente é sorteada por teste e escrita na saída do teste;
  - o `cargo test` só mostra essa saída quando o teste falha.
- `RWFW_TEST_SEED=<semente> cargo test <nome>` repete os mesmos valores, para reproduzir uma falha.
- O gerador é do teste. Dois testes em paralelo não mexem nos valores um do outro, e o mesmo teste com a mesma
  semente gera os mesmos valores.

### 5. Relações

- **Pertence a:** um `belongs_to = UserFactory` no campo. Sem valor, cada linha ganha o próprio pai.
- **Um pai para todas as linhas:** o derive gera um `for_<nome>` por `belongs_to`, com o nome do campo sem o
  `_id`. O `.for_author(UserFactory::new().admin())` cria um pai e liga todas as linhas da chamada a ele.
- **Um pai que já existe:** o setter do campo, como `.author_id(user.id)`. Nenhum pai é criado.
- **Tem muitos:** pelo lado do filho. `PostFactory::new().for_author(UserFactory::new()).create_many(&app, 3)`
  cria um usuário com três posts. O teste também pode criar o usuário antes e passar o `id`.

### 6. O usuário

O `rwfw_core::testing::UserFactory` grava em `auth_users`, a tabela do mod-auth onde o core já grava o admin:

- **Valores padrão:**
  - nome do `fake`;
  - e-mail `user{n}@example.test`;
  - senha `password`.
- **Setters:** `.name(..)`, `.email(..)` e `.password(..)`.
- **`.role("editor")`** cria o papel, se ele faltar, e o liga ao usuário. O `.admin()` é `.role("admin")`.
- **`.permission("blog.posts.view")`** dá a permissão por um papel só desse usuário. Uma permissão que nenhum
  módulo declara falha o teste.
- **O retorno** é um `TestUser { id, name, email, password }`, com a senha em claro para o teste de login.

```rust
let writer = UserFactory::new().permission("blog.posts.create").create(&app).await;
app.sign_in(writer.id).await;
```

O argon2 é lento de propósito, então o hash da senha padrão é feito uma vez por processo.

### 7. Onde as factories moram

- **No módulo,** em `src/factories/`, um arquivo por factory. O `lib.rs` ganha:

  ```rust
  #[cfg(feature = "testing")]
  pub mod factories;
  ```

- **A feature,** no `Cargo.toml` do módulo:

  ```toml
  [features]
  testing = ["rwfw-core/testing"]
  ```

- **No app,** a dev-dependency liga a feature:

  ```toml
  [dev-dependencies]
  mod-blog = { path = "../modules/blog", features = ["testing"] }
  ```

  O `cargo test` liga a feature; o `cargo build` não.
- **Uma factory que só o app usa** fica em `tests/` do app, sem feature.
- **Um módulo que usa a factory de outro** liga a feature dele no próprio `testing`.

### 8. O scaffold

O `rwfw generate model` e o `rwfw generate scaffold` passam a gerar a factory, e o scaffold gera também o teste.

- **A factory** fica em `src/factories/<recurso>.rs`, com `model = <Recurso>` e `timestamps`, e um valor por tipo
  de campo:

  | Tipo | Valor |
  |---|---|
  | `string` | `Sentence(1..4)` |
  | `text` | `Paragraph(1..3)` |
  | `int` | `1..1000` |
  | `decimal` | `1.0..1000.0` |
  | `bool` e `uuid` | `Faker` |
  | `date` e `datetime` | a data e a hora do relógio do teste |
  | opcional (`?`) | `None` |

- **O teste** fica em `crates/app/tests/<módulo>_<recurso>.rs` e cobre:
  - a lista mostra os registros da factory;
  - a página de um registro;
  - criar pelo formulário grava e volta para a lista;
  - criar com o campo obrigatório vazio volta com o erro;
  - editar grava;
  - apagar remove;
  - um usuário sem a permissão leva 403.

  Os testes entram com `sign_in_admin`, menos o da permissão, que usa a `UserFactory`. O teste do formulário
  manda um valor válido por tipo de campo, escrito pelo gerador.
- **O `Cargo.toml`:**
  - o gerador põe a feature `testing` no módulo e a dev-dependency no app, se faltarem;
  - o `manifest.rs` ganha o mesmo que já faz em `[dependencies]` para `[features]` e `[dev-dependencies]`.
- **Tabela e SQLite.** O scaffold segue o `docs/MODULES.md`:
  - a tabela é `<módulo>_<recurso>` (`blog_products`), sem schema, e a entidade perde o `schema_name`;
  - a migration do Postgres não tem mais `CREATE SCHEMA`;
  - sai também a `<versão>_create_<recurso>.sqlite.sql`, com `INTEGER PRIMARY KEY AUTOINCREMENT`, `TEXT` para
    data e hora e o default do `strftime`. Ela é registrada com `Migration::with_sqlite`;
  - a URL não muda: continua `/blog/products`;
  - os templates ganham a variável `table_name`, e a `table` continua sendo o nome da URL.
- **Os templates do projeto:**
  - o `factory.rs.tera`, o `test.rs.tera` e o `migration.sqlite.sql.tera` são novos, e o `rwfw new` passa a
    copiá-los;
  - um app que já tem `.rwfw/templates/` usa os embutidos para esses três;
  - o `model.rs.tera` e o `migration.sql.tera` antigos de um app continuam gerando com schema, o que só funciona
    no Postgres. Nesse caso, o gerador não escreve a migration do SQLite e avisa. O UPGRADING mostra a troca.

### 9. O próprio rwfw

- **mod-blog:** a `PostFactory` do item 1 e a feature `testing`.
- **rwfw-app:**
  - a dev-dependency do mod-blog com a feature;
  - o `blog.rs` usa a `PostFactory` onde o post é só preparo (editar, apagar, stream);
  - o `create_post_needs_the_permission` usa a `UserFactory` no lugar do cadastro pelo formulário;
  - o `auth.rs` troca o `seed_user` pela `UserFactory`;
  - o e2e continua como está, no servidor de verdade.
- **rwfw-core:** o `tests/factory.rs`, novo, testa o derive nos dois bancos.

### 10. Guia, skills e agentes

- **`docs/TESTING.md`:** uma seção "Factories" com o derive, o builder, o `fake` e a semente, as relações, a
  `UserFactory` e onde as factories moram.
- **`docs/MODULES.md`:** a feature `testing` do módulo e o que o scaffold gera.
- **Skill `rwfw-testing`:** "o registro do teste vem de uma factory; campo único usa o `n`".
- **Skill `rwfw-scaffold`:** o scaffold gera a factory e o teste, e a tabela é `<módulo>_<recurso>`.
- **CHANGELOG e UPGRADING.**

## Erros de compilação

O derive recusa, com a mensagem na linha certa:

- uma struct sem `model` nem `table`, ou com os dois;
- um campo que não existe no model, ou que tem outro tipo. Quem recusa é o compilador, na linha do campo;
- um `belongs_to` cujo pai devolve `Row`;
- uma chave desconhecida;
- uma struct de tupla ou um enum.

## Onde o código mora

- `crates/rwfw-macros/src/factory.rs` (novo): o derive.
- `crates/rwfw-core/src/testing/factory.rs` (novo): o trait `Factory`, a gravação pelo `ActiveModel` e pela
  tabela, a `Row`, a sequência e o gerador do `TestApp`.
- `crates/rwfw-core/src/testing/user.rs` (novo): a `UserFactory` e o `TestUser`.
- `crates/rwfw-core/src/testing/mod.rs`: a semente no boot, o `fake` e o derive reexportados.
- `crates/rwfw-core/Cargo.toml`: o `fake` e o `rwfw-macros`, opcionais, na feature `testing`.
- `crates/modules/blog`: `src/factories/` e a feature `testing`.
- `crates/rwfw-cli/src/commands/generate.rs`: a factory, o teste, a tabela e a migration do SQLite.
- `crates/rwfw-cli/src/commands/manifest.rs`: `[features]` e `[dev-dependencies]`.
- `crates/rwfw-cli/src/commands/new_app/scaffold.rs`: os templates novos e os corrigidos.

## Alternativas descartadas

- **Derive na entidade sea-orm.** Só serve a quem tem entidade, e o Coffrebox, o lettrebox e o neodrive não têm.
  O model de produção também carregaria dado de teste.
- **Factories em `src/` sem feature.** Entrariam no binário de produção, com o `fake` junto. Serviriam ao
  `rwfw seed`, que hoje não faz nada; quando o seed vier, ele liga a feature.
- **Factories em `tests/` do app.** Um módulo não poderia oferecer as factories dele, e o mod-blog não teria onde
  pôr a `PostFactory` para o rwfw-app.
- **Sem crate de fake, só o `n`.** Descartada nesta rodada: o `fake` dá valores mais próximos do real, e a
  semente por teste garante a reprodução.
- **Semente fixa, tirada do nome do teste.** Os valores nunca mudariam entre rodadas, e o `fake` não acharia
  nada. Sorteada e impressa, a semente varia e ainda reproduz.
- **Uma sequência do processo.** Os testes rodam em paralelo, e o `n` de um teste dependeria dos outros. Como
  cada teste tem o próprio banco, a sequência por teste basta para o valor ser único.
- **`has` do lado do pai** (`UserFactory::new().has(PostFactory::new(), 3)`). O pai não sabe que campo do filho
  aponta para ele, e o `for_<nome>` do filho já cobre o caso.
- **Gravar pelo repositório do app.** Cada repositório tem uma assinatura, e o `create` não aceita todos os
  campos: o do blog grava todo post com `published = false`.
- **Detectar o banco do app no scaffold e manter o schema no Postgres.** Seriam duas saídas para manter, contra o
  que o guia já diz.

## Fora do R14a

- O `has` do lado do pai e as relações muitos-para-muitos genéricas. O papel do usuário é o caso que entra.
- Um hook `after_create` no derive.
- O `rwfw seed` com factories.
- Factories para as tabelas dos exemplos do `rwfw new` (blog e loja).
- Converter os testes dos apps: entra nos avisos da release.
- Mudar um scaffold que já foi gerado: o código gerado é do app.

## Release

O código que já existe não quebra:

- o derive, a `UserFactory` e o `fake` só entram com a feature `testing`;
- o scaffold muda só o que gerar daqui em diante.

O que o scaffold gera muda: a tabela passa a ser `<módulo>_<recurso>`, sem schema. Um app Postgres que quer
manter um schema por módulo mantém os próprios `.rwfw/templates`.

**O UPGRADING traz os trechos para:**

1. usar factory num módulo: a feature `testing`, o `src/factories/` e a dev-dependency com a feature;
2. pegar o scaffold novo num app que tem `.rwfw/templates`: apagar o `model.rs.tera` e o `migration.sql.tera`,
   para o gerador usar os embutidos, ou trocar `{{ module }}.{{ table }}` por `{{ table_name }}` e tirar o
   `schema_name`.

**Avisos aos apps, pela inbox do ai-memory:**

- lettrebox: os `INSERT` dos testes viram factories de tabela;
- Coffrebox e neodrive: factory de tabela quando o teste precisar de registro;
- api-broker: factory de entidade nas 3 tabelas que têm entidade. A `UserFactory` grava em `auth_users`, e o
  mod-auth copiado precisa ter as mesmas colunas;
- todos: o `RWFW_TEST_SEED` e a tabela com prefixo no scaffold.

## Testes

**Core, integração** (`rwfw-core/tests/factory.rs`, no SQLite e no Postgres):

- a factory de entidade grava e devolve o model, com o `id`;
- a factory de tabela devolve a `Row`, e com `returns` devolve o tipo;
- o `n` começa em 1 em cada teste e sobe por factory;
- dois testes em paralelo têm cada um a própria sequência;
- a mesma semente gera os mesmos valores, e sementes diferentes geram valores diferentes;
- o `timestamps` usa a hora do teste depois de um `app.travel`;
- os setters, o `state` e o `sequence` valem na ordem;
- o `belongs_to` cria um pai por linha, o `for_<nome>` cria um para todas, e o setter não cria nenhum;
- o `make` não grava;
- um erro do banco (`NOT NULL`, `UNIQUE`) vira pânico com a factory e a tabela;
- uuid, bool, data e null nos dois bancos.

**UserFactory:**

- a senha passa no login pelo formulário do rwfw-app;
- o `role` liga o papel, e cria o papel se ele faltar;
- o `permission` dá a permissão, e uma permissão que não existe falha.

**Macro (trybuild):** os erros da seção "Erros de compilação".

**CLI, unitários:**

- a factory e o teste gerados, por tipo de campo;
- a tabela com prefixo e a migration do SQLite;
- com um `.rwfw/templates` antigo, sem SQLite, o gerador avisa;
- o `manifest` com `[features]` e `[dev-dependencies]`.

**Smoke:**

- o scaffold do app Postgres gera a factory e o teste, e o `cargo test` passa;
- o app SQLite ganha o mesmo scaffold, e o `cargo test` passa.

**Gate:** SQLite, Postgres, e2e, smoke, clippy sem aviso novo nos arquivos mexidos, `cargo fmt --check`.

## Pronto quando

- O `#[derive(Factory)]` grava por entidade e por tabela, com `fake`, `n`, estados, `sequence` e `belongs_to`.
- A semente do teste aparece na falha, e o `RWFW_TEST_SEED` repete os valores.
- A `UserFactory` cria um usuário com papel, permissão e senha conhecida.
- O scaffold gera a factory e o teste, e os dois passam no Postgres e no SQLite.
- O scaffold segue o `docs/MODULES.md`: tabela com prefixo e migration do SQLite.
- O rwfw-app usa a `PostFactory` e a `UserFactory`.
- O guia, as skills, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

Do que apareceu durante a implementação, em 09/12/2026:

- **Campo com nome de método do builder.** O `accounts.state` do lettrebox colide com o `.state(..)` do
  builder. O derive recusa o campo e sugere `#[factory(setter = with_state)]`, um atributo novo que dá outro
  nome ao setter. O scaffold põe o `setter` sozinho nos campos `state`, `sequence`, `make`, `create` e
  `create_many`.
- **Semente por app.** O `TestApp::builder().seed(n)` fixa a semente de um app, e o `app.seed()` a lê. Sem
  ele, o teste da semente teria de mudar o `RWFW_TEST_SEED` do processo, que vale para os testes em paralelo.
- **O `make` é síncrono.** Ele não grava, então não precisa de `.await`. Roda dentro do relógio do app, para
  um `default` que lê `clock::now()` ver a hora do teste.
- **O derive sai de `rwfw_core::testing`.** O `rwfw_core::testing::Factory` é o derive e o trait, como o
  `serde::Serialize`. Por isso o `rwfw-macros` virou dependência opcional do core, ligada pela feature
  `testing`. O app não precisa importar o derive do `rwfw_macros`.
- **O `role_exists` e o `exec_params` do `auth.rs` viraram `pub(crate)`,** para a `UserFactory` reaproveitar
  as consultas do RBAC em vez de repetir o SQL.
- **O model e a migration embutidos do gerador viraram templates Tera.** Antes, o gerador montava os dois em
  Rust e o `rwfw new` copiava outra versão, em Tera, para o `.rwfw/templates`. Os dois saíam iguais por
  acaso. Agora o `rwfw new` copia os mesmos templates que o gerador usa.
- **O `table` dos templates continua sendo o nome da URL** (`products`), porque as rotas, as permissões e as
  páginas o usam. A tabela do banco é o `table_name` novo (`blog_products`).
