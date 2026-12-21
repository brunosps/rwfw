# R26 — Notificações: e-mail e sininho ao vivo, com opt-out

Status: rascunho de 21/12/2026, para a revisão adversarial. Depende do R19 (fila), do R22 (e-mail), do R23 (canais) e
do R24 (eventos), prontos na 0.1.0-alpha.27.

Os levantamentos estão em `~/trabalho/rwfw/r26/`: `pesquisa-codigo.md`, `levantamento-apps.md` e
`pesquisa-referencias.md`. As escolhas do Bruno estão em `escolhas.md`.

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
    fn via(&self, to: &Recipient) -> Via<Self> {
        Via::database().mail()
    }

    fn to_database(&self, to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new(format!("Pedido {} enviado", self.number))
            .url(route!("/shop/orders/{id}", id = self.order_id))
    }

    fn to_mail(&self, to: &MailTo) -> MailOut {
        MailOut::message(
            MailMessage::new(format!("Seu pedido {} foi enviado", self.number))
                .line("Ele chega em até 5 dias úteis.")
                .action("Ver o pedido", to.url(route!("/shop/orders/{id}", id = self.order_id))),
        )
    }
}
```

Quem notifica faz isso na mesma conexão em que grava o fato:

```rust
state.notify.send_in(&db, Recipient::user(order.user_id), OrderShipped { order_id, number }).await?;
```

Dentro da transação de quem notifica acontecem três coisas:

1. **Banco.** Para cada usuário com o canal `database`, o rwfw grava uma linha em `rwfw_notifications` e avisa o
   canal `rwfw.notifications.{user}`. O aviso sai no commit, e o sininho de cada aba aberta do usuário se recarrega.
2. **Fila.** Cada canal que fala com fora (o e-mail e os canais do app) vira um job `notification:<nome>` por
   destinatário e canal. O job é enfileirado na mesma transação. Sem commit, não há linha nem job.
3. **Nada de HTTP.** O e-mail sai depois, pelo worker: o job da notificação confere o opt-out e o endereço e chama
   o `mail.send_in` do R22, que faz o resto (livro, transportes, failover, staging).

O destinatário é um usuário (`Recipient::user(id)`) ou um endereço avulso (`Recipient::address(addr)`), para quem
não tem conta. O avulso só recebe pelos canais de fora.

O layout do app põe `<x-bell />`. O sininho é um `turbo-frame` do framework com o selo de não vistas, as últimas
notificações e "marcar todas como lidas". Ele fica ao vivo pelo canal do usuário. Abrir o sininho zera o selo sem
marcar nada como lido.

O usuário pode desligar uma notificação num canal (ou todas as de um canal). O rwfw guarda isso em
`rwfw_notification_prefs`, e a tela de configurações é do app. Uma notificação `mandatory` (segurança, pagamento
falho) ignora o opt-out.

O app escreve um canal próprio (push, Slack do time) com o trait `Channel`. Webhook e Slack prontos ficam para
depois.

## Escolhas do Bruno (21/12/2026)

1. **Canais:** e-mail e sininho. O canal é um trait, e o app escreve o seu. Webhook e Slack prontos ficam para um
   item depois, quando alguém pedir. Nenhum dos cinco apps manda webhook de saída nem Slack hoje.
2. **Preferências:** opt-out no core. Uma tabela pequena (usuário × notificação × canal), conferida onde o canal
   roda, e a marca `mandatory`, que ignora o opt-out. O core dá a API; a tela é do app.
3. **Sininho:** componente pronto. `<x-bell>` com selo, lista das últimas, "marcar todas como lidas", ao vivo pelo
   canal do usuário, rotas do framework e template sobrescrevível. O layout gerado ganha o sininho.
4. **Transação:** a linha do banco é gravada na transação de quem notifica, e o aviso ao vivo sai no commit. Só os
   canais que falam com fora vão pela fila. Isso muda o "sempre pela fila" da ROADMAP.

Decidido por mim, com aviso ao Bruno: o destinatário pode ser um endereço avulso ("envio sob demanda" do Laravel).
Três dos quatro apps em rwfw precisam disso (convite a quem não tem conta, tomador da NFS-e).

## O que acontece hoje

### No rwfw

- **E-mail (R22).** `state.mail.send_in(&conn, mailable)` grava a linha do livro e enfileira o job `mail:<nome>` na
  transação de quem chama. O Mailable leva o `Address` pronto nos dados: ninguém resolve "o e-mail do usuário
  7". O core tem `auth::find_user_by_id`, que faz três consultas (usuário, papéis, permissões).
- **Eventos (R24).** Um listener na transação pode gravar e enfileirar. Um listener em fila roda no worker.
- **Canais (R23).** Não há canal por usuário, e o prefixo `rwfw.` é recusado em qualquer canal declarado
  (`streams/channels.rs:173`). O `<x-stream>` avisa "mudou", e a página se relê inteira ou por bloco. O bloco
  roda o handler inteiro a cada aviso.
- **Componentes.** O único componente do framework é o `<x-stream>` (`view/framework.rs`). O `<x-lazy>` e o
  `<x-poll>` do app gerado são `turbo-frame` com `src`.
- **Layout gerado.** Tem só a barra lateral, com o bloco do usuário embaixo. Não há lugar para um sininho.
- **Tenancy.** Nenhuma tabela do core usa RLS: jobs, livro do e-mail e presença guardam o `tenant_id` como
  texto, e o worker lê entre tenants.
- **Limpeza.** O laço de manutenção do worker apaga o que venceu (jobs, cache, limites, livro do e-mail), cada
  subsistema com a sua chave de retenção.
- **Idioma.** Não há idioma por usuário. O Mailable escolhe o seu com `locale()`.

### Nos apps (levantamento de 21/12)

| App | Sininho | E-mail de aviso | Preferências | Destinatário avulso |
|---|---|---|---|---|
| clia | Não; o status da tarefa do WIRED só aparece no navegador aberto | Não | Não | Convite a quem não tem conta |
| neodrive | Não no servidor | Não | Não | Não |
| lettrebox | Não | Pagamento falhou, NFS-e emitida | Não | Tomador da NFS-e |
| coffrebox | Não; lista de convites por puxada | 6 avisos de segurança, sem fila | Só o idioma | Convite e aviso de conta existente |
| vizzita (fora do rwfw) | Sim, com polling de 45 s | Sim, pela fila | Por conta e tipo, com obrigatória | — |

O que aparece em mais de um app:
- gravar o fato e o aviso na mesma transação;
- o aviso obrigatório;
- o destinatário avulso;
- a retentativa pela fila;
- o sininho que atualiza sem recarregar.

Nenhum app manda webhook de saída nem Slack. Nenhum usa digest, agrupamento ou arquivamento.

## Quem usa

- **lettrebox:** "pagamento falhou" e "NFS-e emitida" viram notificações `mandatory`. O pagamento vai a todos os
  admins da conta, e a NFS-e ao tomador avulso. São gravadas na transação do webhook da Stripe.
- **coffrebox:** os avisos de segurança (sessão nova, senha trocada) viram `mandatory` por e-mail. O convite a
  quem não tem conta é avulso.
- **clia:** a tarefa do WIRED que terminou ou falhou notifica quem a pediu, pelo sininho (ao vivo em qualquer
  página, não só no board) e, se ele quiser, por e-mail.
- **vizzita:** o push móvel é um canal do app (`Channel`), se o api-broker um dia notificar.

## O que muda

### 1. A notificação: `#[notification]` e o trait `Notification`

```rust
pub trait Notification: Serialize + DeserializeOwned + Send + Sync + 'static {
    const NAME: &'static str;          // escrito pelo macro
    const JOB_NAME: &'static str;      // "notification:<nome>"
    const MANDATORY: bool;             // #[notification(mandatory)]
    const HAS_DATABASE: bool;          // o impl define to_database
    const HAS_MAIL: bool;              // o impl define to_mail

    fn options() -> NotifyOptions;     // fila, tentativas, backoff, timeout, sensitive

    /// Os canais deste destinatário. Roda no envio e de novo no worker, a partir do valor.
    fn via(&self, to: &Recipient) -> Via<Self>;

    /// A linha do sininho. Chamado só quando `via` tem `database` e o destinatário é um usuário.
    fn to_database(&self, to: &Recipient) -> DatabaseMessage { .. }   // padrão do macro

    /// O e-mail. Chamado no worker, com o endereço já resolvido.
    fn to_mail(&self, to: &MailTo) -> MailOut { .. }                  // padrão do macro

    /// Uma última conferência no worker, antes de cada canal de fora: o pedido ainda está
    /// enviado? Lê o banco por `ctx.db()`. Devolver `false` pula o canal.
    fn should_send(&self, to: &Recipient, ctx: &NotifyContext<'_>) -> impl Future<Output = Result<bool, AppError>> + Send {
        async { Ok(true) }
    }
}
```

O macro fica no `impl`, como o `#[mailable]`:

```rust
#[notification(name = "billing.payment_failed", mandatory, queue = "notifications", attempts = 5)]
impl Notification for PaymentFailed { .. }
```

- **O nome** é estável, `<módulo>.<notificação>`, com segmentos de `[a-z0-9_]`. É o que a linha do banco, o opt-out
  e o job guardam. Dois nomes iguais param o boot.
- **O job** `notification:<nome>` é registrado pelo macro, como o `mail:<nome>` e o `listener:<nome>`. O prefixo
  `notification:` passa a ser do framework: um `#[job(name = "notification:..")]` não compila, e o registro recusa.
- **As opções** são as do `#[job]` que cabem: `queue` (padrão `notifications`), `attempts` (padrão 5), `backoff`,
  `timeout`, `sensitive`, `when`. `unique` e `throttle` ficam de fora: a chave do job é o id da entrega.
- **`to_database` e `to_mail`** são opcionais. O macro vê quais o `impl` define e escreve `HAS_DATABASE` e
  `HAS_MAIL`, mais um corpo padrão para os que faltam. Um `via` com um canal sem o método recusa o `send_in` antes
  de qualquer SQL (`NotifyError::MissingMethod`), e o `render::<N>` dos testes pega o caso antes da produção.
- **Os dados** viajam no job. Valem as regras do evento: ids, não dados pessoais; até `jobs.max_args_bytes`;
  `#[serde(default)]` num campo novo, para os jobs que já estão na fila.

### 2. O destinatário: `Recipient`

```rust
pub enum Recipient {
    User(UserRecipient),      // Recipient::user(id), com .locale("pt-BR")
    Address(AddressRecipient) // Recipient::address(addr), com .locale(..) e .name(..)
}
```

- **O usuário** é um `Uuid`, o `CurrentUser.id` do core. O rwfw não confere se ele existe no envio. No worker, o
  e-mail sai do `auth_users` (ver 5).
- **O avulso** é um `mail::Address`. Ele só recebe pelos canais de fora: um `via` com `database` para um avulso
  pula o banco sem erro.
- **O idioma** vem de quem notifica, porque o core não tem idioma por usuário. Ele vai no job e chega a
  `to_database`, `to_mail` e ao `MailTo`. Sem idioma, o `locale()` do e-mail fica `None`.
- `send_in` aceita um destinatário ou um iterador deles, até `notifications.max_recipients` (1000). Para mais
  que isso, o app manda em lotes de um job seu. O mesmo usuário duas vezes na lista recebe uma vez.

### 3. Os canais: `Via`

```rust
Via::database()                // o sininho
Via::database().mail()         // sininho e e-mail
Via::mail()                    // só e-mail
Via::none()                    // nada para este destinatário
Via::database().to::<Push>()   // um canal do app; pede `impl To<Push> for Self`
```

- **`via` roda duas vezes.** No envio, para decidir o que gravar e o que enfileirar. No worker, de novo, antes de
  cada canal de fora: se o canal saiu do `via` (o pedido foi cancelado, o usuário mudou), o job termina sem
  mandar, com o motivo `via` no log. Por isso o `via` decide a partir do valor e do destinatário, sem banco.
  O que depende do banco vai no `should_send`.
- **Um canal do app** é um tipo com `impl Channel`, registrado com `RwfwApp::notification_channel(Push::new(..))`
  ou `Module::notification_channels`:

  ```rust
  pub trait Channel: Send + Sync + 'static {
      const NAME: &'static str;   // "push": [a-z0-9_], nem "database" nem "mail"
      type Message: Send;
      fn send(&self, ctx: &NotifyContext<'_>, to: &Recipient, message: Self::Message)
          -> impl Future<Output = Result<(), NotifyFailure>> + Send;
  }

  pub trait To<C: Channel> {
      fn to(&self, to: &Recipient) -> Option<C::Message>;
  }
  ```

  O `Via::to::<C>()` guarda o nome do canal e a função que chama `To<C>::to` e `C::send`. No worker, o job acha o
  canal pelo nome no `via` recalculado. Um canal no `via` que o app não registrou recusa o `send_in`
  (`NotifyError::UnknownChannel`), antes de qualquer SQL.
- **A ordem** dos canais não importa: cada um é um job.

### 4. O envio: `state.notify.send_in`

```rust
let sent = state.notify.send_in(&db, recipients, notification).await?;
// sent.id: o id da entrega (UUIDv7), o mesmo em todas as linhas e jobs dela
```

`send_in` aceita o que o `mail.send_in` aceita: `ScopedDb`, `ScopedTransaction`, `EventDb` (um listener na
transação) e a pool (uma transação própria).

Primeiro ele confere tudo, sem SQL, porque no Postgres um erro de SQL aborta a transação de quem chama:
- o número de destinatários;
- o `via` de cada um, os canais registrados e os métodos de cada canal (`HAS_DATABASE`, `HAS_MAIL`);
- o `DatabaseMessage` de cada usuário (ver 6);
- o e-mail configurado, quando algum `via` tem `mail` (`MailSendError::NotConfigured` vira
  `NotifyError::MailNotConfigured`);
- o tamanho dos dados do job;
- a tabela migrada (conferida no boot, como a do e-mail).

Depois, na transação:
1. **Opt-out do banco.** Uma consulta lê as preferências dos usuários para este nome e para `*` no canal `database`
   (ver 8). Quem desligou fica de fora, salvo `mandatory`.
2. **As linhas.** Um `INSERT` de várias linhas em `rwfw_notifications`, uma por usuário, com o `tenant_id` do
   escopo da conexão (`''` sem escopo).
3. **O aviso ao vivo.** Um `publish_in` por usuário no canal `rwfw.notifications.{user}`, com o id da linha. No
   Postgres sai no commit; no SQLite sai na hora, no processo.
4. **Os jobs.** Um `notification:<nome>` por destinatário e canal de fora, com `enqueue_many_in`. O job leva os
   dados, o destinatário, o canal e o id da entrega, e herda o escopo da conexão, como qualquer job.

`send_in` devolve `Sent { id, stored, queued, skipped }`. `skipped` lista os que o opt-out tirou do banco.

Sem `send_in` com a pool numa rota com `ScopedDb`: a regra é a do e-mail (a linha fica fora da transação do fato).

### 5. O job de um canal de fora

O worker roda `notification:<nome>` com o escopo do job:

1. Deserializa a notificação e recalcula o `via` do destinatário. Sem o canal, termina (`skipped: via`).
2. **Opt-out.** Para um usuário, lê a preferência do canal (este nome, depois `*`). Desligado, e a notificação não é
   `mandatory`: termina (`skipped: opted_out`).
3. **`should_send`.** `false` termina (`skipped: should_send`).
4. **O canal.**
   - **E-mail.** Um usuário vira endereço por uma consulta enxuta nova no core, `auth::user_address(db, id)`,
     que lê `name`, `email` e `email_verified_at` de `auth_users`. Sem usuário: `skipped: no_user`. Com
     `auth.email_confirmation: required` e o e-mail não confirmado: `skipped: unconfirmed`. Depois,
     `to_mail(&MailTo)` dá um `MailOut`, e o job chama `ctx.state().mail.send_in(ctx.db(), ..)`. O Mailable entra
     na transação do job: na retentativa ele não sai duas vezes.
   - **Canal do app.** `To<C>::to` dá a mensagem (`None` termina com `skipped: no_message`), e `C::send` a manda.
5. Um erro vira retentativa, com o `backoff` da notificação. `NotifyFailure::fatal(..)` termina sem retentar. A
   morte do job loga `warn` com o nome, o canal e o id da entrega, sem os dados.

`MailOut` tem duas formas:
- `MailOut::message(MailMessage)`: o e-mail simples do framework, com assunto, saudação, linhas, um botão e um fim.
  Ele sai pelo Mailable do framework `rwfw.notification`, com os templates `rwfw/mail/notification.html.j2` e
  `.txt.j2`, que o app pode sobrescrever. O `preview` dele aparece em `/__rwfw/mail`.
- `MailOut::mailable(m)`: um Mailable do app, com o `to` preenchido a partir do `MailTo`. Serve para quem já tem o
  e-mail pronto.

O `MailTo` dá o endereço, o nome, o id do usuário (quando há), o idioma e `url(caminho)`, que monta a URL absoluta
com o `app.url`.

### 6. A linha do banco: `DatabaseMessage` e `rwfw_notifications`

```rust
DatabaseMessage::new("Pedido 1042 enviado")   // o título, até 200 caracteres, não vazio
    .body("Chega em até 5 dias úteis.")        // opcional, até 1000
    .url(route!("/shop/orders/{id}", id = 7))   // opcional: um caminho do app
    .data(json!({ "order_id": 7 }))             // opcional, até 4 KB: para o template do app
```

- **O texto vai pronto**, no idioma do destinatário. A linha não depende de template nem de código que mude
  depois: uma notificação de seis meses atrás mostra o que mostrava.
- **A `url` é um caminho** que começa com `/` e não com `//`. Uma URL absoluta, um esquema ou um `\` recusam o
  envio (`NotifyError::InvalidMessage`). Abrir a notificação redireciona para ela, e um redirecionamento para fora
  seria um open redirect.
- **O título e o corpo** são texto, nunca HTML: o template escapa.

A tabela (migração do core `202612220001_create_rwfw_notifications`, com o gêmeo SQLite e o `down`):

| Coluna | Postgres | SQLite | O quê |
|---|---|---|---|
| `id` | `UUID` | `TEXT` | UUIDv7 da linha |
| `delivery_id` | `UUID` | `TEXT` | o id da entrega, o mesmo dos jobs |
| `user_id` | `UUID` | `TEXT` | o destinatário |
| `tenant_id` | `TEXT NOT NULL DEFAULT ''` | igual | o escopo de quem notificou |
| `notification` | `TEXT` | `TEXT` | o nome |
| `title`, `body`, `url` | `TEXT` | `TEXT` | o `DatabaseMessage` |
| `data` | `JSONB` | `TEXT` | o `data`, ou `NULL` |
| `created_at`, `seen_at`, `read_at` | `TIMESTAMPTZ` | `TEXT` | o tempo vem do relógio do app, não de `DEFAULT` |

Índices:
- `(user_id, created_at DESC, id DESC)` para a lista, paginada por chave, nunca por `OFFSET`;
- `(user_id) WHERE seen_at IS NULL` para o selo, com o `IS NULL` escrito no SQL (o Postgres não usa índice
  parcial com parâmetro);
- `(created_at)` para a limpeza.

**Sem RLS**, como as outras tabelas do core: quem notifica grava linhas de outros usuários, e o worker apaga
entre tenants. Toda leitura do core filtra por `user_id`. A tabela entra na lista de exceções do
`assert_tenant_tables_protected`. O sininho mostra as notificações do usuário de todos os tenants; o `tenant_id`
serve ao app, que filtra pela API (ver 9).

### 7. O sininho: `<x-bell />`

O componente do framework (`components/bell/index.html.j2`) é um frame que carrega de uma rota do framework:

```html
<turbo-frame id="rwfw-bell" src="/__rwfw/notifications/bell" target="_top" data-turbo-permanent></turbo-frame>
```

- **Sem usuário na sessão**, o componente não renderiza nada.
- **`data-turbo-permanent`** mantém o frame entre visitas do Turbo: ele carrega uma vez por carga de página, não a
  cada clique.
- **A resposta** da rota (template `rwfw/notifications/bell.html.j2`, que o app sobrescreve) tem:
  - o botão com o selo das não vistas (até "99+", contado com `LIMIT 100`);
  - um `<details>` com as últimas `notifications.bell_items` (10), as não lidas em destaque;
  - "marcar todas como lidas";
  - o `<x-stream :channel="channel('rwfw.notifications.{user}', user=user.id)" frame="rwfw-bell" />`.
- **Abrir** o `<details>` manda `POST /__rwfw/notifications/seen`, que marca todas como vistas, e o selo some. O
  script é pequeno (`bell.js`, servido em `/__rwfw/assets/`).
- **Clicar numa notificação** é um formulário `POST /__rwfw/notifications/{id}/read`, que marca a linha como lida
  e vista e responde 303 para a `url` dela, ou para a página de onde veio sem `url`. É `POST`, não link: o Turbo 8
  faz prefetch de link ao passar o mouse, e um `GET` marcaria como lida sem clique.
- **"Marcar todas como lidas"** é `POST /__rwfw/notifications/read`.
- **As três rotas** exigem a sessão e o CSRF, como qualquer formulário. Uma linha de outro usuário responde 404.
- **Ao vivo:** o `<x-stream>` ganha o atributo `frame` (ver 10). Quando chega uma notificação, o sininho recarrega
  só o frame; a página não se mexe.
- **Sem Turbo**, o `<x-bell>` não funciona, e o app usa a API (ver 9).

O layout do `rwfw new app` põe `<x-bell />` no bloco do usuário, ao lado do nome. O layout do dogfood também.

O canal `rwfw.notifications.{user}` é declarado pelo próprio core, com a regra "o usuário da sessão é o do
parâmetro". É o primeiro canal com o prefixo `rwfw.`: o registro ganha um caminho do framework, que os módulos
continuam sem ter.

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
- **Onde é conferido:** o `database` no envio, na transação de quem notifica; os canais de fora no worker, antes de
  mandar. Quem desliga o e-mail depois do envio e antes do worker não recebe.
- **A API:**

  ```rust
  state.notify.prefs(&db, user_id).await?;                           // Vec<Pref>
  state.notify.set_pref(&db, user_id, "shop.order_shipped", "mail", false).await?;
  state.notify.set_pref(&db, user_id, "*", "mail", false).await?;    // nenhum e-mail
  state.notify.clear_pref(&db, user_id, "shop.order_shipped", "mail").await?;
  state.notify.catalog();   // os nomes registrados, com `mandatory`
  ```

  `set_pref` recusa um nome que não está registrado (salvo `*`) e um canal desconhecido. O app monta a tela com o
  `catalog()` e os seus próprios rótulos.

### 9. A API de leitura

Para o app que não usa o `<x-bell>` (sem Turbo, um app desktop, uma página "todas as notificações"):

```rust
state.notify.unseen_count(&db, user_id).await?;                       // até 100
state.notify.list(&db, user_id, Page::first(20)).await?;              // por chave; .after(cursor)
state.notify.list(&db, user_id, Page::first(20).tenant(tenant)).await?;
state.notify.mark_seen(&db, user_id).await?;
state.notify.mark_read(&db, user_id, id).await?;                      // false: não é dele
state.notify.mark_all_read(&db, user_id).await?;                      // um UPDATE só
state.notify.forget_user(&db, user_id).await?;                        // apaga as linhas e o opt-out
```

Cada uma filtra por `user_id`. `mark_*` só toca as linhas que ainda não estão no estado pedido. O app chama
`forget_user` quando apaga um usuário: a tabela não tem chave estrangeira para `auth_users`, porque o core não
depende do mod-auth.

Um cliente fora do navegador ouve o mesmo canal pelo `streams::Data` (o app declara a rota) e relê pela API.

### 10. O `<x-stream frame="..">`

Um atributo novo do `<x-stream>`, para qualquer parte da página que carrega de rota própria:

- Quando todos os `<rwfw-stream>` de um canal têm `frame` e o frame está na página, uma mensagem no canal recarrega
  esse frame (`frame.reload()`), e a página não faz refresh.
- Num lote com canais de frame e canais de página, os frames recarregam e a página segue a regra de hoje
  (inteira ou por bloco) só pelos outros canais.
- Um refresh de tudo (a lacuna, a abertura, mais de 32 canais) recarrega os frames e a página.
- O frame precisa de `src`. Sem ele, o script avisa no `localhost` e faz refresh da página.

Documentado no `STREAMS.md`, seção nova "Frames".

### 11. Limpeza e saúde

- `notifications.keep_days` (90): o laço de manutenção do worker apaga as linhas mais velhas que isso, em lotes de
  500, com teto de 10 s, como o livro do e-mail. As preferências não vencem.
- `/health` ganha `notifications: { table: ok|missing }`.
- O boot confere as duas tabelas, como o e-mail: sem elas, `send_in` recusa (`NotifyError::NotMigrated`) e o boot
  loga um `error` que manda rodar o `migrate`.

### 12. Configuração

```yaml
notifications:
  keep_days: 90          # 1..3650
  bell_items: 10         # 1..50
  max_recipients: 1000   # 1..10000
```

A fila `notifications` nasce com a primeira notificação registrada; `jobs.queues: { notifications: 2 }` dá a ela
slots próprios.

### 13. Os testes do app

```rust
let app = TestApp::boot(build, run_migrations).await;
let user = app.sign_in_user().await;
app.post("/shop/orders/7/ship").await.assert_redirect("/shop/orders/7");

app.notifications().assert_notified::<OrderShipped>(Recipient::user(user));
app.notifications().assert_stored(user, |n| n.title == "Pedido 1042 enviado");
app.jobs().drain().await;
app.mail().last_to("ana@example.com").assert_subject("Seu pedido 1042 foi enviado");
```

`app.notifications()`:
- **O que foi enviado:** `assert_notified::<N>(to)`, `assert_notified_where::<N>(to, |n| ..)`,
  `assert_not_notified::<N>()`, `assert_nothing_notified()`. Grava cada `send_in` que fez commit, como o
  `app.events()`.
- **A linha:** `stored(user)` e `assert_stored(user, |n| ..)`.
- **Os canais de fora:** `outcomes()` com o que cada job fez (`sent`, `skipped` e o motivo, `failed`), e
  `assert_skipped::<N>(to, "mail", Reason::OptedOut)`.
- **Todos os caminhos:** `render::<N>(value, to)` chama `to_database` e `to_mail` de um valor, para pegar o método
  que falta antes da produção.

O sininho se testa com `app.get("/__rwfw/notifications/bell")` e o canal com
`app.channel_token("rwfw.notifications.{user}", ..)`.

### 14. Dogfood

- **mod-demo:** a exportação termina com a notificação `demo.export_ready`. Vai ao usuário logado, se houver, pelo
  sininho e pelo e-mail, e ao endereço avulso que a página aceita, só pelo e-mail. Ela substitui o Mailable de
  mesmo nome, que passa a ser o `MailOut::mailable` dela.
- **O layout do rwfw-app** ganha o `<x-bell />`, e a página de preferências do demo (`/demo/notifications`) mostra
  o `catalog()` com um interruptor por canal.

### 15. Documentação, CLI e exports

- `docs/NOTIFICATIONS.md` (`rwfw docs notifications`): o teste de tópicos do `rwfw docs` muda.
- `docs/STREAMS.md`: a seção "Frames".
- Skill `rwfw-notifications`; a `rwfw-events` aponta para ela ("o aviso ao usuário é uma notificação").
- `rwfw new module` gera `src/notifications.rs` (comentário com exemplo) e o declara no `lib.rs`.
- `rwfw new app`: o `<x-bell />` no layout.
- Exports: `rwfw_core::notifications::{Notification, Recipient, Via, DatabaseMessage, MailMessage, MailOut, MailTo,
  Channel, To, NotifyContext, NotifyFailure, NotifyError, Sent, Pref}` e `rwfw_core::notification` (o macro).
- CHANGELOG e UPGRADING da alpha.28.

## Mensagens

| Onde | Texto |
|---|---|
| Boot, tabela ausente | `the rwfw_notifications table is missing: run the app's migrate command` |
| `send_in`, canal não registrado | `notification shop.order_shipped: the channel push is not registered (RwfwApp::notification_channel)` |
| `send_in`, url de fora | `notification shop.order_shipped: the url must be a path of the app, starting with /` |
| `send_in`, destinatários demais | `notification shop.order_shipped: 1500 recipients, over notifications.max_recipients (1000)` |
| Job morto | `notification died` com `notification`, `channel`, `delivery` |
| `send_in`, método que falta | `notification shop.order_shipped has mail in its via but no to_mail` |

## Onde o código mora

- `crates/rwfw-core/src/notifications/`: `mod.rs` (trait, `Recipient`, `Via`, `Sent`), `send.rs`, `job.rs`,
  `database.rs` (tabela, leitura, limpeza), `prefs.rs`, `mail.rs` (`MailOut`, `MailMessage`, o Mailable
  `rwfw.notification`), `bell.rs` (rotas), `channel.rs`, `config.rs`.
- `crates/rwfw-macros/src/notification.rs`.
- `crates/rwfw-core/templates/components/bell/index.html.j2`, `templates/rwfw/notifications/bell.html.j2`,
  `templates/rwfw/mail/notification.{html,txt}.j2`, `static/bell.js`; `static/stream.js` (frames).
- `crates/rwfw-core/src/streams/channels.rs` (o canal do framework).
- `crates/rwfw-core/src/auth.rs` (`user_address`).
- `crates/rwfw-core/src/testing/notifications.rs`.

## Alternativas descartadas

- **Duas tabelas, evento e destinatário (Noticed v2).** Economiza a cópia do texto por destinatário e dá um contador
  por evento. Os apps notificam um ou poucos destinatários, e a linha com o texto pronto é mais simples de ler,
  limpar e paginar.
- **Guardar só os dados e renderizar na leitura (Laravel).** A linha passaria a depender do código de hoje; uma
  notificação velha quebra quando o template muda. O texto pronto, com `data` opcional, evita isso.
- **O sininho como bloco do layout.** Cada aviso rodaria o handler da página em que o usuário estiver, e o layout
  precisaria da contagem em toda renderização (uma consulta a mais por página). O frame custa uma requisição por
  carga de página e uma por aviso.
- **Polling, como o vizzita.** O canal do R23 já existe e não custa nada parado.
- **RLS por usuário.** Quem notifica grava linhas de outros usuários, e o `WITH CHECK` recusaria sem um escopo por
  destinatário. A leitura filtra por `user_id` em todo SQL do core.
- **Marcar como lida por `GET`.** O prefetch do Turbo 8 marcaria ao passar o mouse.
- **Contador desnormalizado por usuário.** Uma linha quente por usuário; o índice parcial basta até a medição dizer
  o contrário.
- **Um job por destinatário com todos os canais.** A falha do e-mail repetiria os outros canais.
- **Tudo pela fila, inclusive o banco** (a ROADMAP). O sininho esperaria o worker, e no SQLite com o worker em outro
  processo não chegaria ao vivo (escolha 4).

## Fora do R26

- Webhook de saída e Slack prontos (escolha 1), com assinatura, retentativa em dias, desativação e a defesa contra
  SSRF. Um app que precise agora escreve um `Channel`.
- Push móvel e Web Push.
- Digest, agrupamento ("5 comentários novos"), arquivar e apagar pela interface.
- Idioma por usuário no core.
- Um livro de entregas por canal além do que já existe (a linha do banco, o livro do e-mail e a tabela de jobs).
- CLI `rwfw notifications`.

## O que fica aberto

- Se o `frame.reload()` do Turbo com `refresh="morph"` mantém o `<details>` aberto durante a recarga. A etapa 0
  confere no Chromium; se não mantiver, o `bell.js` guarda e restaura o estado.
- O texto final das mensagens.

## Release

0.1.0-alpha.28. O que pode mudar para quem já usa:
- `migrate` cria `rwfw_notifications` e `rwfw_notification_prefs`;
- `notification:` passa a ser prefixo reservado de job;
- `notifications` passa a ser nome de seção da config;
- o layout gerado ganha o `<x-bell />` (só nos apps novos);
- um app com um componente `bell` próprio o mantém, porque o do app vence o do framework.

## Testes

- **Envio:** a linha e o job na transação, e nada sem commit; o avulso não grava linha; o `via` vazio não grava
  nada; o mesmo usuário duas vezes recebe uma; `max_recipients`; a `url` de fora recusa antes do SQL (o Postgres
  continua usável depois do erro); o canal não registrado recusa.
- **Opt-out:** o `database` desligado não grava; o `*` desliga todos; o nome vale mais que o `*`; o `mandatory`
  ignora; o e-mail desligado entre o envio e o worker não sai.
- **Job:** o `via` recalculado pula; o `should_send` pula; o usuário apagado pula; o não confirmado pula com
  `required`; o e-mail entra no livro do R22 e sai uma vez na retentativa; o `NotifyFailure::fatal` não retenta.
- **Canal do app:** um canal de teste recebe a mensagem do `To<C>`; o `None` pula.
- **Sininho:** sem sessão, nada; o selo e o "99+"; `seen` zera o selo; `read` de outra linha é 404; o 303 para a
  `url`; o CSRF; o canal recusa outro usuário.
- **Frame:** e2e no Chromium: a notificação recarrega o frame e não a página; o lote misto; a lacuna recarrega os
  dois.
- **Leitura:** a paginação por chave; o filtro por tenant; `mark_all_read` num UPDATE; `forget_user`.
- **Limpeza:** apaga o que passou de `keep_days` e deixa as preferências.
- **Os dois bancos** em tudo o que grava.

## Pronto quando

- `send_in` grava, avisa e enfileira na transação, nos dois bancos.
- O job do e-mail confere `via`, opt-out e `should_send`, resolve o endereço e manda pelo R22.
- O canal do app funciona com um tipo de teste.
- O `<x-bell>` funciona no Chromium, ao vivo, sem refresh da página.
- O opt-out e a API de leitura funcionam.
- O demo usa tudo isso.
- O gate passa, com a documentação, a skill e o CHANGELOG.

## Etapas

0. O canal do framework (`rwfw.notifications.{user}`), o `<x-stream frame>` no `stream.js`, com e2e.
1. A migração, o trait, o macro, `Recipient`, `Via`, `DatabaseMessage` e o `send_in` com o banco.
2. O job `notification:<nome>`: o e-mail (`MailOut`, `MailMessage`, o Mailable `rwfw.notification`), o canal do app,
   o `should_send`, o opt-out no worker e o `auth::user_address`.
3. O opt-out (`prefs`) e a API de leitura.
4. O sininho: o componente, as rotas, os templates, o `bell.js`, o layout gerado e o do dogfood.
5. O `app.notifications()`, a limpeza e o `/health`.
6. O dogfood do demo.
7. A documentação, a skill, o `new module`, o CHANGELOG e o UPGRADING.
