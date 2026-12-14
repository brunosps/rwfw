# R22 — E-mail: Mailables pela fila, transportes com failover e orçamento, livro de envios

Status: rascunho em 14/12/2026, para a revisão adversarial. Sete escolhas foram feitas antes de escrevê-la:

- **o envio é só pela fila.** `state.mail.send_in(&db, m)` enfileira na transação de quem grava, como o
  `enqueue_in` dos jobs, e o worker manda. Não há "mandar agora": um SMTP fora vira espera e retry, nunca erro
  na tela. Quem precisa compensar uma falha (devolver a cota do código, cancelar o convite) usa o gancho
  `Mailable::failed`, que roda quando o envio morre, como o `on_dead` do R19;
- **há um livro de envios, `rwfw_mails`, com prazo.** Uma linha por mensagem: Mailable, destinatários,
  assunto, transporte, id do provedor e estado. O `sending` é commitado antes da chamada ao provedor, e o
  desfecho depois. Uma tentativa que acha `sending` sem desfecho segue a política do Mailable: manda de novo
  (o padrão) ou desiste. O livro responde ao suporte e alimenta o `rwfw mail list`; a linha some depois de
  `mail.keep_days` (30);
- **os transportes são `smtp`, `ses`, `log` e `memory`, mais um trait para o app plugar outro.** O `smtp` vem
  do lettre 0.11.26 async, com pool, os modos `starttls`, `tls` e `none`, prazo e a recusa de senha em texto
  puro fora do loopback. O `ses` fala com a API v2 (mensagem Raw), assinada com `aws-sigv4` sobre o reqwest que
  o rwfw já tem;
- **o failover passa ao próximo transporte só quando o provedor certamente não pegou a mensagem**: não
  conectou, o TLS ou a autenticação falharam, ele respondeu com um código de recusa, o HTTP falhou antes de
  chegar, ele pediu para esperar, ou o orçamento do transporte recusou. Um erro ambíguo (a conexão caiu
  esperando a resposta do fim da mensagem) tenta o mesmo transporte mais tarde. Uma recusa permanente da
  mensagem (destinatário inválido, conteúdo recusado) não passa adiante: o envio morre com o motivo;
- **a redefinição de senha e a confirmação de e-mail do mod-auth ficam fora**, num item novo logo depois deste
  (R22a). O R22 entrega a infraestrutura, e o app de dogfood usa um e-mail de exemplo;
- **o idioma tem só o gancho.** `Mailable::locale()` escolhe o template do idioma, põe o `Content-Language` e
  passa `locale` ao template. O catálogo de traduções fica com o item do i18n;
- **os dados do Mailable no job são `sensitive` por padrão**: saem do log e da linha quando o envio termina.
  `#[mailable(sensitive = false)]` os mantém, para ver os dados de um envio que falhou.

Item R22 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R19 (a fila) e usa o
R21 (o orçamento de cada transporte e a espera do job recusado) e o R14 (o relógio dos testes). O R22a, o R26
(notificações) e o R34 (link mágico) dependem dele.

## O que acontece hoje

### Nos apps

Levantamento de 14/12/2026 (`~/trabalho/rwfw/r22/levantamento-apps.md`). Cada app escreveu o próprio envio, e
cada um tem um defeito que o R22 resolve:

- **lettrebox** (lettre async): um transporte novo por mensagem, sem prazo (fica nos 60 s do lettre). O
  `starttls: true` liga o TLS implícito da porta 465, e o `false` manda em texto puro. A fila própria
  (`lettrebox.jobs`, worker de 5 s, 5 tentativas) guarda o token cru, como `sensitive`, mas o enqueue fica fora
  da transação do cadastro. O MailHog é o padrão também no compose de deploy. O texto vai em inglês, sem link,
  só com o token.
- **Coffrebox** (lettre async): os modos `starttls`, `tls` e `none` estão certos, com recusa de credencial em
  texto puro fora do loopback e prazo de 15 s. Não há fila: o handler espera o envio num `tokio::spawn` e, se
  falhar, devolve a cota do código e mostra "e-mail indisponível". Os e-mails saem só em texto, por política,
  no idioma do destinatário (`users.locale`), com `Content-Language` e o Message-ID no domínio do remetente.
- **clia-wks/portal** (lettre síncrono): `SmtpTransport` síncrono dentro do handler async, sempre pelo
  `builder_dangerous`, ou seja, em texto puro também em produção, com credencial. Sem prazo, sem pool, sem
  retry; uma falha vira 422 com o erro SMTP cru.
- **Vizzita** (NestJS, nodemailer, pg-boss): fila durável com 5 tentativas e DLQ, uma linha de entrega por
  destinatário, templates por tenant no banco, VERP e DSN nas convocações legais. As variáveis saem com escape
  HTML também na parte de texto.
- **crediuz** (Rails): `deliver_later` sem adaptador de fila (o `:async` em processo perde o e-mail no
  restart). A recuperação de senha reusa o template de boas-vindas, com links para `localhost:3001`.

Em comum: todos têm Mailpit ou MailHog no compose e três escreveram o próprio fake de teste. Só dois têm fila
durável, e todo app Rust tem um bug ou uma guarda própria no TLS.

### No rwfw

Levantamento do código em 14/12/2026 (`pesquisa-codigo-fila.md` e `pesquisa-codigo-app.md`, na mesma pasta).
O rwfw não manda e-mail. O que já existe e o R22 usa:

- **a fila do R19:** `enqueue_in(&conn, job)` na transação, retry com backoff, `on_dead` por um job
  `rwfw.dead_hook`, `sensitive` por tipo, filas com concorrência própria (`jobs.queues: { mail: 2 }`), a espera
  sem gastar tentativa quando um orçamento recusa (`ErrorKind::of_refusal`, `jobs/mod.rs:822-871`) e
  `app.jobs()` nos testes;
- **o orçamento do R21:** taxa, concorrência entre instâncias, pausa pelo `Retry-After` e disjuntor com sonda,
  declarado por nome. O core ainda não declara nenhum orçamento `rwfw.*`, mas o caminho existe: o limite
  legado `rwfw.security.auth` é declarado pelo core só quando a config o liga (`limits/layer.rs:136-156`);
- **o MiniJinja:** `state.view.render_to_string(name, ctx)` roda fora de um request. As props que o extractor
  `View` mescla (`app_url`, `app_title`, `csrf_token`..) saem vazias, sem erro, porque o ambiente usa
  `UndefinedBehavior::Chainable`. O `route()` e o `asset()` dão caminhos relativos. Toda renderização do
  processo passa por um `Mutex` (`minijinja-autoreload`);
- **as camadas de templates:** o overlay ao lado do executável, depois a raiz do app (sem namespace, casa
  qualquer nome), depois uma raiz por módulo (namespace `Module::name()`), depois o embed. O rwfw-core não traz
  template nenhum: layouts e componentes são do app, copiados pelo `rwfw new app`;
- **as rotas de dev:** `/components` e o livereload respondem 404 fora de `is_development()`. O ambiente
  padrão, sem `RWFW_ENV` nem `env:`, é `development`;
- **os comandos:** o CLI repassa `rwfw cache ..` ao binário do app (`__rwfw cache:clear`), que só tem a config,
  não o `AppState`.

### Verificado

- **lettre 0.11.26** (09/12/2026), Rust 1.85. É o mínimo, por correções de segurança: injeção de comando e de
  cabeçalho, um `?tls=` mal escrito que virava conexão sem TLS e o STARTTLS pulado quando anunciado em
  minúsculas. A feature `ring` escolhe o provedor do rustls (`rustls?/ring`), então o lettre não precisa de um
  provedor instalado no processo. Com `default-features = false` e `builder`, `smtp-transport`, `pool`,
  `tokio1`, `tokio1-rustls`, `ring` e `webpki-roots`, não puxa o OpenSSL.
- **O erro do lettre** separa a resposta do servidor (`is_transient()` para 4yz, `is_permanent()` para 5yz,
  `status()` com o código) da falha de conexão, de TLS e de rede (`is_timeout()`, `is_tls()`). O código
  estendido (`5.1.1`) só aparece no texto da resposta.
- **O pool do lettre** limita só as conexões ociosas: um envio sem conexão ociosa abre outra. Quem limita a
  concorrência é o orçamento.
- **Sem `message_id`, o lettre gera `<aleatório@HOSTNAME>`**: o id do container. O R22 sempre passa o seu.
- **SES v2:** `POST /v2/email/outbound-emails` com `Content.Raw` leva os bytes da mensagem como estão (o
  `Simple` recusa vários cabeçalhos). O SES troca o Message-ID e não tem idempotência. Até 40 MB e 50
  destinatários por mensagem; no sandbox, 200 por dia e 1 por segundo. As cotas contam destinatários.
- **aws-sigv4 1.x** sozinho são 61 pacotes e 9 s de build, sem C; o `aws-sdk-sesv2` com o `aws-config` seriam
  178 pacotes, 69 s e o `aws-lc-sys`.
- **html2text 0.17** com a feature `css` lê o CSS do documento: esconde o preheader oculto, põe os links em
  notas e as tabelas em colunas. Traz o html5ever 0.40, que hoje só entra pela feature `testing`.
- **css-inline 0.27** (Rust 1.88): com `default-features = false` não tem cliente HTTP; com
  `load_remote_stylesheets(false)` e `keep_at_rules(true)` mantém as media queries. Traz uma terceira versão
  do `selectors` no lock.
- **Mailpit 1.35** (`axllent/mailpit`): SMTP na 1025, interface e API na 8025, `HEALTHCHECK` embutido. O modo
  chaos (`MP_ENABLE_CHAOS`) devolve 4xx e 5xx reais no SMTP.
- **O `uuid` do workspace não tem `v7`**: o Message-ID em UUIDv7 pede a feature.

## Quem usa

- **Coffrebox:** os 10 e-mails (código de cadastro, convites, avisos de segurança) saem do `tokio::spawn` para
  a fila. A compensação na falha vira o `failed`; a política de "só texto" vira um Mailable com só o `.txt.j2`;
  o idioma do destinatário vira o `locale()`.
- **lettrebox:** a fila própria de e-mail sai, e o enqueue passa a ficar na transação do cadastro. O transporte
  é o `smtp` com o modo TLS certo; o Stalwart do lettrebox pode ser o transporte do Coffrebox.
- **clia-wks:** o `SmtpTransport` síncrono no handler sai. O convite enfileira na transação, e o "e-mail não
  enviado" vira o `failed`.
- **Vizzita (api-broker):** não manda e-mail hoje. Os templates por tenant no banco e o VERP ficam fora.
- **R22a, R26 e R34:** a redefinição de senha, as notificações por e-mail e o link mágico são Mailables.

## O que muda

### 1. O Mailable

Um Mailable é um tipo com os dados do e-mail, que vão no job, e um `impl Mailable` marcado com
`#[mailable(..)]`, como o `#[job]` do R19:

```rust
// crates/modules/billing/src/mail.rs
use rwfw_core::mail::{Address, Envelope, MailContext, Mailable};
use rwfw_macros::mailable;

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    pub to: Address,
    pub order_id: Uuid,
}

#[mailable(name = "billing.receipt")]
impl Mailable for Receipt {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your receipt")
    }

    async fn context(&self, ctx: &mut MailContext) -> anyhow::Result<minijinja::Value> {
        let order = orders::find(ctx.db(), self.order_id).await?;
        ctx.attach("receipt.pdf", "application/pdf", pdf::receipt(&order)?);
        Ok(minijinja::context! { order })
    }

    fn preview() -> Self {
        Receipt { to: Address::parse("ana@example.com").unwrap(), order_id: Uuid::nil() }
    }
}
```

O trait:

```rust
pub trait Mailable: Serialize + DeserializeOwned + Send + Sync + 'static {
    const NAME: &'static str;                 // o #[mailable] escreve
    fn options() -> MailOptions;              // o #[mailable] escreve
    fn envelope(&self) -> Envelope;
    fn context(&self, ctx: &mut MailContext)
        -> impl Future<Output = anyhow::Result<minijinja::Value>> + Send;
    fn preview() -> Self;
    fn locale(&self) -> Option<String> { None }
    fn failed(self, ctx: &MailContext, failure: MailFailure)
        -> impl Future<Output = anyhow::Result<()>> + Send { async { Ok(()) } }
}
```

- **`envelope`** é síncrono e só lê o próprio valor: destinatários, assunto, remetente e cabeçalhos. Roda no
  enqueue, para validar e gravar o livro, e de novo no worker, para montar a mensagem (seção 4).
- **`context`** roda no worker, a cada tentativa, e devolve o contexto do template. É onde o e-mail lê o banco e
  gera os anexos. `MailContext` tem `state()`, `db()` (o `ScopedDb` do job, com o tenant e o usuário de quem
  enfileirou), `scope()`, `mail_id()`, `attempt()`, `locale()`, `get::<T>()` e `attach(nome, mime, bytes)`.
- **`preview`** dá um valor de exemplo para o `/dev/mail` (seção 12) e para os testes. É obrigatório: um
  e-mail sem preview não aparece na página de dev, e escrevê-lo custa três linhas.
- **`locale`** escolhe o idioma (seção 2).
- **`failed`** roda quando o envio morre (seção 9).

**As chaves do `#[mailable]`:**

| Chave | Padrão | O que é |
|---|---|---|
| `name` | obrigatório | o nome estável, gravado no job e no livro: segmentos `[a-z0-9_]` separados por `.`, de 1 a 100 bytes, `<módulo>.<e-mail>` por convenção. `rwfw.` é do framework |
| `template` | do nome | o caminho do template sem extensão (seção 2) |
| `sensitive` | `true` | os dados saem do log e da linha do job quando o envio termina (seção 10) |
| `attempts` | `10` | tentativas de envio, como no job |
| `timeout` | `"2m"` | por tentativa, contando o `context`, a renderização e o envio |
| `on_uncertain` | `"resend"` | `"resend"` ou `"skip"`: o que fazer quando uma tentativa acha o envio anterior sem desfecho (seção 8) |

O macro confere as chaves na compilação, como o `#[job]`, e registra o tipo pelo `inventory` (pelo
`rwfw_core::__private`, então o crate do app não precisa depender do `inventory`). O boot carrega o registro:
nome inválido ou repetido para o boot com os dois tipos na mensagem, e o prefixo `rwfw.` só passa nos crates
do framework.

**Por que atributo e não `#[derive(Mailable)]`**, como o ROADMAP dizia: um derive não pode implementar o trait
que o usuário também implementa à mão. O derive teria de escrever um segundo trait de metadados (o caminho do
`ReactiveComponent`), e o usuário escreveria dois blocos. O `#[mailable]` sobre o `impl` é o molde do `#[job]`,
que os apps já usam.

**Os dados mudam com cuidado**, como os args de um job (`docs/JOBS.md`): um campo novo leva
`#[serde(default)]`, um renomeado `#[serde(alias = "..")]`. Um e-mail na fila com dados que a versão nova não lê
morre com `undecodable`. Um Mailable renomeado ou removido com e-mails na fila morre com `unknown mailable`:
mantenha o nome antigo até a fila esvaziar.

**O tamanho:** os dados vão no job, até `jobs.max_args_bytes` (64 KB). Um PDF não vai nos dados: vai o id, e o
`context` gera o anexo.

### 2. Os templates

**Os nomes.** O primeiro segmento do nome é o módulo; o resto, com `.` virando `/`, é o arquivo dentro de
`mail/`:

| Mailable | Templates |
|---|---|
| `billing.receipt` | `billing/mail/receipt.html.j2` e `billing/mail/receipt.txt.j2` |
| `billing.invoice.overdue` | `billing/mail/invoice/overdue.html.j2` e `.txt.j2` |

`billing/..` é o namespace do módulo `billing`: o arquivo mora em `crates/modules/billing/web/templates/mail/`.
Um Mailable do crate do app, sem módulo, usa o próprio nome como caminho na raiz do app
(`app.welcome` → `web/templates/app/mail/welcome.html.j2`). `#[mailable(template = "..")]` troca o caminho.

**O que existe decide as partes:**

- `.html.j2` e `.txt.j2`: `multipart/alternative` com as duas;
- só `.html.j2`: as duas partes, com o texto gerado do HTML pelo `html2text` (os links em notas, o que é
  oculto por CSS fora, as tabelas em colunas);
- só `.txt.j2`: só texto, `text/plain` (a política do Coffrebox);
- nenhum dos dois: o boot para, com o nome do Mailable e os dois caminhos procurados.

A extensão `.txt.j2` sai sem escape HTML, pelo padrão do MiniJinja (ele olha a extensão sem o `.j2`). Assim o
texto não sai com `&amp;`, o bug que o levantamento achou no Vizzita.

**O layout.** O rwfw-core passa a trazer templates próprios, numa camada nova abaixo do embed:
`rwfw/mail/layout.html.j2`, um layout de e-mail simples (tabela centrada, largura máxima de 600 px, o
`app_title` no topo, um bloco `preheader` oculto e um rodapé), e `rwfw/mail/layout.txt.j2`. Os templates do
e-mail estendem o layout:

```jinja
{% extends "rwfw/mail/layout.html.j2" %}
{% block preheader %}Your receipt for order {{ order.number }}{% endblock %}
{% block content %}
  <h1>Thanks, {{ order.customer_name }}</h1>
  <p><a href="{{ url('/orders/' ~ order.id) }}">See your order</a></p>
{% endblock %}
```

O app troca o layout pondo `rwfw/mail/layout.html.j2` na raiz de templates dele, que vem antes da camada do
rwfw, como já troca as páginas do mod-auth. A camada do rwfw fica embutida no binário (`include_str!`), então
não depende do disco nem da imagem Docker. O layout do app não pode estender o `layouts/base.html.j2` das
páginas: esse traz `<script>`, o CSRF e as props do request, que no worker saem vazias.

**O contexto do template** é o valor de `context`, mais o que o rwfw põe:

- `app_title` e `app_url` da config;
- `locale`, quando o Mailable tem um;
- `mail`, com `name` e `id`;
- `subject`, o assunto do envelope.

O que o `context` devolver com o mesmo nome vence.

**URLs absolutas.** Num e-mail um link relativo não funciona. Na renderização de e-mail, `route()` e `asset()`
devolvem a URL inteira, com o `app.url` na frente, e a função nova `url(caminho)` faz o mesmo com qualquer
caminho. O `app.url` passa a ser obrigatório quando o binário tem um Mailable, salvo em dev e nos testes, onde
o padrão é `http://localhost:{server.port}` e `http://localhost`.

**Variável ausente.** O ambiente do rwfw usa `UndefinedBehavior::Chainable`: uma variável escrita errado sai
vazia, sem erro. O e-mail usa o mesmo ambiente (e o mesmo carregador, os mesmos filtros e o autoreload), então
herda isso. O `/dev/mail` e o `app.mail().render(..)` mostram o resultado; um ambiente estrito só para e-mail
fica fora (seção "Fora do R22").

**O idioma.** Com `locale()` = `Some("pt-BR")`, o worker procura `billing/mail/receipt.pt-BR.html.j2`, depois
`billing/mail/receipt.pt.html.j2`, depois `billing/mail/receipt.html.j2`, e o mesmo para o `.txt.j2`, cada parte
por si. Põe `Content-Language: pt-BR` e passa `locale` ao template. Uma tag fora do formato BCP 47 simples
(`[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*`) é ignorada, com um `warn`. O assunto vem do `envelope`, que tem o valor e
pode escolher o texto pelo idioma.

**O CSS.** Depois de renderizar, o HTML passa pelo `css-inline`: o `<style>` do layout e do template vira
`style=""` em cada elemento, as media queries ficam no `<style>` (`keep_at_rules`), e nenhuma folha de estilo
externa é buscada. Um `<link rel="stylesheet">` fica como está, com um `warn` no primeiro envio do Mailable.

**Onde roda.** A renderização usa o `Mutex` do ambiente, como as páginas. O inline do CSS e o `html2text` rodam
depois, fora dele, num `spawn_blocking`.

**O boot confere** cada Mailable registrado: que exista ao menos um dos dois templates do caminho base (os de
idioma são opcionais), e que os `route('..')` e `asset('..')` literais dos templates existam, pela mesma
checagem das páginas (os `.txt.j2` entram nela). Um template que falta para o boot, em todo ambiente.

### 3. O envio: `state.mail` e o job `rwfw.mail`

```rust
async fn checkout(State(state): State<AppState>, db: ScopedDb, ..) -> Result<Redirect, AppError> {
    let order = orders::create(&db, ..).await?;
    state.mail.send_in(&db, Receipt { to: order.email.clone(), order_id: order.id }).await?;
    Ok(Redirect::to(..))
}
```

| Método | Faz |
|---|---|
| `send_in(&conn, m)` | enfileira na transação de `conn` (`ScopedDb`, `ScopedTransaction`, `DatabaseTransaction`..., os mesmos do `enqueue_in`) e grava a linha do livro na mesma transação |
| `send(m)` | o mesmo, numa transação própria no pool, para quem não está numa |
| `send_in(&conn, Delivery::new(m).delay(d))` | com `delay`, `run_at` ou `scope`, como o `Enqueue` |

O `send_in` devolve o `MailId` (um UUIDv7). Um rollback de quem enviou leva o job e a linha do livro juntos:
nenhum e-mail de um pedido que não existe.

**O enqueue confere**, e um erro volta para quem enviou, antes de qualquer envio:

- o `envelope`: ao menos um destinatário, no máximo 50 no total (o limite do SES), endereços válidos, assunto
  sem CR nem LF e com até 998 bytes, e cabeçalhos extras válidos (seção 4);
- o remetente: o do envelope, ou o `mail.from` da config. Sem nenhum dos dois, é erro;
- o tamanho dos dados, pelo `jobs.max_args_bytes`.

**O job.** Todo e-mail é um job de nome `rwfw.mail`, na fila `mail` (`mail.queue` troca o nome), com os
argumentos:

```json
{"mail": "billing.receipt", "id": "0193b0c4-..", "data": {"to": "ana@example.com", "order_id": ".."}}
```

O `rwfw.mail` é um nome embutido do framework, como o `rwfw.dead_hook` já é: o worker o despacha pelo nome, sem
um tipo `#[job]`. Ele só existe quando o binário registra ao menos um Mailable. Um app sem e-mail continua sem
jobs (sem worker, sem a recusa do `main` sem `process::run`, sem a recusa do `rwfw-tauri`). Um app com Mailables
passa a ter jobs, com tudo o que isso pede: o `process::run` e um worker que sirva a fila `mail`. Um app desktop
(`rwfw_tauri::desktop::attach`) com Mailables é recusado no boot, como um com jobs.

- **`sensitive` passa a valer por envio.** Hoje vale por tipo; o `Enqueue` ganha um campo interno, e o
  `rwfw.mail` grava em cada linha o `sensitive` do Mailable.
- **`attempts` e `timeout`** do `#[mailable]` vão para a linha, como os do `Enqueue`. O backoff é o padrão dos
  jobs (exponencial de 15 s a 1 h).
- **Sem dedupe:** a regra de dedupe é por tipo de job, e o `rwfw.mail` é um tipo só. Dois `send_in` iguais
  mandam dois e-mails. Quem precisa de "um por pedido" confere no próprio banco antes de enviar.
- **O tenant:** o `send_in` num `ScopedDb` leva o escopo, e o `context` roda com ele. O `runtime_role` do R17
  não pede `unscoped` para o `rwfw.mail`: o envio roda no escopo de quem enfileirou, como qualquer job.

**O worker, a cada tentativa:**

1. acha o Mailable pelo nome (`unknown mailable` mata o job) e lê os dados (`undecodable` mata o job);
2. lê a linha do livro: `sent` encerra o job sem mandar (a tentativa anterior mandou e caiu antes de concluir o
   job); `sending` é uma tentativa anterior sem desfecho, e segue a política `on_uncertain` (seção 8);
3. roda o `envelope` e aplica o `redirect_to` e o `allow_domains` (seção 11);
4. roda o `context`, renderiza, faz o inline do CSS e o texto, e monta a mensagem MIME (seção 4);
5. tenta os transportes na ordem do `mail.send_by`, cada um com o seu orçamento (seções 6 e 7);
6. grava o desfecho no livro e conclui, tenta de novo ou morre.

**A fila `mail`** tem laço e vagas próprios no worker (`jobs.queues: { mail: 2 }`; sem a entrada, vale o
`jobs.concurrency`). Uma rajada de e-mails não ocupa as vagas da `default`. Duas apps no mesmo banco não podem
servir a mesma fila: com e-mail nas duas, uma delas troca o `mail.queue`.

### 4. A mensagem

**O envelope:**

```rust
Envelope::to(address)              // o primeiro destinatário
    .to(outro)                     // mais destinatários
    .cc(address).bcc(address)
    .subject("Your receipt")
    .from(Address::named("Billing", "billing@example.com")?)   // senão, mail.from
    .reply_to(address)             // senão, mail.reply_to, se houver
    .header("X-Entity-Ref-ID", order_id.to_string())
```

`Address` é um endereço com nome opcional, validado na construção (`Address::parse("Ana <ana@example.com>")`,
`Address::named(nome, email)`), que vira texto no JSON dos dados. O domínio passa pelo IDNA do lettre.

**Os cabeçalhos que o rwfw põe:**

- `Message-ID: <{mail_id}@{domínio do From}>`. O `mail_id` nasce no enqueue, então o Message-ID é o mesmo em
  toda tentativa e no livro. Nunca o hostname do container;
- `Date`, da hora da tentativa;
- `From`, `To`, `Cc`, `Reply-To` e `Subject` (o `Bcc` nunca vai no cabeçalho: só no envelope SMTP);
- `MIME-Version` e as partes;
- `Content-Language`, com o `locale`;
- `Auto-Submitted: auto-generated` (RFC 3834), para as respostas automáticas não responderem.

Não põe `X-Mailer`, `X-Priority`, `Precedence` nem `List-Unsubscribe`: este último é de e-mail de inscrição e
entra nas notificações (R26), com URL assinada.

**Os cabeçalhos extras** do `.header(nome, valor)`: o nome começa com `X-`, tem só `[A-Za-z0-9-]` e não é um dos
que o rwfw põe; o valor não tem CR nem LF. Um nome fora disso é erro no enqueue.

**As partes:** `multipart/mixed` quando há anexos, com `multipart/alternative` (texto e HTML) dentro; sem anexo,
só o `alternative`, ou só o `text/plain`. O lettre escolhe a codificação de cada parte.

**Os anexos:** `ctx.attach(nome, mime, bytes)` no `context`. A soma passa de `mail.max_attachments_mb` (10)?
O envio morre com `attachments too large`, sem tentar de novo, porque a próxima tentativa geraria o mesmo. Imagem
inline por `cid:` fica fora.

**O tamanho da mensagem** acima de 40 MB, o limite do SES, morre do mesmo jeito.

### 5. Os transportes

```yaml
mail:
  from: "Example <noreply@example.com>"
  transports:
    relay:
      driver: smtp
      host: smtp.example.com
      port: 587
      tls: starttls
      username: apikey
      password_env: SMTP_PASSWORD
    ses:
      driver: ses
      region: us-east-1
  send_by: [relay, ses]
```

Cada transporte tem um nome (segmentos `[a-z0-9_]`, que não podem ser nome de campo do orçamento, como `rate`)
e um `driver`. `mail.send_by` é a ordem do failover; com um transporte só, ele é o padrão.

**`smtp`**, pelo lettre async:

| Chave | Padrão | O que é |
|---|---|---|
| `host` | obrigatório | |
| `port` | 587 com `starttls`, 465 com `tls`, 25 com `none` | |
| `tls` | `starttls` | `starttls`: o servidor tem de oferecer o STARTTLS, senão falha (nunca cai para texto puro); `tls`: TLS implícito (465); `none`: sem TLS |
| `username`, `password_env` | nenhum | `password_env` é o nome da variável de ambiente com a senha, como o `client_secret_env` do SSO. `RWFW__MAIL__TRANSPORTS__RELAY__PASSWORD` também serve |
| `timeout_secs` | 15 | a conexão e cada comando |
| `hello_name` | o domínio do `mail.from` | o nome no EHLO, nunca o hostname do container |
| `pool_idle` | 4 | conexões ociosas guardadas |

- **Senha em texto puro:** `tls: none` com `username` para o boot, a menos que o host seja loopback
  (`localhost`, `127.0.0.0/8`, `::1`). O Mailpit do dev não pede senha.
- **Certificados:** as raízes do `webpki-roots`, embutidas. Um relay interno com CA própria fica fora (seção
  "Fora do R22").

**`ses`**, pela API v2, com a mensagem Raw:

| Chave | Padrão | O que é |
|---|---|---|
| `region` | obrigatório | |
| `access_key_id_env`, `secret_access_key_env`, `session_token_env` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | os nomes das variáveis com as credenciais |
| `configuration_set` | nenhum | o `ConfigurationSetName` |
| `endpoint` | `https://email.{region}.amazonaws.com` | para testes e regiões especiais |
| `timeout_secs` | 15 | |

- A chamada é `POST /v2/email/outbound-emails` com `Content.Raw.Data` (os bytes da mensagem em base64) e
  `Destination` tirado do envelope, assinada com SigV4 pelo `aws-sigv4`, sobre o reqwest 0.12 do rwfw.
- **Atrás da feature `ses` do rwfw-core**, desligada por padrão: o `aws-sigv4` são 61 pacotes que um app sem SES
  não precisa compilar. Um `driver: ses` sem a feature para o boot com "the `ses` driver needs the feature `ses`
  of rwfw-core".
- As credenciais vêm só das variáveis. A cadeia da AWS (perfil, role da instância, IMDS) fica fora.

**`log`** escreve um `info` com o Mailable, o id, os destinatários e o assunto, e o texto em `debug`. É o padrão
em desenvolvimento sem transporte configurado. Em produção, só se estiver no `send_by` de propósito.

**`memory`** guarda as mensagens na memória do `AppState`. É o padrão nos testes (seção 17).

**Um transporte do app** implementa o trait e entra pelo `RwfwApp`:

```rust
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    async fn send(&self, message: &OutgoingMessage) -> Result<Accepted, TransportError>;
}

RwfwApp::new(config).mail_transport("stalwart", Arc::new(StalwartJmap::new(..)))
```

```yaml
mail:
  transports:
    stalwart: { driver: app }
```

`OutgoingMessage` tem os bytes da mensagem (`raw()`), o remetente e os destinatários do envelope SMTP, o
`message_id` e o `mail_id`. `Accepted` tem o id do provedor, se houver. `TransportError` diz se o provedor
pegou a mensagem (seção 6). O nome `MailBackend` fica livre: a documentação e o lettrebox já o usam para outra
coisa.

**Sem `mail:` na config:**

- em desenvolvimento, um transporte `log` só;
- nos testes, um `memory` só;
- em qualquer outro ambiente, com um Mailable no binário, o boot para: "mail has no transport: set
  mail.transports, or mail.send_by: [log] to drop the mails on purpose". Um e-mail de redefinição de senha que
  some em silêncio é pior que um boot que não sobe.

### 6. O failover e o que cada erro quer dizer

O worker tenta os transportes na ordem do `send_by`, até um aceitar. Cada falha tem uma de quatro classes:

| Classe | Quer dizer | O que o worker faz |
|---|---|---|
| **não pegou** | o provedor certamente não ficou com a mensagem | passa ao próximo transporte |
| **pediu espera** | o provedor limitou a taxa ou a cota | pausa o orçamento do transporte e passa ao próximo |
| **ambíguo** | pode ter ficado | não passa adiante: a tentativa falha e o mesmo transporte tenta de novo depois |
| **recusou a mensagem** | o destinatário ou o conteúdo é inválido, e nenhum transporte aceitaria | o envio morre com o motivo |

Quando nenhum transporte aceita e ao menos um falhou por conta própria ("não pegou" ou "ambíguo"), a
tentativa falha e gasta uma tentativa do job, com o erro de cada transporte. Quando todos só pediram espera ou
foram recusados pelo próprio orçamento, o job espera até o menor prazo, sem gastar tentativa (seção 7).

**No SMTP:**

| Falha | Classe |
|---|---|
| a conexão não abre (recusada, DNS, prazo da conexão), o TLS falha, o servidor não oferece o STARTTLS | não pegou |
| resposta 421, 450, 451 ou 452, ou 454 com "throttl" no texto | pediu espera |
| resposta 530, 534, 535 ou 538 (autenticação), ou 5xx com código estendido `5.7.x` | não pegou |
| resposta 550, 551, 553 ou 554 com código estendido `5.1.x` (endereço), `5.6.x` (conteúdo) ou `5.3.4` (tamanho), ou 552 | recusou a mensagem |
| qualquer outra resposta 4xx | não pegou |
| qualquer outra resposta 5xx | não pegou |
| prazo ou erro de rede depois de a conexão abrir | ambíguo |

Uma resposta do servidor, qualquer que seja, quer dizer que ele não aceitou a mensagem: o aceite é o 250 depois
do fim dos dados. O único caso ambíguo é a conexão que cai sem resposta. O lettre não diz em que comando a
conexão caiu, então todo erro de rede depois da conexão aberta conta como ambíguo, mesmo um que caiu no EHLO.
O disjuntor resolve o servidor que trava: cada ambíguo conta como falha no orçamento, e cinco seguidas abrem o
circuito do transporte; daí o orçamento recusa, e a recusa é "não pegou", que passa ao próximo.

**Num destinatário de vários**, um 550 no `RCPT TO` de um deles recusa a mensagem inteira no lettre. O envio morre
com o motivo. Um e-mail pessoal tem um destinatário: é o padrão que o guia recomenda.

**No SES:**

| Resposta | Classe |
|---|---|
| 200 | aceito; o `MessageId` vai para o livro |
| 429, ou um erro com "Throttling" ou "Maximum sending rate" | pediu espera (o `Retry-After`, se houver, ou o `default_pause`) |
| 400 com "Daily message quota exceeded" | pediu espera, até o início do dia seguinte em UTC |
| 400 `SendingPausedException`, `AccountSuspendedException`, `MailFromDomainNotVerifiedException`, 403 (credencial) | não pegou |
| 400 `MessageRejected`, `BadRequestException` | recusou a mensagem |
| 502, 503, 504 | não pegou |
| 500, prazo ou erro de rede depois de enviar o pedido | ambíguo |
| a conexão não abre, o TLS falha | não pegou |

**`log` e `memory`** sempre aceitam; o `memory` pode simular cada classe nos testes (seção 17).

**Um transporte do app** devolve a classe no `TransportError`: `NotTaken(motivo)`, `Throttled { retry_after,
motivo }`, `Uncertain(motivo)` ou `Rejected(motivo)`.

### 7. Um orçamento por transporte

O core declara, para cada transporte da config, o orçamento `rwfw.mail.<nome>`:

- `.concurrency(4)`: até 4 envios ao mesmo tempo pelo transporte, entre todas as instâncias;
- `.circuit(5, 1.minutes(), 30.seconds())`: cinco falhas seguidas em um minuto pausam o transporte por 30 s,
  com a sonda do R21 na volta;
- sem taxa: o provedor que limita diz isso com um 429 ou um 4xx, e a pausa vem dele. A config põe uma taxa
  quando o provedor tem uma conhecida: `limits.budgets.rwfw.mail.ses: { rate: 14, period_secs: 1 }`.

O `memory` e o `log` não têm orçamento. Um `limits.budgets.rwfw.mail.<nome>` de um transporte que não existe
para o boot, como qualquer nome que nenhum código declara (um erro de digitação).

**Cada envio** toma o orçamento do transporte com `acquire()`, peso 1 (uma mensagem), e acerta no fim:

| Desfecho | `Outcome` |
|---|---|
| aceito | `Ok` |
| recusou a mensagem | `Ok`: o transporte funciona, a mensagem é que não passa |
| não pegou | `Failed` |
| ambíguo | `Failed` |
| pediu espera | `RetryAfter(d)` com o prazo do provedor, ou `Throttled` |

**A recusa do orçamento** (pausa, circuito, concorrência ou taxa) conta como "não pegou" e passa ao próximo
transporte. Quando todos recusam, o job espera até o menor `retry_at` entre as recusas, sem gastar tentativa,
pelo caminho do R21 (`waits`, até `jobs.max_waits`). Com o banco fora, os orçamentos recusam com `Unavailable`:
a tentativa falha e gasta uma tentativa, como qualquer erro.

**Peso 1 por mensagem, não por destinatário.** As cotas do SES contam destinatários, mas um e-mail pessoal tem
um. Contar destinatários pediria um `burst` do tamanho do maior envio, senão um e-mail com 2 destinatários e
`burst` 1 nunca passaria (`Impossible`). Um app que manda para muitos de uma vez ajusta a taxa.

### 8. O livro de envios, `rwfw_mails`

Uma linha por e-mail, gravada no enqueue, na transação de quem enviou:

| Coluna | O que é |
|---|---|
| `id` | o `MailId`, UUIDv7 |
| `mailable` | o nome |
| `tenant_id` | o tenant do escopo do enqueue, se houver |
| `job_id` | o job `rwfw.mail` |
| `message_id` | o Message-ID |
| `sender` | o From |
| `recipients` | To, Cc e Bcc, em JSON (`{"to": [..], "cc": [..], "bcc": [..]}`) |
| `subject` | o assunto |
| `state` | `queued`, `sending`, `sent`, `failed`, `uncertain` ou `skipped` |
| `transport` | o transporte da última tentativa |
| `provider_id` | o id do provedor (o `MessageId` do SES, a resposta do 250 no SMTP) |
| `attempts` | as tentativas que chegaram ao provedor |
| `last_error` | o erro da última tentativa, com o texto do provedor |
| `created_at`, `sent_at`, `updated_at` | |

**As transições:**

- o enqueue grava `queued`;
- antes de chamar um transporte, o worker grava `sending`, o transporte e `attempts + 1`, e **commita**, numa
  conexão própria do pool (não na transação do job, que volta atrás em qualquer erro);
- aceito: `sent`, com o `provider_id` e o `sent_at`, commitado antes de concluir o job;
- uma falha que tenta de novo: volta a `queued`, com o `last_error`;
- o envio morre (tentativas esgotadas, recusa da mensagem, `unknown mailable`, prazo do job): o gancho de morte
  grava `failed`, com o motivo (seção 9);
- o `allow_domains` tirou todos os destinatários: `skipped`, e o job conclui (seção 11).

**`sending` sem desfecho.** Uma tentativa que começa e acha `sending` sabe que a anterior chamou um transporte e
não gravou o resultado: o processo caiu, o prazo do job venceu, ou o banco falhou depois do aceite. Pode ter
saído. O Mailable decide:

- `on_uncertain = "resend"` (o padrão): manda de novo, com o mesmo Message-ID. O destinatário pode receber dois,
  e o cliente de e-mail que agrupa por Message-ID mostra um. Um `warn` registra a duplicata possível;
- `on_uncertain = "skip"`: grava `uncertain` e conclui o job sem mandar, com um `warn`. Para o que não pode
  sair duas vezes (um código de uso único que a segunda cópia invalidaria, uma cobrança). O `failed` não roda,
  porque o e-mail pode ter chegado.

**`sent` no começo de uma tentativa** quer dizer que o envio saiu e o job não concluiu: o job conclui sem
mandar. Essa é a única idempotência verdadeira do R22. A janela que sobra é a do aceite antes da gravação do
`sent`: o provedor aceitou, e o processo caiu antes de gravar.

**O prazo.** A manutenção do worker apaga, em lotes, as linhas com mais de `mail.keep_days` (30) dias em estado
final (`sent`, `failed`, `uncertain`, `skipped`), e as `queued` e `sending` desse tempo cujo job já não existe (um
`rwfw jobs cancel`, por exemplo). Os endereços são dado pessoal: o livro não é histórico permanente. Quem precisa
de mais tempo aumenta o `keep_days`; quem precisa de prova de entrega guarda a sua.

**Duas gravações a mais por e-mail** (o `sending` e o desfecho), além da do enqueue. A tabela não entra no RLS:
o worker lê entre tenants, como a `rwfw_jobs`. O papel de runtime recebe os grants pela regra do R17.

### 9. O gancho `failed`

```rust
async fn failed(self, ctx: &MailContext, failure: MailFailure) -> anyhow::Result<()> {
    codes::give_back_quota(ctx.db(), &self.to).await
}
```

- Roda quando o envio morre, pelo `rwfw.dead_hook` do R19, na fila `mail`: o job morto enfileira o gancho, que
  grava `failed` no livro e chama o `failed` do Mailable com os dados. Assim roda também quando o job morreu por
  prazo, com o processo parado no meio.
- `MailFailure` tem `reason()` (`attempts`, `rejected`, `timeout`, `unknown_mailable`, `undecodable`,
  `too_large`), `error()` (o motivo já limpo, seção 10) e `attempt()`.
- Um `failed` que falha tenta de novo, pelas regras do `on_dead`; um que morre só gera log.
- Com `sensitive`, os dados ficam na linha do job até o gancho rodar, e saem depois.
- Não roda com `uncertain` nem com `skipped`.
- Sem `failed` no Mailable, o gancho só grava o livro.

### 10. Os dados pessoais

- **Os dados do Mailable** são `sensitive` por padrão: nunca aparecem no log nem no `rwfw jobs`, e saem da linha
  do job quando o envio conclui, é cancelado ou morre (depois do `failed`).
- **O erro do job.** O `last_error` da `rwfw_jobs` e o `warn` do retry não são cobertos pelo `sensitive`, e uma
  resposta SMTP como `550 5.1.1 <ana@example.com>: user unknown` levaria o endereço para eles. O erro que o
  `rwfw.mail` devolve ao job tem o transporte, a classe, o código e o código estendido, com todo endereço do
  texto trocado por `<address>`. O texto inteiro do provedor vai só para o `last_error` do livro, que some com a
  linha.
- **O log** de cada envio leva o Mailable, o `MailId`, o transporte, a tentativa e o `provider_id`; nunca os
  endereços nem o assunto, que pode ter um nome ou um código. O transporte `log` é a exceção, de propósito: ele
  é para dev.
- **O livro** guarda os endereços e o assunto em claro, para o suporte achar o envio, e apaga depois do prazo.
- **A config:** a senha do SMTP e as credenciais da AWS vêm de variáveis de ambiente, e o `Debug` da config de
  mail as esconde.

### 11. Homologação: `redirect_to` e `allow_domains`

```yaml
mail:
  redirect_to: "qa@example.com"
  allow_domains: [example.com, example.org]
```

- **`redirect_to`** troca todos os destinatários (To, Cc e Bcc) por esse endereço, e põe os originais no
  cabeçalho `X-Rwfw-Original-To`. Como o interceptor do Rails e o `alwaysTo` do Laravel.
- **`allow_domains`** tira os destinatários de fora desses domínios. Se não sobrar nenhum, o envio vira
  `skipped` no livro, com um `info`, e o job conclui.
- Com os dois, o `redirect_to` vale e o `allow_domains` é ignorado, com um `warn` no boot.
- Os dois valem no worker, na hora do envio: uma mudança na config vale para o que está na fila. O livro guarda
  os destinatários originais.
- Os dois juntos com um transporte `memory` ou `log` são permitidos; o boot não os exige em lugar nenhum.

### 12. Desenvolvimento: Mailpit, `/dev/mail` e `rwfw mail send-test`

**Mailpit.** O `compose.dev.yaml` do `rwfw new app` ganha o serviço:

```yaml
  mailpit:
    image: axllent/mailpit:v1.35
    ports:
      - "${RWFW_MAILPIT_SMTP_PORT:-1025}:1025"
      - "${RWFW_MAILPIT_UI_PORT:-8025}:8025"
```

e o `config/development.yaml` gerado aponta para ele:

```yaml
mail:
  from: "My App <noreply@localhost>"
  transports:
    mailpit: { driver: smtp, host: localhost, port: 1025, tls: none }
```

Um app SQLite não tem compose: o `development.yaml` dele fica sem `mail:`, e o transporte é o `log`. O
`compose.yaml` de produção não tem Mailpit (o MailHog no deploy foi um bug do lettrebox).

**`/dev/mail`.** Uma página do framework, como o `/components`:

- lista cada Mailable registrado: nome, tipo, templates achados, idiomas, `sensitive`;
- para cada um, monta o valor do `preview()`, roda o `context` no banco de dev e mostra o HTML num `<iframe
  sandbox>`, o texto, os cabeçalhos e o tamanho. Um `context` que falha (o pedido do preview não existe no
  banco) mostra o erro: o `preview()` pode trazer nos dados o que o `context` precisa;
- `?locale=pt-BR` renderiza num idioma;
- um botão "Send to the dev transport" enfileira o preview pelo `state.mail`, e o Mailpit mostra o resultado.
- Só responde quando o ambiente foi **posto como `development`** (`RWFW_ENV` ou `env:`), não quando é
  `development` por falta de config: um deploy sem `RWFW_ENV` não expõe dados do banco pelo preview. Fora
  disso, 404. O `rwfw dev` põe o `RWFW_ENV`.
- O template da página é do rwfw (`rwfw/dev/mail.html.j2`, na camada nova), sem depender dos layouts do app.

**`rwfw mail send-test --to ana@example.com [--transport relay]`** manda uma mensagem fixa de teste direto pelo
transporte, sem fila, sem livro e sem orçamento, e diz a classe do resultado: confere host, porta, TLS e
credencial antes do primeiro envio de verdade.

### 13. Configuração

```yaml
app:
  url: https://app.example.com      # obrigatório com um Mailable, fora de dev e testes
mail:
  from: "Example <noreply@example.com>"
  reply_to: "support@example.com"   # opcional
  transports: { .. }                # seção 5
  send_by: [relay, ses]             # a ordem; padrão: o único transporte
  queue: mail
  keep_days: 30
  max_attachments_mb: 10
  redirect_to: ~
  allow_domains: []
jobs:
  queues: { mail: 2 }               # as vagas da fila mail em cada worker
limits:
  budgets:
    rwfw.mail.relay: { concurrency: 8 }
```

- Tudo tem padrão, e a seção é opcional, salvo o transporte em produção (seção 5).
- `deny_unknown_fields`: uma chave errada para o boot, com o caminho.
- Pelo ambiente: `RWFW__MAIL__TRANSPORTS__RELAY__HOST=..`, `RWFW__MAIL__SEND_BY=relay,ses`,
  `RWFW__MAIL__ALLOW_DOMAINS=a.com,b.com`.
- O boot confere: `send_by` só com transportes que existem; `driver` conhecido; `tls: none` com senha fora do
  loopback; `ses` com a feature; `from` válido; `app.url` presente.

### 14. Comandos

| Comando | Faz |
|---|---|
| `rwfw mail list [--state S] [--to E] [--mailable N] [--tenant T] [--since 1h]` | as linhas do livro, as mais novas primeiro |
| `rwfw mail show <id>` | uma linha, com o `last_error` e o job |
| `rwfw mail retry <id>` | um envio `failed` volta à fila, pelo `jobs:retry` do job dele; com os dados já fora da linha (`sensitive`), recusa e diz por quê |
| `rwfw mail send-test --to E [--transport T]` | seção 12 |

Seguem o caminho dos `rwfw cache ..`: o CLI repassa ao binário do app (`__rwfw mail:list`), que lê a config, a
tabela e, no `send-test`, monta só o transporte.

### 15. `/health` e logs

O `/health` ganha `"mail": {"transports": ["relay", "ses"], "queue": "mail"}`. O estado de cada transporte
(pausa, circuito aberto) já aparece na seção `budgets`, pelos `rwfw.mail.*`.

Os logs: `info` a cada envio aceito; `warn` a cada falha, com a classe e o erro limpo; `warn` no `sending` sem
desfecho; `error` quando um envio morre.

### 16. O esquema

Uma migration nova do core, `202612140002_create_rwfw_mails`, nos dois bancos:

```sql
-- R22: o livro de envios de e-mail. docs/specs/r22-email.md, seção 8.
CREATE TABLE public.rwfw_mails (
    id           uuid PRIMARY KEY,
    mailable     text NOT NULL,
    tenant_id    text,
    job_id       bigint,
    message_id   text NOT NULL,
    sender       text NOT NULL,
    recipients   jsonb NOT NULL,
    subject      text NOT NULL,
    state        text NOT NULL CHECK (state IN ('queued','sending','sent','failed','uncertain','skipped')),
    transport    text,
    provider_id  text,
    attempts     integer NOT NULL DEFAULT 0,
    last_error   text,
    created_at   timestamptz NOT NULL,
    sent_at      timestamptz,
    updated_at   timestamptz NOT NULL
);
CREATE INDEX rwfw_mails_created_at ON public.rwfw_mails (created_at);
CREATE INDEX rwfw_mails_tenant_created ON public.rwfw_mails (tenant_id, created_at) WHERE tenant_id IS NOT NULL;
CREATE INDEX rwfw_mails_open ON public.rwfw_mails (state) WHERE state IN ('queued', 'sending');
```

- No SQLite, o tempo como texto do `Sql::time`, como a `rwfw_jobs`, e o JSON como `TEXT`.
- O tipo do `tenant_id` segue o da `rwfw_jobs`.
- As horas vêm do relógio do app (`clock::now()`), nunca do `NOW()` do banco, por causa do `travel` dos
  testes.
- A busca por destinatário do `rwfw mail list --to` varre o JSON dentro do prazo, sem índice: o livro é pequeno
  (30 dias) e a busca é de suporte.
- **A migration tem de rodar antes de a versão servir**, como a da alpha.22: sem a tabela, o `send_in` falha
  (`the table rwfw_mails is missing: run migrate`), e o job também.
- Muda junto: `testing/tenant_guard.rs` (a tabela tem `tenant_id`, e entra nas exceções como as do core) e
  `tests/migration.rs` (a lista das migrations do core).

### 17. Os testes do app

Nos testes, o transporte é um `memory` por `TestApp` (o `AppState` é de cada teste), e o `app.mail()` olha para
ele e para o livro:

```rust
#[rwfw_macros::test]
async fn checkout_sends_the_receipt(app: TestApp) {
    app.post("/checkout").form(&input).await.assert_redirect("/orders/1");

    app.mail().assert_queued::<Receipt>(|m| m.to.email() == "ana@example.com").await;
    app.jobs().run_due().await;

    let mail = app.mail().last_to("ana@example.com");
    assert_eq!(mail.subject(), "Your receipt");
    assert!(mail.text().contains("Thanks, Ana"));
    assert_eq!(mail.attachments()[0].name(), "receipt.pdf");
    let link = mail.link_containing("/orders/").unwrap();
}
```

| Método | Faz |
|---|---|
| `assert_queued::<T>(pred)` | há um `rwfw.mail` de `T` na fila cujos dados passam no predicado. Depois do envio os dados saem da linha (`sensitive`): confira antes do `run_due()` |
| `assert_not_queued::<T>()` | |
| `assert_sent::<T>(pred)`, `assert_not_sent::<T>()`, `assert_nothing_sent()` | pelo `memory` |
| `sent()` | as mensagens enviadas, na ordem |
| `last_to(endereço)` | a última para o endereço; entra em pânico sem nenhuma |
| `render::<T>(valor)` | renderiza sem enviar: o `context`, os templates e a mensagem |
| `fail_next(MailFault::NotTaken)` | o próximo envio pelo `memory` falha com a classe dada (`NotTaken`, `Throttled(d)`, `Uncertain`, `Rejected`) |
| `ledger(id)` | a linha do livro |

`SentMail` tem `mailable()`, `mail_id()`, `message_id()`, `from()`, `to()`, `cc()`, `bcc()`, `subject()`,
`html()`, `text()`, `header(nome)`, `attachments()`, `raw()` e `link_containing(trecho)`, que acha um link no
HTML ou no texto.

- Os templates de verdade são usados: um template que falta para o boot do teste, como em produção.
- O `app.url` dos testes é `http://localhost`.
- O `app.travel(..)` vale para o livro e para os orçamentos.
- Um teste de failover declara dois transportes `memory` na config do teste e usa
  `app.mail().transport("primary").fail_next(..)`.
- `another_instance` tem a própria caixa: o que o worker da outra instância manda, o `app.mail()` dela vê.

### 18. `rwfw new app` e `rwfw new module`

- **`rwfw new app`:** o Mailpit no `compose.dev.yaml` (seção 12), o `mail:` do `development.yaml`, o
  `production.yaml` com um `mail:` comentado (um `smtp` com `password_env`), o README com as portas do Mailpit, e
  o `scripts/smoke-template.sh` sorteando as duas portas, como sorteia as do banco.
- **`rwfw new module`:** um `src/mail.rs` com um Mailable de exemplo em comentário e a pasta
  `web/templates/mail/`. O `Cargo.toml` do módulo passa a ter o `serde` com `derive`, que hoje não tem.
- O app gerado não tem Mailable, então não ganha jobs só por ser gerado.

### 19. Dependências

| Crate | Por quê | Features |
|---|---|---|
| `lettre` 0.11.26 | montar a mensagem MIME e o SMTP async | `default-features = false`, `builder`, `smtp-transport`, `pool`, `tokio1`, `tokio1-rustls`, `ring`, `webpki-roots` |
| `html2text` 0.17 | o texto a partir do HTML | `css` |
| `css-inline` 0.27 | o CSS nos elementos | `default-features = false` |
| `aws-sigv4` 1.x | a assinatura do SES | só com a feature `ses` do rwfw-core |
| `uuid` | o `MailId` em UUIDv7 | mais `v7` |

- O TLS fica no `ring`, como o resto do rwfw: nenhum `aws-lc`.
- O html5ever 0.40 passa a entrar na build normal (hoje só entra pela feature `testing`).
- Uma terceira versão do `selectors` entra pelo `css-inline`.
- O MSRV segue 1.95.
- O DKIM fica fora: quem assina é o relay ou o SES (Easy DKIM).

### 20. O guia e o resto da documentação

- **`docs/MAIL.md`** (em inglês), o guia: o Mailable, os templates, o envio, os transportes e o failover, os
  orçamentos, o livro, o `failed`, homologação, dev, configuração, comandos e testes. Link em
  `crates/rwfw-core/docs/`, o tópico `mail` no `rwfw docs` e no smoke.
- A skill `rwfw-mail` e a regra no `block.md` do `rwfw agents`.
- `docs/JOBS.md`: o `rwfw.mail` e o `sensitive` por envio; `docs/TESTING.md`: o `app.mail()`;
  `docs/LIMITS.md`: os orçamentos `rwfw.mail.*`; `docs/DISTRIBUTION.md`: o transporte em produção, o Mailpit em
  dev e o `app.url`; `docs/MODULES.md`: o `mail.rs`; `docs/ARCHITECTURE.md` e `docs/CLI_CONTRACT.md`.
- `CHANGELOG.md` e `UPGRADING.md` (seção "Release").
- O ROADMAP ganha o R22a ("redefinição de senha e confirmação de e-mail no mod-auth").

## Mensagens

Todas em inglês, como as do resto do rwfw:

- `mailable \`billing.receipt\` has no template: looked for billing/mail/receipt.html.j2 and
  billing/mail/receipt.txt.j2`
- `two mailables are named \`billing.receipt\`: mod_billing::mail::Receipt and mod_billing::mail::OldReceipt`
- `mail has no transport: set mail.transports, or mail.send_by: [log] to drop the mails on purpose`
- `mail transport \`relay\` sends a password without TLS to smtp.example.com: use tls: starttls or tls`
- `the \`ses\` driver needs the feature \`ses\` of rwfw-core`
- `app.url is required to send mail outside development and tests: links in mail must be absolute`
- `mail.send_by names \`backup\`, which is not in mail.transports`
- `mail to ana@example.com is invalid: ..` (no enqueue)
- `mailable \`billing.receipt\` was not found: keep the type until the queue has no mail of it` (o job morre)
- `mail 0193b0c4.. was being sent when the last attempt stopped: sending again (on_uncertain = resend)` (warn)
- `mail 0193b0c4.. was being sent when the last attempt stopped: skipped (on_uncertain = skip)` (warn)
- `mail 0193b0c4.. via relay: not taken (535 5.7.8): trying ses` (warn)

## Onde o código mora

- `crates/rwfw-core/src/mail/`:
  - `mod.rs`: `Mail` (o `state.mail`), `Mailable`, `MailOptions`, `Envelope`, `Address`, `Delivery`, `MailId`,
    `MailContext`, `MailFailure`;
  - `registry.rs`: o registro dos Mailables pelo `inventory` e a carga no boot;
  - `render.rs`: templates, idioma, URL absoluta, inline do CSS, texto e a mensagem MIME;
  - `send.rs`: o `rwfw.mail` (as tentativas, o failover, o livro e o orçamento) e o gancho de morte;
  - `transport/`: `mod.rs` (o trait, `OutgoingMessage`, `TransportError`), `smtp.rs`, `ses.rs`, `log.rs`,
    `memory.rs`;
  - `ledger.rs`: o livro, o prazo e o SQL;
  - `config.rs`: a seção `mail:`;
  - `admin.rs`: os comandos;
  - `dev.rs`: o `/dev/mail`.
- `crates/rwfw-core/templates/rwfw/`: a camada nova de templates do framework (`mail/layout.html.j2`,
  `mail/layout.txt.j2`, `dev/mail.html.j2`).
- `crates/rwfw-core/src/jobs/`: o `rwfw.mail` como nome embutido, ao lado do `rwfw.dead_hook`, e o `sensitive`
  por envio.
- `crates/rwfw-core/src/view/`: a camada do framework, o `url()` e o `route()`/`asset()` absolutos na
  renderização de e-mail.
- `crates/rwfw-core/src/testing/mail.rs`: o `app.mail()`.
- `crates/rwfw-macros/src/mailable.rs`: o `#[mailable]`.
- `crates/rwfw-cli`: `rwfw mail ..`, o Mailpit no `new app`, o `mail.rs` no `new module`.
- O dogfood: o `demo.export_ready` no `mod-demo`, mandado pelo job `demo.export` ao terminar, com os templates em
  `crates/modules/demo/web/templates/mail/` e o teste em `crates/rwfw-app/tests/mail.rs`.

## Alternativas descartadas

- **`send_now`**, o envio no processo que diz se saiu: duas semânticas, sem retry e sem orçamento. A escolha 1
  ficou só com a fila e o `failed`.
- **Failover em qualquer erro**, como o Laravel e o Symfony: é a maior fonte de duplicata. Um erro ambíguo num
  transporte e o envio pelo outro mandam dois.
- **Um estado "morto" do transporte em memória por 60 s**, como o Symfony: cada instância descobriria sozinha. O
  disjuntor do orçamento, no Postgres, vale para todas.
- **Renderizar no enqueue**: o job levaria o HTML (até 64 KB), um retry mandaria um conteúdo velho, e os anexos
  iriam na linha. Renderizar no worker, como o Laravel e o Rails, deixa o job pequeno.
- **O SDK da AWS** para o SES: 178 pacotes, 69 s de build e o `aws-lc-sys`, contra 61 pacotes do `aws-sigv4`.
- **SES só pelo SMTP**: funciona pelo transporte `smtp`, com a credencial SMTP derivada do IAM, e continua
  possível. A API dá o `MessageId`, as recusas por tipo e a cota diária, que o SMTP não dá.
- **`#[derive(Mailable)]`**: seção 1.
- **O orçamento por destinatário**: seção 7.
- **O livro gravado pela transação do job** (`ctx.db()`): ela volta atrás em qualquer erro, e o `sending` não
  ficaria gravado justamente quando importa.
- **`List-Unsubscribe` em todo e-mail**: o Google exclui o transacional da regra, e num aviso de segurança ele
  atrapalha. Entra no R26, nas notificações de inscrição.
- **Um `.rwfw/templates` para o layout**: essa pasta é dos templates do gerador (Tera), não do runtime.

## Fora do R22

- A redefinição de senha e a confirmação de e-mail do mod-auth: o R22a, logo depois.
- DKIM (o relay ou o SES assina), bounces e reclamações (o webhook do SES), lista de supressão, rastreio de
  abertura e clique, VERP.
- Templates no banco por tenant (o caso do Vizzita), o catálogo de traduções (o item do i18n).
- Imagem inline por `cid:`.
- Um ambiente MiniJinja estrito só para e-mail.
- A cadeia de credenciais da AWS (perfil, role, IMDS) e a CA própria de um relay interno.
- O dedupe por Mailable (`unique`).
- E-mail no app desktop (`rwfw-tauri`).

## Release

Sai na 0.1.0-alpha.23, junto com a saída do limitador antigo (`security.rate_limit`, `RateLimiter`,
`rate_limit_middleware`), que a alpha.22 deixou depreciado.

O UPGRADING, na seção 0.1.0-alpha.22 → 0.1.0-alpha.23:

1. **Rode o `migrate` antes de a versão servir**: a `202612140002_create_rwfw_mails` cria o livro.
2. **Um app que passa a ter Mailables passa a ter jobs:** o `main.rs` no `process::run` e um worker que sirva a
   fila `mail` (o papel `worker` ou `all`).
3. **Em produção, configure um transporte** (`mail.transports`) e o `app.url`, ou o boot não sobe.
4. **Troque o envio próprio** (recomendado): o `SmtpTransport` síncrono, o `tokio::spawn` com o lettre e a fila
   própria de e-mail viram Mailables; a compensação na falha vira o `failed`; o fake de SMTP dos testes vira o
   `app.mail()`.
5. **O Mailpit** no `compose.dev.yaml` e o `mail:` do `development.yaml`, copiados de um app novo.
6. **Um módulo com Mailable** precisa do `serde` com `derive` no `Cargo.toml`.

O CHANGELOG lista o Added (o `state.mail`, o `#[mailable]`, os transportes, o livro, o `/dev/mail`, os
comandos, o `app.mail()`, o Mailpit) e o Changed (o `sensitive` por envio no `Enqueue`, a camada de templates
do framework, o `route()` e o `asset()` absolutos no e-mail, as dependências novas).

## Testes

**No core (`crates/rwfw-core/tests/mail.rs`, SQLite e Postgres):**

- o `send_in` grava o job e a linha `queued` na transação, e um rollback não deixa nenhum dos dois;
- o worker manda pelo `memory`: `sent` no livro, o Message-ID `<id@domínio>` igual em todas as tentativas, o
  `Date`, o `Auto-Submitted`, sem `Bcc` no cabeçalho;
- as partes: HTML e texto, só HTML (o texto gerado, sem o preheader, com o link em nota), só texto, anexo;
- o `.txt.j2` sem escape HTML;
- o idioma: `pt-BR`, depois `pt`, depois o base, por parte; o `Content-Language`;
- as URLs absolutas do `route()`, do `asset()` e do `url()`;
- o inline do CSS com a media query mantida;
- o failover: o primeiro "não pegou", o segundo aceita; o primeiro "pediu espera" pausa o orçamento dele e o
  segundo aceita; o primeiro "ambíguo" não passa ao segundo e a tentativa falha; "recusou a mensagem" morre com
  o motivo e o `failed` roda; todos os orçamentos recusam e o job espera sem gastar tentativa;
- o disjuntor: cinco ambíguos abrem o circuito do primeiro, e o próximo envio vai pelo segundo;
- `sending` no começo de uma tentativa: `resend` manda de novo com o mesmo Message-ID; `skip` grava `uncertain`
  e não roda o `failed`;
- `sent` no começo de uma tentativa conclui sem mandar;
- o prazo do job vencido durante o envio: o gancho grava `failed` e chama o `failed`;
- o `sensitive`: os dados saem ao concluir, ficam até o `failed` rodar, e o `#[mailable(sensitive = false)]`
  os mantém;
- o erro do job sem o endereço do destinatário; o `last_error` do livro com ele;
- o `redirect_to`, o `X-Rwfw-Original-To` e o `allow_domains` que tira todos (`skipped`);
- o prazo do livro: `app.travel(31 dias)` e `app.jobs().maintain()` apagam os finais e mantêm os abertos com job;
- o boot: template que falta, nome repetido, `send_by` com transporte que não existe, `tls: none` com senha fora
  do loopback, `ses` sem a feature, produção sem transporte, produção sem `app.url`;
- um binário sem Mailable não registra o `rwfw.mail` e continua sem jobs;
- o `/dev/mail`: 404 sem `RWFW_ENV` posto, a lista e o preview com ele;
- os comandos `mail:list`, `mail:show`, `mail:retry` (e a recusa com os dados fora) e `mail:send-test` contra o
  `memory`.

**O SMTP, contra um servidor de teste em processo** (um `TcpListener` que fala o protocolo e responde o que o
teste manda): o STARTTLS exigido e a recusa quando falta, os códigos da tabela da seção 6 em cada classe, o prazo
depois do DATA como ambíguo, o EHLO com o `hello_name`.

**O SES, contra um servidor HTTP de teste:** a assinatura SigV4 (o cabeçalho `Authorization` com a região e o
serviço `ses`), o corpo Raw em base64, e as respostas da tabela da seção 6.

**O Mailpit, no smoke** (`scripts/smoke-template.sh`, com Docker): o app gerado manda um e-mail de teste pelo
`rwfw mail send-test` e a API do Mailpit (`/api/v1/messages`) o mostra.

**O dogfood (`crates/rwfw-app/tests/mail.rs`):** o `demo.export` termina e o `demo.export_ready` sai, com o link
absoluto para o arquivo.

**Os erros do macro**, no trybuild (`tests/ui/bad_mailable.rs`): chave desconhecida, nome inválido, `rwfw.` fora
do framework, `on_uncertain` fora de `resend`/`skip`, duração inválida.

## Pronto quando

- Um módulo declara um Mailable com `#[mailable]`, os templates em `web/templates/mail/`, e o `send_in` na
  transação manda pelo worker, com o livro e o Message-ID estável.
- O failover passa ao próximo transporte só nas classes da seção 6, e o orçamento de cada transporte pausa e abre
  o circuito entre instâncias.
- O `failed` roda quando o envio morre, também por prazo.
- Os dados saem do log, da linha e do erro do job.
- O `/dev/mail` mostra cada Mailable em dev, e o Mailpit recebe no app gerado.
- O `app.mail()` cobre os testes do app sem servidor de SMTP.
- O guia, a skill, o CHANGELOG e o UPGRADING estão escritos, e o gate passa nos dois bancos, no e2e, no vendor, no
  Windows e no smoke.
