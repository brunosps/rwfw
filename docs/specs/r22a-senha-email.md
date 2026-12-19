# R22a — Redefinição de senha, confirmação e troca de e-mail no mod-auth

Status: pronta em 19/12/2026, saiu na 0.1.0-alpha.24; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada em 18/12/2026. Passou pela revisão adversarial em três leituras (fatos,
encaixe no código, casos de falha; 108 achados em `~/trabalho/rwfw/r22a/revisao-*.md`), por uma conferência
independente da revisão (`conferencia.md`, 37 itens) e por duas entrevistas. As escolhas:

1. **Os e-mails do mod-auth ligam pela config.** `auth.password_reset`, `auth.invites`,
   `auth.email_confirmation` e `auth.email_change` ligam as rotas e os Mailables. Desligado, um Mailable não
   registra job nem exige transporte, template ou worker, e o desktop sobe. Para isso, `#[mailable]` e `#[job]`
   ganham a chave `when`, uma função da config que o boot consulta. O R26 e o R34 também a usam.
2. **Os templates de um módulo vão dentro do binário dele**, numa camada de busca abaixo da do app, que continua
   podendo sobrescrevê-los. O `rwfw new app` deixa de copiar o login e o cadastro.
3. **A confirmação tem três modos.**
   - `off`: o padrão de quem atualiza.
   - `optional`: entra normal, e o app trava o que quiser com o extrator `Verified`.
   - `required`: toda rota protegida leva quem não confirmou à página "confirme seu e-mail". É o padrão do app
     novo.
4. **Depois da redefinição, o usuário vai ao login.** Todas as sessões dele caem e os tokens pendentes morrem.
5. **Com a confirmação ligada, o cadastro responde igual com e sem conta:** "confira seu e-mail" nos dois casos,
   e um aviso ao dono da conta que já existe.
6. *(trocada pela 9)*
7. **Entram também:**
   - o convite com link de definir senha;
   - o comando `rwfw auth send-reset`;
   - a troca de e-mail;
   - as respostas em JSON das mesmas rotas.
8. **As contas que já existem ficam sem a marca de e-mail confirmado.** O UPGRADING dá o SQL de cada caso, e o
   boot avisa quantas são.
9. **O SSO liga pelo e-mail só com prova.**
   - Liga direto a uma conta com a marca ou sem senha.
   - A uma conta com senha e sem a marca, só se o navegador estiver logado nela ou depois de um reset.
   - Nenhuma senha se apaga. Quando a conta ganha a marca, caem as identidades de provedor que não confirma o
     e-mail (menos a que for o único jeito de entrar) e as outras sessões.
   - A regra vale também em `off`.
10. **Em `required`, a conta nasce no clique do link.** O cadastro guarda o pedido, e o link pede a senha
    escolhida para criar a conta já confirmada e logada. Em `optional`, a conta nasce no cadastro, pelo worker.
11. **A troca de e-mail tem um "desfazer"** no aviso ao endereço antigo. O link pertence ao dono do endereço
    antigo: sobrevive ao reset e às trocas seguintes, uma exceção à escolha 4.

A base está em `~/trabalho/rwfw/r22a/`:
- `pesquisa-codigo.md`: o código do rwfw;
- `levantamento-apps.md`: os cinco apps;
- `pesquisa-referencias.md`: OWASP, ASVS 5.0, NIST SP 800-63B-4, Laravel, Rails 8, Devise, Phoenix, Django,
  Better Auth e o artigo do MSRC sobre o pré-sequestro de contas.

## O que acontece hoje

### Nos apps

- **O lettrebox e o portal do clia-wks são os dois que usam senha local e querem o recurso.** Nenhum dos dois tem
  "esqueci a senha", e os dois usam formulário HTML.
- **O Coffrebox é conhecimento zero:** a senha não pode ser redefinida. Ele confirma o e-mail com um código de 6
  dígitos antes de criar a conta, e esse fluxo continua dele.
- **O neodrive e o api-broker do Vizzita entram só por SSO.** Um reset ligado daria a um usuário de SSO uma senha
  local, que pularia o Keycloak e o MFA. O api-broker usa uma cópia própria do mod-auth, com as próprias
  migrations, e o `rwfw-core` da versão.
- **O lettrebox:**
  - confirma o e-mail depois de criar a conta, com um token que vai sem link, e deixa entrar sem confirmar. Só a
    criação do tenant pede o e-mail confirmado;
  - o reenvio aceita outro e-mail;
  - a conta que o admin cria (`create_manual_account`) recebe o hash de uma senha aleatória que ninguém sabe.
- **O clia-wks** convida para o time confiando num e-mail que ninguém confirmou, e o convidado sem conta não tem
  como definir senha.
- **Nenhum app tem `email_verified_at`.** Lettrebox, clia e Coffrebox sobrescrevem `auth/login.html.j2` e
  `auth/register.html.j2`.

### No rwfw

- **`auth_users` não tem a marca de e-mail confirmado.** O e-mail é gravado como foi digitado e buscado por
  igualdade exata (`strategies/local.rs:36-39`, `user_repo.rs:37-42`). Os limites, porém, contam o e-mail com
  `to_lowercase()` (`limits.rs:129`): `Ana@x.com` e `ana@x.com` podem ser duas contas.
- **O cadastro diz "Email already taken"**, no envio e na validação ao vivo (`register_user.rs:65-70`), e já
  entra logado. O primeiro usuário vira admin.
- **Não há como derrubar todas as sessões de um usuário.** O `rwfw auth create-admin --update-password` troca a
  senha sem derrubar nenhuma.
- **O SSO liga uma identidade nova a uma conta local pelo e-mail** (`oauth_repo.rs:95-118`), sem olhar se a conta
  local confirmou o e-mail. Com `require_verified_email: false`, liga mesmo quando o provedor também não
  confirmou. O resultado é o "Classic-Federated Merge" do MSRC: quem cadastra o e-mail da vítima com uma senha
  própria fica com acesso à conta dela quando ela entrar pelo SSO.
- **Os três `safe_return_to` do mod-auth deixam passar `/\evil.com`** (`login.rs:83-90`, `register.rs:77-84`).
  O de `sso/[provider]/start.rs:75-81` nem recusa `://`. O `flash::local_path` do core recusa esses casos.
- **Um `#[mailable]` no mod-auth obrigaria todo app que o linka** a ter transporte, `app.url`, templates e worker.
  O `attach_app` e o `attach` do desktop recusariam subir (`rwfw-tauri/src/desktop.rs:43-49`, `65-70`).
- **Os templates de um módulo vêm do disco**, de `CARGO_MANIFEST_DIR/web` (`mod-auth/src/lib.rs:53-55`). Num crate
  do crates.io ou do git, esse caminho só existe na máquina do build, e a imagem Docker não o copia. O mod-auth só
  funciona em produção porque o `rwfw new app` copia o login e o cadastro para o app
  (`new_app/mod.rs:671-687`).
- **O módulo não tem gancho de boot nem de comando.** Ele lê a config a cada pedido, e uma seção inválida só gera
  um `error` no log e desliga as rotas (`config.rs:61-85`).
- **No SQLite, o pool tem uma conexão** (`db.rs:64-71`). Hoje, o primeiro `send_in` de um processo confere a
  tabela `rwfw_mails` nesse pool, fora da transação de quem envia (`mail/send.rs:215-225`).
- **As peças que já existem:**
  - o token de uso único em hash do flash (`DELETE … RETURNING`, `flash.rs:59-85`);
  - o `session_token_hash`;
  - os limites do R21;
  - o `app.url` e os links absolutos do R22;
  - o `failed` do Mailable;
  - o `bus.publish_in` do R18;
  - `view::sensitive`, e um `Referrer-Policy` que o handler pode trocar;
  - a coluna `email_verified` em `auth_oauth_identities`.

## Quem usa

- **lettrebox:**
  - reset;
  - confirmação em `optional`, com o `Verified` na criação do tenant;
  - convite para a conta que o admin cria (troca o `create_manual_account` por `create_without_password`).
- **clia-wks:** reset, confirmação e convite para o convidado sem conta.
- **neodrive e api-broker:**
  - com os padrões, nenhuma rota nova;
  - mudam a busca do e-mail e as regras novas do SSO (seção 9);
  - o api-broker acrescenta a coluna nova à cópia dele (seção 4).
- **Coffrebox:** nada. Ele desliga `password_login`, `registration` e `sso` do mod-auth ao atualizar.
- **O dogfood e o app novo do `rwfw new app`:** tudo ligado, com `required`.
- **R26 e R34:** reaproveitam o `when`, os ganchos do módulo e a tabela de tokens.

## O que muda

### 1. Mailables e jobs que ligam pela config

`#[mailable]` e `#[job]` ganham a chave `when`, que aponta para uma função `fn(&AppConfig) -> bool`:

```rust
#[mailable(name = "auth.password_reset", unscoped = "the sign-in tables belong to no tenant",
           when = crate::config::password_reset_on)]
pub struct PasswordReset { .. }
```

- **A chave vira uma constante associada**, `const WHEN: Option<fn(&AppConfig) -> bool>` em `Job` e em
  `Mailable`, com o padrão `None`. O `MailJob<M>` a repassa, e os dois `inventory::submit!` do `#[mailable]`
  carregam o mesmo valor.
- **O resultado mora no estado de cada app, nunca num `static`.** Os testes montam vários `TestApp` com configs
  diferentes no mesmo processo. `mail::job::registered(&AppConfig)` e `Registry::load(&AppConfig)` avaliam o
  `when` e devolvem os tipos ligados e os nomes dos desligados.
- **Todo consumidor dos registros passa a config que já tem:**
  - o boot (`app.rs:294`, `315`);
  - `rwfw jobs` e `schedule:run`;
  - `/__rwfw/mail` e `mail:retry`;
  - o `attach_app` e o `attach` do Tauri.
- **A conferência de nomes repetidos e de prefixo continua sobre todos os tipos linkados**, ligados ou não. Assim,
  mudar a config não muda o que o boot recusa.
- **Um tipo desligado não existe para o resto do boot.**
  - Não entra no worker.
  - Não conta para exigir transporte, `app.url` ou template.
  - Não aparece no `/__rwfw/mail`.
  - Não impede o desktop.
  - Um schedule que o nomeia é ignorado, com um `debug`, e o `schedule:list` o mostra como "off".
- **`send_in` de um Mailable desligado devolve `MailSendError::Off { name }`.** A conferência vem antes da
  conferência do `inner`, porque um app sem nenhum Mailable ligado tem `Mail::default()`. O `enqueue_in` de um job
  desligado devolve `QueueError::Off { name }`, antes do `NotRegistered`. Os dois enums já são `#[non_exhaustive]`.
- **Um job já na fila cujo tipo ficou desligado morre na rodada seguinte da manutenção**, e os argumentos
  sensíveis saem com ele. Um `mail:*` marca a linha do livro como `failed`. O nome é conhecido, então não precisa
  esperar `jobs.unknown_dead_hours`. A mensagem de nome desconhecido passa a citar "or a type turned off by its
  `when`".

### 2. Os ganchos novos do módulo

```rust
fn check(&self, config: &AppConfig) -> anyhow::Result<()> { Ok(()) }        // antes de conectar
async fn boot(&self, state: &AppState) -> anyhow::Result<()> { Ok(()) }     // com o estado pronto
fn commands(&self) -> Vec<ModuleCommand> { vec![] }                          // __rwfw <módulo>:<comando>
fn templates(&self) -> &'static [(&'static str, &'static str)] { &[] }       // seção 3
```

- **`check`** roda no começo do `build_app`, antes dos registros de Mailables e jobs (o `when` do módulo lê a
  seção que o `check` já validou), e também nos comandos. Um erro para o boot com o nome do módulo.
- **`boot`** roda em todo processo que monta o app, depois do estado. O módulo olha `state.role()` para decidir o
  que faz. Um erro para o boot.
- **`commands`:** `ModuleCommand { name, usage, about, run }`. O `run` recebe um `CommandContext` com `config`,
  `db`, `jobs` (para enfileirar) e a saída. O comando não monta um `AppState` nem sobe ouvinte, watcher ou
  worker. O `command::run_with` despacha `__rwfw auth:send-reset` ao módulo `auth`, e o CLI `rwfw auth
  send-reset` chama o binário do app, como já faz com `rwfw jobs`.

### 3. Os templates de um módulo dentro do binário

- **`rwfw_macros::embed_templates!("web/templates")`** gera a lista no build, com um `include_str!` por arquivo,
  em caminho absoluto a partir do `CARGO_MANIFEST_DIR` do crate. Uma pasta vazia ou que falta dá uma lista vazia.
- **Um arquivo novo pede um `build.rs`.** O `include_str!` rastreia só os arquivos que já inclui, então o
  mod-auth e o módulo gerado pelo `rwfw new module` ganham um `build.rs` com
  `cargo:rerun-if-changed=web/templates`. O Cargo varre a pasta inteira. Num crate do registro o fonte não muda.
- **A busca ganha uma camada** em `load_template_layered`, `locate_template`, `template_names` e
  `ComponentRegistry::scan_layered`:
  1. o overlay em disco ao lado do executável;
  2. a raiz do app, em disco;
  3. as raízes dos módulos, em disco (só existem na máquina do build; em dev, a edição recarrega como hoje);
  4. o embed do app (`TemplateEmbed`);
  5. **os templates embutidos de cada módulo, sob o namespace dele** (`auth/login.html.j2`);
  6. os do framework, `rwfw/*`.
- **`Layers` passa a `#[non_exhaustive]`**, com `Layers::new(..)`, e ganha o campo dos módulos.
- **O app continua sobrescrevendo** qualquer template de módulo com um arquivo de mesmo nome na raiz dele. As
  checagens do boot (os `route('…')` e os templates de e-mail) enxergam a camada nova.
- **As páginas do mod-auth estendem `layouts/auth.html.j2`, que é do app**, como o login de hoje. O layout precisa
  do `<x-flash>`, e o `base` precisa do `{% if sensitive %}` do `view::sensitive`. O MODULES.md e o UPGRADING
  dizem isso. As páginas novas usam só classes que o login e o cadastro já usam, porque o `app.css` dos apps
  existentes é compilado e fixo. Uma checagem do `extends` no boot fica para depois: um app sem o layout descobre
  ao renderizar, como hoje no login.
- **O mod-auth passa a embutir os templates dele.**
  - O `rwfw new app` deixa de copiar `auth/login.html.j2` e `auth/register.html.j2`. Saem a função
    `write_auth_templates`, as constantes dela, o teste `auth_templates_land_in_the_app_template_root` e os
    symlinks em `template-assets`.
  - O README e o Dockerfile gerados dizem como sobrescrever.
  - Os apps que já têm a cópia continuam usando a cópia.
- **O dogfood tira `auth` da lista do `build.rs`**, para os testes passarem pela camada dos módulos.
- **O `rwfw new module` gera o `fn templates()`, o `build.rs` e a pasta `web/templates/`.**

### 4. O esquema

Duas migrations do mod-auth, cada uma com o corpo do Postgres e o do SQLite (`Migration::with_sqlite`). Os ids e
os tempos são gravados pelo Rust (`Uuid::now_v7()`, `Sql::now()`), sem `DEFAULT` do banco. Assim há um relógio
só, o do app, que o `travel` dos testes controla.

**`202612180001_auth_tokens_and_email_verified_at`:**

```sql
SET LOCAL lock_timeout = '5s';                                        -- só Postgres
ALTER TABLE auth_users ADD COLUMN email_verified_at TIMESTAMPTZ;      -- SQLite: TEXT
ALTER TABLE auth_users ADD COLUMN credentials_changed_at TIMESTAMPTZ; -- SQLite: TEXT

CREATE TABLE auth_tokens (
    id          UUID PRIMARY KEY,               -- SQLite: TEXT
    purpose     VARCHAR(32) NOT NULL,           -- password_reset | invite | signup | email_confirmation
                                                -- | email_change | email_revert
    token_hash  VARCHAR(64) NOT NULL UNIQUE,
    user_id     UUID REFERENCES auth_users(id) ON DELETE CASCADE,  -- vazio só em signup
    email       VARCHAR(255) NOT NULL,          -- o e-mail da conta quando o token nasceu; no signup, o do
                                                -- pedido; no email_revert, o endereço antigo
    email_key   VARCHAR(255) NOT NULL,          -- a forma canônica de `email`
    data        TEXT,                           -- JSON: signup {name, password_hash},
                                                -- email_change {new_email}, email_revert {old_email, new_email}
    created_at  TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX auth_tokens_user ON auth_tokens (user_id, purpose);
CREATE INDEX auth_tokens_email_key ON auth_tokens (email_key, purpose);
CREATE INDEX auth_tokens_expires_at ON auth_tokens (expires_at);
```

**`202612180002_auth_users_email_lower`**, sem transação (`.without_transaction()`):

```sql
DROP INDEX CONCURRENTLY IF EXISTS auth_users_email_lower;                    -- só Postgres
CREATE INDEX CONCURRENTLY auth_users_email_lower ON auth_users (lower(email)); -- SQLite: sem CONCURRENTLY
```

Com isso, o `ALTER` não segura `auth_users` enquanto o índice é montado, e o `CONCURRENTLY` não trava as
escritas. Um índice que falhou no meio fica `INVALID`, e o `DROP` da próxima tentativa o tira. Numa tabela grande,
o `migrate` demora; o UPGRADING diz isso.

**`credentials_changed_at`** é gravada na mesma transação de todo fluxo que derruba as sessões de alguém por
segurança (seção 15). É a verdade no banco para o app revogar as credenciais dele.

**O core lê e grava a coluna nova** em `find_current_user`, `find_user_by_id`, `ensure_admin_user` e no
`UserFactory`. Para isso, o boot confere que ela existe quando há `auth_users`. Sem ela, o boot para com "the
column auth_users.email_verified_at is missing: run migrate (mod-auth 202612180001)". Hoje, um app que serve antes
do `migrate` deslogaria todo mundo sem aviso. Um app com cópia do mod-auth (o api-broker) acrescenta a coluna; o
UPGRADING dá o `ALTER TABLE`.

**Os tokens:**

- **O token cru** tem 32 bytes do gerador do sistema, em base64url sem padding (43 caracteres). Só o SHA-256 hex
  vai para o banco. O core expõe `rwfw_core::auth::random_token()` e `rwfw_core::auth::token_hash(&str)`.
- **Até 3 tokens vivos por propósito**, por conta (`user_id`) ou, no `signup`, por `email_key`. Criar um quarto
  apaga o mais velho. Assim, um pedido anônimo não mata o link que acabou de chegar, e um e-mail que chega atrasado
  ainda vale.
- **O `invite` vem só do app**, e nenhum pedido anônimo o toca.
- **O `email_revert` pertence ao dono do endereço antigo**, não à conta. Ele fica fora de toda limpeza de "todos
  os tokens da conta" (reset, troca, confirmação). Só o próprio uso e o prazo o tiram. Há no máximo um vivo por
  conta: o primeiro. Uma segunda troca, enquanto ele vive, não cria outro.
- **Um token expulso pelo quarto leva junto o e-mail que ainda está na fila**, que chega com o link morto. Isso é
  aceito: os três mais novos continuam valendo.
- **O uso é atômico:**

  ```sql
  DELETE FROM auth_tokens WHERE token_hash = $1 AND purpose = $2 AND expires_at > $now RETURNING ..
  ```

  Depois do uso, os outros tokens do mesmo propósito da conta também saem.
- **O token vale só para o endereço de agora.** O `email_key` do token precisa ser a forma canônica do e-mail
  atual da conta. Um token nascido antes de uma troca de e-mail não vale depois dela. A exceção é o
  `email_revert`, que devolve o endereço antigo qualquer que seja o e-mail atual (seção 11).
- **A limpeza dos vencidos** apaga um lote de 100 (`WHERE id IN (SELECT id … LIMIT 100 FOR UPDATE SKIP LOCKED)` no
  Postgres) pelo pool, fora da transação de quem chama. Rodam o job `auth.link_request`, o `send_invite` e as
  funções de `links`, nunca o caminho de uma requisição. Não há schedule.

**A forma canônica do e-mail.** `rwfw_core::auth::email_key(&str) -> String` é a única regra, usada em todo
lugar:
1. tira os espaços das pontas;
2. leva o domínio a ASCII por IDNA (punycode);
3. passa tudo a minúsculas ASCII.

A busca de uma conta pelo e-mail segue três passos:
- o SQL acha os candidatos com `lower(email) = lower($digitado) OR lower(email) = $chave`, pelo índice;
- o Rust fica com os candidatos cuja forma canônica é a chave;
- se sobra mais de um, fica com o de e-mail exatamente igual ao digitado. Sem ele, nenhum, e um `warn` que nomeia
  o caso sem o endereço.

A regra vale para:
- o login;
- o cadastro;
- o reset;
- o reenvio;
- a troca;
- o SSO;
- os limites e o throttle (`limits.rs:129` passa a usar a chave).

O `lower()` do SQLite só troca ASCII, e o do Postgres segue a collation. Por isso a decisão fica no Rust.

**O domínio é gravado na forma canônica.** A partir de agora, todo e-mail gravado (cadastro, convite, troca, SSO,
`create-admin`) leva o domínio em punycode e minúsculas. A parte local fica como veio. Assim, a chave e o
`lower(email)` batem para toda conta nova nos dois bancos. Uma conta antiga gravada com domínio Unicode só é achada
pelo endereço digitado do mesmo jeito. O UPGRADING dá a consulta que lista os e-mails com caractere fora do ASCII.

**O e-mail sai sempre para o endereço gravado.** Todo e-mail do mod-auth vai ao `auth_users.email` lido na
transação que cria o token, ou ao `new_email` do token na troca, ou ao `email` do pedido no `signup`. Nunca vai ao
valor que alguém digitou para buscar a conta. Sem essa regra, `ana@exİmple.com` acharia a conta de
`ana@example.com` no Postgres e levaria o token a outra caixa (o caso "dotless i" do GitHub).

**As travas:**
- toda transação que muda uma conta (gastar token, reset, confirmação, troca, desfazer, vínculo do SSO) começa com
  `SELECT … FROM auth_users WHERE id = $1 FOR UPDATE` e relê e-mail, senha e marca depois da trava;
- criar uma conta e trocar o e-mail tomam também uma trava pela chave: `pg_advisory_xact_lock` com 64 bits do
  SHA-256 da chave. Depois disso, conferem de novo que nenhuma conta tem aquela chave;
- **enquanto um `email_revert` vive, o endereço antigo fica reservado.** A chave dele conta como "em uso" no
  cadastro, no SSO, na troca e no `create_without_password`. Assim, quem trocou o e-mail não ocupa o endereço
  antigo para travar o desfazer;
- o `FOR UPDATE` e o `pg_advisory_xact_lock` são só do Postgres. No SQLite, o pool de uma conexão serializa as
  transações. O job, cujo `ctx.db()` no SQLite não é transação, abre `state.db.begin()` para criar a conta.

O `UNIQUE` antigo, exato, fica. O UPGRADING dá a consulta que acha as duplicatas e o índice único em
`lower(email)` para quem já as limpou.

### 5. A config

```yaml
auth:
  password_login: true
  registration: true
  sso: true
  password_reset: true            # novo, false por padrão
  invites: true                   # novo, false por padrão: o app manda links de definir senha
  email_confirmation: required    # novo: off | optional | required, off por padrão
  email_change: true              # novo, false por padrão
  password_reset_for_sso: false   # novo: a conta só de SSO pode ganhar senha pelo "esqueci a senha"
  password_reset_ttl: 3600        # segundos: de 300 a 86400
  invite_ttl: 259200              # de 3600 a 604800
  email_confirmation_ttl: 86400   # de 3600 a 604800 (cadastro e confirmação)
  email_change_ttl: 86400         # de 600 a 86400
  links:                          # opcional: para onde os links dos e-mails apontam
    password_reset: /auth/password/reset/{token}
    email_confirmation: /auth/email/confirm/{token}
    email_change: /auth/email/change/{token}
    email_revert: /auth/email/revert/{token}
```

- **`password_reset`, `invites` e `email_change` valem só com `password_login`.** Ligados sem ele, ficam
  desligados, com um `warn` no boot.
- **Cada chave liga as rotas dela:**
  - `/auth/password/forgot` vem com `password_reset`;
  - a página de nova senha, `/auth/password/reset/{token}`, vem com `password_reset`, `invites` ou `email_change`,
    porque serve ao reset, ao convite e ao fim do desfazer;
  - `/auth/email/change*` e `/auth/email/revert/*` vêm com `email_change`;
  - as rotas da confirmação vêm com `email_confirmation` diferente de `off`.
- **O link de desfazer vale 7 dias**, um prazo fixo.
- **O mod-auth lê a seção uma vez, no `check`.**
  - Uma seção que não lê **para o boot**, com o caminho da chave. Hoje ela desliga as rotas e loga. Isso quebra
    compatibilidade, e está listado na Release.
  - Os prazos fora da faixa param o boot, com a faixa no texto.
  - O `AuthConfig` lido fica no estado (`services`), e os handlers deixam de desserializar a seção a cada pedido.
- **O core lê `auth.email_confirmation`** pelo `AppConfig::email_confirmation()`, porque o modo muda o
  `CurrentUser`. Um valor fora dos três para o boot. Como a seção inválida também para o boot, o core e o mod-auth
  nunca veem valores diferentes.
- **Um modo diferente de `off` sem o mod-auth registrado para o boot.**
- **Em produção, um recurso novo ligado sem `RWFW_SECRET_KEY` para o boot.** A chave do throttle e as dos limites
  pedem o HMAC.
- **`links`** troca o destino dos links para um app com outro front.
  - Cada valor é um caminho que começa com `/` (o `app.url` vai na frente) ou uma URL `https://` (ou `http://` fora
    de produção).
  - `{token}` aparece exatamente uma vez.
  - Um valor inválido para o boot.

### 6. O pedido, sempre pelo worker

Os pedidos que mandam e-mail fazem o mesmo trabalho com e sem conta. A requisição só faz três coisas:
1. valida;
2. conta os limites;
3. enfileira o job `auth.link_request`.

O worker decide o resto. Assim, nem o tempo nem a resposta dizem se o endereço tem conta.

O job:

```rust
#[job(name = "auth.link_request", queue = "mail", sensitive,
      unscoped = "the sign-in tables belong to no tenant",
      throttle = "60s", throttle_drop, attempts = 5, expire_after = "15m",
      when = crate::config::any_mail_on)]
```

- **A chave do throttle** é `keyed_hash(config, "auth.link_request", propósito | chave do e-mail)`. O handler a
  calcula, porque o `fn key(&self)` do job não vê a `secret_key`, e a guarda num campo `key` dos argumentos. O
  `fn key` do job devolve esse campo, como o macro exige com `throttle`. A chave fica em claro em `rwfw_jobs`, e
  por isso é um HMAC.
- **A fila é a `mail`**, a mesma dos e-mails do app, que todo worker com e-mail já serve. Uma enxurrada de pedidos
  falsos fica presa antes, nos limites por IP e por e-mail.
- **O core expõe `rwfw_core::auth::keyed_hash`**, com o mesmo derivador dos limites.
- **O pedido de suporte** (seção 15) usa a chave com o prefixo `support`, e o throttle do usuário não o descarta.

Os argumentos, um enum:

| Propósito | Argumentos | O que o worker faz |
|---|---|---|
| `PasswordReset` | `email` | 1. procura a conta; sem ela, termina. 2. conta com senha, ou sem senha e sem identidade de SSO: token `password_reset` e `auth.password_reset`. 3. conta só de SSO: `auth.sso_only` ("your account signs in with Google"), salvo com `password_reset_for_sso`, quando segue como a conta com senha |
| `Signup` | `email`, `name`, `password_hash` | 1. conta com essa chave: `auth.account_exists { reason: signup }` ao dono. 2. sem conta, em `required`: token `signup` com nome e hash, e `auth.email_confirmation`. 3. sem conta, em `optional`: cria a conta sem a marca (o primeiro usuário vira admin), token `email_confirmation` e `auth.email_confirmation` |
| `EmailConfirmation` | `email` | 1. conta sem a marca: token `email_confirmation` e o e-mail. 2. senão, termina. Um cadastro em `required` que perdeu o link cadastra de novo: o reenvio não copia os dados de um `signup`, que podem ser os de outra pessoa |
| `EmailChange` | `user_id`, `new_email` | 1. trava a conta. 2. o novo endereço livre: token `email_change` e `auth.email_change` ao novo. 3. em uso: `auth.account_exists { reason: email_change }` ao dono dele. 4. a conta com a marca: `auth.email_change_requested` ao endereço atual, nos dois casos |

- **O token nasce na transação do job**, junto do `send_in`, como pede o R22, e nunca entra nos argumentos. Ele vai
  nos dados do Mailable, que são `sensitive`.
- **O hash da senha do cadastro vai nos argumentos**, que também são `sensitive`, e sai deles quando o job termina.
  O Argon2 roda na requisição, nos dois casos.
- **No SQLite, o `ctx.db()` do job não é uma transação.** Os passos de um token fazem commit um a um, e uma nova
  tentativa depois de uma queda pode deixar um token a mais, que o limite de 3 vivos absorve. A criação de uma conta
  (`Signup` em `optional`) abre `state.db.begin()` (seção 4).
- **O `expire_after` de 15 min** mata o pedido velho em vez de mandar o link horas depois. O reset, a confirmação e
  a troca precisam de worker, e o AUTH diz isso.
- **Antes do `send_in` de um e-mail pedido por anônimo** (`password_reset`, `sso_only`, `email_confirmation`,
  `account_exists` e o link de `email_change`), o worker conta `auth.mail.to` pela chave do destinatário, só na
  primeira tentativa do job. O excesso some em silêncio, com um `info` (seção 12). Os avisos de segurança
  (`email_change_requested`, `password_changed`, `email_changed`), o pedido de suporte e os e-mails que saem dos
  handlers e da API `links` não contam.

### 7. A redefinição de senha

**O pedido.** `GET /auth/password/forgot` mostra o formulário com o e-mail. `POST /auth/password/forgot`:

1. valida o formato (`#[input(authorize = anyone)]`);
2. conta `auth.password.forgot.ip` e `auth.password.forgot.email` pela chave do e-mail digitado, com ou sem conta.
   Uma recusa responde 429 com o tempo de espera e não diz nada sobre a conta;
3. enfileira `auth.link_request { PasswordReset }`;
4. redireciona (303) de volta com "If an account uses this email, we sent a link to reset its password. The link
   works for {prazo}." O prazo sai de `password_reset_ttl`.

**O link.** `GET /auth/password/reset/{token}` confere o token sem gastá-lo, porque os leitores de link dos
clientes de e-mail fazem GET.

- Inválido, vencido ou já usado: a página "This link is invalid or has expired. If you just used it, sign in.",
  com o caminho para pedir outro.
- Válido: o formulário com a senha nova e a confirmação.
  - O e-mail da conta aparece num campo somente leitura, sem `name`, com `autocomplete="username"`, para o
    gerenciador de senhas guardar o par certo.
  - O título é "Set your password" para a conta sem senha (convite ou desfazer) e "Reset your password" para as
    outras.
  - Um `_back` oculto traz o próprio caminho. Com `Referrer-Policy: no-referrer`, o POST não leva `Referer`, e sem o
    `_back` um erro voltaria para `/` (`flash.rs:180-200`).

**A nova senha.** `POST /auth/password/reset/{token}`, com o token no caminho. Um campo `token` iria em claro para
o `old` do flash.

1. Conta `auth.password.reset.ip`.
2. Valida a senha (mínimo de 8, `password_confirmation` igual) **antes** de gastar o token. Um erro volta ao
   formulário pelo `_back`.
3. Calcula o hash da senha nova (`hash_password_async`), fora da transação.
4. Numa transação, com a conta travada:
   - gasta o token (`password_reset` ou `invite`) e confere a chave;
   - grava o hash e preenche `email_verified_at` se estava vazio, porque o link provou a caixa;
   - derruba todas as sessões e apaga os tokens da conta, a troca pendente inclusive. O `email_revert` fica,
     porque é do dono do endereço antigo (seção 4);
   - se a conta ganhou a marca agora, aplica a regra das identidades (seção 9);
   - grava `credentials_changed_at` e publica `auth.sessions_revoked` (seção 15);
   - manda `auth.password_changed` se a conta já tinha senha.
5. Depois do commit, zera `auth.login.email` e `auth.login.email_ip` dessa chave com o IP atual. Quem provou a
   caixa não continua travado.
6. Redireciona ao login com "Your password was changed. Sign in with the new one." (ou "Your password is set.").

Se o token não vale mais nesse ponto, a pessoa volta à página de link inválido, sem nada gravado.

**O link no login.** A página de login padrão mostra "Forgot your password?" quando `passwordReset` está no
contexto. Quem sobrescreve o login acrescenta o link (UPGRADING).

### 8. O convite

Para a conta que outra pessoa cria (o admin do lettrebox, o convite do clia-wks), com `auth.invites: true`:

```rust
let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com").await?;
mod_auth::links::send_invite(&state, &txn, user_id).await?;
```

- **`create_without_password`** cria a conta sem senha, sem identidade e sem a marca. Um e-mail que já tem conta
  pela chave devolve `AccountError::EmailTaken`.
- **`send_invite`** cria o token `invite` (`invite_ttl`) e manda `auth.invite`. Ele recusa:
  - a conta que já tem senha: `LinkError::HasPassword` (use o reset);
  - a conta com identidade de SSO;
  - o app com `invites` desligado: `LinkError::Off`.
- **A página é a do reset, com "Set your password".** Ao concluir, o e-mail fica confirmado e a pessoa vai ao
  login.
- **Também públicas:** `links::send_password_reset(&state, &conn, user_id)` e
  `links::send_email_confirmation(&state, &conn, user_id)`, para o app montar os próprios fluxos.

### 9. O SSO

As regras valem nos três modos e substituem o vínculo pelo e-mail de hoje (`oauth_repo.rs:95-118`). "O provedor
confirmou" quer dizer `email_verified` verdadeiro na resposta dele.

**A identidade já existe:** entra como hoje. A conta ganha a marca quando estas três coisas valem juntas:
- o provedor confirmou o e-mail;
- a chave do e-mail é a da conta;
- a conta não tem senha.

É o caminho das contas só de SSO anteriores à migration, que, em `required`, não ficam presas.

**Sem identidade, e com uma conta com a mesma chave:**

| A conta | O provedor confirmou | O que acontece |
|---|---|---|
| qualquer | não | recusa: "An account already uses this email. Sign in with your usual method." |
| com a marca | sim | liga, como hoje |
| sem senha (convite, ou só de outro provedor) | sim | liga e grava a marca |
| com senha e sem a marca, navegador logado nela | sim | liga e grava a marca: quem está ali tem a senha e o provedor |
| com senha e sem a marca, sem essa sessão | sim | recusa: "An account already uses this email. Sign in with its password, then use Google again.", com o link do login e `return_to` para o início do SSO. O reset também resolve, porque dá a marca. Com `password_login: false`: "An account already uses this email. Ask an administrator." |
| qualquer, navegador logado nela | não | liga, sem gravar a marca: quem está ali já entra na conta |

Com isso, o Classic-Federated Merge fecha também em `off`, e nenhuma senha é apagada.

**"Navegador logado nela" é a sessão da requisição do callback**, lida pelo `SignedIn` (em `required`, quem não tem
a marca é um `PendingUser`), nunca um dado guardado na partida. O `state` do OIDC passa a se amarrar ao navegador
por um cookie curto (`HttpOnly`, `SameSite=Lax`, `Path=/auth/sso`, 10 min), gravado na partida e conferido no
callback. Sem ele, o atacante logado na conta que pré-cadastrou começaria o SSO e mandaria a URL do provedor à
vítima, e o callback no navegador dela ligaria a identidade dela à conta dele. O cookie fecha também o login CSRF
pelo SSO de hoje.

**Sem identidade e sem conta:** cria a conta como hoje, com `email_verified_at` quando o provedor confirmou e o
domínio gravado na forma canônica. Com duas ou mais contas na chave, ou com a chave reservada por um
`email_revert`, recusa em vez de criar.

**Quando uma conta ganha a marca**, por qualquer caminho (link, SSO, troca, comando):
- as identidades dela cujo provedor não confirmou o e-mail caem, menos a do provedor da sessão que confirmou;
- se uma dessas identidades é o único jeito de entrar (a conta não tem senha nem outra identidade), ela fica, e o
  `email_verified` dela passa a verdadeiro, porque a caixa foi provada por outro caminho;
- as outras sessões caem, `credentials_changed_at` é gravado e o evento sai. A sessão de quem plantou uma identidade
  não sobrevive à identidade.

Um provedor que não confirma e-mail (`require_verified_email: false`) cria a conta sem a marca. Em `required`, a
pessoa confirma pelo link com a sessão aberta.

Sai também o `safe_return_to` do início do SSO, trocado pelo `flash::local_path` (seção 17).

### 10. A confirmação do e-mail

**A marca no usuário.** `rwfw_core::auth::CurrentUser` ganha `email_verified: bool` e passa a
`#[non_exhaustive]`. Quem o monta nos testes usa `CurrentUser::new(id, name, email)`, que nasce confirmado, com os
métodos `.roles(..)`, `.permissions(..)` e `.verified(false)`. As props compartilhadas ganham
`auth.user.email_verified`, em snake_case como as outras.

**Os três modos** de `auth.email_confirmation`:

- **`off`:** o login e o cadastro não mudam. A marca ainda é gravada por quem prova a caixa: reset, convite, SSO
  com e-mail confirmado (seção 9), troca de e-mail e o comando de suporte.
- **`optional`:**
  - o cadastro passa pelo worker e responde igual com e sem conta (seção 6). A conta nasce no job, sem a marca, e
    a pessoa recebe o link. A Precognition deixa de dizer que o e-mail está em uso, como no `required`;
  - o login entra normal;
  - o extrator `rwfw_core::auth::Verified` recusa quem não tem a marca: 303 para a pendência, ou 403
    `{"error": "email_not_confirmed"}`.

O extrator não vê o estado, então o `shared_props_middleware` põe o modo numa extension. Em `off`, as rotas da
confirmação não existem, e o `Verified` responde 403 sem redirecionar. O AUTH diz para não usar o `Verified` com
`off`.
- **`required`:**
  - o cadastro guarda o pedido, e a conta nasce no link (abaixo);
  - quem já tem conta e não tem a marca (contas antigas, SSO sem e-mail confirmado) entra, mas o core o trata como
    pendente.

**Como o `required` funciona.** O `shared_props_middleware`, e o endpoint reativo, que monta o próprio usuário,
fazem uma coisa só: quando o usuário não tem a marca, **não inserem `CurrentUser`**, e inserem
`PendingUser(CurrentUser)`. Tudo que lê `CurrentUser` passa a ver "ninguém", sem mudar nada:
- o extrator;
- as regras do `#[input]`, as do app inclusive;
- o `Authorize::user()`;
- o escopo e o `ScopedDb`;
- os limites `By::User`;
- o `mod_auth::middleware::require_auth`;
- o código do app.

Só os pontos que respondem à recusa olham o `PendingUser`, e trocam o login por um 303 para `/auth/email/pending`
(ou um 403 `email_not_confirmed` em JSON e na Precognition):
- `CurrentUser::from_request_parts`;
- `input::denied`;
- o `require_auth` e o `require_permission` do core e do mod-auth.

O `reached_the_handler` da Precognition aceita a pendência.

O extrator `rwfw_core::auth::SignedIn` aceita os dois tipos. As páginas de pendência, reenvio, confirmação e troca
de e-mail o usam, e o logout também. Um app que autentica por conta própria (token de dispositivo, chave de API,
com `find_user_by_id`) chama `rwfw_core::auth::admit(user, &state)`, que aplica a mesma regra.

**O cadastro em `required`.** `POST /auth/register`:
1. valida (o Precognition deixa de dizer que o e-mail está em uso);
2. conta `auth.register.ip` e `auth.register.email`;
3. calcula o hash da senha;
4. enfileira `auth.link_request { Signup }`;
5. responde 303 para `/auth/email/sent`, que diz "Check your email: we sent a link to ana@x.com to continue.", com o
   endereço digitado, que veio do flash.

Ninguém entra, e o `Set-Cookie` não muda. Quem errou o endereço cadastra de novo. A conta só existe depois do link.
Assim, quem cadastra o e-mail de outra pessoa não consegue entrar para descobrir se a conta existia, não ocupa a
conta e não vira o primeiro admin.

**O link de confirmação.** `GET /auth/email/confirm/{token}` não gasta nada. Todas as páginas de token levam o
`_back`.

- **Token `signup`:** pede a senha escolhida no cadastro e mostra o botão "Create my account". Logado como outra
  pessoa: "You are signed in as x@y. Sign out to create another account."
- **Token `email_confirmation`:**
  - logado como o dono: o botão "Confirm my email";
  - sem sessão, conta com senha: a senha e "Confirm and sign in". Quem tem só a caixa não confirma uma conta cuja
    senha outra pessoa escolheu, e o leitor de link não confirma nada;
  - sem sessão, conta sem senha: "Sign in, then open the link again", sem `return_to`;
  - logado como outra pessoa: "You are signed in as x@y. Sign out to confirm the other account." Uma sessão de outra
    conta nunca confirma esta;
  - a conta já confirmada: "Your email is already confirmed.", com o caminho para entrar.
- **Inválido ou vencido:** a página de link inválido, com o reenvio.

`POST /auth/email/confirm/{token}`:
- conta `auth.email.confirm.ip`;
- quando pede a senha, conta os limites do login pela chave do token (`auth.login.email_ip` e `auth.login.email`,
  `Closed`) e confere a senha antes de gastar;
- **`signup`:** numa transação, com a trava da chave:
  - se uma conta passou a ter essa chave, gasta o token e mostra "This email already has an account. Sign in.";
  - senão, gasta o token, apaga os outros `signup` da chave, cria a conta com a marca (o primeiro usuário vira
    admin), cria a sessão e redireciona à home com "Your account is ready.";
- **`email_confirmation`:** numa transação, com a conta travada:
  - gasta o token, confere a chave e grava `email_verified_at`;
  - apaga os outros `email_confirmation` da conta e aplica a regra das identidades e das sessões (seção 9); sem
    sessão, cria uma;
  - redireciona à home com "Your email is confirmed." Voltar ao `return_to` de quem foi mandado à pendência fica
    para depois.

**A pendência e o reenvio.** `GET /auth/email/pending` (`SignedIn`) mostra "Confirm your email". Com um token
`email_confirmation` vivo, diz "we sent a link to a***@x.com". Sem ele, mostra o botão "Send me a link". O GET nunca
manda nada, porque o prefetch do Turbo dispararia e-mails. A página leva
`<meta name="turbo-visit-control" content="reload">`, porque um frame que recebe o 303 mostraria "Content missing".
Ela também traz o logout. A troca de e-mail não aparece: ela pede a marca (seção 11).

`POST /auth/email/resend`:
- logado, o e-mail vem da sessão, e nunca de um campo; sem sessão (na página `/auth/email/sent`), vem de um campo;
- conta `auth.email.resend.ip` e `auth.email.resend.email`, com ou sem conta;
- enfileira `auth.link_request { EmailConfirmation }`;
- responde 303 com "If this email needs confirming, we sent a new link."

### 11. A troca de e-mail e o desfazer

Com `auth.email_change: true`. **A troca pede a conta com a marca.** Uma conta não provada mandaria links a
qualquer endereço, e contas são de graça. Quem errou o endereço no cadastro cadastra de novo: em `required`, a conta
só nasce no link; em `optional`, a conta errada fica sem a marca.

- **`GET /auth/email/change`** (`SignedIn`) mostra o e-mail novo e a senha atual.
  - A conta sem a marca recebe "Confirm your email first", com o caminho da pendência.
  - A conta com identidade de SSO e sem senha recebe "Your account signs in with SSO; its email comes from the
    provider", e nenhum formulário.
  - A conta sem senha e sem identidade (um convite pendente) recebe "Set your password first".
- **`POST /auth/email/change`:**
  - conta `auth.email.change.user` (`Closed`, porque confere a senha);
  - confere a marca, a senha atual e recusa um endereço com a mesma chave do atual;
  - enfileira `auth.link_request { EmailChange }`;
  - responde sempre "We sent a link to the new address. The change happens when you open it."

  O worker manda um e-mail ao endereço novo nos dois casos (seção 6), então o tempo e a caixa de quem pediu não
  dizem se ele está em uso.
- **`GET /auth/email/change/{token}`** pede a sessão do dono do token.
  - Sem sessão: "Sign in, then open the link again", sem `return_to`. O token iria em claro para o `old` do flash e
    para o `Referer` da página de login.
  - Com a sessão de outra pessoa: o aviso para sair.
  - Com a sessão do dono: o botão "Use n***@x.com".
- **`POST /auth/email/change/{token}`**, numa transação, com a conta travada e a trava da chave nova:
  1. gasta o token (o `user_id` precisa ser o da sessão) e confere que o e-mail atual ainda é o do token;
  2. confere que o novo continua livre e não reservado. Se não estiver, mostra "This email is already in use": aqui
     a pessoa já provou o endereço novo;
  3. troca o e-mail (com o domínio na forma canônica), grava `email_verified_at` e apaga os tokens da conta, menos
     um `email_revert` vivo;
  4. aplica a regra das identidades e das sessões (seção 9): as outras sessões caem, e o evento sai;
  5. se não há `email_revert` vivo, cria um (7 dias, com `old_email` e `new_email`), amarrado à conta e ao endereço
     antigo, e manda `auth.email_changed` ao endereço antigo com o link de desfazer. Com um vivo, manda só o aviso,
     sem link novo: o desfazer que vale é o do primeiro endereço;
  6. redireciona à home com "Your email is now n@x.com."
- **O desfazer pertence ao endereço antigo.** Ele nasce só de uma conta que tinha a marca, então o endereço antigo
  foi provado. Nenhuma limpeza de tokens o tira (seção 4), e enquanto ele vive a chave antiga fica reservada. Quem
  trocou o e-mail não o mata com uma segunda troca, com um reset pelo endereço novo nem ocupando o endereço antigo.
- **`GET /auth/email/revert/{token}`**, sem sessão, mostra "Undo the change of your account's email to n***@x.com?
  This signs out every device and asks for a new password.", com um botão.
- **`POST /auth/email/revert/{token}`:**
  1. conta `auth.email.revert.ip`;
  2. numa transação, com a conta travada e a trava da chave antiga, gasta o token. O e-mail atual da conta não
     importa: o desfazer devolve o endereço antigo depois de qualquer número de trocas;
  3. devolve o e-mail antigo e grava a marca;
  4. **apaga a senha, todas as sessões, todos os tokens e todas as identidades de SSO**. Quem trocou o e-mail pode
     ter ligado o próprio provedor;
  5. grava `credentials_changed_at` e publica o evento;
  6. cria um token `password_reset` e redireciona à página dele, "Set your password". A página existe sempre que
     `email_change` está ligado (seção 5).
- **A redefinição de senha cancela a troca pendente** (seção 7), mas não o desfazer.
- **Um "Cancel this change" no aviso ao endereço atual fica de fora.** Quem pede a troca prova o endereço novo em
  segundos, e o desfazer cobre o depois.

### 12. Os limites

Ficam declarados no `limits.rs` do mod-auth, sempre. Um limite declarado não pede nada do app. Todos são
`.sensitive()`.

| Nome | Padrão | `on_error` | O que conta |
|---|---|---|---|
| `auth.password.forgot.ip` | 10 por 15 min | Open | todo pedido de reset, por IP |
| `auth.password.forgot.email` | 5 por hora | Open | todo pedido de reset, pela chave do e-mail digitado |
| `auth.password.reset.ip` | 20 por 15 min | Open | todo POST de nova senha |
| `auth.register.email` | 5 por hora | Open | todo cadastro com a confirmação ligada, pela chave |
| `auth.email.confirm.ip` | 30 por minuto | Open | todo POST de confirmação |
| `auth.email.resend.ip` | 10 por 15 min | Open | todo reenvio, por IP |
| `auth.email.resend.email` | 3 por hora | Open | todo reenvio, pela chave |
| `auth.email.change.user` | 5 por hora | Closed | todo pedido de troca, pelo usuário |
| `auth.email.revert.ip` | 10 por 15 min | Open | todo POST de desfazer |
| `auth.mail.to` | 5 por hora | Open | todo e-mail pedido por anônimo, pela chave do destinatário, no worker (seção 6) |

- As chaves de e-mail contam com ou sem conta. Uma recusa diz só que aquele endereço foi pedido demais.
- **`auth.mail.to`** segura a inundação de uma caixa pela soma das rotas: cadastro, "esqueci", reenvio e troca. O
  excesso é descartado em silêncio, com um `info`. Os avisos de segurança e o pedido de suporte não contam, então
  quem gasta os slots de uma caixa não cala o aviso nem o admin.
- O throttle de 60 s do `auth.link_request` segura os cliques repetidos.
- `Attempts` ganha as mensagens dos limites novos: "Too many reset requests. Try again in 12 minutes.", e assim por
  diante.

### 13. Os e-mails

Nove Mailables no `mail.rs` do mod-auth, todos `unscoped = "the sign-in tables belong to no tenant"` e
`sensitive`:

| Nome | Para | Dados | `when` |
|---|---|---|---|
| `auth.password_reset` | a conta | link, `expires_at` | `password_reset` |
| `auth.sso_only` | a conta | os provedores | `password_reset` |
| `auth.password_changed` | a conta | quando | `password_reset` |
| `auth.invite` | a conta | nome, app, link, `expires_at` | `invites` |
| `auth.email_confirmation` | a conta, ou o endereço do cadastro | link, `expires_at` | confirmação ligada |
| `auth.account_exists` | o dono do endereço | o motivo, os links de login e de reset | confirmação ligada ou `email_change` |
| `auth.email_change` | o endereço novo | link, `expires_at` | `email_change` |
| `auth.email_change_requested` | o endereço atual | o novo, mascarado | `email_change` |
| `auth.email_changed` | o endereço antigo | o novo mascarado, o link de desfazer | `email_change` |

- **Os que levam link** têm o `expire` do envio em metade do prazo do token. O texto calcula o tempo que resta na
  hora de montar o e-mail, a partir de `expires_at`: o `context` roda a cada tentativa, e a frase "works for 60
  minutes" de um e-mail que saiu atrasado não mente. O `failed` apaga o token que não chegou. O
  `auth.email_changed` leva o link de desfazer e segue a mesma regra (metade dos 7 dias). Os outros avisos usam o
  `expire` padrão.
- **Nenhum texto digitado por terceiros vai a um endereço não provado.** O `auth.email_confirmation`, o
  `auth.email_change` e o `auth.account_exists` não levam nome. Um nome de cadastro com uma URL faria do app um
  relé de phishing com o DKIM dele. O `auth.invite` leva o nome que o app gravou.
- **O `auth.account_exists` muda conforme a conta.** Para uma conta só de SSO, diz "sign in with Google", e não
  "reset your password". Com o reset desligado, o `auth.email_change_requested` aconselha "sign in and change it
  back" em vez do reset.
- **Os templates** são `auth/mail/<nome>.html.j2` e `.txt.j2`, em inglês, sobre o layout do rwfw, embutidos no
  mod-auth. O app troca o texto ou o idioma sobrescrevendo o arquivo.
- **Os links são absolutos**, do `app.url` ou do `auth.links`, nunca do `Host` do pedido. O envenenamento do link
  pelo cabeçalho fica de fora por construção.
- **O endereço mascarado** mostra a primeira letra e o domínio (`n***@x.com`).
- **O `preview()` de cada um** usa dados de exemplo, para o `/__rwfw/mail`.

### 14. As páginas de token e o JSON

**Os cabeçalhos.** Todas as páginas de token, e as respostas em JSON delas, levam `Referrer-Policy: no-referrer`
e o `view::sensitive`, que dá `Cache-Control: no-store` e tira o snapshot do Turbo. Os formulários vão com
`data-turbo="false"`. O AUTH recomenda tirar `/auth/password/reset/*`, `/auth/email/confirm/*`, `/auth/email/change/*`
e `/auth/email/revert/*`
dos logs do proxy.

**O JSON.** As mesmas rotas aceitam `Content-Type: application/json` e respondem JSON, sem redirecionar. O core
expõe `rwfw_core::view::wants_json(path, &HeaderMap)`, que hoje é o `flash::wants_json`, `pub(crate)`.

| Rota | Sucesso | Erros |
|---|---|---|
| `POST /auth/password/forgot` | 202 `{"status": "accepted"}` | 422, 429 |
| `GET /auth/password/reset/{token}` (`Accept: application/json`) | 200 `{"purpose", "email", "expires_at"}` | 404 `{"error": "invalid_token", "hint": "sign_in_if_used"}` |
| `POST /auth/password/reset/{token}` | 200 `{"status": "password_changed"}` | 422 (senha), 404 (token), 429 |
| `POST /auth/register` (confirmação ligada) | 202 `{"status": "check_email"}` | 422, 429 |
| `GET /auth/email/confirm/{token}` | 200 `{"purpose", "needs_password", "needs_sign_in"}` | 403 (outra sessão), 404 |
| `GET /auth/email/pending` | 200 `{"email", "link_sent"}` | 401 (sem sessão) |
| `POST /auth/email/confirm/{token}` | 200 `{"status": "confirmed"}`, ou `"created"`, com o cookie da sessão quando entrou | 401 (senha, ou conta sem senha e sem sessão), 403 (outra sessão), 404, 409 (o cadastro achou conta), 429, 503 (limite `Closed` sem banco) |
| `POST /auth/email/resend` | 202 `{"status": "accepted"}` | 422 (sem e-mail e sem sessão), 429 |
| `POST /auth/email/change` | 202 `{"status": "accepted"}` | 401 (senha), 403 (conta sem senha ou sem a marca), 422, 429, 503 |
| `GET /auth/email/change/{token}` | 200 `{"new_email"}` (mascarado) | 401 (sem sessão), 403 (outra sessão), 404 |
| `POST /auth/email/change/{token}` | 200 `{"status": "changed", "email"}` | 401 (sem sessão), 403 (outra sessão), 404, 409 (em uso) |
| `GET /auth/email/revert/{token}` | 200 `{"new_email"}` (mascarado) | 404 |
| `POST /auth/email/revert/{token}` | 200 `{"status": "reverted", "set_password": "<url>"}` | 404, 429 |
| qualquer rota protegida, em `required` | — | 403 `{"error": "email_not_confirmed"}` |

O JSON segue a isenção de CSRF que já existe. Ela é segura porque o rwfw não tem camada de CORS: o preflight de
outra origem falha sempre. Por isso as rotas servem a **uma SPA na mesma origem ou a um app nativo**. Um front em
outra origem não as chama do navegador, e o cookie `SameSite=Lax` não iria num `fetch` entre sites. O AUTH diz isso
e avisa que ligar CORS com credenciais um dia torna a isenção insegura. O app nativo aponta os links dos e-mails
para as próprias telas com `auth.links`.

### 15. As sessões, o evento e os comandos de suporte

- **`rwfw_core::auth::revoke_sessions(db: &impl ConnectionTrait, user_id, keep: Option<&str>) ->
  anyhow::Result<u64>`** apaga as sessões do usuário, menos a do token `keep`. Ela cobre só `auth_sessions`.
- **A revogação das credenciais do app.** O bus entrega no máximo uma vez, e no SQLite fica no processo, então a
  verdade fica no banco:
  - todo fluxo que derruba sessões por segurança grava `auth_users.credentials_changed_at` na mesma transação: o
    reset, a confirmação pelo link, a troca, o desfazer, a marca ganha pelo SSO e os comandos de suporte;
  - `rwfw_core::auth::credentials_changed_at(db, user_id)` a lê. O app compara com a data de emissão dos tokens de
    dispositivo e das chaves de API dele e recusa os anteriores. O AUTH mostra como;
  - como dica, para fechar conexões abertas, o fluxo publica no bus `Message::new("auth.sessions_revoked",
    user_id)` com `publish_in`, na mesma transação. Os comandos, que não têm bus, só gravam a coluna.
- **As funções de sessão e de usuário do core passam a `db: &impl ConnectionTrait`:**
  - `create_session`;
  - `delete_session`;
  - `find_user_by_id`;
  - `ensure_admin_user`;
  - `assign_role`;
  - `user_count`.

  Quem passa `&DatabaseConnection` continua compilando, e os fluxos rodam numa transação.
- **`rwfw auth create-admin`:**
  - procura a conta pela chave (o `ensure_admin_user` passa a usar `email_key`) e recusa quando há duas;
  - cria o admin com a marca e o domínio na forma canônica;
  - a conta que já existe e é promovida ganha a marca só com `--update-password`, que troca a senha. Sem ele, uma
    conta pré-cadastrada com a senha de outra pessoa viraria admin confirmado;
  - `--update-password` derruba as sessões e grava `credentials_changed_at`. A revogação fica no comando, não no
    `ensure_admin_user`, para o `seed_user` dos e2e não derrubar sessões;
  - o comando continua no binário do CLI, e o UPGRADING pede o CLI da mesma versão do app.
- **`rwfw auth send-reset <e-mail>`** (`__rwfw auth:send-reset`):
  - procura a conta pela chave;
  - recusa o e-mail sem conta, a conta só de SSO (salvo `password_reset_for_sso`) e o app com `password_reset`
    desligado;
  - enfileira o pedido com a chave de suporte;
  - imprime "Queued a reset link for a***@x.com (job <id>); the worker sends it."

  O admin nunca escolhe nem vê a senha.
- **`rwfw auth confirm-email <e-mail>`** (`__rwfw auth:confirm-email`) grava a marca e aplica a regra das
  identidades e das sessões (seção 9): a identidade que é o único jeito de entrar fica e passa a confirmada, as
  sessões caem e `credentials_changed_at` é gravado. É a saída de suporte para quem está preso na pendência sem
  receber e-mail.

### 16. Os apps que atualizam

- **A migration não preenche `email_verified_at`.**
- **O boot avisa quando a confirmação está ligada.** No processo que roda o worker, uma vez por boot, ele conta as
  contas com senha, sem a marca e sem um `email_confirmation` vivo, com `LIMIT 10001`: "12 accounts with a password
  have no confirmed email: see UPGRADING". Ou "more than 10000". Conta à parte as contas sem senha e sem a marca
  que entram só por um provedor que não confirma e-mail: "3 accounts sign in only through a provider that does not
  confirm email".
- **O UPGRADING dá o SQL de cada caso:**
  - marcar as contas antigas como confirmadas (`email_verified_at = created_at`);
  - marcar as de SSO cujo provedor confirmou;
  - copiar de uma tabela do app (o lettrebox tem `email_verifications.verified_at`);
  - ou deixar vazio, e cada pessoa confirma pela pendência.

  O caso "ficou em `off` e depois ligou" é o mesmo, porque o cadastro em `off` não grava a marca.
- **O UPGRADING também diz:**
  - que o link "Forgot your password?" precisa entrar no login sobrescrito, e que a cópia de `auth/login.html.j2`
    e `auth/register.html.j2` pode sair, para usar a do módulo;
  - que, com SSO, o primeiro login por Google de uma conta antiga com senha e sem a marca pede uma vez "sign in
    with its password" (seção 9);
  - que o lettrebox troca as contas manuais, que têm um hash aleatório, por `create_without_password`, e dá o SQL
    que zera o hash das que nunca foram usadas;
  - que o api-broker, e quem mais tiver cópia do mod-auth, acrescenta as duas colunas novas;
  - que quem monta o usuário por conta própria (`find_user_by_id`, token de dispositivo, chave de API) chama
    `rwfw_core::auth::admit` e compara com `credentials_changed_at`;
  - que os apps só de SSO marcam as contas antigas pelo SQL, porque nelas a recusa do SSO não tem a senha como
    saída;
  - que, ao desligar um recurso, os e-mails dele na fila morrem (seção 1).

### 17. O `return_to`

Os três `safe_return_to` do mod-auth (login, cadastro e início do SSO) passam a usar `rwfw_core::flash::local_path`.
Os testes cobrem `/\evil.com`, `/%09/evil.com`, `//evil.com` e `https://evil.com`. O R22a traz o fluxo "entre para
continuar" a partir de um e-mail, e com isso um redirecionamento aberto vira isca de phishing.

### 18. O SQLite

- **O pool tem uma conexão.** `mail::boot::check_table` passa a marcar `table_seen` quando acha a tabela, e o
  `send_in` dentro de uma transação deixa de esperar a conexão que a própria transação prende.
- **A regra de todos os handlers do R22a:** os limites, o Argon2 e as leituras de `state.*` vêm antes de abrir a
  transação.
- **Um teste de cada fluxo roda no SQLite**, com o primeiro envio do processo.
- **O SQLite serve a um processo só.** Web e worker em processos separados no mesmo arquivo continuam fora, como
  hoje.

### 19. O `rwfw new app`, o dogfood e o desktop

- **O app novo** sai com `password_reset: true`, `invites: true`, `email_confirmation: required` e
  `email_change: true` no `development.yaml` e no `production.yaml`.
  - Com isso ele tem Mailables, e o boot de produção pede o transporte, o `app.url` e o `RWFW_SECRET_KEY`. O
    `production.yaml` e o README gerados citam os três.
  - A mensagem do boot diz quais recursos pedem o e-mail: "mail has no transport: auth.password_reset and
    auth.email_confirmation send mail; set mail.transports or turn them off". Para isso, o `mail::boot::setup`
    passa a receber os nomes.
  - As frases do README gerado sobre o cadastro mudam.
- **O desktop.** O `main.rs` gerado pelo `--tauri`, com qualquer banco, aplica `config.with_override(..)` com
  `auth.password_reset: false`, `auth.invites: false`, `auth.email_confirmation: off` e
  `auth.email_change: false` antes de montar o app. O desktop lê os mesmos `config/*.yaml` do servidor, e o
  `attach_app` recusaria os Mailables ligados. O smoke gera `--tauri` com Postgres.
- **O dogfood liga os quatro recursos** no `development.yaml` e no `production.yaml`.
  - O `config/test.yaml`, lido por todos os testes do workspace, fica com os padrões.
  - Os testes de fluxo ligam o que querem por `TestApp::builder().config(..)`.
  - Os testes que mudam: os de `/auth/register` em `tests/auth.rs`, que esperam "Email already taken", e o e2e do
    cadastro, apenas onde ligarem a confirmação.

### 20. Os testes do app

- **O `UserFactory`** cria a conta confirmada por padrão. `.unverified()` fica no builder e grava a coluna no
  INSERT. O `ensure_admin_user` também cria confirmada, e por ele passam o `rwfw auth create-admin` e o
  `seed_user` dos e2e.
- **O link sai do e-mail que o worker mandou.** O pedido enfileira `auth.link_request`, e só quando ele roda o
  Mailable entra na fila:

  ```rust
  app.jobs().run_due().await;                                 // roda o auth.link_request
  app.mail().assert_queued::<PasswordReset>(|_| true).await;  // antes do envio, enquanto os dados existem
  app.jobs().run_due().await;                                 // manda o e-mail
  let link = app.mail().last_to("ana@x.com").link_containing("/auth/password/reset/").unwrap();
  ```
- **Os limites e o relógio do teste** valem como no R21 (`from_ip`, `travel`, `assert_limited`).
- **`TestRequest::from(..)` põe o `Referer` à mão.** Os testes das páginas de token rodam sem ele, como o
  navegador com `no-referrer`.

### 21. O guia e o resto da documentação

- **AUTH.md**, com as seções novas:
  - reset, convite, confirmação e os três modos, troca e desfazer;
  - o JSON, `auth.links` e o CORS;
  - o SSO e o pré-sequestro;
  - os limites, os e-mails e como trocar o texto;
  - o evento, os comandos e o worker obrigatório;
  - a enumeração que sobra (seção "O que fica aberto").
- **MODULES.md:** os ganchos `check`, `boot`, `commands` e `templates`, o `embed_templates!`, o `build.rs`, a ordem
  das camadas e o layout de que as páginas precisam.
- **MAIL.md e JOBS.md:** a chave `when`, os erros `Off` e o `Delivery::expire_after`.
- **TESTING.md:** o `UserFactory::unverified()`, o `CurrentUser::new` e a receita do reset.
- **DISTRIBUTION.md:** o mod-auth não depende mais da cópia dos templates.
- **CHANGELOG, UPGRADING, ROADMAP**, a skill `rwfw-mail` e a de módulos.

## O que fica aberto

- **No `optional`, a conta nasce no cadastro, pelo worker.** Quem cadastra o e-mail de outra pessoa com uma senha
  própria descobre, ao entrar, se a conta existia. Isso custa a ele um e-mail na caixa da vítima e um slot de dois
  limites. O primeiro usuário vira admin com um endereço não provado. O AUTH diz isso, e quem precisa fechar usa
  `required`.
- **Um provedor que não confirma e-mail** (`require_verified_email: false`) cria contas sem prova em qualquer modo, e
  a recusa "An account already uses this email" diz que a conta existe. O AUTH recomenda `require_verified_email:
  true` com a confirmação ligada.
- **O `email_verified` do provedor é confiado como vem.** Um provedor que o declara sem provar a caixa (o caso nOAuth
  do Entra) liga contas que não deveria. O SSO.md diz quais provedores merecem a confiança; uma chave por provedor
  fica para depois.
- **Três prazos passam das 24 h do NIST SP 800-63B-4** para códigos de recuperação por e-mail: o teto de 7 dias da
  confirmação (o padrão é 24 h), o `signup`, que guarda o hash da senha pelo mesmo prazo, e o desfazer de 7 dias.
  A confirmação prova um endereço e não recupera conta; o desfazer é a volta de quem perdeu a conta, e precisa de
  tempo para a pessoa notar o aviso.
- **A troca de e-mail conta como sinal para quem tem conta.** O endereço novo recebe sempre um e-mail, mas o dono do
  endereço vê de qual tipo.
- **O `rwfw auth create-admin` continua no binário do CLI**, com o core da versão dele.
- **Sem um teto global de e-mails do mod-auth.** O `auth.mail.to` e os limites por IP seguram a inundação de uma
  caixa. Um teto global derrubaria os resets legítimos numa enxurrada. Quem precisar põe um CAPTCHA, e o AUTH
  mostra onde.

## Mensagens

| Situação | Texto |
|---|---|
| pedido de reset | If an account uses this email, we sent a link to reset its password. The link works for 60 minutes. |
| link inválido | This link is invalid or has expired. If you just used it, sign in. |
| senha trocada | Your password was changed. Sign in with the new one. |
| senha definida | Your password is set. Sign in with it. |
| cadastro com confirmação | Check your email: we sent a link to ana@x.com to continue. |
| conta criada pelo link | Your account is ready. |
| cadastro que achou conta no link | This email already has an account. Sign in. |
| pendência com link | Confirm your email: we sent a link to a***@x.com. |
| reenvio | If this email needs confirming, we sent a new link. |
| confirmado | Your email is confirmed. |
| outra sessão | You are signed in as x@y. Sign out to confirm the other account. |
| conta sem senha no link | Sign in, then open the link again. |
| troca pedida | We sent a link to the new address. The change happens when you open it. |
| troca feita | Your email is now n@x.com. |
| desfazer | Undo the change of your account's email to n***@x.com? This signs out every device and asks for a new password. |
| conta só de SSO na troca | Your account signs in with SSO; its email comes from the provider. |
| troca sem a marca | Confirm your email first. |
| SSO em app sem senha local | An account already uses this email. Ask an administrator. |
| SSO sobre conta com senha não confirmada | An account already uses this email. Sign in with its password, then use Google again. |
| SSO sem e-mail confirmado sobre conta existente | An account already uses this email. Sign in with your usual method. |
| limite | Too many reset requests. Try again in 12 minutes. |
| boot sem transporte | mail has no transport: auth.password_reset and auth.email_confirmation send mail; set mail.transports or turn them off |
| boot sem a coluna | the column auth_users.email_verified_at is missing: run migrate (mod-auth 202612180001) |
| boot com contas antigas | 12 accounts with a password have no confirmed email: see UPGRADING |

## Onde o código mora

- **rwfw-core:**
  - `mail/job.rs`, `mail/mod.rs`, `jobs/registry.rs` e `jobs/mod.rs`: o `when`, o filtro e os erros `Off`;
  - `jobs/maintenance.rs`: o tipo desligado morre na hora;
  - `mail/send.rs`: `Delivery::expire_after`;
  - `mail/boot.rs`: o `table_seen` e os nomes no setup;
  - `module.rs` e `app.rs`: os quatro ganchos, a camada de templates, a checagem da coluna e do modo;
  - `command.rs`: o despacho dos comandos dos módulos;
  - `view/renderer.rs`: `Layers` e a camada dos módulos;
  - `view/shared.rs` e `reactive/endpoint.rs`: o `PendingUser`;
  - `input.rs` e `precognition.rs`: as recusas;
  - `auth.rs`:
    - `CurrentUser`, `PendingUser`, `SignedIn`, `Verified` e `admit`;
    - `revoke_sessions`, `credentials_changed_at`, `random_token`, `token_hash`, `keyed_hash` e `email_key`;
    - as assinaturas em `ConnectionTrait`;
    - a coluna nova;
  - `config.rs`: `email_confirmation()`;
  - `view/mod.rs`: `wants_json` público;
  - `testing/user.rs`: o `.unverified()`.
- **rwfw-macros:** a chave `when` em `mailable.rs` e `job.rs`; o `embed_templates!`.
- **mod-auth:**
  - `config.rs`, com o `check`, o estado e as funções `when`;
  - `limits.rs` e `mail.rs` (os nove Mailables);
  - `jobs.rs` (`auth.link_request`) e `tokens.rs` (criar, conferir, gastar, limpar, travar);
  - `links.rs` e `accounts.rs` (a API pública) e `commands.rs`;
  - as rotas em `routes/password/` e `routes/email/`, mais o `register.rs`;
  - `repositories/oauth_repo.rs` e o cookie do `state` em `routes/sso/` (seção 9), `middleware.rs` e os três
    `safe_return_to`;
  - as duas migrations, o `build.rs` e `web/templates/{password,email,mail}/`.
- **rwfw-cli:**
  - `new_app`: a config nova, sem a cópia dos templates, e o override do desktop;
  - `new_module`: o `fn templates()` e o `build.rs`;
  - `rwfw auth send-reset` e `confirm-email`, e o `create-admin` com a marca.
- **rwfw-tauri:** o `attach_app` e o `attach` olham os tipos ligados.
- **rwfw-app (dogfood):** o `build.rs` sem `auth`, a config e os testes.

## O que a implementação mudou

- **A migration do índice** (`202612180002`) tem só o `CREATE INDEX CONCURRENTLY`: o Postgres não roda um
  `DROP` e um `CREATE INDEX CONCURRENTLY` no mesmo corpo. O comentário dela diz como sair de um índice
  `INVALID`.
- **O `auth.password_changed`** liga com `password_page_on` (reset, convite ou troca), e não só com
  `password_reset`: a página de nova senha também serve ao convite e ao fim do desfazer.
- **O gancho que guarda os serviços do módulo chama `provide`**, porque `services` já era outra coisa no
  `Module`. Os comandos o leem por `CommandContext::get`.
- **"O único jeito de entrar"** (seção 9) é lido assim: a identidade que é a única entrada da conta fica, e o
  `email_verified` dela passa a verdadeiro.
- **O extrator `Session` e o 401 em JSON** das páginas moram no próprio mod-auth (`pages.rs`), e não no core.
  O core expõe `pending_refusal` e o `TestApp::state()`.
- **`OauthRepository::resolve_or_create_user` saiu**, em vez de mudar de comportamento: o callback chama
  `mod_auth::sso::resolve`, numa transação com a trava da chave. Está no UPGRADING.
- **O cookie `rwfw_sso_state` guarda o próprio `state`**, comparado em tempo constante; o caminho é
  `/auth/sso`, uma constante, porque o `route!` só aceita rotas que existem.
- **O JSON:** `GET /auth/email/change` dá `{"email", "offer"}` (`form`, `confirm_first`, `sso` ou
  `password_first`); `GET /auth/email/pending` e `GET /auth/email/confirm/{token}` levam também `confirmed`; o
  `POST /auth/email/revert/{token}` responde 409 `email_taken` quando outra conta tem o endereço antigo; a senha
  errada em JSON é 401 `invalid_password`.
- **Os comandos de módulo** rodam como `__rwfw <módulo>:<comando>` no binário do app. O CLI dá nome só aos dois do
  mod-auth (`rwfw auth send-reset` e `confirm-email`); um `rwfw <módulo>:<comando>` genérico ficou de fora.
- **Os componentes de um módulo** (`<x-..>`) continuam lidos do disco: o embed leva só os templates, porque o
  disco também não carrega componentes de módulo com namespace.
- **O `Dockerfile` gerado** não mudou; só o README do app novo diz como sobrescrever um template do mod-auth.
- **O desktop do `rwfw new app --tauri`** ganhou o `src-tauri/icons/icon.png`. Sem ele o `generate_context!` não
  compila, e nenhum smoke compilava o desktop antes deste.
- **O IdP dos testes** foi para `crates/rwfw-app/tests/idp`, com as claims (`subject`, `email`, `verified`)
  escolhidas por teste.

## Alternativas descartadas

- **Uma feature Cargo no mod-auth para os e-mails:** a feature vale para o binário inteiro, e o desktop do mesmo app
  herdaria os Mailables.
- **O app fornecer o envio (um `AuthMailer`):** cada app reescreveria os mesmos e-mails.
- **O CLI copiar as páginas e os e-mails para o app:** os apps existentes copiariam à mão, e um template esquecido
  pararia o boot.
- **Um token sem estado (HMAC com a impressão da senha, como Rails e Django):** um token não se revoga sozinho, e não
  há como limitar quantos ficam vivos. A tabela dá uma regra só para os seis propósitos e serve ao R34.
- **Um código numérico em vez de link:** pede limite de tentativas e prazo curto, e pode ser repassado por telefone
  a um golpista. Fica para o R34.
- **Trocar o token da URL por um cookie com um redirecionamento (Django):** a página do token já leva `no-referrer`,
  `no-store` e nenhum recurso de terceiros, e o token morre no uso e no prazo.
- **Mandar e-mail a um endereço sem conta** ("esse endereço não tem conta"): o app mandaria e-mail a qualquer
  endereço digitado.
- **Entrar logado depois do reset:** escolha 4.
- **Tomar posse da conta não confirmada pelo SSO** (a escolha 6 original): apagava a senha do dono legítimo que só
  não confirmou. Com um provedor cujo `email_verified` não prova a caixa, virava tomada de conta. Escolha 9.
- **Criar a conta no cadastro em `required`:** deixava descobrir se a conta existia, ocupar a conta e criar o
  primeiro admin sem confirmação. Escolha 10.
- **Uma migration que marca todas as contas como confirmadas:** escolha 8. Uma conta pré-sequestrada passaria como
  confirmada.
- **Limpar os tokens por um schedule:** obrigaria worker a todo app com o mod-auth.
- **Um token vivo por vez:** qualquer pessoa invalidaria o link de outra, e um e-mail atrasado chegaria morto.
- **Fazer o `required` checagem por checagem:** cada leitor de `CurrentUser` esquecido seria uma brecha. O
  `PendingUser` fecha todos de uma vez.
- **Uma coluna `email_canonical` com índice único:** pede preencher as linhas antigas em Rust (o IDNA não existe no
  SQL) e falha onde há duplicatas. A trava pela chave e a conferência no Rust bastam, e o UPGRADING dá o índice
  único para quem limpou.

## Fora do R22a

- A troca de senha logado (uma página de configurações) e "sair de todos os aparelhos". O `revoke_sessions` e o
  evento já servem a eles.
- O link mágico e o código numérico: R34.
- O idioma por usuário: os e-mails saem no idioma dos templates do app até o item de i18n.
- Apagar as contas nunca confirmadas depois de N dias. Em `required` elas não nascem.
- MFA. O reset não pula um segundo fator que ainda não existe.
- Os componentes e os assets de um módulo vindo do registro.
- A confirmação por código antes de criar a conta (o fluxo do Coffrebox).
- O CORS.
- Um comando de suporte para trocar o e-mail de uma conta.

## Release

Para a 0.1.0-alpha.24. Quebra compatibilidade:

- `CurrentUser` ganha `email_verified` e passa a `#[non_exhaustive]`; quem o monta usa `CurrentUser::new`. O JSON
  dele e o `SharedAuthUser` ganham o campo.
- Em `required`, o usuário sem a marca deixa de estar nas extensions como `CurrentUser`.
- O core lê e grava `auth_users.email_verified_at` e `credentials_changed_at`, e o boot para sem elas: `migrate`
  antes de servir, e as cópias do mod-auth acrescentam as colunas.
- Todo e-mail gravado leva o domínio na forma canônica (punycode, minúsculas).
- O login, o cadastro, o reset e o SSO procuram o e-mail pela forma canônica.
- O SSO deixa de ligar pelo e-mail a uma conta existente quando o provedor não confirmou o e-mail, e a uma conta com
  senha e sem a marca sem a sessão dela (seção 9). O `state` do OIDC passa a pedir o cookie da partida: um login
  SSO começado antes do deploy falha uma vez.
- Uma seção `auth:` que não lê para o boot.
- O `rwfw new app` deixa de copiar os templates do mod-auth, e o `main.rs` do desktop desliga os recursos.
- Com a confirmação ligada, o cadastro passa pelo worker, deixa de entrar logado e de dizer "Email already taken".
  Em `required`, a conta nasce no link.
- `rwfw auth create-admin` procura pela chave, grava a marca na conta que cria (e na promovida com
  `--update-password`), e `--update-password` derruba as sessões.
- As funções de sessão e de usuário do core recebem `&impl ConnectionTrait`.
- `Layers` passa a `#[non_exhaustive]`, com `Layers::new`.
- Mudam no mod-auth:
  - `mod_auth::models::user::Model` e `ActiveModel` ganham `email_verified_at`;
  - `AuthConfig` ganha campos e passa a `#[non_exhaustive]`;
  - `UserRepository::find_by_email`, `OauthRepository::resolve_or_create_user` e `RegisterUserUseCase::execute`
    mudam de comportamento.
- O `return_to` do mod-auth recusa os caminhos que o `local_path` recusa.

## Testes

**Core:**

- **O `when`:**
  - um Mailable e um job com `when` falso não entram no registro, nas checagens de transporte, de `app.url` e de
    template, nem no `attach_app` e no `attach`;
  - `send_in` devolve `Off`, e `enqueue_in` também;
  - dois `TestApp` com configs diferentes no mesmo processo veem registros diferentes;
  - um schedule de um job desligado é ignorado;
  - um job desligado na fila morre na manutenção, sem os argumentos.
- **Os ganchos:** o `check` para o boot; o `boot` roda; um comando de módulo despacha e recebe os argumentos.
- **A camada dos templates de módulo:**
  - o app sobrescreve, e o disco do módulo vence o embed;
  - o boot acha os `route('…')` dos templates embutidos;
  - o `template_names` lista os dois;
  - uma pasta vazia compila.
- **O `required`:**
  - o `PendingUser` não aparece como `CurrentUser` para o extrator, para uma regra `authorize = fn`, para o
    reativo, para o `ScopedDb`, para um limite `By::User` e para o `mod_auth::middleware::require_auth`;
  - as recusas mandam à pendência (303) ou respondem 403 em JSON e na Precognition;
  - o `SignedIn` aceita;
  - o `Verified` recusa sem a marca em `optional`;
  - o `admit` aplica a regra.
- **O `revoke_sessions`** com e sem `keep`; o `credentials_changed_at` gravado em cada fluxo da seção 15.
- **O `email_key`:** maiúsculas, espaços, domínio IDN, `İ` e duplicatas.
- **O `Delivery::expire_after`.**
- **O boot sem a coluna para, e o boot com modo diferente de `off` sem o mod-auth também.**
- **O `UserFactory`** confirmado por padrão, com `.unverified()`.
- **No SQLite, o primeiro `send_in` do processo dentro de uma transação não trava.**

**mod-auth (no dogfood, no Postgres e no SQLite):**

- **Reset de ponta a ponta:**
  - o pedido responde igual com e sem conta (mesmo `Location`, mesmo corpo), e o job manda só com conta;
  - o e-mail vai ao endereço gravado, mesmo quando o pedido veio por uma variante (maiúsculas, `İ`);
  - o GET não gasta o token, e a senha fraca também não, e volta à mesma URL pelo `_back`, sem `Referer`;
  - a nova senha entra e a velha não, e as sessões caíram;
  - o mesmo link de novo falha, e o link vencido falha (`travel`);
  - o quarto token apaga o primeiro;
  - os contadores do login foram zerados;
  - o `password_changed` saiu, e `auth.sessions_revoked` foi publicado.
- **Reset de outros tipos de conta:**
  - conta só de SSO: sai `sso_only`, e com `password_reset_for_sso` sai o link;
  - conta sem senha e sem SSO: o link diz "Set your password".
- **O token nascido antes de uma troca de e-mail não vale depois dela.**
- **Os limites e o throttle:**
  - os limites do pedido contam com e sem conta;
  - o throttle de 60 s descarta o segundo pedido, e o pedido de suporte passa;
  - o `auth.mail.to` descarta o sexto e-mail da hora para um endereço, e não descarta o aviso de troca nem o
    pedido de suporte.
- **O convite:**
  - `send_invite` manda o link, e o "esqueci" anônimo não apaga o convite;
  - com `password_reset: false` e `invites: true`, a página do convite abre;
  - a conta com senha recebe `HasPassword`, e com `invites` desligado, `Off`.
- **O cadastro com `required`:**
  - a resposta, o corpo e a ausência de `Set-Cookie` são iguais com e sem conta;
  - o dono recebe `account_exists`, sem o nome digitado;
  - o pedido novo recebe o link;
  - a conta só existe depois do link com a senha certa, e a senha errada não gasta o token;
  - dois pedidos para o mesmo e-mail: o primeiro link a ser usado cria a conta, e o outro diz "already has an
    account";
  - o primeiro usuário vira admin só pelo link;
  - o Precognition não diz "em uso".
- **O cadastro com `optional`:** a conta nasce no job sem a marca, e o login entra.
- **O cadastro com `off`:** como hoje.
- **A confirmação:**
  - o GET não gasta;
  - logado como o dono, o botão confirma;
  - sem sessão, a senha errada não gasta o token, e a certa confirma e entra;
  - a conta sem senha pede para entrar;
  - logado como outro, não confirma;
  - as outras sessões caíram;
  - o reenvio respeita os limites e não aceita outro e-mail logado;
  - a pendência só diz "we sent" com token vivo, e o GET dela não manda nada.
- **O `required` no navegador:**
  - uma rota protegida manda à pendência, e a pendência, o reenvio e o logout funcionam;
  - a conta só de SSO anterior à migration ganha a marca no próximo login.
- **A troca de e-mail:**
  - a senha errada falha e conta no limite;
  - o e-mail em uso responde igual e manda `account_exists` ao dono dele;
  - o link precisa da sessão do dono, e sem sessão não leva `return_to`;
  - a conta sem a marca não troca;
  - a troca grava a marca, derruba as outras sessões e avisa o antigo com o link de desfazer;
  - uma segunda troca não cria outro desfazer;
  - o reset cancela a troca pendente e não o desfazer.
- **O desfazer:**
  - devolve o e-mail antigo depois de duas trocas e de um reset pelo endereço novo;
  - apaga a senha, as sessões, os tokens e as identidades, e grava `credentials_changed_at`;
  - leva à página de definir senha, também com `password_reset: false`;
  - enquanto vive, o endereço antigo não se cadastra, não entra por SSO e não é destino de troca.
- **O SSO:** cada linha da tabela da seção 9, mais:
  - o usuário novo com e-mail confirmado nasce confirmado;
  - duas contas na chave: recusa;
  - ganhar a marca tira as identidades não confirmadas, menos a da sessão e a que é o único jeito de entrar, e
    derruba as outras sessões: a sessão de quem plantou a identidade não vale mais (X-I4 completo);
  - a partida do SSO logada num navegador e o callback em outro não ligam (o cookie do `state`);
  - em `required`, quem tem senha e não tem a marca entra, inicia o SSO logado e liga;
  - app só de SSO, provedor sem `email_verified`, `required`: o `confirm-email` deixa a pessoa entrar de novo.
- **O JSON:** cada linha da tabela da seção 14.
- **O `auth.links`:** uma URL própria vai no e-mail, e um valor sem `{token}` para o boot.
- **Os comandos:**
  - `rwfw auth send-reset` com conta com senha, sem senha e só de SSO, e com os slots do `auth.mail.to` gastos;
  - `confirm-email`;
  - `create-admin` com `ANA@x.com` acha `ana@x.com`; a promoção sem `--update-password` não grava a marca.
- **O boot:** avisa as contas sem a marca, e uma seção `auth:` inválida para o boot.
- **As páginas de token** levam `Referrer-Policy: no-referrer` e `Cache-Control: no-store`.
- **O `return_to`:** `/\evil.com`, `/%09/evil.com` e `//evil.com` voltam à home.
- **Os e-mails:** um nome de cadastro com uma URL não aparece em nenhum deles.

**CLI e smoke:**
- o app novo sobe em dev com o Mailpit e manda o reset;
- o app gerado não tem a cópia dos templates do mod-auth, e o login renderiza pelo embed;
- o `rwfw new module` gera o `fn templates()` e o `build.rs`, e um template novo entra no build;
- o `--tauri` com Postgres compila, e o attach sobe.

**e2e:**
- o reset no navegador: o pedido, o e-mail no transporte `memory`, a página, uma senha curta que volta à mesma
  página, a nova senha e o login;
- o cadastro em `required` no navegador: o pedido, o link, a senha e a conta;
- o e2e do cadastro ajustado.

## Pronto quando

- O gate da CI passa: fmt, clippy, testes no SQLite e no Postgres, `testing,ses`, vendor, e2e, Windows e smoke.
- Os testes acima existem e passam.
- O app gerado em produção, com `mail.transports` e `app.url`, manda o reset. Sem eles, para com a mensagem nova. O
  desktop sobe.
- AUTH, MODULES, MAIL, JOBS, TESTING, DISTRIBUTION, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
