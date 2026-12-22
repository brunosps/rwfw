# R26 — Notificações: e-mail e sininho ao vivo, com opt-out

Status: pronta em 21/12/2026, saiu na 0.1.0-alpha.28; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada em 21/12/2026 (reescrita depois da revisão adversarial). Depende
do R19 (fila), do R22 (e-mail), do R23 (canais) e do R24 (eventos), prontos na 0.1.0-alpha.27.

Os levantamentos, as revisões e as resoluções estão em `~/trabalho/rwfw/r26/`: `pesquisa-codigo.md`,
`levantamento-apps.md`, `pesquisa-referencias.md`, `revisao-{fatos,codigo,falhas}.md` e `resolucoes.md`. As escolhas
do Bruno estão em `escolhas.md`.

## Em uma página

Uma notificação é uma struct com `#[notification]`, no `notifications.rs` do módulo. Ela diz por quais canais sai e
o que cada canal mostra:

```rust
// crates/modules/shop/src/notifications.rs
#[derive(Serialize, Deserialize)]
pub struct OrderShipped {
    pub order_id: i64,
    pub number: String,
}

#[notification(name = "shop.order_shipped")]
impl Notification for OrderShipped {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Pedido {} enviado", self.number))
            .url(route!("/shop/orders/{id}", id = self.order_id))
    }

    fn to_mail(&self, _to: &MailTo) -> MailOut {
        MailOut::message(
            MailMessage::new(format!("Seu pedido {} foi enviado", self.number))
                .line("Ele chega em até 5 dias úteis.")
                .action("Ver o pedido", route!("/shop/orders/{id}", id = self.order_id)),
        )
    }
}
```

Quem notifica faz isso na mesma conexão em que grava o fato:

```rust
state.notify.send_in(&db, Recipient::user(order.user_id), OrderShipped { order_id, number }).await?;
```

Na conexão de quem notifica acontecem duas coisas:

1. **Banco.** Para cada usuário com o canal `database`, o rwfw grava uma linha em `rwfw_notifications`, e o canal
   `rwfw.notifications.{user}` recebe um aviso. No Postgres o aviso sai no commit, e o sininho de cada aba aberta
   do usuário se recarrega.
2. **Fila.** Cada canal que fala com fora (o e-mail e os canais do app) vira um job `notification:<nome>` por
   destinatário e canal, na mesma transação. Sem commit, não há linha nem job.

O e-mail sai depois, pelo worker. O job confere o opt-out e o endereço e chama o `mail.send_in` do R22, que cuida
do livro, dos transportes, do failover e do staging.

O destinatário é um usuário (`Recipient::user(id)`) ou um endereço avulso (`Recipient::email(addr)`), para quem não
tem conta. O avulso só recebe pelos canais de fora.

O layout do app põe `<x-bell />`. O sininho é um `turbo-frame` do framework com o selo das não vistas, as últimas
notificações e "marcar todas como lidas". Ele fica ao vivo pelo canal do usuário. Abrir o sininho zera o selo sem
marcar nada como lido.

O usuário pode desligar uma notificação num canal, ou todas as de um canal. O rwfw guarda isso em
`rwfw_notification_prefs`, e a tela de configurações é do app. Uma notificação `mandatory` (segurança, pagamento
falho) ignora o opt-out.

O app escreve um canal próprio (push, Slack do time) com o trait `Channel`. Webhook e Slack prontos ficam para
depois.

## Escolhas do Bruno (21/12/2026)

1. **Canais:** e-mail e sininho. O canal é um trait, e o app escreve o seu. Webhook e Slack prontos ficam para um
   item depois, quando alguém pedir. Nenhum dos cinco apps manda webhook de saída nem Slack hoje.
2. **Preferências:** opt-out no core. Uma tabela pequena (usuário × notificação × canal), conferida onde o canal
   roda, e a marca `mandatory`, que ignora o opt-out. O core dá a API; a tela é do app.
3. **Sininho:** componente pronto. `<x-bell>` com selo (zera ao abrir, sem marcar como lida), lista das últimas,
   "marcar todas como lidas", ao vivo pelo canal do usuário, rotas do framework e template sobrescrevível. O layout
   gerado ganha o sininho.
4. **Transação:** a linha do banco é gravada na transação de quem notifica, e o aviso ao vivo sai no commit. Só os
   canais que falam com fora vão pela fila. Isso muda o "sempre pela fila" da ROADMAP.

Decidido por mim, com aviso ao Bruno: o destinatário pode ser um endereço avulso ("envio sob demanda" do Laravel).
Três dos quatro apps em rwfw precisam disso (convite a quem não tem conta, tomador da NFS-e).

## O que acontece hoje

### No rwfw

- **E-mail (R22).** `state.mail.send_in(&conn, mailable)` grava a linha do livro e enfileira o job `mail:<nome>` na
  transação de quem chama. Aceita `ScopedDb`, `ScopedTransaction`, `DatabaseTransaction`, a pool e `EventDb`
  (`jobs/enqueue.rs:36-125`). O Mailable leva o `Address` pronto nos dados: ninguém resolve "o e-mail do usuário
  7". O core tem `auth::find_user_by_id`, que faz três consultas (usuário, papéis, permissões).
- **Eventos (R24).** Um listener na transação pode gravar e enfileirar. Um listener em fila roda no worker.
- **Canais (R23).** Não há canal por usuário, e o prefixo `rwfw.` é recusado em qualquer padrão de canal
  (`streams/channels.rs:174`; o `channel!` também recusa). O bus reserva só `rwfw.bus.` (`bus/mod.rs:49`), então
  publicar em `rwfw.notifications.*` passa. O `<x-stream>` avisa "mudou", e a página se relê inteira ou por bloco.
- **Rotas do framework.** O middleware de props compartilhadas pula `/__rwfw/` (`view/shared.rs:90-97`): ali não há
  `CurrentUser`, `auth` nem o prop `csrf_token`. O CSRF vale (`csrf.rs:152-157`), e o `CsrfToken` está na extensão.
  A única rota `/__rwfw/` com sessão é o `/__rwfw/stream`, que acha o usuário sozinha (`machine::session_user`).
- **Componentes.** O único componente do framework é o `<x-stream>` (`view/framework.rs`). Ele repassa atributos
  não declarados ao `<rwfw-stream>`. O `<x-lazy>` e o `<x-poll>` do app gerado são `turbo-frame` com `src` e
  `refresh="morph"`, e a resposta do próprio frame vem sem `src`.
- **Turbo 8.0.13 (vendorizado).** Faz prefetch de `a[href]` ao passar o mouse. Um `data-turbo-permanent` com `src`
  não recarrega na visita nem no refresh por morph (`turbo.min.js:3359-3373`, `5454-5459`, `6392-6393`). O
  `frame.reload()` só morfa com `refresh="morph"`.
- **Layout gerado.** Tem só a barra lateral, com o bloco do usuário embaixo. O logout é `data-turbo="false"`.
- **Tenancy.** Nenhuma tabela do core usa RLS. `rwfw_jobs`, `rwfw_job_throttles` e `rwfw_mails` guardam o
  `tenant_id` como texto, e o worker lê entre tenants. O guard de tenant tem as exceções numa const
  (`testing/tenant_guard.rs` `QUEUE_TABLES`).
- **Limpeza.** O laço de manutenção do worker apaga o que venceu (jobs, cache, limites, livro do e-mail, em lotes de
  500 com teto de 10 s).
- **Idioma.** Não há idioma por usuário. O Mailable escolhe o seu com `locale()`.
- **SQLite.** O `ScopedDb` do request e o `ctx.db()` do job não têm transação: cada statement comita sozinho. O bus
  de memória entrega na hora do `publish_in`.

### Nos apps (levantamento de 21/12)

| App | Sininho | E-mail de aviso | Preferências | Destinatário avulso |
|---|---|---|---|---|
| clia | Não; o status da tarefa do WIRED só aparece no navegador aberto | Não | Não | Convite a quem não tem conta |
| neodrive | Não no servidor | Não | Não | Não |
| lettrebox | Não | Pagamento falhou, NFS-e emitida | Não | Tomador da NFS-e |
| coffrebox | Não; lista de convites por puxada | 6 avisos de conta (senha, autenticador, recuperação), sem fila | Só o idioma | Convite e aviso de conta existente |
| vizzita (fora do rwfw) | Sim, com polling de 45 s | Sim, pela fila | Por conta e tipo, com obrigatória | — |

O que aparece em mais de um app:
- gravar o fato e o aviso na mesma transação;
- o aviso obrigatório;
- o destinatário avulso;
- a retentativa pela fila;
- o sininho que atualiza sem recarregar.

Nenhum app manda webhook de saída nem Slack. Nenhum usa digest, agrupamento ou arquivamento.

## Quem usa

Os apps estão longe: lettrebox na alpha.3, coffrebox e neodrive na alpha.7, e o portal do clia por caminho. Adotar o
R26 pede subir até a alpha.28, passando pela fila (R19), pelo e-mail (R22) e pelos canais (R23).

- **lettrebox:** "pagamento falhou" e "NFS-e emitida" viram notificações `mandatory`. O pagamento vai a todos os
  admins da conta, e a NFS-e ao tomador avulso. Ficam na transação do webhook da Stripe, que já grava o evento
  processado: o webhook repetido é barrado pelo fato, e a notificação junto.
- **coffrebox:** os avisos de conta viram `mandatory` por e-mail. Os de troca de senha e de e-mail vão ao endereço
  da hora do fato (`Recipient::user(id).mail_to(antigo)`). O convite a quem não tem conta é avulso.
- **clia:** a tarefa do WIRED que terminou ou falhou notifica quem a pediu pelo sininho, ao vivo em qualquer página
  e não só no board, e, se a pessoa quiser, por e-mail.
- **vizzita:** o push móvel é um canal do app (`Channel`), se o api-broker um dia notificar.

## O que muda

### 1. A notificação: `#[notification]` e o trait `Notification`

```rust
pub trait Notification: Serialize + DeserializeOwned + Send + Sync + 'static {
    const NAME: &'static str;          // escrito pelo macro
    const JOB_NAME: &'static str;      // "notification:<nome>"
    const MANDATORY: bool;             // #[notification(mandatory)]

    fn options() -> NotifyOptions;     // escrito pelo macro

    /// Os canais deste destinatário, a partir do valor e do destinatário, sem banco.
    fn via(&self, to: &Recipient) -> Via<Self>;

    /// A linha do sininho. Só é chamado quando o `via` tem `database` e o destinatário é um usuário.
    fn to_database(&self, to: &Recipient) -> DatabaseMessage { unreachable!() }

    /// O e-mail. Chamado no worker, com o endereço já resolvido.
    fn to_mail(&self, to: &MailTo) -> MailOut { unreachable!() }

    /// A última conferência no worker, antes de cada canal de fora: o pedido ainda está
    /// enviado? Lê o banco por `ctx.db()`. `false` pula o canal.
    fn should_send(&self, to: &Recipient, ctx: &NotifyContext<'_>)
        -> impl Future<Output = Result<bool, AppError>> + Send { async { Ok(true) } }
}
```

O macro fica no `impl`, como o `#[mailable]`:

```rust
#[notification(name = "billing.payment_failed", mandatory, queue = "billing_alerts", attempts = 8)]
impl Notification for PaymentFailed { .. }
```

- **O nome** é estável, `<módulo>.<notificação>`, com segmentos de `[a-z0-9_]` e até 87 bytes (o job
  `notification:<nome>` tem até 100). É o que a linha do banco, o opt-out e o job guardam. Dois nomes iguais param o
  boot com uma mensagem própria, como a dos Mailables.
- **O job** `notification:<nome>` é registrado pelo macro, como o `mail:<nome>` e o `listener:<nome>`. O prefixo
  `notification:` passa a ser do framework: um `#[job(name = "notification:..")]` não compila, e o registro recusa.
- **As opções:**
  - `queue`: padrão `notifications`;
  - `attempts`: padrão 5;
  - `backoff` e `timeout`;
  - `sensitive`: padrão ligado, como no Mailable. Os args levam o destinatário, e num avulso isso é um e-mail.
    `sensitive = false` desliga;
  - `unscoped = "motivo"`: para notificar de onde não há tenant;
  - `when = caminho`: ver abaixo;
  - `renamed_from = "nome.velho"`: ver 8;
  - `unique` e `throttle` ficam de fora.
- **`when` desligado** desliga a notificação inteira. O `send_in` não faz nada e devolve `Sent` com `off: true`.
  Não é erro: desligar o aviso não deve derrubar o fato. O `catalog()` a deixa de fora, e o `set_preference` recusa
  o nome dela.
- **Os métodos de canal.** `to_database` e `to_mail` são opcionais. O macro vê quais o `impl` define e escreve um
  marcador para cada um. O `Via` só deixa pedir `.database()` ou `.mail()` de um tipo com o marcador, e a falta do
  método é um erro de compilação. A mensagem vem do `#[diagnostic::on_unimplemented]`: "`PaymentFailed` has no
  `to_mail`: write it in its `impl Notification`". O corpo padrão do trait nunca roda.
- **`via` é obrigatório**, como o `envelope` do Mailable. Os nomes reservados do macro são `NAME`, `JOB_NAME`,
  `MANDATORY`, `WHEN` e `options`.
- **Os dados** viajam no job, serializados uma vez no envio (o tipo não precisa de `Clone`), com teto de 8 KB.
  Valem as regras do evento: ids, não dados pessoais; `#[serde(default)]` num campo novo, para os jobs que já estão
  na fila.

### 2. O destinatário: `Recipient`

```rust
Recipient::user(id)                          // um usuário do core (Uuid)
Recipient::user(id).locale("pt-BR")
Recipient::user(id).mail_to(endereco_antigo) // o e-mail fica fixo no envio
Recipient::email(addr)                       // avulso: só os canais de fora
Recipient::email(addr).locale("pt-BR")
```

- **O usuário** é um `Uuid`, o `CurrentUser.id` do core. O envio não confere se ele existe; no worker, o e-mail sai
  do `auth_users` (ver 5).
- **O endereço fixo** (`mail_to`) serve aos avisos sobre a própria conta: "sua senha foi trocada" e "seu e-mail foi
  trocado" vão ao endereço da hora do fato, não ao que o worker leria depois, que pode ser o de quem invadiu. O job
  usa esse endereço sem reler e sem conferir a confirmação.
- **O avulso** é um `mail::Address`. Um `via` com `database` para um avulso pula o banco sem erro.
- **O idioma** vem de quem notifica, porque o core não tem idioma por usuário. Ele vai no job e chega a
  `to_database`, `to_mail` e ao `MailTo`. Sem idioma, o `locale()` do e-mail fica `None`.
- `send_in` aceita um destinatário ou um iterador deles, até `notifications.max_recipients` (1000). Para mais que
  isso, o app manda em lotes de um job seu. O mesmo usuário duas vezes recebe uma vez. Dois avulsos com o mesmo
  e-mail em minúsculas recebem uma vez. Um usuário e um avulso com o mesmo e-mail recebem duas.

### 3. Os canais: `Via`

```rust
Via::new()                              // nada para este destinatário
Via::new().database()                   // o sininho
Via::new().database().mail()            // sininho e e-mail
Via::new().mail()                       // só e-mail
Via::new().database().to::<Push>()      // um canal do app; pede `impl To<Push> for Self`
```

- **O canal é decidido no envio** e vai no job. O worker não recalcula o `via` para decidir. Ele só o recalcula para
  achar a função de um canal do app. Se um deploy tirou o canal do `via`, o job termina com `skipped: via_changed`,
  logado em `info`. Por isso o `via` não depende do relógio nem do banco. O que muda entre o envio e o worker (o
  pedido foi cancelado) é conferido no `should_send`.
- **Um canal do app** é um tipo com `impl Channel`, registrado com `RwfwApp::notification_channel(Push::new(..))`:

  ```rust
  pub trait Channel: Send + Sync + 'static {
      const NAME: &'static str;   // [a-z0-9_]; nem "database" nem "mail"
      type Message: Send;
      fn send(&self, ctx: &NotifyContext<'_>, to: &Recipient, message: Self::Message)
          -> impl Future<Output = Result<(), NotifyFailure>> + Send;
  }

  pub trait To<C: Channel> {
      fn to(&self, to: &Recipient) -> Option<C::Message>;
  }
  ```

  O `Via::to::<C>()` guarda o nome do canal e um ponteiro para uma função monomorfizada, que chama `To<C>::to` e
  `C::send`. O registro guarda a instância do canal pelo nome. É o molde do `run_erased::<J>` dos jobs. O boot
  recusa `database`, `mail` e nome repetido. Um canal no `via` que o app não registrou recusa o `send_in`
  (`NotifyError::UnknownChannel`), antes de qualquer SQL. Um `.to::<C>()` repetido conta uma vez.
- **Fora de produção e dos testes**, um canal do app exige `notifications.deliver: true`, ou o boot para, como o
  e-mail que entrega de verdade sem `mail.deliver`. Um staging com cópia do banco de produção não manda push aos
  aparelhos dos clientes.

### 4. O envio: `state.notify.send_in`

```rust
let sent = state.notify.send_in(&db, recipients, notification).await?;
let sent = state.notify.send_in(&db, recipients, Notify::new(notification).scope(scope)).await?;
// sent.id: o id da entrega (UUIDv7), o mesmo em todas as linhas e jobs dela
```

`send_in` aceita as conexões que o `mail.send_in` aceita. `Notify::scope` é o `Delivery::scope` do e-mail: uma rota
ou um job `unscoped` diz o escopo do envio, ou a notificação é `unscoped`. O job herda o escopo da conexão. O
`user_id` desse escopo é o de quem notificou, não o do destinatário: um `should_send` com RLS por usuário lê como o
autor.

**Primeiro, tudo o que recusa sem SQL.** No Postgres, um erro de SQL aborta a transação de quem chama, e uma recusa
depois de uma escrita deixaria a escrita para trás:
- o `when` (desligado: `Sent { off: true }`, nada mais);
- o número de destinatários;
- o `via` de cada um e os canais registrados;
- o `DatabaseMessage` de cada usuário (ver 6);
- o tamanho dos dados;
- a tabela migrada (a flag do boot; ver 11);
- `Jobs::prepare` de cada job, que recusa com `Off`, `NotRegistered`, `ArgsTooLarge`, `UnknownQueue`, `Unscoped`,
  `TenantMismatch` ou `Backlog`. Essas recusas viram `NotifyError::Queue(..)`.

**Depois, um bloco no banco**, com `begin()` sobre a conexão de quem chama. No Postgres, isso é um savepoint na
transação dele. No SQLite e na pool, é uma transação própria. No bloco:
1. **O opt-out.** Uma consulta lê as preferências dos usuários para este nome, o `renamed_from` e `*`, em todos os
   canais do `via`. Quem desligou um canal fica de fora dele, salvo `mandatory`. Um e-mail desligado não vira job.
2. **As linhas.** `INSERT` de várias linhas em `rwfw_notifications`, em lotes de 500, uma por usuário com
   `database`. Cada linha leva o `tenant_id` do escopo (`''` sem escopo).
3. **Os jobs.** Um `notification:<nome>` por destinatário e canal de fora, com `enqueue_many_in`, em lotes de 1000.
   O job leva os dados, o destinatário, o canal, o idioma e o id da entrega.

**Por fim, o aviso ao vivo.** Um `Bus::publish_many_in` novo leva um aviso por usuário com linha no canal
`rwfw.notifications.{user}`. No Postgres, é um único `SELECT pg_notify(c, p) FROM unnest(..)` e sai no commit de
quem chama. Num `EventDb`, vai para o `Outbox` e sai com o despacho. No SQLite, sai na hora. Com o disjuntor de NOTIFY
da fila aberto (a fila do Postgres acima da metade), o `send_in` não publica, e as abas pegam a mudança pela rede de
segurança do sininho (ver 7).

`send_in` devolve `Sent { id, off, stored, queued, opted_out }`. `opted_out` lista o par destinatário e canal que o
opt-out tirou.

**No SQLite com `ScopedDb`** não há transação do request. O bloco do `send_in` é atômico em si, mas não com o que o
handler grava antes ou depois. A regra: chame `send_in` por último. Numa transação crua do SQLite, o aviso sai antes
do commit. O GET do sininho espera a única conexão e lê depois do commit; se houver rollback, a recarga não acha nada
de novo.

O webhook repetido não tem chave de idempotência própria: o app grava o evento processado na mesma transação, e a
segunda entrega é barrada pelo fato, com a notificação junto.

### 5. O job de um canal de fora

O worker roda `notification:<nome>` com o escopo do job:

1. **O opt-out**, de novo, para um usuário e uma notificação que não é `mandatory`. Lê pela pool (a tabela não tem
   RLS), o nome, o `renamed_from` e depois o `*`. Desligado: `skipped: opted_out`. Quem desliga o e-mail depois do
   envio e antes do worker não recebe.
2. **`should_send`.** `false` termina com `skipped: should_send`.
3. **O canal.**
   - **E-mail.** O endereço é o `mail_to` fixo, se houver. Senão, sai de `auth::user_address(db, id)`, uma consulta
     enxuta nova (`name`, `email`, `email_verified_at`), que confere uma vez se `auth_users` existe e liga o `Uuid`
     como o mod-auth grava. Sem a tabela ou sem o usuário: `skipped: no_user`. Com
     `auth.email_confirmation: required` e o e-mail não confirmado: `skipped: unconfirmed`. Depois, `to_mail(&MailTo)`
     dá um `MailOut`, e o job chama `ctx.state().mail.send_in(ctx.db(), Delivery::new(m).scope(..))`, com o tenant do
     job.
   - **Canal do app.** O job faz `ctx.db().commit()` antes do HTTP, para não segurar uma transação do Postgres
     aberta durante o `C::send` (a regra de `jobs/context.rs:202-206`). `To<C>::to` dá a mensagem: `None` termina com
     `skipped: no_message`. Depois `C::send` a manda.
4. Um pulo loga em `info` com o nome, o canal, o motivo e o id da entrega. Um erro vira retentativa, com o `backoff`
   da notificação. `NotifyFailure::fatal(..)` termina sem retentar. A morte do job loga `warn` com o nome, o canal e o
   id da entrega, sem os dados.

**O e-mail são dois jobs.** O da notificação passa o e-mail ao R22. O `mail:<nome>` manda, com as opções do
Mailable (fila `mail`, 10 tentativas, expiração em 24 h). As opções da notificação cobrem só a passagem. O resultado
do job da notificação leva o `MailId`, e quem quer saber da entrega lê o livro por ele.

No Postgres a passagem acontece uma vez: o `mail.send_in` entra na transação do job, que comita com a conclusão. No
SQLite cada statement comita sozinho, e um crash entre o `send_in` e a conclusão do job manda o e-mail duas vezes.

**Um canal do app entrega pelo menos uma vez.** Um `C::send` que deu certo, seguido de uma falha na conclusão (lease
perdido, commit que falhou), manda de novo. O `NotifyContext::idempotency_key()` é igual em toda tentativa
(`{entrega}:{destinatário}:{canal}`) e vai no cabeçalho de idempotência do provedor, quando ele tiver um.

`MailOut` tem duas formas:
- **`MailOut::message(MailMessage)`**: o e-mail simples do framework, com assunto, saudação, linhas, um botão e um
  fim. `MailMessage::action(rótulo, caminho)` recebe um caminho do app; o framework monta a URL absoluta com o
  `app.url` e valida o caminho com `flash::local_path`. Um caminho inválido termina o job com
  `fatal: invalid_url`.

  O e-mail sai pelo Mailable do framework `rwfw.notification`, com os templates `rwfw/mail/notification.html.j2` e
  `.txt.j2`, que o app pode sobrescrever. Esse Mailable:
  - fica ligado só quando alguma notificação ligada tem `to_mail` (`when`). Sem isso, um app continua subindo sem
    `mail.transports` e sem `app.url`, e o desktop continua aceito;
  - é sempre `sensitive`, porque o texto pronto quase sempre tem dado da pessoa;
  - registra no livro o nome da notificação, não só `rwfw.notification`;
  - tem `preview` em `/__rwfw/mail`;
  - tem os templates na tabela `TEMPLATES` do framework.
- **`MailOut::mailable(m)`**: um Mailable do app, que ele monta com `to.address()`. O job confere que os
  destinatários do `envelope()` são exatamente esse endereço. Se não forem, termina com `fatal: recipient_mismatch`:
  o opt-out e a confirmação conferidos têm de ser os do e-mail que sai. Uma notificação `sensitive` com um Mailable
  que não é `sensitive` termina com `fatal: not_sensitive`.

O `MailTo` dá o endereço, o nome, o id do usuário (quando há) e o idioma.

O `NotifyContext` dá `db()`, `state()`, `get::<T>()`, `delivery()`, `attempt()`, `is_last_attempt()` e
`idempotency_key()`. O `NotifyFailure` guarda um `anyhow::Error`, tem `From` para o `?` dentro do `send`, e oferece
`fatal(..)` e `retry_in(..)`. A cadeia do erro é preservada: um `state.budgets.acquire(..)?` recusado num canal
espera sem gastar tentativa, como no e-mail.

### 6. A linha do banco: `DatabaseMessage` e as tabelas

```rust
DatabaseMessage::new("Pedido 1042 enviado")   // o título; cortado em 200 caracteres com "…"
    .body("Chega em até 5 dias úteis.")        // opcional; cortado em 1000
    .url(route!("/shop/orders/{id}", id = 7))   // opcional: um caminho do app
    .data(json!({ "order_id": 7 }))             // opcional, até 4 KB: para o template do app
    .about("auth.user:5f1c..")                  // opcional: de quem a notificação fala (ver 9)
```

- **O texto vai pronto**, no idioma do destinatário. A linha não depende de template nem de código que mude depois:
  uma notificação de seis meses atrás mostra o que mostrava.
- **Título e corpo longos são cortados**, na fronteira de um caractere, com "…" e um `debug` no log. Um título vazio
  recusa.
- **A `url` é um caminho**, validado com `flash::local_path`: só ASCII visível, sem `//`, sem `/\` e sem esquema.
  Um caminho com acento chega codificado. O que não passa recusa o envio (`NotifyError::InvalidMessage`), porque
  abrir a notificação redireciona para ela.
- **Título, corpo e `data` são texto.** O template escapa título e corpo. O `data` é entrada não confiável num
  template do app, e o filtro de template novo `local_path` serve a um link vindo dele (`{{ n.data.link | local_path
  }}` vira `#` quando não passa).

**`rwfw_notifications`** (migração do core `202612220001_create_rwfw_notifications`, com o gêmeo SQLite e os dois
`down`; as três tabelas vão juntas):

| Coluna | Postgres | SQLite | O quê |
|---|---|---|---|
| `id` | `UUID` | `TEXT` | UUIDv7 da linha |
| `delivery_id` | `UUID` | `TEXT` | o id da entrega, o mesmo dos jobs |
| `user_id` | `UUID` | `TEXT` | o destinatário |
| `tenant_id` | `TEXT NOT NULL DEFAULT ''` | igual | o escopo de quem notificou |
| `notification` | `TEXT` | `TEXT` | o nome |
| `title`, `body`, `url` | `TEXT` | `TEXT` | o `DatabaseMessage` |
| `data` | `JSONB` | `TEXT` | o `data`, ou `NULL` |
| `about` | `TEXT` | `TEXT` | o `about`, ou `NULL` |
| `created_at`, `read_at` | `TIMESTAMPTZ` | `TEXT` | o tempo vem do relógio do app, não de `DEFAULT` |

- No SQLite os UUIDs são texto com hífens, e todo SQL do core nelas liga `.to_string()`, como o livro do e-mail. Um
  `Uuid` ligado direto vira BLOB no SQLite e não acha nada. O `NOTIFICATIONS.md` avisa quem lê a tabela à mão.
- Índices:
  - `(user_id, created_at DESC, id DESC)`: a lista, paginada por chave, nunca por `OFFSET`; o selo; "marcar todas";
  - `(created_at)`: a limpeza;
  - `(about) WHERE about IS NOT NULL`: o `forget_about`.
- `fillfactor = 80`. A única coluna que muda, `read_at`, fica fora dos índices, e a leitura de uma linha é um update
  HOT.

**`rwfw_notification_marks`**: uma linha por usuário, com as marcas d'água.

| Coluna | O quê |
|---|---|
| `user_id` | chave primária |
| `seen_at`, `seen_id` | o par `(created_at, id)` da mais nova já vista |
| `read_at`, `read_id` | o par da mais nova já lida por "marcar todas" |
| `updated_at` | |

- **Lida:** `read_at` da linha preenchido, ou a linha não mais nova que a marca de lidas.
- **Não vista** (o selo): mais nova que a marca de vistas e não lida. Conta pelo índice da lista, com `LIMIT 100`,
  e o selo mostra "99+".
- **Abrir o sininho** e **"marcar todas"** são um UPSERT na marca, não um UPDATE de N linhas. "Marcar todas" avança
  também a marca de vistas. Uma marca nunca anda para trás.

**Sem RLS**, como as outras tabelas do core. Quem notifica grava linhas de outros usuários, e o worker apaga entre
tenants. Toda leitura do core filtra por `user_id`. `rwfw_notifications` entra na const `QUEUE_TABLES` do guard de
tenant; as outras duas não têm `tenant_id`, e o guard não as vê.

### 7. O sininho: `<x-bell />`

O componente do framework (`components/bell/index.html.j2`) é renderizado com a página:

```html
{% set bell = rwfw_bell() %}
{% if bell %}
<turbo-frame id="{{ bell.frame }}" src="/__rwfw/notifications/bell" target="_top" refresh="morph"
             data-turbo-permanent></turbo-frame>
<x-stream :channel="bell.channel" :frame="bell.frame" />
<script type="module" src="/__rwfw/assets/bell.js"></script>
{% endif %}
```

**`rwfw_bell()`** é uma função de template do framework. Ela devolve o id do frame e o canal assinado, ou nada:
- **Nada** quando nenhuma notificação ligada tem `to_database`, porque aí o canal nem existe (ver 10). O layout
  gerado com `<x-bell />` funciona num app novo sem notificação.
- **Nada** quando não há usuário admitido. Um usuário pendente, com `auth.email_confirmation: required`, não vê o
  sininho, porque a rota e a regra do canal o recusariam.
- **Nada** no segundo `<x-bell>` da mesma página. A documentação diz: um por página.
- **O id do frame** é `rwfw-bell-<marca do usuário>`, a mesma marca HMAC que o token do stream usa, que não revela o
  id. Quando outro usuário entra no mesmo navegador, a página dele tem outro id, e o Turbo descarta o frame
  permanente velho, com as notificações do anterior.
- **O canal** é assinado com a sessão da página e tem a idade dela. Por isso ele não fica dentro do frame: um token
  no frame permanente envelheceria, e o `stream.js` reabriria a página com um `since` velho a cada visita.

**O frame.** O `data-turbo-permanent` o mantém entre as visitas do Turbo, e ele carrega uma vez por carga de página.
A rota `GET /__rwfw/notifications/bell` (template `rwfw/notifications/bell.html.j2`, que o app sobrescreve) responde
o frame sem `src`, com:
- o botão com o selo das não vistas;
- um `<details>` com as últimas `notifications.bell_items` (10), as não lidas em destaque;
- "marcar todas como lidas";
- a marca d'água do que a lista mostra, o par `(created_at, id)` da mais nova.

**Abrir o `<details>`.** O `bell.js` esconde o selo na hora e manda `POST /__rwfw/notifications/seen` com a marca
d'água. Uma notificação que chegou depois de a lista ser renderizada continua não vista.

**Clicar numa notificação.** É um formulário `POST /__rwfw/notifications/{id}/read`, não um link, porque o Turbo 8
faz prefetch de link ao passar o mouse, e um `GET` marcaria como lida sem clique. A rota:
1. marca a linha (`RETURNING url`);
2. valida a `url` de novo com `local_path`, porque uma linha pode vir de uma versão anterior, de um SQL do app ou de
   um banco restaurado;
3. responde 303 para ela, ou, sem `url`, para a página de onde veio (`flash::back_url`, mesma origem).

Uma linha já lida também dá 303. Uma linha de outro usuário dá 404.

**"Marcar todas como lidas"** é `POST /__rwfw/notifications/read`, com a marca d'água. O formulário responde dentro
do frame.

**As três rotas POST** publicam no canal do usuário, na mesma transação. Todas as abas dele recarregam o sininho,
inclusive a que agiu: o frame permanente não muda numa visita.

**As quatro rotas** têm uma camada própria, que não passa pelo middleware de props e não toca o flash:
- **O usuário.** A sessão vem do cookie, e o usuário vem pelo mesmo caminho do `/__rwfw/stream`
  (`machine::session_user`, com o cache do registro) e pelo `admit`. Sem sessão, ou com um pendente, a rota responde
  um frame vazio com 200, não um redirect que o Turbo mostraria como "Content missing".
- **O CSRF** vale. O template põe o campo `_csrf` a partir do `CsrfToken` da extensão, e o `bell.js` manda o
  `X-CSRF-Token` do `<meta name="csrf-token">`. No `localhost`, ele avisa quando o meta falta.
- **`Cache-Control: private, no-store`** sempre, com ou sem template sobrescrito. A URL é a mesma para todos os
  usuários, e uma CDN que guarda tudo entregaria a lista de um a outro.
- **Sem a tabela**, a rota responde um frame vazio e loga em `debug`.

**O `bell.js`** é pequeno, servido em `/__rwfw/assets/`, e escuta por delegação no `document`, porque o conteúdo do
frame troca a cada recarga:
- **O `<details>` aberto.** Cancela o `turbo:before-morph-attribute` do `open` do `<details>` do sininho, para a
  recarga não fechá-lo. Enquanto ele está aberto, cancela também o `rwfw:before-frame-reload` e recarrega quando ele
  fechar. Assim a lista não desce sob o cursor, e o clique não cai na notificação errada.
- **A rede de segurança.** Recarrega o frame numa visita do Turbo quando ele tem mais de 60 s, e quando a aba volta a
  ficar visível. Isso cobre o aviso que não chega:
  - no SQLite com o worker em outro processo, o aviso de uma notificação mandada por um job fica no processo do
    worker;
  - o disjuntor de NOTIFY aberto;
  - uma conexão que caiu.

**Sem Turbo**, o `<x-bell>` não funciona, e o app usa a API (ver 9).

**O custo.** Com o sininho no layout, toda aba logada abre uma conexão SSE, também nas páginas que não tinham canal.
Cada aba conta em `streams.max_per_user` e numa das seis conexões por origem do HTTP/1.1, e o proxy precisa da
configuração de SSE do `DISTRIBUTION.md`. Um envio para muitos usuários faz cada aba pedir o frame. O `stream.js`
espalha essas recargas em até 2 s, e a rota acha o usuário pelo cache da sessão.

O layout do `rwfw new app` põe `<x-bell />` no bloco do usuário, ao lado do nome. O layout do dogfood também. Um
componente `bell` do app vence o do framework, porque o framework é a última camada.

### 8. O opt-out: `rwfw_notification_prefs`

| Coluna | O quê |
|---|---|
| `user_id` | o usuário |
| `notification` | o nome, ou `*` para todas do canal |
| `channel` | `database`, `mail` ou o nome de um canal do app |
| `enabled` | ligado ou desligado |
| `updated_at` | |

Chave primária `(user_id, notification, channel)`.

- **A regra:** sem linha, ligado. A linha do nome vale mais que a do `*`. Uma notificação `mandatory` sai sempre.
- **Onde é conferido:** no envio, para todos os canais, e de novo no worker, para os canais de fora.
- **A API:**

  ```rust
  state.notify.preferences(&db, user_id).await?;    // o efeito, por notificação e canal
  state.notify.set_preference(&db, user_id, "shop.order_shipped", "mail", false).await?;
  state.notify.set_preference(&db, user_id, "*", "mail", false).await?;    // nenhum e-mail
  state.notify.clear_preference(&db, user_id, "shop.order_shipped", "mail").await?;
  state.notify.catalog();   // os nomes ligados, com `mandatory` e os canais que têm método
  ```

  - **`preferences`** devolve, para cada notificação do catálogo e cada canal (os que ela tem método, mais os canais
    do app), `enabled`, a origem (`default`, o nome ou `*`) e `locked` nas `mandatory`. A tela do app monta os
    interruptores com isso e os seus próprios rótulos.
  - **`set_preference`** recusa:
    - um nome fora do catálogo, salvo `*`;
    - uma notificação `mandatory` (`NotifyError::Mandatory`);
    - um canal desconhecido.
  - **O usuário vem da sessão.** A documentação e o demo usam o `CurrentUser.id`. Um `user_id` vindo da URL ou do
    formulário deixa um usuário desligar as notificações de outro.
- **Renomear.** Com `#[notification(name = "shop.order_dispatched", renamed_from = "shop.order_shipped")]`:
  - o registro aceita também o job `notification:shop.order_shipped`, e os jobs em voo no deploy rodam;
  - o opt-out lê os dois nomes, e o novo vale mais;
  - a leitura por nome inclui os dois.

  O boot loga um `warn` com a contagem de preferências de nomes que não estão no catálogo nem num `renamed_from`.

### 9. A API de leitura e o esquecimento

Para o app que não usa o `<x-bell>` (sem Turbo, um app desktop, uma página "todas as notificações"):

```rust
state.notify.unseen(&db, user_id).await?;                             // até 100
state.notify.list(&db, user_id, Feed::first(20)).await?;              // .next: o cursor
state.notify.list(&db, user_id, Feed::first(20).after(cursor).tenant(tenant)).await?;
state.notify.mark_seen(&db, user_id, Some(upto)).await?;              // None: até a mais nova
state.notify.mark_read(&db, user_id, id).await?;                      // Option<Read { url }>
state.notify.mark_all_read(&db, user_id, Some(upto)).await?;
```

- Cada chamada filtra por `user_id`.
- `mark_read` devolve `None` só quando a linha não é do usuário. Para uma linha já lida, devolve a `url`.
- Um cliente fora do navegador ouve o mesmo canal pelo `streams::Data` (o app declara a rota) e relê pela API.

O esquecimento:

```rust
state.notify.forget_user(&db, user_id).await?;            // as linhas, a marca e as preferências
state.notify.forget_member(&db, user_id, tenant).await?;  // as linhas desse usuário nesse tenant
state.notify.forget_about(&db, "auth.user:5f1c..").await?; // as linhas de outros que falam dessa pessoa
```

- **`forget_user`.** O app o chama quando apaga um usuário. A tabela não tem chave estrangeira para `auth_users`,
  porque o core não depende do mod-auth.
- **`forget_member`.** O app o chama quando tira alguém de um tenant. O sininho mostra as notificações de todos os
  tenants do usuário, e sem isso quem saiu continuaria lendo os avisos do tenant por 90 dias.
- **`forget_about`.** Apaga as linhas de outros usuários que falam de uma pessoa ("Ana comentou no seu pedido"). O
  texto pronto copia o dado dela nessas linhas, e o `about` é a etiqueta que diz de quem a notificação fala.
- **O que fica**, e o `NOTIFICATIONS.md` diz por quanto tempo:
  - os jobs que ainda estão na fila: o de um usuário apagado termina com `skipped: no_user`, e o de um avulso manda;
  - o livro do e-mail;
  - os jobs concluídos e mortos, com os args limpos pelo `sensitive`;
  - os logs.

### 10. O canal do framework

O core declara `rwfw.notifications.{user}` só quando alguma notificação ligada tem `to_database`. Assim, um app sem
sininho não passa a servir páginas ao vivo: não pede `RWFW_SECRET_KEY` e não ganha o aviso do SQLite com papéis
separados.

- **A declaração.** É o primeiro canal com o prefixo `rwfw.`. O `Declared` ganha `framework: true`, e o
  `ChannelTable::build` usa um parse do framework sem a regra do `rwfw.` só para essas entradas. Os módulos continuam
  sem o prefixo.
- **A regra.** O usuário admitido da sessão é o do parâmetro.
- **A publicação.** O core publica com `Message::new`, sem `channel!`.
- **O boot** não procura esse canal nos templates. O componente usa o `rwfw_bell()`, não o `channel('…')`.

### 11. O `<x-stream frame="..">`

Um atributo novo do `<x-stream>`, para qualquer parte da página que carrega de rota própria. O componente já repassa
o atributo ao `<rwfw-stream>`; o que muda é o `stream.js`:

- **Só o frame recarrega.** Quando todos os `<rwfw-stream>` de um canal têm `frame`, e o
  `turbo-frame[src]` com esse id está na página, uma mensagem no canal recarrega o frame (`frame.reload()`), e a
  página não faz refresh.
- **Num lote misto**, os frames recarregam, e a página segue a regra de hoje (inteira ou por bloco) pelos outros
  canais. Sem outros canais, não há `fetch` da página.
- **Um refresh de tudo** (a lacuna, a abertura, mais de 32 canais) recarrega a página e também chama `reload()` nos
  frames. O refresh por morph e a visita não tocam um frame permanente.
- **A recarga de um frame:**
  - espera um tempo aleatório de 0 a 2 s, o que espalha um envio para muitos usuários;
  - é adiada para o `turbo:load` durante uma visita;
  - fica fora do disjuntor da página, com um teto próprio de uma recarga por frame a cada 2 s, e as mensagens do
    intervalo se juntam;
  - dispara antes um `rwfw:before-frame-reload` cancelável no frame;
  - avança a marca d'água como o refresh da página.
- **A idade dos tokens.** O `t` de um `<rwfw-stream frame>` não entra no `oldest` da página nem na heurística de
  "restaurada do cache". Um `<x-stream frame>` dentro de um elemento permanente teria um token mais velho que a
  página.
- **Um frame sem `src`** faz o script avisar no `localhost` e cair no refresh da página.

Documentado no `STREAMS.md`, seção nova "Frames".

### 12. Limpeza, saúde e a tabela ausente

- **A limpeza.** O laço de manutenção do worker, e o `app.jobs().maintain()` dos testes, apagam as linhas com mais de
  `notifications.keep_days`, lidas ou não. São lotes de 500 com teto de 10 s, como o livro do e-mail. As marcas e as
  preferências não vencem.
- **O `/health`** ganha `notifications: { table, waiting, oldest_secs }`. São os jobs `notification:*` esperando nas
  filas das notificações registradas e a idade do mais velho, numa consulta com teto de 2 s, como o `overdue` do
  e-mail. Sem nenhuma notificação, a chave não aparece.
- **A tabela ausente.** O boot confere as três tabelas, como o e-mail. Sem elas, loga um `error` que manda rodar o
  `migrate`, e o `send_in` recusa com `NotifyError::NotMigrated`. A recusa dispara uma nova sonda no máximo a cada
  5 s, fora da transação de quem chama, como a presença do R25. O `send_in` nunca consulta a pool dentro do envio:
  no SQLite isso esperaria a única conexão, presa na transação de quem chama.

### 13. Configuração

```yaml
notifications:
  keep_days: 90          # 1..3650
  bell_items: 10         # 1..50
  max_recipients: 1000   # 1..5000
  deliver: false         # canais do app fora de produção e dos testes
```

A fila `notifications` nasce com a primeira notificação registrada. `jobs.queues: { notifications: 2 }` dá a ela
slots próprios. Uma notificação urgente usa uma fila própria (`queue = "..."`). No e-mail, a urgência pede
`MailOut::mailable` com um Mailable numa fila própria, porque o `rwfw.notification` é um só.

### 14. Os testes do app

```rust
let app = TestApp::boot(build, run_migrations).await;
let user = create_user(&app, "ana@example.com").await;
app.sign_in(user).await;
app.post("/shop/orders/7/ship").await.assert_redirect("/shop/orders/7");

app.notifications().assert_notified::<OrderShipped>(Recipient::user(user));
app.notifications().assert_stored(user, |n| n.title == "Pedido 1042 enviado");
app.jobs().drain().await;
assert_eq!(app.mail().last_to("ana@example.com").subject(), "Seu pedido 1042 foi enviado");
```

`app.notifications()`:
- **O que foi enviado:**
  - `assert_notified::<N>(to)`, `assert_notified_where::<N>(to, |n| ..)`;
  - `assert_not_notified::<N>()`, `assert_nothing_notified()`.

  O recorder guarda cada `send_in` com os ids das linhas e dos jobs. Um assert só conta o envio que ainda tem linha
  em `rwfw_notifications` ou job em `rwfw_jobs`. Assim, um rollback some da contagem nos dois bancos e em qualquer
  conexão. O job concluído fica 24 h, mesmo com os args limpos.
- **A linha:** `stored(user)` e `assert_stored(user, |n| ..)`.
- **Os canais de fora:**
  - `outcomes()`, com o que cada job fez: `queued` com o `MailId`, `sent`, `skipped` com o motivo, ou `failed`;
  - `assert_skipped::<N>(to, "mail", Skip::OptedOut)`.
- **Todos os caminhos:** `render::<N>(value, to)` chama `to_database` e `to_mail` de um valor e renderiza o
  e-mail, para pegar um texto quebrado antes da produção.
- **O destinatário que não existe.** Um `Recipient::user` sem linha em `auth_users` (quando a tabela existe) falha o
  teste no `send_in`. Um `vault_id` passado por engano no lugar de um `user_id` não passa em silêncio.

O sininho se testa com `app.get("/__rwfw/notifications/bell")`. O canal se testa com
`app.channel_token("rwfw.notifications.{user}", &[("user", ..)], Some(user))`.

### 15. Dogfood

- **mod-demo: a exportação.** Ela termina com a notificação `demo.export_ready`, no lugar do Mailable de mesmo nome,
  que passa a ser o `MailOut::mailable` dela:
  - vai ao usuário que a pediu (o job ganha `user: Option<Uuid>`, com `#[serde(default)]`), pelo sininho e pelo
    e-mail;
  - vai ao endereço avulso dos testes (o `notify` de hoje), só pelo e-mail.

  O envio fica no listener da transação do `ExportFinished`.
- **O rwfw-app.** O layout ganha o `<x-bell />`.
- **A página de preferências** `/demo/notifications` mostra o `preferences()` com um interruptor por canal, para o
  usuário da sessão.
- **No SQLite com o worker separado**, o sininho de quem exportou se atualiza pela rede de segurança (ver 7). O e2e
  cobre o Postgres.

### 16. Documentação, CLI e exports

- `docs/NOTIFICATIONS.md` (`rwfw docs notifications`), com o symlink em `crates/rwfw-core/docs/`. O teste de tópicos
  do `rwfw docs` muda.
- `docs/STREAMS.md`: a seção "Frames".
- Skill `rwfw-notifications`. A `rwfw-events` aponta para ela: "o aviso ao usuário é uma notificação".
- `rwfw new module` gera `src/notifications.rs` (comentário com exemplo) e o declara no `lib.rs`.
- `rwfw new app`: o `<x-bell />` no layout.
- Exports:
  - `rwfw_core::notifications::{Notification, Recipient, Via, Notify, DatabaseMessage, MailMessage, MailOut, MailTo,
    Channel, To, NotifyContext, NotifyFailure, NotifyError, Sent, Feed, Preference, Read, Skip}`;
  - `rwfw_core::notification`, o macro.
- CHANGELOG e UPGRADING da alpha.28.

## Mensagens

| Onde | Texto |
|---|---|
| Boot, tabela ausente | `the rwfw_notifications table is missing: run the app's migrate command` |
| Boot, nome repetido | `notification shop.order_shipped is declared twice (crate_a, crate_b)` |
| Boot, canal do app fora de produção | `notifications: the environment staging sends through the channel push; set notifications.deliver: true to mean it` |
| Boot, preferências órfãs | `notifications: 12 preferences name notifications that no longer exist (shop.order_old)` |
| Compilação, método que falta | `` `PaymentFailed` has no `to_mail`: write it in its `impl Notification` `` |
| `send_in`, canal não registrado | `notification shop.order_shipped: the channel push is not registered (RwfwApp::notification_channel)` |
| `send_in`, url de fora | `notification shop.order_shipped: the url must be a path of the app, starting with /` |
| `send_in`, destinatários demais | `notification shop.order_shipped: 1500 recipients, over notifications.max_recipients (1000)` |
| `set_preference`, obrigatória | `notification billing.payment_failed is mandatory: it has no preference` |
| Job, pulo | `notification skipped` (`info`), com `notification`, `channel`, `reason`, `delivery` |
| Job morto | `notification died` (`warn`), com `notification`, `channel`, `delivery` |

## Onde o código mora

- `crates/rwfw-core/src/notifications/`:
  - `mod.rs`: o trait, `Recipient`, `Via`, `Notify`, `Sent`, os erros;
  - `send.rs`, `job.rs`, `channel.rs`, `config.rs`;
  - `database.rs`: as tabelas, a leitura, as marcas, a limpeza e o esquecimento;
  - `prefs.rs`;
  - `mail.rs`: `MailOut`, `MailMessage`, `MailTo` e o Mailable `rwfw.notification`;
  - `bell.rs`: a camada, as rotas e o `rwfw_bell()`.
- `crates/rwfw-macros/src/notification.rs`.
- Templates e estáticos:
  - `crates/rwfw-core/templates/components/bell/index.html.j2`;
  - `templates/rwfw/notifications/bell.html.j2`;
  - `templates/rwfw/mail/notification.{html,txt}.j2`;
  - `static/bell.js`; e o `static/stream.js` muda (os frames).
- Mudanças em código que já existe:
  - `crates/rwfw-core/src/streams/channels.rs`: o canal do framework;
  - `crates/rwfw-core/src/bus/`: `publish_many_in`;
  - `crates/rwfw-core/src/auth.rs`: `user_address`;
  - `crates/rwfw-core/src/jobs/registry.rs`: o prefixo `notification:` e o `renamed_from`;
  - `crates/rwfw-core/src/view/`: o filtro `local_path` e a função `rwfw_bell`.
- `crates/rwfw-core/src/testing/notifications.rs`.

## O que a implementação mudou

- **Os asserts do harness são `async`**, porque consultam o banco: um envio conta enquanto uma linha ou um job dele
  está lá, e o rollback o tira.
- **Os ids são UUIDv7 com um `ContextV7` global**, para a ordem do sininho valer com o relógio congelado dos testes.
- **A API mora em `notifications/api.rs`.** As marcas (`mark_seen`, `mark_read`, `mark_all_read`) avisam as abas pela
  API, e não só pelas rotas, para que um app sem `<x-bell>` também recarregue as abas.
- **O `drain()` do harness roda o job sem transação**, também no Postgres. O teste do `commit()` antes do canal do app
  usa `start_worker()` no Postgres, e a mutação sem o `commit()` falha nele.
- **O e2e do sininho é um binário à parte** (`tests/e2e_bell.rs`). A notificação dele liga o sininho em toda página
  logada e mudaria as contagens de streams do `e2e.rs`. Pelo mesmo motivo, o helper do `blog.rs` pula o stream do
  sininho. A sobrescrita do template no teste vem do `web_root` do app, porque o template de um módulo ganha o
  prefixo do módulo.
- **O aviso de preferências órfãs** saiu na etapa 5, junto da sonda das tabelas, como função pura com teste.
- **A checagem do nome repetido** já estava no registro de jobs desde a etapa 1, por isso `type_name` e
  `module_path` saíram do registro da notificação.
- **Os testes do core criam o usuário** (`someone`), porque um `Recipient::user` sem linha em `auth_users` passou a
  falhar o teste. "A user that is gone" cria o usuário e o apaga antes do worker.
- **O dogfood:** o Mailable `demo.export_ready` passou a `sensitive`, porque a notificação é sensível por padrão e o
  e-mail vai ao endereço de uma pessoa. O listener em fila `demo.export_ready_mail` deu lugar a um da transação.
  Entraram `From<NotifyError> for AppError`, em que uma preferência recusada vira 400, e `rwfw_core::notification`.
- **O UPGRADING** cobre também a seção `notifications` da config e a conexão SSE por aba logada, da seção
  "Release".
- **O que ficava aberto:** o e2e da etapa 4 confere que o `<details>` fica aberto durante a recarga (a mutação sem
  a trava foi pega) e que o 303 do "marcar todas" recarrega o frame. O texto das mensagens é o dos templates do
  framework.
- **Achado:** `frame="x-{{ v }}"` num componente não interpola; o atributo dinâmico é `:frame`.
- **O gate:** o `check-sqlite-only` continua vermelho em `tests/schedule.rs:1413`, que o R26 não tocou. No Postgres
  falharam uma vez, com a máquina em carga, o `notices_in_a_burst_make_one_check` (R23, já registrado no R25) e o
  `a_round_a_few_seconds_late_logs_at_debug`. O `Logs::capture` desse teste usa `set_default`, que é por thread, e a
  captura veio vazia. Os dois binários passaram em três rodadas seguidas.

## Alternativas descartadas

- **Duas tabelas, evento e destinatário (Noticed v2).** Economiza a cópia do texto por destinatário. Os apps
  notificam um ou poucos destinatários, e a linha com o texto pronto é mais simples de ler, limpar e paginar.
- **Guardar só os dados e renderizar na leitura (Laravel).** A linha passaria a depender do código de hoje, e uma
  notificação velha quebraria quando o template mudasse.
- **`seen_at` em cada linha, com índice parcial.** Abrir o sininho de quem tem muitas não vistas seria um UPDATE de N
  linhas, nenhum deles HOT, porque a coluna está no predicado do índice. A marca d'água por usuário é um UPSERT.
- **O `<x-stream>` dentro da resposta do frame.** O token sairia sem usuário (a rota não passa pelo middleware de
  props) e envelheceria no frame permanente.
- **Frame sem `data-turbo-permanent`.** Uma requisição a mais por visita, com a sessão e duas consultas.
- **O sininho como bloco do layout.** Cada aviso rodaria o handler da página em que o usuário estiver, e o layout
  precisaria da contagem em toda renderização.
- **Polling, como o vizzita.** O canal do R23 já existe e não custa nada parado.
- **RLS por usuário.** Quem notifica grava linhas de outros usuários, e o `WITH CHECK` recusaria sem um escopo por
  destinatário.
- **Marcar como lida por `GET`.** O prefetch do Turbo 8 marcaria ao passar o mouse.
- **Um job por destinatário com todos os canais.** A falha do e-mail repetiria os outros canais.
- **Tudo pela fila, inclusive o banco** (a ROADMAP). O sininho esperaria o worker (escolha 4).
- **Recusar o título longo.** Um nome comprido derrubaria o comentário que gerou o aviso.
- **Chave de idempotência no `send_in`.** O fato gravado na mesma transação já barra o webhook repetido.
- **Limite e lista de supressão para o avulso.** O avulso tem a mesma exposição do `mail.send_in` de hoje. O limite é
  da rota, com o `Limits` do R21, e o `NOTIFICATIONS.md` diz isso.
- **Duas retenções (lidas e não lidas).** Uma chave basta, e o app escolhe o número.
- **Recalcular o `via` no worker para decidir.** Com o `via` sem banco, a resposta é a mesma, salvo num deploy, em
  que ele descartaria envios em silêncio.

## Fora do R26

- Webhook de saída e Slack prontos (escolha 1), com assinatura, retentativa em dias, desativação e a defesa contra
  SSRF. Um app que precise agora escreve um `Channel`.
- Push móvel e Web Push.
- Digest, agrupamento ("5 comentários novos"), arquivar e apagar pela interface.
- Prioridade por envio (um `Delivery::priority` no R22).
- Lista de supressão e "não quero mais" para avulsos.
- Idioma por usuário no core.
- Filtrar o sininho pelo tenant da página.
- CLI `rwfw notifications`.

## O que fica aberto

- Se cancelar o `turbo:before-morph-attribute` do `open` mantém o `<details>` aberto durante a recarga por morph. O
  e2e da etapa 4 confere. Se não mantiver, o `bell.js` guarda e devolve o estado.
- Se o 303 do "marcar todas", dentro do frame, recarrega o frame como esperado. O e2e da etapa 4 confere.
- O texto final das mensagens.

## Release

0.1.0-alpha.28. O que pode mudar para quem já usa:
- `migrate` cria `rwfw_notifications`, `rwfw_notification_marks` e `rwfw_notification_prefs`;
- `notification:` passa a ser prefixo reservado de job. Um job do app com esse nome deixa de compilar; esvazie a fila
  antes do deploy;
- `notifications` passa a ser seção da config do core. Um módulo chamado `notifications` que lê a seção de mesmo
  nome com `module_config` precisa de outro nome;
- um componente `bell` do app vence o do framework. Se ele faz outra coisa, o `<x-bell />` da documentação mostra o
  do app;
- o layout gerado ganha o `<x-bell />` (só nos apps novos), e com notificação de banco toda aba logada abre uma
  conexão SSE;
- nenhum app muda de comportamento sem declarar uma notificação.

## Testes

- **Envio.**
  - A linha e o job na transação, e nada sem commit: no Postgres e numa transação crua do SQLite.
  - O avulso não grava linha; o `via` vazio não grava nada; o mesmo usuário duas vezes recebe uma.
  - `max_recipients` e os lotes no limite da faixa, nos dois bancos.
  - A `url` de fora (`/\t/x`, `//x`, `/\x`, `https:x`) recusa antes do SQL, e o Postgres continua usável depois.
  - O canal não registrado recusa.
  - Cada recusa do `Jobs::prepare` vem antes de qualquer linha.
  - O `when` desligado não grava nada e não dá erro.
  - O título longo é cortado.
  - O aviso sai uma vez por usuário, em um `pg_notify`.
- **Opt-out.**
  - O `database` desligado não grava; o e-mail desligado não enfileira.
  - O `*` desliga todos, e o nome vale mais que o `*`.
  - O `mandatory` ignora, e `set_preference` recusa a obrigatória.
  - O e-mail desligado entre o envio e o worker não sai.
  - O `renamed_from` lê os dois nomes e roda o job velho.
- **Job.**
  - O `should_send` pula; o usuário apagado pula; o não confirmado pula com `required`.
  - O `mail_to` usa o endereço fixo depois de o usuário trocar o e-mail.
  - O e-mail entra no livro do R22, com o nome da notificação, e sai uma vez na retentativa (Postgres).
  - `NotifyFailure::fatal` não retenta; `recipient_mismatch`, `not_sensitive` e `invalid_url` terminam `fatal`.
  - O canal que saiu do `via` termina com `via_changed`.
- **Canal do app.**
  - Um canal de teste recebe a mensagem do `To<C>`, e o `None` pula.
  - A transação está fechada durante o `send`.
  - A `idempotency_key` é igual entre tentativas.
  - O boot fora de produção sem `notifications.deliver` para.
- **Boot.**
  - Um app sem notificação de e-mail sobe sem `mail.transports` e sem `app.url`.
  - Um app sem notificação de banco não declara o canal.
  - O desktop sobe sem notificação.
- **Sininho.**
  - Sem sessão e pendente: frame vazio.
  - O selo e o "99+".
  - `seen` com a marca d'água não marca a que chegou depois.
  - `read` de outra linha dá 404; `read` de uma já lida dá 303.
  - O 303 para a `url`, e a `url` de uma linha adulterada volta para a origem.
  - O CSRF.
  - `Cache-Control` com o template sobrescrito.
  - As três rotas POST publicam.
  - O canal recusa outro usuário.
- **Frame (e2e no Chromium):**
  - a notificação recarrega o frame e não a página;
  - o lote misto;
  - a lacuna recarrega os dois;
  - um token de 11 minutos não faz a visita refazer a página;
  - a troca de usuário em outra aba não mostra o sininho do anterior;
  - "marcar todas" atualiza as duas abas;
  - o `<details>` aberto não fecha nem desce na recarga;
  - a rede de segurança recarrega na visita depois de 60 s.
- **Leitura.**
  - A paginação por chave.
  - O filtro por tenant.
  - `mark_all_read` é um UPSERT.
  - `forget_user`, `forget_member` e `forget_about`.
- **Limpeza.** Apaga o que passou de `keep_days` e deixa as marcas e as preferências.
- **Saúde.** `waiting` e `oldest_secs` com jobs parados.
- **Harness.** O `send_in` numa `scope.begin()` que voltou atrás não conta; o usuário que não existe falha o teste.
- **Os dois bancos** em tudo o que grava.

## Pronto quando

- `send_in` confere tudo antes do SQL, grava, enfileira e avisa, nos dois bancos.
- O job do e-mail confere opt-out e `should_send`, resolve o endereço e manda pelo R22.
- O canal do app funciona com um tipo de teste.
- O `<x-bell>` funciona no Chromium, ao vivo, sem refresh da página e sem atravessar a troca de usuário.
- O opt-out, a API de leitura e o esquecimento funcionam.
- O demo usa tudo isso.
- O gate passa, com a documentação, a skill e o CHANGELOG.

## Etapas

0. **O `<x-stream frame>` no `stream.js`**, com e2e numa rota do demo fora de `/__rwfw/`:
   - a recarga do frame, o lote misto e o refresh de tudo;
   - o espalhamento, o adiamento na visita e o teto;
   - o `rwfw:before-frame-reload`;
   - a idade dos tokens de frame.
1. **O envio com o banco.**
   - A migração das três tabelas.
   - O trait e o macro: marcadores, opções, `unscoped`, `when` e `renamed_from`.
   - `Recipient`, `Via`, `Notify` e `DatabaseMessage`.
   - A leitura do opt-out.
   - `send_in`: o `prepare` antes do SQL, o bloco, os lotes, o `publish_many_in` e o disjuntor.
   - O recorder do harness, com os ids.
2. **O job `notification:<nome>`.**
   - O e-mail: `MailOut`, `MailMessage`, `MailTo`, o Mailable `rwfw.notification` com o `when`, e o
     `auth::user_address`.
   - O canal do app: o registro, `To<C>`, `NotifyContext`, `NotifyFailure` e o `notifications.deliver`.
   - O opt-out no worker, o `should_send` e os resultados.
3. **O resto da API:** `preferences`, `set_preference`, `catalog`, a leitura, as marcas e o esquecimento.
4. **O sininho.**
   - O canal do framework e o `rwfw_bell()`.
   - A camada e as rotas.
   - Os templates, o `bell.js`, o filtro `local_path`.
   - O layout gerado e o do dogfood.
   - O e2e do sininho.
5. **Operação e testes:** o `app.notifications()` completo, a limpeza, o `/health` e a sonda da tabela.
6. **O dogfood** do demo.
7. **A documentação:** a skill, o `new module`, o CHANGELOG e o UPGRADING.
