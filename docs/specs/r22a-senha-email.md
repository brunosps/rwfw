# R22a — Redefinição de senha, confirmação e troca de e-mail no mod-auth

Status: rascunho de 18/12/2026, para a revisão adversarial. Oito escolhas foram feitas antes de escrevê-la, na
entrevista de 18/12:

- **os e-mails do mod-auth ligam pela config.** `auth.password_reset`, `auth.email_confirmation` e
  `auth.email_change` ligam as rotas e os Mailables. Desligado, um Mailable não registra job nem exige
  transporte, template ou worker, e o app desktop sobe. Isso muda o core: `#[mailable]` e `#[job]` ganham a
  chave `when`, uma função da config que o boot consulta uma vez. Serve também ao R26 e ao R34;
- **os templates de um módulo vão dentro do binário dele.** Um gancho novo no `Module` embute `web/templates`
  no crate, numa camada de busca abaixo da do app, que continua sobrescrevendo. Vale para todo módulo que vem
  do crates.io ou do git. O `rwfw new app` deixa de copiar o login e o cadastro;
- **a confirmação tem três modos.** `required`: o usuário entra, mas toda rota protegida o leva à página
  "confirme seu e-mail"; é o padrão do app novo. `optional`: entra normal, e o app trava o que quiser com o
  extrator `Verified`. `off`: o padrão de quem atualiza;
- **depois da redefinição, o usuário vai ao login.** Todas as sessões dele caem, os tokens pendentes morrem e
  sai o aviso "sua senha foi alterada". Ele não entra sozinho;
- **com a confirmação ligada, o cadastro responde igual com e sem conta.** Ele diz "confira seu e-mail" nos
  dois casos e manda ao dono da conta existente um aviso. Com a confirmação em `off`, continua "Email already
  taken";
- **o SSO toma posse da conta local que nunca confirmou o e-mail**, com a confirmação ligada. Ele apaga a senha
  local, as sessões e os tokens, marca o e-mail como confirmado, liga a identidade e avisa o e-mail;
- **entram também** o link de definir senha (conta criada por outra pessoa), o comando `rwfw auth send-reset`,
  a troca de e-mail e as respostas em JSON das mesmas rotas;
- **as contas que já existem ficam sem a marca** quando um app liga a confirmação. A migration não chuta; o
  UPGRADING dá o SQL de cada caso, e o boot avisa quantas contas antigas estão sem a marca.

A base está em três levantamentos, em `~/trabalho/rwfw/r22a/`: o código do rwfw (`pesquisa-codigo.md`), os
cinco apps (`levantamento-apps.md`) e as referências (`pesquisa-referencias.md`: OWASP, ASVS 5.0, NIST SP
800-63B-4, Laravel, Rails 8, Devise, Phoenix, Django, Better Auth e o artigo do MSRC sobre o pré-sequestro de
contas).

## O que acontece hoje

### Nos apps

- **Só dois dos cinco usam senha local e querem o recurso: o lettrebox e o portal do clia-wks.** Nenhum dos
  dois tem "esqueci a senha". Os dois são apps de formulário HTML.
- **O Coffrebox é conhecimento zero:** redefinir a senha não pode existir. Ele confirma o e-mail com um código
  de 6 dígitos antes de criar a conta (HMAC no banco, 15 min, 5 tentativas, cota por caixa, a mesma resposta
  com e sem conta). Esse fluxo continua dele.
- **O neodrive e o api-broker do Vizzita entram só por SSO.** Um reset ligado daria a um usuário de SSO uma
  senha local, um segundo caminho que pula o Keycloak e o MFA dele.
- **O lettrebox** confirma o e-mail depois de criar a conta, com um token que vai sem link, e deixa entrar sem
  confirmar; só a criação do tenant pede o e-mail confirmado. O reenvio aceita outro e-mail. A conta que o
  admin cria nasce com uma senha que ninguém sabe: falta um link de "definir senha".
- **O clia-wks** convida para o time confiando num e-mail que ninguém confirmou, e o convidado sem conta não
  tem como definir senha.
- **Nenhum app tem `email_verified_at`.** As tabelas de convite deles já ocupam nomes como
  `account_invites`. Lettrebox, clia e Coffrebox sobrescrevem `auth/login.html.j2` e `auth/register.html.j2`.
- O Keycloak do Vizzita faz reset e confirmação por link, com HTML e texto em pt-BR e en; o convite é um
  `UPDATE_PASSWORD` de 72 h, o molde do "definir senha".

### No rwfw

- **`auth_users` não tem marca de e-mail confirmado.** O e-mail é gravado como foi digitado e buscado por
  igualdade exata (`strategies/local.rs:36-39`, `user_repo.rs:37-42`), enquanto os limites contam o e-mail em
  minúsculas (`limits.rs:129`): `Ana@x.com` e `ana@x.com` podem ser duas contas.
- **O cadastro diz "Email already taken"** no envio e na validação ao vivo (`register_user.rs:65-70`), e já
  entra logado. O primeiro usuário vira admin.
- **Não há como derrubar todas as sessões de um usuário** (o S01 deixou para depois). A troca de senha do
  `rwfw auth create-admin --update-password` não derruba nenhuma.
- **O SSO liga uma identidade nova a uma conta local pelo e-mail** (`oauth_repo.rs:100`), sem saber se a conta
  local confirmou o e-mail, e mesmo quando o provedor não confirmou o dele (`require_verified_email: false`).
  Quem cadastra o e-mail da vítima com senha própria fica com acesso à conta dela quando ela entrar pelo SSO
  (o "Classic-Federated Merge" do MSRC).
- **Um `#[mailable]` no mod-auth obrigaria todo app que o linka** a ter transporte, `app.url`, templates e
  worker, e o `attach_app` do desktop recusaria subir (`mail/boot.rs`, `rwfw-tauri/src/desktop.rs:43-49`).
- **Os templates de um módulo vêm do disco**, de `env!("CARGO_MANIFEST_DIR")/web` (`mod-auth/src/lib.rs:53-55`).
  Num crate do crates.io ou do git esse caminho só existe na máquina do build, e a imagem gerada não o copia
  (`new_app/docker.rs:64-68`). O mod-auth só funciona em produção porque o `rwfw new app` copia o login e o
  cadastro para o app (`new_app/mod.rs:671-687`). Um template de e-mail que faltasse pararia o boot.
- Já existem as peças: o molde de token de uso único em hash do flash (`flash.rs:59-85`: `DELETE … RETURNING`
  com prazo), o `session_token_hash` (SHA-256), os limites do R21 por chave e por IP, o `app.url` e os links
  absolutos do R22, `view::sensitive` e o `Referrer-Policy` que um handler pode trocar.

## Quem usa

- **lettrebox:** reset, confirmação em `optional` (ele trava só a criação do tenant), definir senha para a
  conta que o admin cria.
- **clia-wks:** reset, confirmação, definir senha para o convidado sem conta.
- **neodrive, api-broker:** nada; com `password_login: false` nenhuma rota nova aparece.
- **Coffrebox:** nada; ele desliga `password_login`, `registration` e `sso` do mod-auth ao atualizar.
- **O app de dogfood e o app novo do `rwfw new app`:** tudo ligado, com `required`.
- **R26 e R34** reaproveitam o `when` e a tabela de tokens.

## O que muda

### 1. Mailables e jobs que ligam pela config

`#[mailable]` e `#[job]` ganham a chave `when`, o caminho de uma função `fn(&AppConfig) -> bool`:

```rust
#[mailable(name = "auth.password_reset", unscoped = "the sign-in tables belong to no tenant",
           when = crate::config::password_reset_on)]
pub struct PasswordReset { .. }
```

- **O boot chama cada `when` uma vez**, antes de tudo que olha os Mailables e os jobs, e guarda o resultado. A
  config não muda com o processo no ar. Sem `when`, o tipo está sempre ligado, como hoje.
- **Um tipo desligado não existe para o resto do boot:** não entra no registro de jobs do worker, não conta
  como Mailable para exigir transporte, `app.url` ou template, não aparece no `/__rwfw/mail` nem no
  `rwfw mail`/`rwfw jobs`, e não impede o `attach_app` do desktop.
- **`send_in` de um Mailable desligado** devolve `MailSendError::Off { name }` antes de qualquer SQL ("mail
  `auth.password_reset` is off in this app"); `enqueue_in` de um job desligado devolve o erro equivalente. O
  mod-auth nunca chega a isso: as rotas que mandariam respondem 404 quando o recurso está desligado.
- **Um job já na fila cujo tipo ficou desligado** se comporta como um nome desconhecido: espera
  `jobs.unknown_dead_hours` e morre. O boot do worker não apaga nada.
- Um `when` que entra em pânico para o boot com o nome do tipo.

### 2. Os templates de um módulo dentro do binário

- **`Module::templates()`**, com o padrão vazio, devolve `&'static [(&'static str, &'static str)]`: o nome
  relativo a `web/templates` e o texto. O macro `rwfw_macros::embed_templates!("web/templates")` gera a lista
  no build, com um `include_str!` por arquivo, a partir do `CARGO_MANIFEST_DIR` do crate.
- **A busca ganha uma camada** (`load_template_layered`, `locate_template`, `template_names`):
  1. o overlay em disco ao lado do executável;
  2. a raiz do app, em disco;
  3. as raízes dos módulos, em disco (só existem na máquina do build: em dev, a edição recarrega como hoje);
  4. o embed do app (`TemplateEmbed`);
  5. **os templates embutidos de cada módulo, com o namespace do módulo** (`auth/login.html.j2`);
  6. os do framework, `rwfw/*`.
- O app continua sobrescrevendo qualquer template do módulo com um arquivo de mesmo nome na raiz dele. As
  checagens do boot (os `route('…')` dos templates, os templates de e-mail) enxergam a camada nova.
- **O mod-auth passa a embutir os dele.** O `rwfw new app` deixa de copiar `auth/login.html.j2` e
  `auth/register.html.j2` para o app, e o README do app gerado diz como sobrescrever. Os apps existentes que
  têm a cópia continuam usando a cópia.
- **O `rwfw new module` gera o `fn templates()`**, para o módulo novo funcionar vindo do registro.
- Um arquivo novo em `web/templates` pede um build do crate (o macro lista a pasta no build). Em dev a camada 3
  já o acha.
- Os componentes (`web/components`) e os assets dos módulos ficam fora (seção "Fora do R22a").

### 3. O esquema

Uma migration do mod-auth, `202612180001_auth_tokens_and_email_confirmation`, nos dois bancos:

```sql
ALTER TABLE auth_users ADD COLUMN email_verified_at TIMESTAMPTZ;      -- SQLite: TEXT
CREATE INDEX auth_users_email_lower ON auth_users (lower(email));

CREATE TABLE auth_tokens (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     UUID NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    purpose     VARCHAR(32) NOT NULL,   -- password_reset | set_password | email_confirmation | email_change
    token_hash  VARCHAR(64) NOT NULL UNIQUE,
    email       VARCHAR(255) NOT NULL,  -- o e-mail da conta quando o token nasceu
    new_email   VARCHAR(255),           -- só em email_change
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX auth_tokens_user_purpose ON auth_tokens (user_id, purpose);
CREATE INDEX auth_tokens_expires_at ON auth_tokens (expires_at);
```

- **O token cru** tem 32 bytes do gerador do sistema, em base64url sem padding (43 caracteres). Só o
  `session_token_hash` (SHA-256 hex) vai para o banco.
- **Um token vivo por usuário e propósito:** criar um apaga os anteriores do mesmo propósito, na mesma
  transação.
- **O uso é atômico:** `DELETE FROM auth_tokens WHERE token_hash = $1 AND purpose = $2 AND expires_at > $now
  RETURNING ..`, no molde do flash. Depois, o `email` do token precisa ser o e-mail atual da conta (sem
  diferenciar maiúsculas): um token nascido antes de uma troca de e-mail não vale.
- **A limpeza é oportunista:** cada criação apaga os tokens vencidos de todos (pelo índice de `expires_at`),
  como o flash. Nenhum schedule; o mod-auth não obriga worker por isso.
- `email_verified_at` vazio quer dizer "não confirmado". Nada na migration preenche a coluna (seção 15).

**O e-mail passa a ser procurado sem diferenciar maiúsculas** no login, no cadastro, no reset, no reenvio, na
troca e no SSO. A regra: a conta com o e-mail exatamente igual; sem ela, a única conta cujo `lower(email)` bate;
com duas ou mais assim, nenhuma, e um `warn` que nomeia o caso (sem o endereço). O cadastro novo recusa um e-mail
que já existe com outras maiúsculas. O `UNIQUE` antigo fica; o UPGRADING dá a consulta que acha as duplicatas.

### 4. A config

```yaml
auth:
  password_login: true
  registration: true
  sso: true
  password_reset: true            # novo, false por padrão
  email_confirmation: required    # novo: off | optional | required, off por padrão
  email_change: true              # novo, false por padrão
  password_reset_for_sso: false   # novo: uma conta só de SSO pode ganhar senha pelo "esqueci a senha"
  password_reset_ttl: 3600        # segundos: de 300 a 86400
  set_password_ttl: 259200        # de 3600 a 604800
  email_confirmation_ttl: 86400   # de 3600 a 604800
  email_change_ttl: 86400         # de 600 a 86400
  links:                          # opcional: para onde os links dos e-mails apontam
    password_reset: /auth/password/reset/{token}
    email_confirmation: /auth/email/confirm/{token}
    email_change: /auth/email/change/{token}
```

- **`password_reset` vale só com `password_login`.** Sem login por senha não há reset, nem definir senha, nem
  troca de e-mail (que pede a senha atual).
- **`email_confirmation` é lido pelo core**, porque o `CurrentUser` é do core (seção 7): um valor fora dos três
  para o boot. O resto da seção segue a regra de hoje do mod-auth: uma seção que não lê desliga as rotas
  (com um `error` no log), e agora também os recursos novos e os Mailables deles.
- **`links`** troca o destino dos links, para um app cujo front é outro (SPA, app móvel). Cada valor é um
  caminho que começa com `/` (o `app.url` vai na frente) ou uma URL `https://` (ou `http://` fora de produção),
  com `{token}` exatamente uma vez. Um valor inválido para o boot. O padrão são as páginas do mod-auth.
- Os prazos fora da faixa param o boot com a faixa no texto.

### 5. A redefinição de senha

**O pedido.** `GET /auth/password/forgot` mostra o formulário com o e-mail. `POST /auth/password/forgot`:

1. valida o formato do e-mail (`#[input(authorize = anyone)]`);
2. conta `auth.password.forgot.ip` e depois `auth.password.forgot.email` pela chave do e-mail digitado, em
   minúsculas, **com ou sem conta**. Uma recusa responde 429 com o tempo de espera e não diz nada sobre a conta;
3. **enfileira sempre** o job `auth.link_request { purpose: PasswordReset, email }`, com `throttle = "60s"` e
   `throttle_drop` pela chave HMAC do e-mail: um segundo pedido em 60 s é descartado em silêncio;
4. redireciona (303) de volta ao formulário com a mensagem "If an account uses this email, we sent a link to
   reset its password. The link works for 60 minutes."

Com e sem conta, o pedido faz o mesmo trabalho, então o tempo da resposta não diz quem tem conta.

**O job, no worker** (`auth.link_request`, fila `mail`, `sensitive`, `unscoped`, `when` = reset ou confirmação
ligados), na transação dele:

- procura a conta pelo e-mail (seção 3). Sem conta, termina;
- **conta com senha:** cria o token `password_reset` e manda o Mailable `auth.password_reset` com o link;
- **conta sem senha e sem identidade de SSO** (criada pelo app para um convite): cria o token `set_password` e
  manda `auth.set_password`. O convidado que perdeu o convite consegue outro;
- **conta só de SSO** (sem senha, com identidade): termina, salvo com `auth.password_reset_for_sso: true`,
  quando segue como a conta com senha. Um app que entra por SSO corporativo não quer que o desligamento no IdP
  deixe uma senha local viva;
- o token nasce na transação de quem manda o e-mail, como pede o R22, e nunca entra nos argumentos do job.
  Ele entra nos dados do Mailable, que são `sensitive`: saem da linha do job quando o envio termina.

**O link.** `GET /auth/password/reset/{token}` confere o token **sem gastá-lo** (os leitores de link dos
clientes de e-mail fazem GET):

- inválido, vencido ou já usado: a página "This link is invalid or has expired", com o caminho para pedir outro;
- válido: o formulário com a senha nova e a confirmação, o e-mail da conta somente leitura com
  `autocomplete="username"` (o gerenciador de senhas guarda o par certo) e o título conforme o propósito ("Reset
  your password" ou "Set your password");
- a resposta leva `Referrer-Policy: no-referrer` e o `view::sensitive` (`Cache-Control: no-store`, sem snapshot
  do Turbo). O formulário vai com `data-turbo="false"`, como o login.

**A nova senha.** `POST /auth/password/reset/{token}`, com o token no caminho (um campo `token` iria para o
`old` do flash em claro):

1. conta `auth.password.reset.ip`;
2. valida a senha (mínimo de 8, `password_confirmation` igual) **antes** de gastar o token: um erro volta ao
   formulário com o mesmo link;
3. calcula o hash da senha nova (`hash_password_async`), fora da transação;
4. numa transação: gasta o token (`password_reset` ou `set_password`), confere o e-mail, grava o hash, preenche
   `email_verified_at` se estava vazio (o link provou a caixa), **derruba todas as sessões do usuário**, apaga
   todos os outros tokens dele (a troca de e-mail pendente inclusive) e, no `password_reset`, manda o aviso
   `auth.password_changed`;
5. depois do commit, zera `auth.login.email` desse e-mail e `auth.login.email_ip` desse e-mail com o IP atual:
   quem provou a caixa não continua travado;
6. redireciona ao login com "Your password was changed. Sign in with the new one." Ele não entra sozinho.

Um token que não vale mais nesse ponto volta à página de link inválido, sem gravar nada.

**O link no login.** A página de login padrão mostra "Forgot your password?" quando `passwordReset` está no
contexto. Quem sobrescreve o login põe o link (UPGRADING).

### 6. O link de definir senha

Para a conta criada por outra pessoa: o admin do lettrebox, o convite do clia-wks.

```rust
let user_id = mod_auth::accounts::create_without_password(&txn, "Ana", "ana@example.com").await?;
mod_auth::links::send_set_password(&state, &txn, user_id).await?;
```

- `create_without_password` cria a conta sem senha, sem identidade e sem a marca de e-mail. O e-mail repetido
  devolve `AccountError::EmailTaken`.
- `send_set_password` cria o token `set_password` (`set_password_ttl`, 72 h por padrão) e manda
  `auth.set_password`. Recusa a conta que já tem senha (`LinkError::HasPassword`: use o reset) e a conta só de
  SSO. Pede `auth.password_reset` ligado (`LinkError::Off`).
- A página é a mesma do reset, com o título "Set your password". Ao concluir, o e-mail fica confirmado e a pessoa
  vai ao login, sem aviso de senha trocada.
- Também públicas: `mod_auth::links::send_password_reset(&state, &conn, user_id)` e
  `mod_auth::links::send_email_confirmation(&state, &conn, user_id)`, para o app montar os próprios fluxos.

### 7. A confirmação do e-mail

**A marca no usuário atual.** `rwfw_core::auth::CurrentUser` ganha `email_verified: bool` e passa a
`#[non_exhaustive]`, com `CurrentUser::new(id, name, email)` e os métodos `.roles(..)`, `.permissions(..)` e
`.verified(..)` para quem o monta nos testes. O `find_current_user` lê a coluna. As props compartilhadas levam
`auth.user.emailVerified`.

**Os três modos** de `auth.email_confirmation`:

- **`off`:** nada muda no login nem no cadastro. A marca ainda é preenchida por quem prova a caixa (reset,
  definir senha, SSO com e-mail confirmado, troca de e-mail).
- **`optional`:** o cadastro manda o link e responde igual com e sem conta (abaixo). O login entra normal. O
  extrator `rwfw_core::auth::Verified` recusa o usuário sem a marca: o app o usa nas rotas que pedem o e-mail
  confirmado.
- **`required`:** como `optional`, e **toda checagem de autenticação do core trata o usuário sem a marca como
  "confirme seu e-mail"**: o extrator `CurrentUser`, o `require_auth`, o `require_permission` e o `authorize`
  do `#[input]` com `authenticated` ou `can(..)`. Uma página recebe 303 para `/auth/email/pending`; uma chamada
  JSON recebe 403 `{"error": "email_not_confirmed"}`. As rotas públicas não mudam. O extrator
  `rwfw_core::auth::SignedIn` aceita o usuário sem a marca: as páginas de pendência, reenvio, confirmação,
  troca de e-mail e o logout o usam.

**O cadastro com a confirmação ligada** (`optional` ou `required`), `POST /auth/register`:

1. os limites de hoje (`auth.register.ip`) e `auth.register.email` pela chave do e-mail digitado;
2. o hash da senha é calculado **nos dois casos**, para o tempo da resposta não dizer quem tem conta;
3. **e-mail sem conta:** numa transação, cria a conta sem a marca (o primeiro usuário ainda vira admin), cria o
   token `email_confirmation` e manda `auth.email_confirmation`;
4. **e-mail com conta:** manda ao dono `auth.account_exists` ("Someone tried to sign up with this email. You
   already have an account: sign in, or reset your password"), com os links de login e, se ligado, de reset;
5. **nos dois casos, ninguém entra:** 303 para `/auth/email/sent` ("Check your email: we sent a link to
   continue"). O `Set-Cookie` também não diz nada.

A validação ao vivo do e-mail (Precognition) deixa de dizer que ele está em uso. Com `off`, o cadastro é o de
hoje: "Email already taken" e entra logado. A diferença de tempo que sobra entre os dois casos (alguns INSERTs a
mais na conta nova) fica coberta pelo Argon2, que domina a resposta, e pelos limites (alternativas
descartadas).

**O link de confirmação.** `GET /auth/email/confirm/{token}` não gasta nada e mostra, conforme quem abre:

- **logado como o dono do token:** um botão "Confirm my email", que faz POST;
- **sem sessão:** o campo da senha e o botão "Confirm and sign in". Quem tem só o acesso à caixa não confirma
  uma conta cuja senha outra pessoa escolheu (o "credential pre-stuffing" do Phoenix), e o leitor de link não
  confirma nada;
- **logado como outra pessoa:** "You are signed in as x@y. Sign out to confirm the other account.";
- **já confirmado:** "Your email is already confirmed", com o caminho para entrar;
- **token inválido ou vencido:** a página de link inválido, com o reenvio.

`POST /auth/email/confirm/{token}`: conta `auth.email.confirm.ip`; sem sessão, confere a senha com os limites do
login (`auth.login.*` pelo e-mail do token) antes de gastar o token; numa transação, gasta o token, confere o
e-mail, grava `email_verified_at`, apaga os outros tokens `email_confirmation` do usuário e **derruba as outras
sessões dele** (uma sessão aberta por quem cadastrou o e-mail de outra pessoa morre aqui). Sem sessão, cria uma.
Redireciona à home com "Your email is confirmed."

**O reenvio.** `GET /auth/email/pending` (`SignedIn`) diz "Confirm your email: we sent a link to a***@x.com",
com o reenvio, a troca de e-mail (se ligada) e o logout. `POST /auth/email/resend`:

- logado: o e-mail vem da sessão; sem sessão (a página `/auth/email/sent`), de um campo;
- conta `auth.email.resend.ip` e `auth.email.resend.email`, com ou sem conta;
- enfileira sempre `auth.link_request { purpose: EmailConfirmation, email }` com o mesmo throttle do reset; o
  worker só manda se a conta existe, não tem a marca e tem senha;
- responde 303 com "If this email needs confirming, we sent a new link." O reenvio nunca aceita, logado, um
  e-mail diferente do da conta.

### 8. A troca de e-mail

Com `auth.email_change: true` (e `password_login`):

- **`GET /auth/email/change`** (`SignedIn`, então serve também a quem errou o e-mail no cadastro): o e-mail
  novo e a senha atual. A conta sem senha recebe "Your account signs in with SSO; its email comes from the
  provider" e nenhum formulário.
- **`POST /auth/email/change`:** conta `auth.email.change.user` (`Fail::Closed`, porque confere a senha);
  confere a senha atual; recusa o e-mail igual ao atual. Numa transação: apaga a troca pendente anterior; se o
  e-mail novo está livre, cria o token `email_change` (com `email` = o atual e `new_email`) e manda
  `auth.email_change` **ao endereço novo**; se a conta tem a marca, manda `auth.email_change_requested` **ao
  endereço atual** ("A change of your account's email to n***@x.com was requested. If it was not you, reset
  your password"). Responde sempre "We sent a link to the new address. The change happens when you open it."
  O e-mail novo em uso não recebe nada, e a resposta não diz que ele está em uso.
- **`GET /auth/email/change/{token}`** pede a sessão do dono do token (sem ela, vai ao login com `return_to`
  para o link) e mostra o botão "Use n***@x.com".
- **`POST /auth/email/change/{token}`:** numa transação, gasta o token (`user_id` = o da sessão), confere que o
  e-mail atual ainda é o do token e que o novo continua livre (aqui a pessoa já provou o endereço novo, então
  "This email is already in use" pode aparecer), troca o e-mail, grava `email_verified_at`, apaga todos os
  tokens do usuário, **derruba as outras sessões** e manda `auth.email_changed` ao endereço antigo.
  Redireciona à home com "Your email is now n@x.com."
- A redefinição de senha cancela a troca pendente (seção 5).

### 9. O SSO

- **O usuário novo criado pelo SSO** nasce com `email_verified_at` quando o provedor confirmou o e-mail
  (`email_verified`).
- **Ligar a uma conta local pelo e-mail só quando o provedor confirmou o e-mail.** Com
  `require_verified_email: false` e o e-mail não confirmado pelo provedor, uma conta local com o mesmo e-mail
  recusa o vínculo ("An account already uses this email. Sign in with its password first.") em vez de ligar.
- **Com a confirmação ligada, uma conta local sem a marca é tomada pelo SSO:** numa transação, o `password_hash`
  fica vazio, as sessões e os tokens dela caem, `email_verified_at` é gravado, a identidade é ligada, e
  `auth.sso_linked` avisa o e-mail ("Your account now signs in with Google. The password it had was removed").
  O provedor acaba de provar a caixa, e a senha de uma conta nunca confirmada pode ser de quem a cadastrou. A
  pessoa passa a entrar pelo SSO; uma senha nova, só com `auth.password_reset_for_sso: true`.
- **Com a confirmação em `off`**, o vínculo é o de hoje: toda conta está sem a marca, e tomar posse apagaria a
  senha de todo mundo. A AUTH registra o risco e o caminho: ligar a confirmação.
- A conta local com a marca é ligada como hoje.

### 10. As sessões

- `rwfw_core::auth::revoke_sessions(&conn, user_id, keep: Option<&str>) -> u64` apaga as sessões do usuário,
  menos a do token `keep`. O reset, a confirmação, a troca de e-mail e a tomada pelo SSO a usam.
- `rwfw auth create-admin --update-password` passa a derrubar as sessões do admin.
- "Sair de todos os aparelhos" numa página continua fora (seção "Fora do R22a").

### 11. Os limites

Declarados no `limits.rs` do mod-auth, sempre (um limite declarado não pede nada do app), todos `.sensitive()`:

| Nome | Padrão | `on_error` | Conta |
|---|---|---|---|
| `auth.password.forgot.ip` | 10 por 15 min | Open | todo pedido de reset, por IP |
| `auth.password.forgot.email` | 3 por hora | Open | todo pedido de reset, pelo e-mail digitado |
| `auth.password.reset.ip` | 20 por 15 min | Open | todo POST de nova senha |
| `auth.register.email` | 5 por hora | Open | todo cadastro com a confirmação ligada, pelo e-mail digitado |
| `auth.email.confirm.ip` | 30 por minuto | Open | todo POST de confirmação |
| `auth.email.resend.ip` | 10 por 15 min | Open | todo reenvio, por IP |
| `auth.email.resend.email` | 3 por hora | Open | todo reenvio, pelo e-mail |
| `auth.email.change.user` | 5 por hora | Closed | todo pedido de troca, pelo usuário |

- As chaves de e-mail contam com ou sem conta: uma recusa diz só que aquele endereço foi pedido demais.
- O throttle do job `auth.link_request` (60 s por propósito e e-mail) segura a inundação de uma caixa entre os
  limites.
- `Attempts` ganha as variantes das mensagens: "Too many reset requests. Try again in 12 minutes.", e assim por
  diante.

### 12. Os e-mails

Nove Mailables no `mail.rs` do mod-auth, todos `unscoped = "the sign-in tables belong to no tenant"`,
`sensitive` (o padrão) e com `expire` do envio igual ao prazo do token: um link que chega depois de vencer é
pior que nenhum. Para isso, `Delivery` ganha `.expire_after(d)`, como o `Enqueue`.

| Nome | Para | Dados | `when` |
|---|---|---|---|
| `auth.password_reset` | a conta | link, minutos | reset ligado |
| `auth.set_password` | a conta | nome, link, horas | reset ligado |
| `auth.password_changed` | a conta | quando | reset ligado |
| `auth.email_confirmation` | a conta | link, horas | confirmação ligada |
| `auth.account_exists` | o dono | links de login e de reset | confirmação ligada |
| `auth.email_change` | o endereço novo | link, horas | troca ligada |
| `auth.email_change_requested` | o endereço atual | o novo, mascarado | troca ligada |
| `auth.email_changed` | o endereço antigo | o novo, mascarado | troca ligada |
| `auth.sso_linked` | a conta | o provedor | confirmação e SSO ligados |

- Os templates são `auth/mail/<nome>.html.j2` e `.txt.j2`, em inglês, sobre o layout do rwfw, embutidos no
  mod-auth (seção 2). O app troca o texto ou o idioma sobrescrevendo o arquivo. Cada um diz o prazo do link e
  "If it was not you, ignore this email; your password stays the same" onde cabe.
- Os links são absolutos, do `app.url` (o R22 já monta assim) ou do `auth.links`. Nunca do `Host` do pedido: o
  envenenamento do link pelo cabeçalho fica de fora por construção.
- O endereço mascarado mostra a primeira letra e o domínio (`n***@x.com`).
- O `preview()` de cada um usa dados de exemplo, para o `/__rwfw/mail`.

### 13. As respostas em JSON

As mesmas rotas aceitam JSON (`Content-Type: application/json`) e respondem JSON, sem redirecionar:

| Rota | Sucesso | Erros |
|---|---|---|
| `POST /auth/password/forgot` | 202 `{"status": "accepted"}` | 422, 429 |
| `GET /auth/password/reset/{token}` (com `Accept: application/json`) | 200 `{"purpose", "email", "expires_at"}` | 404 `{"error": "invalid_token"}` |
| `POST /auth/password/reset/{token}` | 200 `{"status": "password_changed"}` | 422 (senha), 404 (token), 429 |
| `POST /auth/register` (confirmação ligada) | 202 `{"status": "check_email"}` | 422, 429 |
| `POST /auth/email/confirm/{token}` | 200 `{"status": "confirmed"}`, com o cookie da sessão quando entrou | 401 (senha), 404, 429 |
| `POST /auth/email/resend` | 202 `{"status": "accepted"}` | 429 |
| `POST /auth/email/change` | 202 `{"status": "accepted"}` | 401 (senha), 422, 429 |
| `POST /auth/email/change/{token}` | 200 `{"status": "changed", "email"}` | 404, 409 (em uso) |

O JSON segue a isenção de CSRF que já existe (o preflight do CORS protege o `application/json`). Um front
separado aponta os links dos e-mails para as próprias telas com `auth.links` e chama essas rotas.

### 14. O comando de suporte

`rwfw auth send-reset <e-mail>` (no app, `__rwfw auth:send-reset`): procura a conta, manda o link de
redefinição (conta com senha) ou de definir senha (conta sem senha e sem SSO) e imprime "Queued a reset link to
a***@x.com (mail <id>); the worker sends it." Recusa a conta só de SSO (salvo `password_reset_for_sso`), o
e-mail sem conta e o app com `auth.password_reset` desligado. O admin nunca escolhe nem vê a senha.

### 15. Os apps que atualizam

- A migration não preenche `email_verified_at`. **O boot avisa**, com a confirmação ligada, quantas contas
  criadas antes da migration estão sem a marca, uma vez por boot ("12 accounts created before email
  confirmation existed have no confirmed email: see UPGRADING"). A conta é pela data em que a migration rodou.
- O UPGRADING dá o SQL de cada caso: marcar as antigas como confirmadas (`email_verified_at = created_at`),
  marcar as de SSO cujo provedor confirmou, copiar de uma tabela do app (o lettrebox tem
  `email_verifications.verified_at`), ou deixar vazio para que cada um confirme no próximo login (com
  `required`, a página de pendência manda o link).
- O UPGRADING diz o link "Forgot your password?" que o login sobrescrito precisa ganhar, e que a cópia de
  `auth/login.html.j2` e `auth/register.html.j2` pode ser apagada para usar a do módulo.

### 16. O `rwfw new app`, o dogfood e o desktop

- **O app novo** sai com `password_reset: true`, `email_confirmation: required` e `email_change: true` no
  `development.yaml` e no `production.yaml`. Com isso ele tem Mailables, e o boot de produção pede o transporte e o
  `app.url`, que o `production.yaml` já traz comentados; a mensagem do boot passa a dizer quais recursos pedem
  o e-mail ("mail has no transport: auth.password_reset and auth.email_confirmation send mail; set
  mail.transports or turn them off"). O app de SQLite (o desktop) sai com tudo desligado.
- **O dogfood** liga os três, com os testes de fluxo em `crates/rwfw-app/tests/auth_password.rs`,
  `auth_confirmation.rs` e `auth_email_change.rs`, e o e2e do cadastro muda (`e2e.rs:1708` deixa de esperar
  "Email already taken").
- **O desktop** sobe com a config dele, onde os recursos ficam desligados; o `attach_app` olha só os Mailables
  ligados.

### 17. Os testes do app

- `UserFactory` cria a conta confirmada por padrão; `.unverified()` deixa sem a marca. O `ensure_admin_user`
  (o `rwfw auth create-admin` e o `seed_user` dos e2e) também cria confirmada.
- O link sai do e-mail que o worker mandou: `app.jobs().run_due()` e `app.mail().last_to(e-mail)
  .link_containing("/auth/password/reset/")`. Os dados `sensitive` saem do job depois do envio, então
  `assert_queued` vem antes do `run_due()`.
- Os limites e o relógio do teste valem como no R21 (`from_ip`, `travel`, `assert_limited`).

### 18. O guia e o resto da documentação

- **AUTH.md:** as seções novas (reset, definir senha, confirmação e os três modos, troca de e-mail, JSON e
  `auth.links`, o SSO e o pré-sequestro, os limites, os e-mails e como trocar o texto, o comando).
- **MODULES.md:** `Module::templates()` e o `embed_templates!`, a ordem das camadas.
- **MAIL.md e JOBS.md:** a chave `when`, o `MailSendError::Off` e o `Delivery::expire_after`.
- **TESTING.md:** o `UserFactory::unverified()` e o teste de ponta a ponta do reset.
- **DISTRIBUTION.md:** o mod-auth não depende mais da cópia dos templates na imagem.
- **CHANGELOG, UPGRADING, ROADMAP** e a skill `rwfw-mail` (e a de módulos, para o embed).

## Mensagens

| Situação | Texto |
|---|---|
| pedido de reset | If an account uses this email, we sent a link to reset its password. The link works for 60 minutes. |
| link inválido | This link is invalid or has expired. |
| senha trocada | Your password was changed. Sign in with the new one. |
| cadastro com confirmação | Check your email: we sent a link to continue. |
| pendência | Confirm your email: we sent a link to a***@x.com. |
| reenvio | If this email needs confirming, we sent a new link. |
| confirmado | Your email is confirmed. |
| outra sessão | You are signed in as x@y. Sign out to confirm the other account. |
| troca pedida | We sent a link to the new address. The change happens when you open it. |
| troca feita | Your email is now n@x.com. |
| conta só de SSO na troca | Your account signs in with SSO; its email comes from the provider. |
| SSO sem e-mail confirmado sobre conta local | An account already uses this email. Sign in with its password first. |
| limite | Too many reset requests. Try again in 12 minutes. |
| boot sem transporte | mail has no transport: auth.password_reset and auth.email_confirmation send mail; set mail.transports or turn them off |
| boot com contas antigas | 12 accounts created before email confirmation existed have no confirmed email: see UPGRADING |

## Onde o código mora

- **rwfw-core:** `mail/job.rs` e `jobs/registry.rs` (o `when` e o filtro do boot), `mail/send.rs`
  (`MailSendError::Off`, `Delivery::expire_after`), `view/renderer.rs` (a camada dos módulos), `module.rs`
  (`Module::templates`), `auth.rs` (`CurrentUser`, `SignedIn`, `Verified`, `revoke_sessions`, o modo
  `required` nas checagens, a busca sem maiúsculas no `ensure_admin_user`), `config.rs`
  (`email_confirmation()`), `testing/user.rs` (`.unverified()`).
- **rwfw-macros:** a chave `when` em `mailable.rs` e `job.rs`; `embed_templates!`.
- **mod-auth:** `config.rs`, `limits.rs`, `mail.rs` (os nove Mailables), `jobs.rs` (`auth.link_request`),
  `tokens.rs` (criar, conferir, gastar, limpar), `links.rs` e `accounts.rs` (a API pública), as rotas em
  `routes/password/`, `routes/email/` e o `register.rs`, `repositories/oauth_repo.rs` (o SSO), a migration, e
  `web/templates/{password,email,mail}/`.
- **rwfw-cli:** `new_app` (a config nova, sem a cópia dos templates), `new_module` (o `fn templates()`), o
  `rwfw auth send-reset`.
- **rwfw-tauri:** o `attach_app` olha os Mailables ligados.

## Alternativas descartadas

- **Feature Cargo no mod-auth** para os e-mails: a feature vale para o binário inteiro, e o desktop do mesmo
  app herdaria o Mailable e seria recusado.
- **O app fornece o envio** (um `AuthMailer`): cada app reescreveria os mesmos e-mails, e o mod-auth não teria
  um fluxo pronto.
- **O CLI copiar as páginas e os e-mails para o app:** os apps existentes copiariam à mão, e um template de
  e-mail esquecido pararia o boot.
- **Token sem estado** (HMAC com a impressão da senha, como Rails e Django): não dá para revogar um token
  sozinho nem amarrar ao e-mail de destino, e a troca de e-mail e o "um vivo por vez" ficam difíceis. A tabela dá
  uma regra só para os quatro propósitos e serve ao R34.
- **Código numérico em vez de link:** precisa de limite de tentativas e prazo curto, e pode ser repassado por
  telefone a um golpista. O link com POST resolve o leitor de link. O código fica para depois (R34).
- **Tirar o token da URL com um redirecionamento** (Django): pede uma sessão de visitante. A página do token
  leva `no-referrer`, `no-store` e nenhum recurso de terceiros, e o token morre no uso e no prazo.
- **Mandar e-mail ao endereço sem conta** ("esse endereço não tem conta"): o app passaria a mandar e-mail a
  qualquer endereço digitado.
- **Entrar logado depois do reset:** escolha 4.
- **Barrar o login até confirmar:** escolha 3; a sessão restrita deixa a confirmação usar a sessão.
- **Mover o cadastro inteiro para o worker** para igualar o tempo até o último INSERT: o Argon2 domina a
  resposta, e a conta criada mais tarde complicaria o primeiro admin e o fluxo do formulário.
- **Uma migration que marca todas as contas como confirmadas:** escolha 8; uma conta pré-sequestrada passaria
  como confirmada.
- **Limpar os tokens por um schedule:** obrigaria worker a todo app com o mod-auth; a limpeza oportunista basta.

## Fora do R22a

- A troca de senha logado (uma página de configurações) e "sair de todos os aparelhos": o `revoke_sessions` fica
  pronto para eles.
- O link mágico e o código numérico: R34.
- O idioma por usuário: os e-mails saem no idioma dos templates do app até o item de i18n.
- Apagar as contas nunca confirmadas depois de N dias.
- MFA; o reset não pula um segundo fator que ainda não existe.
- Os componentes e os assets de um módulo vindo do registro.
- A confirmação por código antes de criar a conta (o fluxo do Coffrebox).

## Release

Para a 0.1.0-alpha.24. As mudanças que quebram:

- `CurrentUser` ganha `email_verified` e passa a `#[non_exhaustive]`: quem o monta usa `CurrentUser::new`.
- O login, o cadastro e o SSO procuram o e-mail sem diferenciar maiúsculas.
- O SSO deixa de ligar uma identidade com e-mail não confirmado pelo provedor a uma conta local existente.
- O `rwfw new app` deixa de copiar os templates do mod-auth.
- Com a confirmação ligada, o cadastro deixa de entrar logado e de dizer "Email already taken".
- `rwfw auth create-admin --update-password` derruba as sessões do admin.
- A migration `202612180001` precisa rodar antes da versão servir (o `find_current_user` lê a coluna nova).

## Testes

**Core:**

- um Mailable e um job com `when` falso não entram no registro, no check de transporte, de `app.url` e de
  template, nem no `attach_app`; `send_in` devolve `Off`; com `when` verdadeiro, tudo como hoje;
- a camada dos templates de módulo: o app sobrescreve; o disco do módulo vence o embed; o boot acha os
  `route('…')` dos templates embutidos; o `template_names` lista os dois;
- `revoke_sessions` com e sem `keep`;
- `required`: o `CurrentUser`, o `require_auth`, o `require_permission` e o `authorize` mandam à pendência (303)
  ou respondem 403 JSON; `SignedIn` aceita; `Verified` recusa sem a marca nos três modos;
- `Delivery::expire_after`;
- o `UserFactory` confirmado por padrão e `.unverified()`.

**mod-auth (no dogfood):**

- reset de ponta a ponta: o pedido responde igual com e sem conta (mesmo `Location`, mesmo corpo); o job manda
  só com conta; o GET não gasta o token; a senha fraca não gasta o token; a nova senha entra e a velha não; as
  sessões caíram; o mesmo link de novo falha; o link vencido falha (`travel`); o token antigo morre quando sai
  um novo; os contadores do login foram zerados; o aviso `password_changed` saiu;
- reset de conta só de SSO: nada sai (e sai com `password_reset_for_sso`); de conta sem senha e sem SSO: sai o
  link de definir senha;
- o token nascido antes de uma troca de e-mail não vale depois dela;
- a busca sem maiúsculas acha `Ana@x.com` por `ana@x.com`; duas contas que só diferem nas maiúsculas: nenhuma;
- os limites do pedido contam com e sem conta; o throttle de 60 s descarta o segundo pedido;
- `send_set_password`: a conta sem senha recebe o link; a página diz "Set your password"; o e-mail fica
  confirmado; a conta com senha recebe `HasPassword`;
- cadastro com `required`: a resposta, o corpo e a ausência de `Set-Cookie` são iguais com e sem conta; o dono
  recebe `account_exists`; a conta nova recebe o link; o Precognition não diz "em uso";
- cadastro com `off`: como hoje;
- confirmação: o GET não gasta; logado como o dono, o botão confirma; sem sessão, a senha errada não gasta o
  token e a certa confirma e entra; logado como outro, não confirma; as outras sessões caíram; o reenvio respeita
  os limites e não aceita outro e-mail logado;
- `required`: uma rota protegida manda à pendência e a pendência, o reenvio e o logout funcionam;
- troca de e-mail: a senha errada falha e conta no limite; o e-mail em uso responde igual e não manda nada ao
  novo; o link precisa da sessão do dono; a troca grava a marca, derruba as outras sessões e avisa o antigo; o
  reset cancela a troca pendente;
- SSO: o usuário novo com e-mail confirmado nasce confirmado; o provedor sem e-mail confirmado não liga a conta
  local; com a confirmação ligada, a conta local sem a marca é tomada (senha vazia, sessões caídas, aviso); com
  `off`, liga como hoje;
- JSON: cada linha da tabela da seção 13;
- `auth.links` com URL própria vai no e-mail; um valor sem `{token}` para o boot;
- `rwfw auth send-reset` com conta com senha, sem senha e só de SSO;
- o boot avisa as contas antigas sem a marca;
- a página do token leva `Referrer-Policy: no-referrer` e `Cache-Control: no-store`.

**CLI e smoke:** o app novo sobe em dev com o Mailpit e manda o reset; o app gerado não tem mais a cópia dos
templates do mod-auth e o login renderiza pelo embed; o `rwfw new module` gera o `fn templates()`.

**e2e:** o reset no navegador (pedido, e-mail no transporte `memory`, página, nova senha, login), e o e2e do
cadastro ajustado.

## Pronto quando

- O gate da CI passa (fmt, clippy, testes no SQLite e no Postgres, `testing,ses`, vendor, e2e, Windows, smoke).
- Os testes acima existem e passam.
- O app gerado em produção, com `mail.transports` e `app.url`, manda o reset; sem eles, para com a mensagem
  nova; o desktop sobe.
- AUTH, MODULES, MAIL, JOBS, TESTING, DISTRIBUTION, CHANGELOG, UPGRADING e ROADMAP estão atualizados.
