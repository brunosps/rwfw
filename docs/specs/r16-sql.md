# R16 — `sql!`: SQL cru com parâmetros

Status: aprovada e implementada em 09/12/2026, à espera do merge. Antes de escrevê-la, três escolhas foram feitas:

- a variável entra no SQL como no `format!`: `{id}` ou `{conta.id}` vira parâmetro, e `{{` dá uma chave
  literal. A sintaxe não briga com os casts do Postgres (`::jsonb`), que os apps usam muito;
- texto que não é valor só entra de dois jeitos: `{x:raw}`, que só aceita `&'static str`, e um `Sql` aninhado,
  que entra com os parâmetros dele. Não há como pôr uma `String` montada em tempo de execução no texto;
- entram também a remoção do `rwfw_core::query`, o uso do `sql!` no próprio rwfw, um teste-guarda para os
  apps e um guia com o antes e depois de cada padrão achado nos apps.

Item R16 do [ROADMAP](../ROADMAP.md), onda 2: `sql!` com bind seguro (variáveis capturadas viram
parâmetros). Não depende de outro item. O R17 (tenant e RLS) depende dele.

## O que acontece hoje

Lido no código do rwfw e dos apps em 09/12/2026.

1. **Mandar um valor como parâmetro exige contar placeholders à mão.** O jeito seguro é
   `Statement::from_sql_and_values`, e o número de cada placeholder tem de casar com a posição do valor no
   vetor:

   ```rust
   let sql = format!(
       "INSERT INTO {FLASH_TABLE} (id, data, expires_at) VALUES ({}, {}, {})",
       placeholder(1), placeholder(2), placeholder(3),
   );
   db.execute(Statement::from_sql_and_values(backend, sql, [token.into(), data.into(), expires.into()]))
   ```

   O placeholder é `$N` no Postgres e `?` no SQLite, então o código ainda pede o backend
   (`rwfw_core::sql::placeholder(backend, n)`). Uma cláusula opcional muda a numeração de tudo o que vem
   depois.
2. **O core tem ajudas soltas, e uma delas monta SQL com literal:**
   - `placeholder`, `bool_literal`, `uuid_literal` e `now_iso`, em `rwfw_core::sql`;
   - `escape_sql`, interno, que dobra aspas. Um teste garante que ele só envolve timestamps do próprio
     framework;
   - o `rwfw_core::query`: o trait `SqlQuery`, com `{{param}}` no SQL, e o `render_template`, que troca cada
     `{{param}}` pelo valor como literal com aspas dobradas. Nada executa um `SqlQuery`. Os únicos impls são
     3 queries do blog e do mod-auth, que ninguém chama. O resto do módulo (operadores de busca, filtro,
     paginador, `QueryParams`, `ListOfRecords`) só serve a ele.
3. **O próprio rwfw tem uns 40 lugares de SQL cru** com `format!` e `placeholder`: `auth.rs` (20), o banco de
   teste (17), o ledger das migrations (9), o flash (8), o lock (3) e as factories.

**Nos apps (levantamento de 09/12/2026):**

| App | Lugares | Como numera | O que chama a atenção |
|---|---|---|---|
| Coffrebox | 148 | `$N` à mão (240 linhas) | WHERE opcional com `$N` contado por `valores.len()` (`audit/src/lib.rs:107`); fragmento `sql_situacao(t)` |
| api-broker | ~206 | `$N` à mão | 6 cópias de um `stmt()`; `IN ($4..$N)` gerado (`persistence/cache.rs:175`); 17 listas via `jsonb_array_elements_text($2::jsonb)`; `= ANY($3)` com `Vec`; tabela de uma lista fixa (`persistence/audit.rs:182`) |
| portal do clia | 128 | **nenhum parâmetro** | `Statement::from_string(format!(..))` com um `escape_sql` próprio (119 chamadas) e `uuid_literal` (139); o `channel` da URL chega ao SQL só com `escape_sql` (`repository.rs:6080`) |
| lettrebox | 161 | cópia do `placeholder` (378 chamadas) | testes que proíbem `escape_sql`, valor em `format!` de SQL e `push_str` (`accounts/src/repository.rs:4956-5040`) |
| neodrive | 21 | `placeholder` do rwfw | fragmentos de tempo por backend (`sync/src/routes/pairing.rs:283`); `RETURNING` contra `last_insert_rowid()` |

- **Todos leem a linha com `try_get("", "coluna")`.** Ninguém usa `FromQueryResult`, sea-query nem as macros
  do sqlx.
- **Valores que aparecem:** `Uuid` (a maioria), `String`, `i64`/`i32`, `bool`, `Option<T>`, `DateTime<Utc>`,
  `NaiveDate`, JSON (como texto com `::jsonb`, ou `serde_json::Value`) e `Vec<String>` como array do Postgres.
  Um `Option` vazio hoje se escreve `Value::Uuid(None)`.
- **Texto que não é valor, em todos os apps:** nome de tabela tirado de uma lista fixa, SQL de tempo diferente
  por banco, sufixo `ORDER BY`/`LIMIT` escolhido entre dois literais, cláusulas `AND` opcionais. Ninguém põe
  no texto um valor que vem do request, a não ser pelo `escape_sql` do clia.
- **O portal do clia é o caso de risco.** Com o `standard_conforming_strings` padrão do Postgres, o
  `escape_sql` basta, e não achei um lugar explorável. Mas um escape esquecido abre uma injeção, e nada no
  build avisa.
- **Ninguém usa o `rwfw_core::query`**, nem copiou.

## Quem usa

- **O dev do app:** escreve o SQL cru com as variáveis no lugar, sem contar placeholder, sem escapar nada e
  sem pedir o backend.
- **O portal do clia:** troca o `escape_sql` por parâmetros. O teste-guarda mostra o que falta.
- **api-broker, Coffrebox, lettrebox e neodrive:** apagam o `stmt()` próprio, o `placeholder` copiado e o
  `$N` contado à mão. As cláusulas opcionais e as listas param de exigir numeração.
- **O R17:** o `SET LOCAL` do Postgres não aceita parâmetro, então o tenant entra por
  `sql!("SELECT set_config('app.tenant_id', {tenant}, true)")`.
- **O próprio rwfw:** o core e o mod-auth passam a usar o `sql!`, e o `escape_sql` some.

## O que muda

1. **A macro `sql!`.** Ela recebe uma string literal (normal ou `r#"..."#`) e devolve um `Sql`:

   ```rust
   use rwfw_core::sql;

   let conta = sql!("SELECT id, nome FROM contas WHERE id = {id} AND dono_id = {usuario.id}")
       .one(&db)
       .await?;
   ```

   - **`{nome}` ou `{caminho.de.campos}`** vira um parâmetro. A macro pega a variável por referência e copia o
     valor para o parâmetro, então ela continua usável depois. Uma expressão (`{usuario.nome()}`, `{a + 1}`)
     não entra: calcule antes num `let`;
   - **`{{` e `}}`** dão uma chave literal;
   - **`$1` escrito no texto é recusado** na compilação, para não misturar a numeração à mão com a da macro.
     O `$$` de função do Postgres continua valendo;
   - **o placeholder sai na hora de executar:** `$1..$N` no Postgres, `?` no SQLite. O mesmo `sql!` roda nos
     dois bancos, e o cast que o app escrever (`{dados}::jsonb`) fica como está.
2. **Texto que não é valor.**
   - **`{nome:raw}`** entra no texto como está e só aceita `&'static str`: um literal, uma `const` ou um
     `match` que devolve literais. Uma `String` não compila, com uma mensagem que diz para usar `{nome}`:

     ```rust
     let tabela: &'static str = match tipo {
         Tipo::Acesso => "audit_acessos",
         Tipo::Pagamento => "audit_pagamentos",
     };
     sql!("SELECT * FROM {tabela:raw} WHERE criado_em >= {desde}")
     ```

   - **Um `Sql` dentro de `{}`** entra com o texto e os parâmetros dele, e a numeração de tudo se ajusta;
   - **`push`** acrescenta um `Sql` ao fim, e **`Sql::join(partes, " AND ")`** junta vários:

     ```rust
     let mut filtro = sql!("conta_id = {conta}");
     if let Some(desde) = &filtro_desde {
         filtro.push(sql!(" AND criado_em >= {desde}"));
     }
     let linhas = sql!("SELECT * FROM audit_eventos WHERE {filtro} ORDER BY criado_em DESC")
         .all(&db)
         .await?;
     ```

3. **Listas.** `{ids:list}` vira um parâmetro por item: `id IN ({ids:list})` sai como `id IN ($1, $2, $3)`.
   Aceita qualquer coleção percorrível por referência (`Vec`, slice, `HashSet`) de valores que viram
   parâmetro.
   - **Lista vazia:** sai `NULL`, e `id IN (NULL)` não acha nada, que é o resultado certo;
   - **`NOT IN` com lista vazia:** `id NOT IN (NULL)` também não acharia nada, e o certo seria tudo. A macro
     vê o `NOT IN (` antes do `{x:list}`, e com a lista vazia a execução falha com uma mensagem, em vez de
     devolver o resultado errado;
   - **arrays do Postgres:** `= ANY({ids})` com um `Vec` já funciona num app com Postgres, porque o feature
     `sqlx-postgres` do sea-orm liga o `postgres-array`. É o que o api-broker faz hoje. O SQLite não tem array
     e recusa o valor na execução, então o guia recomenda o `{ids:list}` para o SQL que roda nos dois.
4. **Valores.** Qualquer tipo que o sea-orm converte em `Value` vira parâmetro: `String`, `&str`, inteiros,
   `bool`, `Uuid`, as datas do chrono, `Decimal`, `serde_json::Value` e `Option` de todos eles. `None` vira
   `NULL` com o tipo certo, sem `Value::Uuid(None)`. As tabelas do próprio rwfw no SQLite guardam data como o
   texto do `now_iso()`, e o código do rwfw continua mandando esse texto. O guia diz isso, para o app comparar
   data com data no mesmo formato.
5. **Executar e ler.** O `Sql` roda numa conexão ou numa transação (`&impl ConnectionTrait`):
   - `.execute(&db)` devolve quantas linhas mudaram;
   - `.one(&db)` devolve a linha e falha quando não há nenhuma; `.optional(&db)` devolve `Option`;
     `.all(&db)` devolve todas. Elas devolvem o `QueryResult` do sea-orm, lido com `try_get`, como hoje;
   - `.one_as::<T>(&db)`, `.optional_as::<T>(&db)` e `.all_as::<T>(&db)` leem numa struct com
     `#[derive(FromQueryResult)]`;
   - `.statement(backend)` devolve o `Statement` do sea-orm, para o que ainda pede um (o
     `find_by_statement`, por exemplo);
   - o erro é o `DbErr` do sea-orm, o mesmo do `query_one` de hoje. O `AppError` ganha `From<DbErr>`, como
     `Internal`, para um handler usar `?` direto;
   - o `Debug` de um `Sql` mostra o SQL com os placeholders e quantos parâmetros ele tem, sem os valores, que
     podem ser segredo. A mensagem do `.one` sem linha também.
6. **Onde ela mora.** A macro fica no `rwfw-macros` e sai pelo core, `rwfw_core::sql!`, e pelo
   `rwfw_core::prelude`. O módulo `rwfw_core::sql` e a macro `sql!` têm o mesmo nome, como `std::vec` e
   `vec!`, então um `use rwfw_core::sql;` traz os dois. O core passa a depender sempre do `rwfw-macros`, que
   hoje só entra com o feature `testing`.
7. **O próprio rwfw usa o `sql!`.** O SQL cru de `auth.rs`, `flash.rs`, `migration/` (ledger, lock,
   rollback), `testing/` (factories, harness, banco de teste) e `db.rs` passa para o `sql!`, e o `escape_sql`
   some. Fica de fora o que não aceita parâmetro:
   - o corpo das migrations, que roda como está;
   - DDL com nome gerado pelo framework: `CREATE DATABASE … TEMPLATE`, `DROP DATABASE`,
     `COMMENT ON DATABASE` e `VACUUM INTO` do banco de teste. O Postgres não aceita parâmetro em DDL. Eles
     continuam com `format!` e o nome entre aspas, com o comentário de exceção do teste-guarda.
8. **O `rwfw_core::query` sai inteiro:** `SqlQuery`, `render_template`, `SqlValue`, `SearchColumn`, os
   operadores de busca, o filtro, o paginador, `QueryParams`, `ListOfRecords` e `PaginationMeta`. Saem junto as
   pastas `queries/` do blog e do mod-auth, com as 3 queries que ninguém chama. O `rwfw_core::pagination`
   não muda.
9. **Teste-guarda para os apps.** O `rwfw_core::testing::assert_sql_is_bound(raiz)` lê os `.rs` de todo
   `src/` abaixo da raiz e falha, com arquivo e linha, quando acha:
   - `escape_sql(`, do rwfw ou de uma cópia do app;
   - um `format!` cujo texto tem SQL (`SELECT `, `INSERT INTO`, `UPDATE `, `DELETE FROM`, ` WHERE `,
     ` VALUES`) e alguma interpolação, `{}` ou `{nome}`. Isso pega o SQL montado antes, numa variável, e
     passado depois ao `Statement`. Um `{{` não conta.

   Uma linha `// rwfw: raw sql: <motivo>` logo antes libera o comando seguinte, e o motivo é obrigatório.
   - O `rwfw new` gera `crates/app/tests/sql_guard.rs`, que chama o guarda na raiz do app. Um app antigo cria
     o arquivo quando quiser, pelo UPGRADING;
   - o core roda o guarda em si e no mod-auth. Isso substitui o teste de hoje do `escape_sql`.
10. **Guia `docs/SQL.md`** (`rwfw docs sql`), em inglês:
    - o `sql!`, o `raw`, o aninhado, as listas, executar e ler;
    - as datas no SQLite e os arrays, que só o Postgres tem;
    - o teste-guarda e a exceção;
    - **antes e depois** de cada padrão achado nos apps: o `stmt()` próprio, o `placeholder` copiado, o `$N`
      contado à mão numa cláusula opcional, o `IN` gerado, a lista por JSON, o `escape_sql`, o fragmento por
      backend.

    O `MODULES.md` e as skills `rwfw-module` e `rwfw-scaffold` apontam para ele.

## Mensagens

Na compilação, apontando para a string do `sql!`:

- "sql!: `{}` needs a name, such as `{id}`";
- "sql!: `{usuario.nome()}` is not a name or a field path; compute it in a `let` first";
- "sql!: `{x:foo}`: the options are `{x:raw}` and `{x:list}`";
- "sql!: unclosed `{`; write `{{` for a literal brace" (e o mesmo para `}`);
- "sql!: `$1` in the text; capture the value with `{name}` instead";
- `{x:raw}` com uma `String`: "`{x:raw}` takes a `&'static str`, text known when the code compiles; to send a
  value, write `{x}`".

Na execução:

- `.one` sem linha: "sql! found no row for: SELECT … WHERE id = $1 (1 parameter)";
- `NOT IN` com lista vazia: "sql!: the list after NOT IN is empty, so every row would be left out; check for
  an empty list before the query".

No teste-guarda, uma linha por achado: "crates/modules/app/src/repository.rs:2766: SQL built with format!
and a value; use sql! (docs/SQL.md), or mark it with `// rwfw: raw sql: <reason>`".

## Onde o código mora

- `crates/rwfw-macros/src/sql.rs`: ler a string, os `{..}` e as mensagens; gerar a chamada ao core.
- `crates/rwfw-core/src/sql.rs` vira a pasta `sql/`: as ajudas de hoje em `mod.rs`, o `Sql` em `builder.rs`
  (partes, numeração, `push`, `join`, execução, leitura).
- `crates/rwfw-core/src/lib.rs`: `pub use rwfw_macros::sql`, o `sql` no prelude e `extern crate self as
  rwfw_core`, para a macro funcionar dentro do próprio core.
- `crates/rwfw-core/src/testing/sql_guard.rs`: o teste-guarda.
- `crates/rwfw-core/src/error.rs`: `From<DbErr>` no `AppError`.
- `auth.rs`, `flash.rs`, `migration/`, `testing/` e `db.rs` do core: o SQL cru passa para o `sql!`.
- `crates/rwfw-core/src/query/` e as pastas `queries/` do blog e do mod-auth: saem.
- `crates/rwfw-cli`: o `rwfw new` gera `crates/app/tests/sql_guard.rs`; o `rwfw docs` ganha o guia `sql`.
- `docs/SQL.md`, `docs/MODULES.md`, as skills, CHANGELOG, UPGRADING e ROADMAP.

## Alternativas descartadas

- **`:nome` ou `$nome` no lugar de `{nome}`.** `:nome` exige separar o nome do cast em `:dados::jsonb`, e
  `$nome` briga com o `$1` e o `$$` do Postgres.
- **Uma `String` como texto cru (`Sql::raw_unchecked`).** Daria saída para o caso não previsto, mas reabre a
  porta que a macro fecha. Tudo o que o levantamento achou cabe em `&'static str` ou em `Sql` aninhado.
- **Conferir o SQL contra o banco na compilação, como o `sqlx::query!`.** Pede um banco, ou um cache, no
  build, e os apps rodam em dois bancos. O `sql!` confere a forma da string e deixa o SQL para os testes.
- **Um construtor de consultas (sea-query).** Os apps escrevem SQL, e nenhum usa o sea-query. A macro mantém
  o SQL que eles já têm.
- **Lista só como array do Postgres (`= ANY`).** O SQLite não tem array.
- **Lista vazia sempre `NULL`, sem erro no `NOT IN`.** Devolveria nenhuma linha onde o certo é todas, sem
  aviso.

## Fora do R16

- Migrar os apps: cada um migra a partir do aviso e do guia.
- Depreciar `placeholder`, `bool_literal` e `uuid_literal`: os apps ainda usam, e a migração vem antes.
- INSERT de várias linhas num comando: os apps inserem uma linha por vez. Dá para fazer com `Sql::join`.
- `ORDER BY` por uma coluna que o usuário escolhe: um `match` que devolve `&'static str` resolve, e o guia
  mostra.
- O tenant e o `set_config` (R17).

## Release

0.1.0-alpha.17. O que quebra é a saída do `rwfw_core::query`, que nenhum app usa. A dependência nova do core
no `rwfw-macros` não muda nada para o app, que já depende dele.

**No UPGRADING:**

1. o `rwfw_core::query` saiu: um app que o usasse mantém uma cópia (nenhum usa);
2. o teste-guarda: criar `crates/app/tests/sql_guard.rs` quando o SQL cru do app estiver em `sql!`;
3. o `sql!` e o guia, para trocar o SQL cru aos poucos.

**Avisos aos apps, pela inbox do ai-memory:**

- **portal do clia:** sem inbox. Recebe pela main. O guarda lista os 128 lugares com `escape_sql`, e o
  `channel` da URL (`repository.rs:6080`) é o primeiro a trocar;
- **api-broker:** as 6 cópias do `stmt()`, o `IN` gerado do `cache.rs` e as 17 listas por JSON;
- **Coffrebox:** o WHERE opcional do `audit`, o `$N` à mão e o `sql_situacao(t)` como `Sql` aninhado;
- **lettrebox:** os próprios testes-guarda podem dar lugar ao do rwfw, e as duas cópias do `placeholder`
  saem. O app está na alpha.3;
- **neodrive:** os fragmentos de tempo por backend como `&'static str` escolhido por `match`.

## Testes

**Macro, na compilação (`trybuild`, em `crates/rwfw-core/tests/ui/`):** cada mensagem da lista acima, e o
`{x:raw}` com `String`.

**Core, sem banco:** o mesmo `Sql` sai com `$1..$N` no Postgres e `?` no SQLite. A numeração continua certa
com `Sql` aninhado, `push`, `join` e listas. `{{`/`}}` viram chave. O `Debug` não mostra valores.

**Core, no SQLite e no Postgres (`#[rwfw_macros::test]`):**

- cada tipo de valor vai e volta: `String`, `i64`, `bool`, `Uuid`, `DateTime<Utc>`, `serde_json::Value`,
  `Option` com `Some` e `None`;
- um texto com `'; DROP TABLE x; --` é gravado como está, e a tabela continua lá;
- `{x:raw}` com uma `const` e com um `match`;
- cláusulas opcionais com `push` e `join`, com 0, 1 e várias;
- `{ids:list}` com 0, 1 e 3 itens; `NOT IN` com lista vazia falha;
- `.execute`, `.one`, `.optional`, `.all` e as versões `_as` com `FromQueryResult`; `.one` sem linha falha
  com a mensagem;
- dentro de uma transação, e o rollback dela desfaz o que o `sql!` fez.

**Teste-guarda:** acha `escape_sql`, o `format!` de SQL com valor numa linha e em várias, o SQL montado numa
variável; não acha `{{`, `format!` sem SQL, nem o que tem o comentário de exceção; pede o motivo. E ele roda
limpo no core e no mod-auth.

**O que já existe continua passando** depois da troca do SQL do core: a suíte inteira nos dois bancos, o e2e
e o smoke. O app que o `rwfw new` gera passa no próprio teste-guarda, também depois de um `generate scaffold`.

## Pronto quando

- O `sql!` existe, com `{nome}`, `{x:raw}`, `Sql` aninhado, `push`, `join` e `{x:list}`, e roda nos dois
  bancos.
- O core e o mod-auth usam o `sql!`, o `escape_sql` saiu e o guarda passa neles.
- O `rwfw_core::query` saiu.
- O `rwfw new` gera o teste-guarda, e o app gerado passa nele.
- O guia `rwfw docs sql`, as skills, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

Do que apareceu durante a implementação, em 09/12/2026:

- **O `.statement(backend)` devolve `Result`.** Uma lista vazia depois de `NOT IN` falha também ali, e não
  só ao executar.
- **Horário virou parte do `Sql`: `Sql::time(at)` e `Sql::now()`.** O auth gravava `expires_at` e
  `updated_at` como literal no texto, porque o Postgres recusa um parâmetro de texto numa coluna
  `timestamptz`. Passar `DateTime<Utc>` direto resolve o Postgres, mas no SQLite o `sqlx` escreve
  `12:00:00+00:00`, e as linhas do framework têm `12:00:00.000+00:00`: comparadas como texto, as duas
  ordenam errado no mesmo segundo. O `Sql::time` manda `timestamptz` no Postgres e o texto do `now_iso()`
  no SQLite. Fica no guia, na seção de horários.
- **O harness de teste precisa de nome de tabela em tempo de execução.** O `assert_database_has` e as
  factories recebem a tabela e as colunas do teste. Para eles há um `Sql::identifier`, interno ao crate e
  só com o feature `testing`, que põe cada parte entre aspas e dobra as aspas de dentro. Não é API pública:
  o app continua com texto só por `&'static str`.
- **`use rwfw_core::sql::{self, ..}` traz só o módulo.** O `self` não pega a macro, então o módulo
  reexporta a macro e `use rwfw_core::sql::{Sql, sql};` traz os dois. `use rwfw_core::sql;` também traz.
- **O `VACUUM INTO` do SQLite aceita parâmetro.** O caminho do template de teste foi para o `sql!`, e só o
  DDL do Postgres (`CREATE DATABASE`, `DROP DATABASE`, `COMMENT ON DATABASE`) ficou com `format!` e o
  comentário de exceção. O corpo das migrations também tem o comentário, embora o guarda não o acuse.
- **Os testes do auth deixaram de precisar do `uuid_literal`.** Eles semeavam o banco com o id escrito no
  texto, que no SQLite tem de ser o BLOB que o ORM grava. Com o `Uuid` como parâmetro, o id sai igual ao da
  produção.
- **O guarda lê o código com um lexer pequeno.** Ele separa string, string crua, char e lifetime, e
  comentário, para não acusar o SQL que está dentro de uma string (os exemplos do próprio guarda, os
  templates do CLI) nem um `format!` comentado. O comentário de exceção vale até a primeira linha que
  termina em `;`.
- **O guarda roda no workspace inteiro**, e não só no core e no mod-auth: ele passa limpo, e o teste fica
  mais simples. Rodado sobre o `auth.rs`, o `flash.rs` e o `testing/database.rs` da `main`, ele acusa 54
  lugares.
- **Os `$1` que já eram parâmetro também foram para o `sql!`** (locks de migration e do banco de teste,
  `pg_database`), para o core ter um jeito só de escrever SQL.
