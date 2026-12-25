# R34: link por e-mail (login, convite sem senha e convidado)

Status: revisada em 25/12/2026. O Bruno respondeu as três entrevistas, mas **ainda não aprovou o texto**. O código da
parte 1 começou por ordem dele ("seguirem tudo o que for recomendado em caso de duvida", 25/12, 02h19). A publicação
espera a aprovação. As escolhas que ele não viu estão em "Para o Bruno rever". Depende do R21 (limites), do R22 e do R22a (e-mail,
tokens e links do mod-auth) e do R33 (autorização por recurso), todos prontos. A spec é curta, por escolha do Bruno: o
detalhe fica no código e nos testes.

Sai em duas versões, com uma aprovação só: a **parte 1** (login por link e convite sem senha) e a **parte 2**
(convidado).

## Em uma página

```yaml
auth:
  login_link: true           # desligado por padrão; não depende de password_login
  login_link_ttl: 900        # segundos, de 300 a 3600
  invites: true              # passa a valer também sem senha, com login_link
  guest_link_ttl: 259200     # 3 dias, de 3600 a 604800
  guest_session_ttl: 604800  # 7 dias, de 3600 a 2592000
  guests: true               # desligado por padrão
  guest_links_per_email: 10     # por dia, de 1 a 1000
  guest_links_per_inviter: 200  # por dia, de 1 a 100000
```

```rust
// Parte 1. Convite sem senha: o app cria a conta, dá o papel e manda o convite na mesma transação.
let user_id = accounts::create_without_password(&tx, &name, &email).await?;
links::send_invite(&state, &tx, user_id).await?; // sem password_login, o link aceita e entra

// Parte 2. Convidado: uma concessão num recurso, para um e-mail, com data de fim.
let grant = guests::invite(&state, &tx,
    GuestInvite::new(&participation, ParticipationRole::Companion, "ana@example.com")
        .name("Ana")
        .title("Viagem a Lisboa")               // na página do link e no assunto
        .expires_at(trip.ends_at)               // obrigatório, até 365 dias à frente
        .opens(format!("/participacoes/{id}"))  // para onde o link leva; sem segredo
        .invited_by(host.id)                    // quem convida, para o limite de envios
        .context(json!({ "host": host.name })), // o que o template do app lê
).await?;

// A conta limitada a uma coisa é a mesma concessão, presa a uma conta que já existe:
GuestInvite::for_account(&request, ProjectRole::Approver, approver_id)

// O convidado só existe nas rotas marcadas. O handler é o de sempre.
Router::new().route("/participacoes/{id}", get(show).post(fill)).guests()

async fn fill(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Html<String>, AppError> {
    let p = authz.find::<Participation>(&db, id, ParticipationAction::Fill).await?;
    let actor = authz.actor(&db, &p, ParticipationAction::Fill).await?;
    // Actor::User(id) ou Actor::Guest(Guest { grant, email, name, account })
}

guests::revoke(&tx, grant.id).await?; // a requisição seguinte já nega
```

- **Login por link.** Quem tem conta pede um link, abre o e-mail e aperta um botão. Vale 15 minutos e uma vez.
- **Convite sem senha.** Num app sem senha, a pessoa aceita o convite e já entra.
- **Convidado.** Quem não tem conta recebe uma **concessão**: um papel do R33 num recurso, com data de fim. O link do
  e-mail vale uma vez e abre o acesso naquele navegador por 7 dias. O convidado nunca é um usuário.
- **Conta limitada a uma coisa.** É a mesma concessão, presa a uma conta. Abre só aquele recurso, sem abrir a sessão.
- **Um link nunca age sozinho.** Abrir mostra. Só o botão, um POST com CSRF, gasta e entra.

## Escolhas do Bruno (25/12/2026)

1. O R34 cobre o login por link, o convite sem senha, o convidado sem conta e a conta limitada a uma coisa. O código
   numérico fica fora. A confirmação de um ato forte por um e-mail novo fica com o app.
2. O link do convidado é de uso único. O primeiro clique abre o acesso naquele navegador, e um botão manda outro link
   ao mesmo e-mail.
3. Prazos padrão: link de login 15 minutos; link do convidado 3 dias; acesso do convidado 7 dias. O app ajusta cada um
   numa faixa. A concessão sempre tem data de fim.
4. Conta com senha e e-mail nunca confirmado: o link não entra direto. A página pede a senha, ou deixa criar uma nova.
   Nenhuma senha se apaga sozinha (a escolha 9 do R22a continua).
5. Na primeira versão o convidado usa páginas, listas, formulários e envio de arquivo. Atualização ao vivo, sockets e
   jobs em nome dele ficam para depois.
6. Duas versões: a parte 1 com as pendências pequenas da alpha.33, e depois a parte 2.
7. Com uma conta logada, vale a conta. Onde ela não tem permissão, vale o convite. Se o convite é de outro e-mail, a
   página mostra os dois e oferece sair da conta antes de abrir.
8. Num app sem senha, a conta que guarda uma senha nunca confirmada recebe o aviso e o botão "Entrar e descartar a
   senha antiga".
9. O convite sem senha fica, mesmo sem uso hoje no clia studio e no TripHosts.

### Para o Bruno rever

Escolhas do agente, com o motivo. Cada uma pode mudar antes da publicação.

- **Conta só de SSO não entra por link**, sem chave para liberar: o link passaria por cima do provedor.
- **Entrar por link apaga a ligação de SSO que o provedor não confirmou.** Estende a escolha 9 do R22a, e só pesa em
  app com `require_verified_email: false`.
- **Falta decidir: a senha nova de uma conta já confirmada não apaga uma ligação de SSO que o provedor não confirmou.**
  É a regra da escolha 9 do R22a, que só vale quando a conta ganha a marca. Em app com `require_verified_email: false`,
  quem ligou um provedor à conta de outra pessoa continua entrando depois que ela troca a senha. Recomendo apagar também
  nesse caso; não mudei, porque a escolha é sua.
- **O portão do app** (recusar uma conta bloqueada em toda porta) ficou para o R39: nenhum app usa hoje.
- **O quarto convite em 24 horas para a mesma conta dá erro**, também nos apps com senha.
- **Limites:** os números da tabela da parte 1, 10 convites por dia por caixa e 200 por quem convida, e a concessão de
  até 365 dias.
- **O convite do clia studio e o link do comprador do TripHosts ficam nos apps.**
- **Quem saiu da organização não volta pelo convite.** Conta conectada que não é membro, com um convite para uma coisa
  de lá, vale só como convidado naquela página: os papéis antigos dela não respondem.
- **"Sair da conta e abrir" encerra a sessão do app, não a do provedor de SSO**: encerrar a do provedor levaria a pessoa
  para fora da página do convite.
- **A chave `auth.guests` existe** porque o e-mail do convite precisa saber no boot se está ligado. Ligada, pede
  `RWFW_SECRET_KEY` em todo ambiente que não seja desenvolvimento ou teste.

## O que acontece hoje

- **Tokens.** `auth_tokens` guarda só o SHA-256, a finalidade, o usuário (opcional), o e-mail, um `data` e o prazo. O
  `find` lê sem gastar e o `spend` gasta com um `DELETE .. RETURNING`. Ficam 3 vivos por finalidade e dono, e o quarto
  apaga o mais velho (`auth/tokens.rs`).
- **Pedidos.** O "Esqueci a senha" conta por IP e por e-mail, enfileira o job `auth.link_request` e responde igual com
  e sem conta. As páginas de token têm `no-referrer` e `no-store`.
- **Sem senha, quase nada liga.** Com `password_login` desligado, o reset, o convite e a troca de e-mail desligam
  (`auth/config.rs:208-212`). O convite de hoje só serve para escolher uma senha.
- **Entrar.** `create_session` é chamada em cinco lugares do mod-auth, é pública no core, e os apps a chamam direto. A
  sessão não guarda como a pessoa entrou.
- **Só existe conta ou ninguém.** `Principal` tem `Anonymous` e `User`. A sessão exige uma linha em `auth_users`.
- **Nos apps.** O clia studio tem um login por link provisório e o link do pedido: a pessoa tem conta, e o link abre
  só um pedido, porque o e-mail pode ser encaminhado. O TripHosts decidiu que quem compra e quem acompanha entram sem
  conta. O link do comprador já está sendo feito no app e fica lá. O do acompanhante é da entrega 4, e é o caso daqui.

## Regras fixas

Valem para as duas partes e não são opção do app.

- **GET e HEAD nunca gastam, nunca entram e nunca gravam.** Leitores de e-mail e antivírus abrem links.
- **A aba que pediu nunca entra sozinha.** A sessão nasce só no navegador que aperta o botão.
- **O banco guarda só o hash.** O token só aparece no e-mail e no endereço da própria página, que tem `no-referrer` e
  `no-store`. Ele nunca vai para `return_to`, log ou outro endereço.
- **A resposta de um pedido não revela nada.** É igual com e sem conta, porque quem procura é o job.
- **Pedido de quem não entrou nunca manda e-mail a endereço sem conta** (a regra do R22a). O convidado recebe porque
  alguém do app o convidou.
- **Todo jeito de entrar do mod-auth passa por uma função só.**

## Parte 1: login por link

### Pedir

- `auth.login_link` liga o recurso. Desligado, as rotas respondem 404. A página de login ganha "Receber um link por
  e-mail"; sem senha e sem SSO, é a única forma.
- `POST /auth/link` conta os limites, enfileira o pedido e mostra sempre a mesma frase: "Se houver uma conta, mandamos
  um link. Se você pediu há pouco, use o último e-mail." O `return_to` local, validado, viaja no `data` do token.
- Com 3 links de login vivos, o job não manda nada nem apaga link. Assim, quem pede sem parar não tranca a dona: ela
  entra por qualquer um dos três.

### Abrir e entrar

- `GET /auth/link/{token}` mostra "Entrar como ana@example.com". Com outra conta logada, mostra as duas e pede para
  sair antes, como a confirmação de e-mail já faz.
- `POST /auth/link/{token}` gasta o token numa transação, confere que o e-mail do token ainda é o da conta, e entra.
  Usar um link apaga os outros links de login da conta. Sem `return_to`, leva a `/home`, como as outras entradas.
- Link vencido, usado ou inventado dá a mesma página 404, com o formulário de pedir outro.

### Conta só de SSO

- Não entra por link: passaria por cima do bloqueio e do segundo fator do provedor. Recebe um e-mail com o nome do
  provedor, com texto próprio, e a tela é a mesma.
- "Só de SSO" é a conta com uma identidade de um provedor **ligado hoje**, que **confirmou** o e-mail, e sem senha que
  sirva para entrar. Com `password_login` desligado, nenhuma senha serve.
- Enquanto a conta não tem a marca, só vale como confirmada a identidade cujo e-mail é o da conta: um estranho pode
  criar a conta por SSO e trocar o e-mail no provedor por um dele, confirmado.
- Entrar por link pela primeira vez apaga as identidades não confirmadas, sem exceção: com o link, elas deixam de ser o
  único jeito de entrar. Só pesa em app com `require_verified_email: false`.
- A conta `admin` entra por link. O reset por e-mail já dá o mesmo poder.

### Conta com senha e sem a marca de e-mail confirmado

Alguém pode ter criado a conta com o e-mail de outra pessoa e uma senha própria. Se o link só entrasse, a conta
ganharia a marca e a senha do estranho continuaria valendo.

- **Com `password_login` ligado**, a página do link não tem o botão de entrar. Ela pede a senha da conta, com o limite
  do login, ou oferece "Criar uma senha nova" ali mesmo: a nova troca a antiga e as outras sessões caem.
- **Com `password_login` desligado**, a senha guardada não serve para entrar. A página avisa que a conta tem uma senha
  antiga nunca confirmada, e o botão é "Entrar e descartar a senha antiga".
- O login por senha ou SSO que estava no meio do caminho não cria sessão: confere de novo com a conta travada.
- A primeira entrada por link encerra os convites vivos da conta, com e sem senha.
- Nos dois casos a conta ganha a marca (`accounts::proved`) e entra. A identidade de SSO que um estranho tenha ligado
  cai junto.
- **Conta com a marca:** entra direto, sem chamar `proved`. Entrar no computador não derruba o celular.
- **Conta sem senha e sem a marca:** entra e chama `proved`.

### Limites

| Chave | Valor | Conta |
|---|---|---|
| `auth.link.ip` | 60 a cada 15 min | pedidos por IP |
| `auth.link.email_ip` | 3 a cada 15 min | pedidos por e-mail e IP |
| `auth.link.to` | 10 por hora | e-mails de login **enviados** por caixa |
| `auth.link.open` | 30 por minuto | POST das páginas de link, por IP |

- O balde da caixa é separado do `auth.mail.to`: pedidos de reset feitos por um estranho não calam o login. O job só
  conta depois de decidir que vai mandar, e antes de abrir a transação, porque no SQLite o pool tem uma conexão só. A
  transação trava a conta e confere de novo.
- As chaves são guardadas como HMAC, como as outras.

### Entrada única

- `mod_auth::entry::enter(state, conn, user_id, Method)` cria a sessão na senha, no cadastro, no SSO, na
  confirmação de e-mail, no link e no convite. `Method::Sso` leva o provedor e o `id_token`, que o logout usa.
- `auth_sessions` ganha `auth_method` e `authenticated_at`, que aceitam nulo, e `CurrentUser` os expõe como `Option`. O
  boot confere as duas colunas. O R39 (2FA) entra por aqui.
- `create_session` continua pública. O guia manda o app trocar para `enter`.

### Convite sem senha

- `auth.invites` passa a valer com `password_login` **ou** `login_link`. Com senha, só muda o limite de envios.
- Sem senha, o link leva a `/auth/invite/{token}`, com texto e chave de `auth.links` próprios. A página mostra quem
  convidou, quando o app diz (`links::send_invite_from`), e o botão "Aceitar e entrar". A página de senha passa a
  exigir `password_login`.
- O POST trava a conta e só entra se ela ainda não tem marca, senha nem SSO. Senão, manda pedir um link de login. O
  primeiro aceite grava a marca, e com isso os outros convites vivos param de valer.
- Com outra conta logada, a página pede para sair antes.
- O quarto convite em 24 horas para a mesma conta é recusado (`LinkError::TooMany`), com e sem senha. Se o convite
  vale menos que isso, conta o prazo dele.

### Pendências da alpha.33, na mesma versão

- Tirar as dependências sem uso: `axum-extra` e `tower-sessions` do rwfw-core, `chrono` e `serde_json` do rwfw-shared.
- O aviso de código morto (`Conflict::Tenant`) num app só de SQLite.
- O 403 do `require_permission` e o 415 do `#[input]` viram página de erro para o navegador.
- O `pages::error` do mod-auth ganha `code`.

## Parte 2: convidado

### Concessão, link e acesso

São três tabelas do core, porque são três prazos.

- **Concessão** (`rwfw_grants`): quem (e-mail, nome, idioma e, na conta limitada, `user_id`), o quê (tenant, tipo e id
  do recurso), o papel, quem deu (opcional: quem convida pode não ter conta), a data de fim, `revoked_at`, e o que o
  convite precisa para ser mandado de novo (título, `opens`, contexto).
  - Há **uma concessão não revogada por recurso e e-mail**. Convidar de novo, mesmo uma vencida, mantém o id, troca o
    papel e a data, e manda outro link. É assim que o app estende o prazo. Se a conta por trás muda, a antiga é
    revogada e nasce outra.
- **Link** (`rwfw_grant_links`): o hash, a concessão, o prazo de 3 dias e `used_at`. Um `UPDATE .. WHERE used_at IS
  NULL .. RETURNING` gasta. Usar um link marca os outros daquela concessão como usados.
- **Acesso** (`rwfw_guest_sessions`): o hash do cookie, a concessão e o prazo de 7 dias.

A faxina só apaga links e acessos de concessão vencida ou revogada há mais de 24 horas. Enquanto ela vive, a página sabe de quem era o
link velho, e quem volta semanas depois recebe a oferta de um novo.

**O cookie** é `__Host-rwfw_guest` (sem o prefixo no desenvolvimento), `HttpOnly`, `SameSite=Lax`, e dura até o fim da
concessão. Quem decide os 7 dias é a linha do acesso.

- **Um cookie, um e-mail.** Abrir o link de outro e-mail mostra os dois endereços e troca o convidado.
- **Valor novo a cada link aberto.** Ele leva as outras concessões do mesmo e-mail (até 20; sai a mais antiga), cada
  uma com o seu prazo, e o valor velho morre. Um cookie plantado não ganha nada.

### Convidar e mandar e-mail

- `guests::invite` grava a concessão, emite o link e enfileira o e-mail na transação de quem chama. O token só existe
  no e-mail. O app troca o texto substituindo o template do framework pelo caminho, como já faz com os do mod-auth; o
  template recebe o tipo do recurso, o título e o `context`.
- **Outros e-mails do app** (um lembrete, "mande seus documentos") levam um link com `guests::link(&mut ctx, grant_id)`,
  chamado no `context` do `Mailable`, dentro do worker. O token sai de um HMAC do e-mail com a concessão: as novas
  tentativas do mesmo e-mail dão o mesmo link. Na prévia, é um endereço de exemplo, sem gravar.
- `guests::resend`, `guests::revoke`, `guests::list(&db, &recurso)`, `guests::revoke_user(&tx, user_id)` e
  `guests::forget(&tx, &recurso)` completam a API. Ela fica no mod-auth, que tem as páginas; as tabelas e o motor ficam
  no core.
- **Limites de convite**, na transação e com a caixa travada: 10 envios por dia por caixa e 200 por dia por quem
  convida (`invited_by`; sem ele, vale só o da caixa), ajustáveis na config. Conta cada link emitido, também o de uma
  concessão revogada. Estourou, o app recebe um erro. No e-mail padrão, um
  nome com endereço de site não sai.

### Abrir

- `GET /auth/guest/{token}` mostra o título, o e-mail convidado e o botão "Abrir". `POST` gasta, grava o cookie e leva
  ao `opens`. Se aquele navegador já tem o acesso, e não há conta de outra pessoa logada, o link só leva ao recurso, sem
  gastar. Com outra conta logada, mostra as duas, também sem gastar.
- **Link usado ou vencido, concessão viva:** responde 410. "Mandar um link novo para a***@example.com". Vai sempre ao e-mail
  gravado, nunca a um digitado. No máximo 3 links vivos, 3 pedidos por hora e 10 por dia por concessão.
- **Conta de outra pessoa logada:** a página mostra as duas e oferece "Abrir e continuar na conta" ou "Sair da conta e
  abrir como ana@example.com".
- **Concessão revogada ou vencida:** 404, igual a um link inventado.

### Só nas rotas marcadas

`.guests()` marca um `Router`, como o `.verify_authorized()`. Fora dele o cookie nem é lido, e o convidado é anônimo.
Dentro dele, quando há um convidado:

- as concessões do cookie são lidas uma vez, antes do handler, e a revogação vale na requisição seguinte; `fresh()` as
  relê na conexão dada;
- uma resposta sem checagem de um recurso vira 500, em produção também. Contam `find`, `require`, `can`, `filter`,
  `can_many` e `can_on`. Não contam `anyone`, `can("x")` e `skip`;
- a resposta sai com `private, no-store`;
- quem chega sem conta e sem cookie vai a `/auth/guest`, e não ao login. A página diz "abra o link do seu e-mail" e
  tem o caminho do login para quem tem conta;
- quem chega com um acesso vencido vai à mesma página, no lugar do 401, do 403, do 404 e do login. Ela sabe de quem era
  o acesso e oferece um link novo.

### Quem responde: a conta ou o convidado

- **Para cada ação, responde a conta quando um papel dela permite a ação. Se falta papel (404 ou 403), responde a
  concessão.** O não do `refine` da conta é final. As duas nunca se somam: cada checagem tem um ator só.
- `authz.actor(&db, &recurso, ação)` diz quem respondeu. É o que o app grava no registro dele.
- O filtro segue a regra: as linhas da conta, mais as da concessão em que a conta não tem papel para a ação.
- `Principal` ganha o caso `Guest`, e `Principal::user_id()` dá `None` para ele. No `refine`, `Who::user_id()` dá a
  conta da concessão, quando há uma: um corte como "quem criou não aprova" continua valendo pelo link.
- O convidado nunca é `CurrentUser` nem admin. Uma conta que ainda não confirmou o e-mail conta como ninguém.
- Sair da conta apaga também o cookie de convidado, por causa do computador dividido. O convidado tem o seu "Sair".

### Alcance

- A concessão é dada num tipo **sem `PARENT`**, como os vínculos do R33, e vale nele e nos filhos. O motor usa a subida
  à raiz e o cache que já existem.
- Não sobe, e **não passa pelo `.inherit`**: um convidado da viagem não ganha as participações.
- Um tipo que precisa de convidado próprio é raiz, e recebe os papéis de cima pelo `.inherit`, que pede uma tabela do
  app (`Memberships::table`), mesmo sem linhas, e leva só os papéis diretos do tipo de cima. No TripHosts, a
  participação é raiz e herda os papéis da viagem, e os documentos são filhos dela.
- O papel é um papel da `Policy` do tipo. O `refine` e o `refine_sql` valem para o convidado como para qualquer um.

### O que o convidado usa na primeira versão

| Ponto | Convidado, numa rota marcada |
|---|---|
| Handler com `Authz` (`find`, `require`, `can`, `filter`, `access`) | sim |
| `#[input]` com `can_on` ou `anyone` | sim; sem a ação, 403 |
| `#[input]` com `authenticated` ou `can("x")` | não |
| Envio direto de arquivo | sim: o bilhete guarda o convidado, com o teto de um usuário |
| Template | `guest.email` e `guest.name`; `auth` continua nulo |
| Canal, stream e socket | não |
| Job | roda sem pessoa; o app passa o id da concessão nos argumentos |

### Tenant e RLS

- A concessão guarda o tenant do recurso, e a checagem compara os dois. Num app com tenant, o tipo que recebe concessão
  declara `tenant()`; sem ele, o `invite` recusa.
- `member::<R>()` nega o convidado com 404, salvo numa rota marcada: ali ele passa com uma concessão viva naquele
  tenant. O escopo fica com o tenant e sem usuário, e a exigência de checagem cobre o que a RLS não corta.
- Um resolver próprio do app lê as concessões por `auth.grants()`, para achar o tenant antes de ler uma linha.
- Conta conectada que não é membro e passa só pela concessão fica fora do pedido: `member` faz isso sozinho, e o
  resolver do app diz com `Scope::guest_only()`.
- As três tabelas não têm RLS, como as outras `rwfw_*`, e entram nas exceções do `tenant_guard`.

### A conta por trás da concessão

- Com `for_account`, o e-mail sai da conta no convite e em cada envio. Abrir e mandar de novo conferem que a conta
  existe e tem o mesmo e-mail, e a leitura das concessões confere o mesmo a cada requisição.
- Reset de senha, troca de e-mail e desfazer a troca fecham os links e os acessos de convidado daquela conta.
- A concessão **não** acompanha os papéis da conta. Quem tira a pessoa do projeto revoga na mesma transação, ou o
  handler relê o papel com o `user` do `Actor`. O guia diz isso.

### Revogar, apagar e o que o link prova

- Revogar fecha os links e os acessos. A linha da concessão fica, com o id, para o registro do app.
- Quem apaga o recurso chama `guests::forget` na mesma transação: ela apaga as concessões, com nome e e-mail. O guia
  recomenda `Uuid` para recurso com convidado, e servir arquivo pelo `respond`, não por URL assinada.
- O link prova que alguém com acesso àquela mensagem apertou o botão. Não prova quem é a pessoa. O registro do aceite
  (quem, quando, IP, versão do texto) é do app e deve ser copiado na hora.

## Migrations

- **Parte 1 (mod-auth):** `auth_method` e `authenticated_at` em `auth_sessions`, nos dois bancos. O token de login não
  pede migration.
- **Parte 2 (core):** as três tabelas, para Postgres e SQLite. O bilhete do upload não pede migration.

## Harness

- `app.sign_in_by_link(email)` percorre o pedido, o e-mail e o botão.
- `app.guest(&recurso, papel)` cria a concessão, põe o cookie no cliente do teste e devolve a concessão.
- `assert_filter_matches_guest` compara o filtro e a checagem para convidados, com e sem conta.

## Fora do R34

- O código numérico, a opção de exigir o mesmo navegador e o login por link em conta só de SSO.
- Um portão do app que recusa a entrada de uma conta: nenhum app usa hoje. Entra no `enter`, com o R39.
- O app abrir o acesso do convidado sem o e-mail (`guests::open`), e a concessão num tipo do meio da cadeia.
- O convidado em canais, streams, sockets e jobs, e o convidado que vira conta.
- A trilha de auditoria do framework, a CLI de concessões e o painel.

## Release (UPGRADING)

- **Parte 1.** `login_link` nasce desligado.
  - `Purpose`, `LinkKind` e `jobs::Request` ganham casos e viram `#[non_exhaustive]`: um `match` do app ganha o `_`.
  - Suba o worker antes do web: um worker velho não lê o pedido novo.
  - O quarto convite em 24 horas passa a dar erro: quem tem um botão de reenviar trata `LinkError::TooMany`.
  - Quem chama `create_session` troca por `enter`. Quem copiou o mod-auth copia também a migration da sessão.
  - **clia studio:** troca só o `login_links`. Os links vivos morrem em 15 minutos: basta pedir outro. O convite dele
    fica no app, porque a conta nasce no aceite, e passa a abrir a sessão pelo `enter`. Criar `/home`, que leva ao
    `/inicio`.
- **Parte 2.** Nenhuma rota abre sozinha: só existe convidado onde o app marca a rota e cria uma concessão.
  - Antes, o app sobe à alpha.33 e declara só o tipo do convite, com `Policy`, `Load` e `Memberships::framework()`, ou
    `Memberships::table` se ele herda. O resto do R33 pode esperar.
  - **clia studio:** pedido novo usa `for_account`; pedido aberto termina no link antigo, e a tabela sai quando o
    último fechar. A versão se lê a partir do pedido. Muda para o cliente: outro aparelho pede outro e-mail. O segundo
    e-mail da decisão continua no app.
  - **TripHosts:** o acompanhante nasce como concessão, na entrega 4. O comprador, o aceite e o código para dinheiro
    ficam no app.

## Testes

- **Login:** GET e HEAD dez vezes não gastam; vinte POSTs juntos abrem uma sessão só, nos dois bancos; cada
  finalidade é recusada nas rotas das outras; o token não aparece em log nem em outro endereço.
- **Respostas iguais:** com conta, sem conta, conta de SSO e o quarto pedido seguido.
- **Senha plantada e SSO plantado:** não entram depois do primeiro link, com `password_login` ligado e desligado.
- **Limites:** mil pedidos de reset não calam o login; dez pedidos de um estranho, e a dona pede 20 minutos depois e
  recebe.
- **Convite sem senha:** aceita e entra; o segundo convite vivo não entra; o convite de quem já entrou por link também
  não; o quarto em 24 horas é recusado.
- **Convites e e-mails do app:** os dois limites, com convites juntos e com revogar no meio; três tentativas do mesmo
  e-mail dão um link só; convidar de novo uma concessão vencida.
- **Convidado:** o segundo POST do mesmo link não entra; o link de um mês atrás oferece outro; o acesso vencido leva a
  `/auth/guest`; o valor velho do cookie não abre nada; o link de outro e-mail troca o convidado.
- **Isolamento:** dois convidados na mesma viagem não se veem; a concessão no filho de uma herança não abre o pai; o
  filtro concorda com a checagem; numa rota sem marca o convidado é anônimo; numa rota marcada, com `member` e só
  `anyone`, 500.
- **Conta e convidado juntos:** a conta que só lê e a concessão que preenche; o `refine` da conta que nega; o `Actor`
  de cada um; o link reaberto com outra conta logada mostra as duas; sair da conta fecha o convidado.
- **Conta por trás:** e-mail trocado, conta apagada e reset cortam o link; "quem criou não aprova" vale pelo link.
- **Fim:** revogar e vencer negam na requisição seguinte; `forget` e um id reciclado; outro tenant nega.
- **Upload:** o bilhete de um convidado não serve a outro, e o teto vale.
- **Goldens do R38:** com `login_link` desligado, as páginas de hoje não mudam.

## Etapas

Parte 1:

0. **Esqueleto (eu).** As chaves da config, `Purpose::Login`, a assinatura do `enter`, a migration e as rotas vazias.
1. **A (eu, por ser autenticação).** O `enter`; pedir, abrir e entrar; a conta sem a marca; os limites.
2. **B.** O convite sem senha, as páginas, os e-mails e os textos em `en` e `pt-BR`, `auth.links`,
   `sign_in_by_link` e o demo.
3. **C.** As pendências da alpha.33, o `docs/AUTH.md`, a skill `rwfw-auth`, o CHANGELOG e o UPGRADING.

Parte 2:

0. **Esqueleto (eu).** As tabelas, `Principal::Guest`, `Actor`, `GuestInvite`, `.guests()` e as assinaturas.
1. **D (eu).** O cookie, o acesso, o link (também o `guests::link`), a conta por trás, revogar, a faxina e os limites.
2. **E.** O motor: a concessão na checagem, no filtro, no `can_many` e no cache; o `#[input]`, o tenant e o upload.
3. **F.** O harness, o demo com um convidado, o e-mail, as páginas, os textos, o guia, a skill, o CHANGELOG e o
   UPGRADING.

Eu reviso o diff de cada etapa. O gate é o de sempre, uma vez por versão.

## Pronto quando

- **Parte 1:** no demo, uma conta sem senha entra por link e por convite, e a página da senha plantada aparece.
- **Parte 2:** no demo, um convidado abre o link, preenche um formulário, manda um arquivo e não vê o que é dos
  outros; revogado, a requisição seguinte já nega.
- O gate passa nas duas.
