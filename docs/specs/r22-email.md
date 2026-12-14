# R22 — E-mail: Mailables pela fila, transportes com failover e orçamento, livro de envios

Status: implementada em 14/12/2026, para a 0.1.0-alpha.23; o que a implementação mudou está em "O que a
implementação mudou", antes das alternativas descartadas. Aprovada para implementação em 14/12/2026. A revisão adversarial em três leituras (fatos, encaixe no
código, casos de falha) e uma conferência independente da revisão estão incorporadas, e o Bruno mandou seguir
("pode seguir"). Sete escolhas foram feitas antes de escrevê-la:

- **o envio é só pela fila.** `state.mail.send_in(&db, m)` enfileira na transação de quem grava, como o
  `enqueue_in` dos jobs, e o worker manda. Não há "mandar agora": um SMTP fora vira espera e retry, nunca erro
  na tela. Quem precisa compensar uma falha (devolver a cota do código, cancelar o convite) usa o gancho
  `Mailable::failed`, que roda quando o envio morre, pelo `on_dead` do R19;
- **há um livro de envios, `rwfw_mails`, com prazo.** Uma linha por mensagem: Mailable, destinatários,
  assunto, transporte, id do provedor e estado. O `sending` é gravado no ponto sem volta, logo antes de a
  mensagem sair, e o desfecho depois. Uma tentativa que acha `sending` sem desfecho segue a política do
  Mailable: manda de novo (o padrão) ou desiste. O livro responde ao suporte e alimenta o `rwfw mail list`; a
  linha some depois de `mail.keep_days` (30);
- **os transportes são `smtp`, `ses`, `log` e `memory`, mais um trait para o app plugar outro.** O `smtp`
  conversa com o servidor comando a comando, pela conexão do lettre 0.11.26, com prazo em cada fase, os modos
  `starttls`, `tls` e `none` e a recusa de senha em texto puro fora do loopback. O `ses` fala com a API v2
  (mensagem Raw), assinada com `aws-sigv4` sobre o reqwest que o rwfw já tem;
- **o failover passa ao próximo transporte só quando o provedor certamente não pegou a mensagem.** Um erro
  ambíguo (a conexão caiu esperando a resposta do fim da mensagem) nunca passa adiante na mesma tentativa: segue
  a política do Mailable, e com `resend` a tentativa seguinte começa pelo mesmo transporte. Um destinatário
  recusado pelo servidor não passa adiante;
- **a redefinição de senha e a confirmação de e-mail do mod-auth ficam fora**, num item novo logo depois deste
  (R22a). O R22 entrega a infraestrutura, e o app de dogfood usa um e-mail de exemplo;
- **o idioma tem só o gancho.** `Mailable::locale()` escolhe o template do idioma, põe o `Content-Language` e
  passa `locale` ao template. O catálogo de traduções fica com o item do i18n;
- **os dados do Mailable no job são `sensitive` por padrão**: saem do log e da linha quando o envio termina.
  `#[mailable(sensitive = false)]` os mantém, para ver os dados de um envio que falhou.

Item R22 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R19 (a fila) e usa o
R21 (o orçamento de cada transporte e a espera do job recusado) e o R14 (o relógio dos testes). O R22a, o R26
(notificações) e o R34 (link mágico) dependem dele.

### A revisão adversarial

Três leituras independentes do rascunho (`~/trabalho/rwfw/r22/revisao-fatos.md`, `revisao-codigo.md` e
`revisao-falhas.md`) acharam 11 pontos que bloqueavam, 32 importantes e 44 menores, com sobreposição entre elas.
Dois comportamentos do lettre foram testados contra um servidor SMTP falso em processo. O que mudou:

- **Um job por Mailable.** O rascunho punha todo e-mail num nome embutido, `rwfw.mail`. Num deploy em rolagem,
  um worker antigo pegaria o e-mail de um Mailable novo e o mataria, e o nome embutido pedia desvios em uns doze
  pontos da fila. Agora o `#[mailable]` registra o job `mail:<nome>`, e o R19 já faz o resto: o worker só pega
  os nomes que conhece, e o `sensitive`, as tentativas, o prazo e o gancho de morte são do tipo (seção 3).
- **O SMTP comando a comando.** No lettre async, o `timeout` só cobre o connect TCP: um relay que aceita e trava
  segurava a tentativa até o prazo do job, sem failover e sem contar no disjuntor. E o erro do lettre não diz em
  que fase a conversa caiu: a conexão que fecha depois do ponto final chega como "resposta", e lê-la assim
  mandaria em duplicata. O rwfw dirige a conexão do lettre e põe prazo e classe em cada fase (seções 5 e 6).
- **O `sending` no ponto sem volta** (depois do 354 do `DATA`; logo antes do POST no SES), e não antes do
  orçamento. Assim o `skip` não marca como incerto o que certamente não saiu (seção 8).
- **O ambíguo aplica a política na hora**, e a tentativa seguinte começa pelo mesmo transporte. Antes, o `skip`
  não cobria o ambíguo que o próprio worker classificava, e o `resend` podia mandar pelos dois provedores.
- **As tabelas de erro por fase.** Um 4xx de um destinatário (caixa cheia, greylisting) não pausa mais o
  transporte de todos; o remetente recusado, o tamanho e o conteúdo são deste transporte, não "nenhum aceitaria";
  o 504 e o 502 do SES são ambíguos; a cota diária do SES espera 10 min, porque é uma janela móvel de 24 h; o
  `MessageRejected` de identidade não verificada é configuração do transporte (seção 6).
- **O disjuntor conta só o transporte doente**: uma resposta do servidor sobre esta mensagem conta `Ok`, e a
  autenticação, a conexão e o prazo contam `Failed` (seção 7).
- **O livro com fence**: cada transição confere o estado e a execução do job, e o aceite sempre vence. O gancho
  não sobrescreve um `sent`, e a manutenção reconcilia as linhas de envios cancelados ou mortos sem gancho
  (seção 8).
- **O gancho `failed` lê o livro**: ele recebe `maybe_delivered()` quando o envio pode ter chegado, e os motivos
  seguem o `DeadReason` do R19 (seção 9).
- **O prazo do e-mail** (`expire`, 24 h): a espera sem gastar tentativa deixa de durar dias.
- **O `context` faz commit antes do transporte** e pode desistir do envio (`MailError::skip`).
- **Os dados pessoais**: a limpeza vale para todo erro do job, não só o do transporte; o assunto de um Mailable
  `sensitive` não vai para o livro; o transporte `log` só imprime o e-mail inteiro em dev posto.
- **Homologação com rede**: fora de produção, um transporte que entrega de verdade pede `redirect_to`,
  `allow_domains` ou `mail.deliver: true`.
- **A página de dev vai para `/__rwfw/mail`**, o prefixo reservado do framework, e só responde ao loopback.
- **Os endereços internacionais**: o domínio vai em Punycode, como o SES exige, e a parte local fora do ASCII é
  recusada no enqueue.

Ficaram de fora, com o motivo:

- **o pool de conexões SMTP**: uma conexão por envio é o que os apps de hoje fazem, e o pool do lettre não
  descarta a conexão de um envio cancelado no meio;
- **ligar o Mailable de um módulo por config**: um `#[job]` num módulo já obriga o app a ter worker, e o
  Mailable segue a mesma regra. O R22a decide como o mod-auth liga os dele;
- **uma coluna de app no livro e no nome do orçamento**: o R19 já pede um app e um ambiente por banco (um worker
  de outro app recusa servir a mesma fila), e o livro segue a mesma regra;
- **trocar o destinatário no `context`**: o `skip` cobre o e-mail que não deve mais sair;
- **um driver `drop`**: o `log` fora do dev posto já não imprime endereço nem texto;
- **um `db()` só de leitura no `context`**: o commit antes do transporte já resolve a transação aberta, e o
  SQLite não tem como recusar a escrita numa conexão compartilhada. O guia diz que o token nasce no `send_in`;
- **recusar o `send(m)` sem escopo num app com tenant**: o `enqueue` do R19 não recusa, e o e-mail segue a fila.
  O guia manda usar o `send_in` na conexão do request ou o `Delivery::scope(..)`;
- **mandar aos destinatários aceitos e guardar o adiado para depois**: pede um estado por destinatário. Um 4xx de
  um destinatário segura a mensagem inteira, e o guia recomenda um destinatário por e-mail.

Uma conferência independente da revisão (`revisao-conferencia.md`) achou os 43 pontos graves tratados (35 por
inteiro, 6 em parte, 2 recusados com motivo) e mais 9 ajustes importantes e 15 menores, que esta versão já tem:
a reconciliação não corre contra o gancho, cada transição do livro tem a guarda dela, o job ganha o `runs` e o
escritor da conexão de controle, o `jobs:retry` de um e-mail devolve o livro, a espera no processo não usa o
`max_wait` do R21, o prazo dos comandos não cresce com os destinatários, a cota de um relay é "pediu espera", e
o SMTP usa o `message_iter` com uma marca para separar o corpo do ponto final.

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
  `rwfw.dead_hook`, `sensitive`, `attempts`, `timeout` e `expire_after` por tipo, filas com concorrência própria
  (`jobs.queues: { mail: 2 }`), a espera sem gastar tentativa quando um orçamento recusa
  (`ErrorKind::of_refusal`, `jobs/mod.rs:822-871`; `JobError::wait_until`) e `app.jobs()` nos testes. O
  registro é pelo `inventory`, e `JobRegistration::new::<J>` é `const fn` (`jobs/registry.rs:30`). O worker só
  pega os nomes que conhece (`jobs/run.rs:333`); um nome desconhecido espera `jobs.unknown_dead_hours` (24 h), e
  args que não decodificam esperam 60 s, até 10 vezes (`jobs/run.rs:912-934`);
- **o orçamento do R21:** taxa, concorrência entre instâncias, pausa pelo `Retry-After` e disjuntor com sonda,
  declarado por nome. O estado se lê sem tomar vaga (`Budgets::show`, com `paused_until`). O core ainda não
  declara nenhum orçamento `rwfw.*`, mas o caminho existe: o limite legado `rwfw.security.auth` é declarado pelo
  core só quando a config o liga (`limits/layer.rs:136-156`);
- **o MiniJinja:** `state.view.render_to_string(name, ctx)` roda fora de um request. As props que o extractor
  `View` mescla (`app_url`, `app_title`, `csrf_token`..) saem vazias, sem erro, porque o ambiente usa
  `UndefinedBehavior::Chainable`. O `route()` e o `asset()` recebem o `&State` da renderização e dão caminhos
  relativos. Toda renderização do processo passa por um `Mutex` (`minijinja-autoreload`);
- **as camadas de templates:** o overlay ao lado do executável, depois a raiz do app (sem namespace, casa
  qualquer nome), depois uma raiz por módulo (namespace `Module::name()`, em kebab-case quando o `rwfw new
  module` o gera), depois o embed. O rwfw-core não traz template nenhum: layouts e componentes são do app,
  copiados pelo `rwfw new app`;
- **as rotas de dev:** `/components` e o livereload respondem 404 fora de `is_development()`. O ambiente
  padrão, sem `RWFW_ENV` nem `env:`, é `development`. O prefixo `/__rwfw/` é do framework (o livereload, as
  ações reativas);
- **os comandos:** o CLI repassa `rwfw cache ..` ao binário do app (`__rwfw cache:clear`), que só tem a config,
  não o `AppState`.

### Verificado

Conferido nas fontes (o código dos crates no registro local, as RFCs, a documentação da AWS) pela revisão de
fatos, que achou 39 de 43 referências ao código do rwfw certas e corrigiu as outras quatro.

- **lettre 0.11.26** (09/12/2026), Rust 1.85. É o mínimo, por correções de segurança: injeção de comando e de
  cabeçalho, um `?tls=` mal escrito que virava conexão sem TLS e o STARTTLS pulado quando anunciado em
  minúsculas. Com `default-features = false` e `builder`, `smtp-transport`, `tokio1`, `tokio1-rustls`, `ring` e
  `webpki-roots`, não puxa o OpenSSL, o `aws-lc` nem o `hostname`. Sem provedor do rustls instalado, o lettre
  usa o `ring::default_provider()`. **A feature `ring` está depreciada na própria 0.11.26** (o rustls vai
  aposentar o provedor `ring`), mas só na documentação: o reqwest e o sqlx do rwfw também estão no `ring`, e a
  troca é do rwfw inteiro, não do e-mail.
- **No transporte async, o `timeout` do lettre só limita o connect TCP** (`async_net.rs:166-176`). O DNS, o TLS,
  a saudação, cada comando e a resposta ao ponto final ficam sem prazo. Testado: com `.timeout(2s)`, um servidor
  que não manda o 220 e um que trava depois do ponto ainda esperavam aos 8 s.
- **O erro do lettre não diz a fase.** Não há `is_connection()`; uma falha no handshake TLS chega como erro de
  conexão (`is_tls()` falso); a conexão que fecha sem resposta chega como `is_response()` com `status()` nulo;
  e o `send` de alto nível não diz se um 550 veio do `MAIL FROM` ou do `RCPT TO`. A API de baixo nível é pública:
  `AsyncSmtpConnection::connect_tokio1`, `starttls`, `auth`, `command`, `message_iter` e `read_response`. O
  `ServerInfo` do EHLO só guarda o `8BITMIME`, o `SMTPUTF8`, o `STARTTLS` e os mecanismos do AUTH: não o `SIZE` nem
  o `ENHANCEDSTATUSCODES`.
- **O `send` do lettre falha a mensagem inteira num `RCPT TO` recusado**, a menos que se ligue o
  `allow_partial_recipients`, que não diz quais foram recusados.
- **O pool do lettre** limita só as conexões ociosas, e devolve ao pool a conexão de um envio cancelado no meio
  (só descarta com `has_broken()`).
- **Sem `message_id`, o lettre não põe Message-ID**; o `message_id(None)` gera um no `localhost`. O R22 sempre
  passa o seu.
- **O lettre valida o domínio internacional, mas não o converte**: o endereço guarda o Unicode. O SES exige
  Punycode no domínio e recusa a parte local fora do ASCII.
- **SMTP:** o aceite é o 250 depois do ponto final (RFC 5321, 4.1.1.4). Os códigos estendidos só vêm quando o
  servidor anuncia `ENHANCEDSTATUSCODES`. O 552 por excesso de destinatários deve ser tratado como temporário
  (4.5.3.1.10), e o `5.2.2` (caixa cheia) também (RFC 3463). O `5.3.4` é o limite de tamanho *daquele* sistema.
  Os `5.1.7` e `5.1.8` são do remetente. A RFC 5321 pede 10 min de espera pela resposta ao ponto final
  (4.5.3.2.6): um prazo curto ali fabrica duplicatas.
- **SES v2:** `POST /v2/email/outbound-emails`, protocolo `rest-json`, assinatura SigV4 com o serviço `ses`. O
  `Content.Raw.Data` vai em base64, e o `Destination` é opcional (define o envelope). O tipo do erro vem no
  cabeçalho `x-amzn-ErrorType` ou no `__type` do corpo. O SES troca o Message-ID e o `Date` e não tem
  idempotência. Até 40 MB *depois* da codificação MIME e 50 destinatários; no sandbox, 200 por 24 h e 1 por
  segundo; as cotas contam destinatários e a diária é uma janela móvel de 24 h (a AWS recomenda esperar até 10
  min). O `MessageRejected` cobre também a identidade não verificada na região.
- **aws-sigv4 1.7** assina um pedido do `http` 1.x (o do reqwest 0.12) sem o SDK, com o `aws-credential-types` e
  o `aws-smithy-runtime-api`; são 55 pacotes, sem C. O `aws-sdk-sesv2` com o `aws-config` seriam 178 pacotes, 69
  s de build e o `aws-lc-sys`.
- **html2text 0.17** com a feature `css` lê o `<style>` e o `style=""`, põe os links em notas e as tabelas em
  colunas, e esconde só `display: none` (e `height: 0` com `overflow: hidden`). Traz o html5ever 0.40, que hoje
  só entra pela feature `testing`.
- **css-inline 0.27** (Rust 1.88): com `default-features = false` não tem cliente HTTP, e então o
  `load_remote_stylesheets(false)` é obrigatório (o padrão `true` falha sem a feature `http`). O
  `keep_at_rules(true)` mantém as media queries; o `<link rel="stylesheet">` sai da mensagem. Traz uma terceira
  versão do `selectors` no lock.
- **MiniJinja 2.24:** o `.txt.j2` sai sem escape HTML (o callback padrão olha a extensão sem o `.j2`). Uma função
  como o `route()` lê uma variável da renderização pelo `State`, desde que ela esteja no contexto inicial. O
  `Debug` de um erro de template, com a feature `debug` (ligada fora do `--release`), imprime os valores das
  variáveis.
- **Mailpit 1.35** (`axllent/mailpit:v1.35`, tag móvel da 1.35.x): SMTP na 1025, interface e API
  (`/api/v1/messages`) na 8025, `HEALTHCHECK` embutido. O modo chaos só dispara no remetente, no destinatário e
  na autenticação: não simula o caso ambíguo.
- **Google:** o one-click unsubscribe vale só para marketing; o transacional está fora da regra.
- **O `uuid` do workspace não tem `v7`**: o `MailId` em UUIDv7 pede a feature.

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
use rwfw_core::mail::{context, Address, Envelope, MailContext, MailError, Mailable, Value};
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

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let Some(order) = orders::find(ctx.db(), self.order_id).await? else {
            return Err(MailError::skip("the order no longer exists"));
        };
        ctx.attach("receipt.pdf", "application/pdf", pdf::receipt(&order)?);
        Ok(context! { order })
    }

    fn preview() -> Self {
        Receipt { to: Address::parse("ana@example.com").unwrap(), order_id: Uuid::nil() }
    }
}
```

O trait:

```rust
pub trait Mailable: Serialize + DeserializeOwned + Send + Sync + 'static {
    const NAME: &'static str;                 // o #[mailable] escreve os quatro primeiros
    const JOB_NAME: &'static str;             // "mail:" + NAME
    const HAS_FAILED: bool;                   // se o bloco tem um `failed`
    fn options() -> MailOptions;
    fn envelope(&self) -> Envelope;
    fn context(&self, ctx: &mut MailContext)
        -> impl Future<Output = Result<Value, MailError>> + Send;
    fn preview() -> Self;
    fn locale(&self) -> Option<String> { None }
    fn failed(self, ctx: &MailContext, failure: MailFailure)
        -> impl Future<Output = Result<(), MailError>> + Send { async { Ok(()) } }
}
```

- **`envelope`** é síncrono e só lê o próprio valor: destinatários, assunto, remetente e cabeçalhos. Roda no
  enqueue, para validar e gravar o livro, e de novo no worker, para montar a mensagem (seção 4).
- **`context`** roda no worker, a cada tentativa, e devolve o contexto do template. É onde o e-mail lê o banco e
  gera os anexos. `MailContext` tem `state()`, `db()` (o `ScopedDb` do job, com o tenant e o usuário de quem
  enfileirou), `scope()`, `mail_id()`, `attempt()`, `locale()`, `get::<T>()` e `attach(nome, mime, bytes)`.
  Depois que o `context` volta, o worker faz o commit do `db()` antes de chamar o transporte: uma transação
  aberta durante o SMTP seguraria uma conexão do pool *idle in transaction*. Uma escrita do `context` fica
  valendo mesmo que o envio falhe, e roda de novo a cada tentativa: o token de um link nasce no `send_in`, na
  transação de quem envia, e vai nos dados, que já são `sensitive`.
- **`MailError::skip(motivo)`** no `context` desiste do envio: o livro grava `skipped` com o motivo, o job
  conclui e o `failed` não roda. É o pedido cancelado antes de o recibo sair, ou a conta apagada antes do
  lembrete. O `MailError::fatal(motivo)` mata o envio na hora, com o motivo `fatal`, e o `failed` roda. Os outros
  erros (o `?` de qualquer erro) seguem as regras do job: tentam de novo.
- **`preview`** dá um valor de exemplo para a página de dev (seção 12) e para os testes.
- **`locale`** escolhe o idioma (seção 2).
- **`failed`** roda quando o envio morre (seção 9).

`Value` e `context!` são os do MiniJinja, reexportados pelo `rwfw_core::mail`: o crate do módulo não precisa
depender do `minijinja` nem do `anyhow`.

**As chaves do `#[mailable]`:**

| Chave | Padrão | O que é |
|---|---|---|
| `name` | obrigatório | o nome estável, gravado no job e no livro: segmentos `[a-z0-9_-]` separados por `.`, até 95 bytes, `<módulo>.<e-mail>` por convenção, com o nome do módulo como o `Module::name()` o escreve. `rwfw.` é do framework |
| `template` | do nome | o caminho do template sem extensão (seção 2) |
| `queue` | `"mail"` | a fila do job |
| `sensitive` | `true` | os dados saem do log e da linha do job quando o envio termina (seção 10) |
| `ledger_subject` | `false` | com `sensitive`, se o assunto vai para o livro (seção 10) |
| `attempts` | `10` | tentativas de envio, como no job |
| `timeout` | `"5m"` | por tentativa, contando o `context`, a renderização e os transportes (seção 5) |
| `expire` | `"24h"` | o envio que não saiu nesse prazo, contado do `run_at`, morre com `expired` e roda o `failed` |
| `on_uncertain` | `"resend"` | `"resend"` ou `"skip"`: o que fazer quando o envio pode ter chegado (seção 8) |
| `unscoped` | nenhum | como o `#[job(unscoped = "..")]`: o envio roda sem escopo, com o motivo |

**O Mailable é um tipo de job.** O `#[mailable]` escreve o `impl Mailable` e registra, pelo mesmo `inventory`
dos jobs, o tipo `MailJob<Receipt>` do core com o nome `mail:billing.receipt`
(`JobRegistration::new::<MailJob<Receipt>>`, que é `const fn`). `MailJob<M>` implementa o `Job` do R19: o
`run` é o envio (seção 3), o `on_dead` é o gancho (seção 9), e o `options()` vem das chaves acima. Daí, sem
código novo na fila:

- o worker só pega os e-mails dos Mailables que conhece. Num deploy em rolagem, o e-mail de um Mailable novo
  espera um worker da versão nova, em vez de morrer num worker velho;
- o `sensitive`, as tentativas, o prazo, o `expire` e a fila são do tipo, como num job;
- o gancho de morte acha o tipo pelo nome e chama o `on_dead` com os dados;
- `rwfw jobs list --name mail:billing.receipt` mostra a fila de um e-mail.

O macro confere as chaves na compilação e escreve o `HAS_FAILED` pelo que acha no bloco. O boot carrega o
registro: nome inválido ou repetido para o boot com os dois tipos na mensagem, o prefixo `rwfw.` só passa nos
crates do framework (também depois do `mail:`: `mail:rwfw.x` é do framework), e o prefixo `mail:` é dos Mailables.
O `#[job]` o recusa na compilação, e o `#[mailable]` registra pelo construtor `JobRegistration::mailable::<J>`, que
marca a linha: o boot recusa um `mail:` sem a marca.

**Por que atributo e não `#[derive(Mailable)]`**, como o ROADMAP dizia: um derive não pode implementar o trait
que o usuário também implementa à mão. O derive teria de escrever um segundo trait de metadados (o caminho do
`ReactiveComponent`), e o usuário escreveria dois blocos. O `#[mailable]` sobre o `impl` é o molde do `#[job]`,
que os apps já usam.

**Os dados mudam com cuidado**, como os args de um job (`docs/JOBS.md`): um campo novo leva
`#[serde(default)]`, um renomeado `#[serde(alias = "..")]`. Um e-mail na fila com dados que a versão nova não lê
segue a regra do R19: espera 60 s, até 10 vezes, por um worker que os leia, e então morre sem gancho. Um
Mailable removido com e-mails na fila é um nome de job desconhecido: espera `jobs.unknown_dead_hours` e morre.
Nos dois casos a manutenção marca a linha do livro como `failed`, com o motivo `abandoned` (seção 8), e o
`jobs:retry` do job, quando um binário o conhecer, a devolve à fila. Mantenha o nome antigo até a fila esvaziar.

**O tamanho:** os dados vão no job, até `jobs.max_args_bytes` (64 KB). Um PDF não vai nos dados: vai o id, e o
`context` gera o anexo.

### 2. Os templates

**Os nomes.** O primeiro segmento do nome é o módulo; o resto, com `.` virando `/`, é o arquivo dentro de
`mail/`:

| Mailable | Templates |
|---|---|
| `billing.receipt` | `billing/mail/receipt.html.j2` e `billing/mail/receipt.txt.j2` |
| `billing.invoice.overdue` | `billing/mail/invoice/overdue.html.j2` e `.txt.j2` |
| `user-billing.receipt` | `user-billing/mail/receipt.html.j2` e `.txt.j2` (o módulo `user-billing`) |

`billing/..` é o namespace do módulo `billing`: o arquivo mora em `crates/modules/billing/web/templates/mail/`.
O primeiro segmento é o `Module::name()` como ele é escrito, e o `rwfw new module` o gera em kebab-case; por
isso o nome do Mailable aceita `-`. Um Mailable do crate do app, sem módulo, usa o próprio nome como caminho na
raiz do app (`app.welcome` → `web/templates/app/mail/welcome.html.j2`). `#[mailable(template = "..")]` troca o
caminho.

**O que existe decide as partes:**

- `.html.j2` e `.txt.j2`: `multipart/alternative` com as duas;
- só `.html.j2`: as duas partes, com o texto gerado do HTML pelo `html2text` (os links em notas, o que é
  `display: none` fora, as tabelas em colunas);
- só `.txt.j2`: só texto, `text/plain` (a política do Coffrebox);
- nenhum dos dois: o boot para, com o nome do Mailable e os dois caminhos procurados, e sugere o
  `#[mailable(template = "..")]`.

A extensão `.txt.j2` sai sem escape HTML, pelo padrão do MiniJinja (ele olha a extensão sem o `.j2`). Assim o
texto não sai com `&amp;`, o bug que o levantamento achou no Vizzita.

**O layout.** O rwfw-core passa a trazer templates próprios, que o carregador acha por último, depois do disco e do
embed do app (um fallback estático, sem campo novo no `Layers`):
`rwfw/mail/layout.html.j2`, um layout de e-mail simples (tabela centrada, largura máxima de 600 px, o
`app_title` no topo, um bloco `preheader` com `display: none` e um rodapé), e `rwfw/mail/layout.txt.j2`. Os
templates do e-mail estendem o layout:

```jinja
{% extends "rwfw/mail/layout.html.j2" %}
{% block preheader %}Your receipt for order {{ order.number }}{% endblock %}
{% block content %}
  <h1>Thanks, {{ order.customer_name }}</h1>
  <p><a href="{{ absolute_url('/orders/' ~ order.id) }}">See your order</a></p>
{% endblock %}
```

O app troca o layout pondo `rwfw/mail/layout.html.j2` na raiz de templates dele, que vem antes da camada do
rwfw, como já troca as páginas do mod-auth. A camada do rwfw fica embutida no binário (`include_str!`), então
não depende do disco nem da imagem Docker, e entra no `template_sources` da checagem do boot. O layout do app
não pode estender o `layouts/base.html.j2` das páginas: esse traz `<script>`, o CSRF e as props do request, que
no worker saem vazias. Um preheader escondido de outro jeito (`opacity: 0`, fonte 0) aparece no texto gerado: o
guia diz para usar `display: none`.

**O contexto do template** é o valor de `context`, mais o que o rwfw põe:

- `app_title` e `app_url` da config;
- `locale`, quando o Mailable tem um;
- `mail`, com `name` e `id`;
- `subject`, o assunto do envelope.

O que o `context` devolver com o mesmo nome vence.

**URLs absolutas.** Num e-mail um link relativo não funciona. Na renderização de e-mail, `route()` e `asset()`
devolvem a URL inteira, e a função nova `absolute_url(caminho)` faz o mesmo com qualquer caminho. O mecanismo é
uma variável oculta no contexto inicial da renderização (`__rwfw_base_url`), que as três funções leem pelo
`State`; sem ela, numa página, `route()` e `asset()` seguem relativos e `absolute_url()` usa o `app.url`. A base
é o `app_url` do contexto final, para um app com domínio por tenant pô-lo no `context`, ou o `app.url` da config.
O nome não é `url()` porque uma variável `url` no contexto, o nome natural do link de um e-mail de redefinição,
esconderia a função. O `app.url` passa a ser obrigatório quando o binário tem um Mailable, salvo no
desenvolvimento posto (seção 12) e nos testes, onde o padrão é `http://localhost:{server.port}` e
`http://localhost`. Um servidor sem `RWFW_ENV` não manda links para o `localhost`: o boot para.

**Variável ausente.** O ambiente do rwfw usa `UndefinedBehavior::Chainable`: uma variável escrita errado sai
vazia, sem erro. O e-mail usa o mesmo ambiente (e o mesmo carregador, os mesmos filtros e o autoreload), então
herda isso. A página de dev e o `app.mail().render(..)` mostram o resultado; um ambiente estrito só para e-mail
fica fora (seção "Fora do R22").

**O idioma.** Com `locale()` = `Some("pt-BR")`, o worker procura `billing/mail/receipt.pt-BR.html.j2`, depois
`billing/mail/receipt.pt.html.j2`, depois `billing/mail/receipt.html.j2`, e o mesmo para o `.txt.j2`, cada parte
por si. A tag é normalizada antes (idioma em minúsculas, região em maiúsculas: `pt-br` vira `pt-BR`), porque o
BCP 47 não distingue maiúsculas e o disco distingue. Põe `Content-Language: pt-BR` e passa `locale` ao template.
Uma tag fora do formato BCP 47 simples (`[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*`) é ignorada, com um `warn`. O
assunto vem do `envelope`, que tem o valor e pode escolher o texto pelo idioma.

**O CSS.** Depois de renderizar, o HTML passa pelo `css-inline`, com `load_remote_stylesheets(false)` e
`keep_at_rules(true)`: o `<style>` do layout e do template vira `style=""` em cada elemento, as media queries
ficam no `<style>`, e nenhuma folha de estilo externa é buscada. Um `<link rel="stylesheet">` sai da mensagem; a
checagem do boot avisa com um `warn` quando um template de e-mail tem um.

**Onde roda.** A renderização usa o `Mutex` do ambiente, como as páginas. O inline do CSS e o `html2text` rodam
depois, fora dele, no `ctx.spawn_blocking` do job, que segura a vaga e o lease enquanto roda.

**O boot confere** cada Mailable registrado: que exista ao menos um dos dois templates do caminho base (os de
idioma são opcionais), e que os `route('..')` e `asset('..')` literais dos templates existam, pela mesma
checagem das páginas (os `.txt.j2` entram nela). Um template que falta para o boot, em todo ambiente.

### 3. O envio: `state.mail` e o job do Mailable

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
| `send(m)` | o mesmo, no pool, como o `enqueue` do R19: sem escopo, salvo o de um `Delivery` |
| `send_in(&conn, Delivery::new(m).delay(d))` | com `delay`, `run_at` ou `scope`, como o `Enqueue` |

O `send_in` devolve o `MailId` (um UUIDv7). No Postgres, um rollback de quem enviou leva o job e a linha do livro
juntos: nenhum e-mail de um pedido que não existe. No SQLite, que não tem transação por request, o job e a linha
são dois commits, nessa ordem, a menos que quem envia abra a transação (`db.begin()`); um processo que cai entre
os dois deixa um job sem linha, e o worker a cria (passo 2 abaixo). O escopo segue a regra do R19: o `send_in`
num `ScopedDb` leva o tenant, e o `send(m)` no pool vai sem escopo. Num app com tenant, o guia manda usar o
`send_in` na conexão do request ou o `Delivery::scope(..)`.

**O enqueue confere tudo antes de qualquer SQL**, porque no Postgres um erro de SQL aborta a transação inteira de
quem envia. Um erro volta para quem enviou:

- o `envelope`: ao menos um destinatário, no máximo 50 no total (o limite do SES), endereços válidos (seção 4),
  assunto com até 998 bytes, e cabeçalhos extras válidos;
- o remetente: o do envelope, ou o `mail.from` da config. Sem nenhum dos dois, é erro;
- o tamanho dos dados, pelo `jobs.max_args_bytes`;
- a tabela `rwfw_mails`: o boot confere que ela existe e, se não, loga um `error`, e o `send_in` recusa sem tocar
  na transação de quem envia (`the table rwfw_mails is missing: run migrate`), conferindo de novo, fora dela,
  até a tabela aparecer.

**O job.** Todo e-mail é um job `mail:<nome>`, na fila do Mailable (`mail`), com os argumentos:

```json
{"id": "0193b0c4-..", "message_id": "<0193b0c4-..@example.com>", "data": {"to": {"name": null, "email": "ana@example.com"}, "order_id": ".."}}
```

O Message-ID nasce no enqueue e vai nos argumentos e no livro: é o mesmo em toda tentativa, mesmo que o
`mail.from` do worker mude.

Um app com Mailables tem jobs, com tudo o que isso pede: o `process::run` e um worker que sirva a fila `mail`. Um
app sem Mailable continua sem jobs. Um app desktop com Mailables é recusado no boot: o
`rwfw_tauri::desktop::attach` já recusa jobs, e o `attach_app`, que roda o worker, passa a recusar Mailables
("mail is not supported on desktop yet").

**O worker, a cada tentativa** (o `run` do `MailJob<M>`):

1. lê a linha do livro. `sent` conclui o job sem mandar: uma tentativa anterior mandou e não concluiu.
   `skipped`, `uncertain`, `failed` ou `cancelled` concluem sem mandar, com um `warn` (o `jobs:retry` de um e-mail
   devolve a linha a `queued` antes de o job voltar, seção 14). `sending` é uma tentativa anterior que passou do
   ponto sem volta e não gravou o desfecho: segue o `on_uncertain` (seção 8);
2. roda o `envelope` e aplica o `redirect_to` e o `allow_domains` (seção 11). Sem linha no passo 1 (o SQLite
   acima), cria agora a linha como `queued`, com o envelope, e segue;
3. lê o estado dos orçamentos dos transportes do `send_by`, sem tomar vaga (`Budgets::show`). Se todos estão em
   pausa ou com o circuito aberto, o job espera até o fim da menor pausa, sem gastar tentativa e sem rodar o
   `context`: uma espera longa não refaz consultas, PDF e renderização a cada volta;
4. roda o `context`, faz o commit do `db()`, renderiza, faz o inline do CSS e o texto, e monta a mensagem MIME
   (seção 4). O `MailError::skip` grava `skipped` e conclui;
5. tenta os transportes, cada um com o seu orçamento (seções 5 a 7). A ordem é a do `mail.send_by`, salvo
   depois de um ambíguo, que começa pelo transporte dele (seção 8);
6. grava o desfecho no livro e conclui, tenta de novo, espera ou morre.

**A fila `mail`** tem laço e vagas próprios no worker (`jobs.queues: { mail: 2 }`; sem a entrada, vale o
`jobs.concurrency`). Uma rajada de e-mails não ocupa as vagas da `default`.

### 4. A mensagem

**O envelope:**

```rust
Envelope::to(address)              // o primeiro destinatário
    .also_to(outro)                // mais destinatários (o `to` é o construtor)
    .cc(address).bcc(address)
    .subject("Your receipt")
    .from(Address::named("Billing", "billing@example.com")?)   // senão, mail.from
    .reply_to(address)             // senão, mail.reply_to, se houver
    .header("Feedback-ID", "receipt:billing")
```

**`Address`** é um endereço com nome opcional, validado na construção (`Address::parse("Ana <ana@example.com>")`,
`Address::named(nome, email)`), e vai no JSON dos dados como `{"name": .., "email": ..}`, que volta igual com
vírgula, aspas, acento ou `<>` no nome. O domínio é convertido para a forma ASCII (Punycode, pelo
`idna::domain_to_ascii`, que já está no lock): `ana@açaí.com.br` vira `ana@xn--aa-4iaz.com.br` no envelope e no
cabeçalho, como o SES exige e todo relay aceita. Uma parte local fora do ASCII (`joão@..`) pediria o SMTPUTF8 e é
recusada na construção; o guia diz isso.

**O assunto:** o builder troca CR e LF por espaço, como o Coffrebox faz: o assunto costuma vir do usuário (o nome
do cofre num convite), e um erro aí derrubaria o negócio de quem envia.

**Os cabeçalhos que o rwfw põe:**

- `Message-ID: <{mail_id}@{domínio do From}>`, com o domínio em ASCII. Nunca o hostname do container. O SES troca
  o Message-ID pelo dele, e o livro guarda os dois (`message_id` e `provider_id`);
- `Date`, da hora da tentativa;
- `From`, `To`, `Cc`, `Reply-To` e `Subject` (o `Bcc` nunca vai no cabeçalho: só no envelope SMTP);
- `MIME-Version` e as partes;
- `Content-Language`, com o `locale`;
- `Auto-Submitted: auto-generated` (RFC 3834), para as respostas automáticas não responderem.

Não põe `X-Mailer`, `X-Priority`, `Precedence` nem `List-Unsubscribe`: este último é de e-mail de inscrição e
entra nas notificações (R26), com URL assinada.

**Os cabeçalhos extras** do `.header(nome, valor)`: o nome tem só `[A-Za-z0-9-]` e não é um dos que o rwfw põe
nem um de transporte (`Bcc`, `Sender`, `Return-Path`, `Received`, `DKIM-Signature`, `MIME-Version`,
`Content-*`, `Resent-*`); o valor não tem CR nem LF. A convenção `X-` foi depreciada (RFC 6648), e o
`Feedback-ID` do Google Postmaster não a segue. Um nome fora disso é erro no enqueue.

**As partes:** `multipart/mixed` quando há anexos, com `multipart/alternative` (texto e HTML) dentro; sem anexo,
só o `alternative`, ou só o `text/plain`. Cada parte sai em quoted-printable ou base64, nunca em 8 bits, e o
envelope é ASCII: o envio não depende do `8BITMIME` nem do `SMTPUTF8` do servidor.

**Os anexos:** `ctx.attach(nome, mime, bytes)` no `context`. A soma passa de `mail.max_attachments_mb` (10)?
O envio morre com `too_large`, sem tentar de novo, porque a próxima tentativa geraria o mesmo. Imagem inline por
`cid:` fica fora.

**O tamanho da mensagem** é medido depois da codificação MIME (um anexo cresce cerca de 37% em base64) e
conferido por transporte: o `ses` recusa acima de 40 MB sem chamar a API. No `smtp`, a recusa por tamanho vem
do servidor, no 552 ou no `5.3.4` da resposta ao ponto final: o lettre não lê o `SIZE` que o servidor anuncia no
EHLO. As duas recusas são "recusou a mensagem" daquele transporte (seção 6).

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

Cada transporte tem um nome, de um segmento só (`[a-z0-9_]`, sem ponto, que o leitor da config cortaria, e que
não seja um nome de campo do orçamento, como `rate`), e um `driver`. `mail.send_by` é a ordem do failover; com
um transporte só, ele é o padrão. A config de cada transporte é lida em dois passos: primeiro o `driver`, depois
as chaves na struct do driver, com `deny_unknown_fields` e o caminho no erro, porque um número vindo do ambiente
(`RWFW__MAIL__TRANSPORTS__RELAY__PORT=2525`) chega como texto.

**`smtp`.** O rwfw conversa com o servidor pela conexão de baixo nível do lettre
(`AsyncSmtpConnection::connect_tokio1`, `starttls`, `auth`, `command`, `message_iter`), com um
`tokio::time::timeout` em cada chamada, e classifica cada falha pela fase em que ela aconteceu (seção 6). Uma
conexão por envio, que termina com `QUIT`: sem pool. O `message_iter` recebe o corpo por um iterador que marca
quando acaba; depois disso o lettre escreve o ponto final e lê a resposta, então a marca separa "o corpo não
saiu inteiro" (não pegou) de "o ponto final começou a sair" (ambíguo, sem resposta). Testado contra um servidor
falso em processo: o 354 do `DATA` volta como sucesso, e a conexão que fecha depois do ponto final chega como
`incomplete response` com a marca ligada.

| Chave | Padrão | O que é |
|---|---|---|
| `host` | obrigatório | |
| `port` | 587 com `starttls`, 465 com `tls`, 25 com `none` | |
| `tls` | `starttls` | `starttls`: o servidor tem de oferecer o STARTTLS, senão falha (nunca cai para texto puro); `tls`: TLS implícito (465); `none`: sem TLS |
| `username`, `password_env` | nenhum | `password_env` é o nome da variável de ambiente com a senha, como o `client_secret_env` do SSO. A senha nunca vai na config |
| `timeout_secs` | 15 | o prazo do STARTTLS (com o EHLO que ele refaz) e do AUTH; a conexão, o TLS implícito, a saudação e o EHLO, que o lettre faz numa chamada só, têm o dobro, e o `MAIL`, os `RCPT` e o `DATA`, juntos, também |
| `final_timeout_secs` | 120 | o prazo da resposta ao ponto final, a que diz se o servidor aceitou |
| `hello_name` | o domínio do `mail.from`, em ASCII | o nome no EHLO, nunca o hostname do container |

- **Os prazos.** O corpo e a resposta ao ponto final são uma chamada só do lettre, com o prazo de
  `timeout_secs` mais 1 s por MB mais o `final_timeout_secs`; quando ele vence, a marca do iterador diz a classe.
  A resposta ao ponto final tem um prazo bem maior que os comandos: ali o servidor roda antivírus e filtros, e um
  prazo vencido é ambíguo, que pode virar uma segunda cópia. A RFC 5321 pede 10 min; 120 s é o meio-termo com o
  prazo do job.
- **O prazo do job.** O `timeout` do Mailable (5 min) cobre o `context`, a renderização e os transportes. O
  worker só começa a chamada a um transporte se o tempo que sobra cabe no pior caso dela (no SMTP, sete vezes o
  `timeout_secs`, mais 1 s por MB, mais o `final_timeout_secs`: 225 s mais o tamanho, com os padrões, qualquer
  que seja o número de destinatários); senão, a tentativa termina ali, antes do `sending`,
  como uma falha que gasta tentativa. Assim o rwfw sempre acerta o orçamento (`finish`) antes de o job ser
  abortado, e o disjuntor vê a falha.
- **Senha em texto puro:** `tls: none` com `username` para o boot, a menos que o host seja loopback
  (`localhost`, `127.0.0.0/8`, `::1`). O Mailpit do dev não pede senha.
- **A variável da senha:** nos papéis que rodam o worker (`worker` e `all`), o boot confere que o `password_env`
  existe; no `web`, não, para o segredo não precisar estar lá.
- **Certificados:** as raízes do `webpki-roots`, embutidas. Um relay interno com CA própria fica fora (seção
  "Fora do R22").
- **Por que `starttls` é o padrão**, se a RFC 8314 recomenda o TLS implícito para submissão: os relays que os
  apps usam (SES, Mailgun, Postmark, SendGrid, o Stalwart) documentam a 587 com STARTTLS primeiro, e o
  `starttls` do rwfw nunca cai para texto puro. O `tls` cobre a 465.

**`ses`**, pela API v2, com a mensagem Raw:

| Chave | Padrão | O que é |
|---|---|---|
| `region` | obrigatório | |
| `access_key_id_env`, `secret_access_key_env` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | os nomes das variáveis com as credenciais |
| `configuration_set` | nenhum | o `ConfigurationSetName` |
| `endpoint` | `https://email.{region}.amazonaws.com` | para testes e regiões especiais; `https`, salvo em loopback |
| `timeout_secs` | 15 | o prazo da conexão e o da resposta; o envio do pedido tem mais 1 s por MB |

- A chamada é `POST /v2/email/outbound-emails` com `Content.Raw.Data` (os bytes da mensagem em base64) e
  `Destination` tirado do envelope, assinada com SigV4 pelo `aws-sigv4`, sobre o reqwest 0.12 do rwfw. A
  assinatura usa a hora do sistema, nunca o `clock::now()`: o `travel` dos testes a invalidaria.
- **Atrás da feature `ses` do rwfw-core**, desligada por padrão: o `aws-sigv4` são 55 pacotes que um app sem SES
  não precisa compilar. Um `driver: ses` sem a feature para o boot com "the `ses` driver needs the feature `ses`
  of rwfw-core".
- As credenciais vêm só das variáveis, e são lidas uma vez. Uma credencial temporária (`AWS_SESSION_TOKEN`)
  vence em horas e o processo não a relê, então não é aceita: a cadeia da AWS (perfil, role da instância, IMDS)
  fica fora.

**`log`** escreve um `info` com o Mailable, o id e o número de destinatários. Só quando o ambiente foi **posto**
como `development` (seção 12) ele escreve também os destinatários, o assunto e o texto, em `debug`. É o padrão no
desenvolvimento posto sem transporte configurado, e um transporte `{ driver: log }` no `send_by` é o jeito de não
mandar nada de propósito.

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
`message_id` e o `mail_id`. `Accepted` tem o id do provedor, se houver. `TransportError` diz a classe (seção 6).
O worker grava o `sending` antes de chamar o `send` de um transporte do app, porque não sabe onde fica o ponto sem
volta dele. O nome `MailBackend` fica livre: a documentação e o lettrebox já o usam para outra coisa.

**Sem `mail:` na config:**

- no desenvolvimento posto, um transporte `log` só;
- nos testes, um `memory` só;
- em qualquer outro caso, com um Mailable no binário, o boot para: "mail has no transport: set
  mail.transports (a transport with driver: log keeps the mails off the network)". Isso inclui o desenvolvimento por falta
  de config: um servidor de produção sem `RWFW_ENV` não manda os e-mails para o log em silêncio. Um e-mail de
  redefinição de senha que some sem aviso é pior que um boot que não sobe.

### 6. O failover e o que cada erro quer dizer

O worker tenta os transportes até um aceitar. Cada falha tem uma classe:

| Classe | Quer dizer | O que o worker faz |
|---|---|---|
| **não pegou** | o provedor certamente não ficou com a mensagem | passa ao próximo transporte |
| **pediu espera** | o provedor limitou a taxa ou a cota | pausa o orçamento do transporte e passa ao próximo |
| **adiou** | o servidor recusou por ora, por algo desta mensagem (caixa cheia, greylisting) | a tentativa falha e gasta uma tentativa; a próxima começa de novo pelo `send_by` |
| **ambíguo** | pode ter ficado | não passa adiante: aplica o `on_uncertain` (seção 8) |
| **recusou o destinatário** | o servidor disse que o endereço não existe | tira o destinatário; sem nenhum aceito, o envio morre com `rejected` |
| **recusou a mensagem** | este transporte não aceita esta mensagem (tamanho, conteúdo) | passa ao próximo; se todos os do `send_by` a recusaram nesta tentativa, o envio morre com `rejected` ou `too_large` |

Quando nenhum transporte aceita, a tentativa falha e gasta uma tentativa do job, com o erro de cada transporte,
salvo dois casos: quando todos só pediram espera ou foram recusados pelo próprio orçamento, o job espera até o
menor prazo, sem gastar tentativa (seção 7); e quando cada transporte do `send_by` foi chamado e recusou a
mensagem, o envio morre. Um transporte pulado pelo orçamento não recusou nada: se um foi pulado, a tentativa
falha como as outras, porque ele talvez aceite.

**No SMTP, por fase.** Como o rwfw dirige a conversa, ele sabe em que fase cada falha aconteceu. Uma "taxa" é um
421, ou um 4xx com `4.7.0`, `4.7.1` ou `4.7.28` e um texto de limite ("rate", "throttl", "too many"). Uma "cota"
é um `5.4.5`, ou um 4xx ou 5xx cujo texto fala de cota ou de limite de envio ("quota", "limit exceeded", "sending
limit"), como o `550 5.4.5 Daily user sending limit exceeded` do Google e o `554 5.2.0 ..
SubmissionQuotaExceededException` do Office 365. A cota vale em qualquer fase e vem antes de todas as linhas
abaixo: é "pediu espera", com a pausa do `max_pause` (15 min) e `RetryAfter(max_pause)` no orçamento.

| Fase | Falha | Classe | Orçamento |
|---|---|---|---|
| conexão, TLS, saudação, EHLO, STARTTLS, AUTH | taxa | pediu espera | `RetryAfter` |
| | qualquer outra: recusada, DNS, prazo, TLS, STARTTLS ausente com `tls: starttls`, AUTH 530/534/535/538, outra resposta | não pegou | `Failed` |
| `MAIL FROM` | taxa | pediu espera | `RetryAfter` |
| | 5xx: o remetente (`5.1.7`, `5.1.8`, `5.7.x`, domínio não verificado) | não pegou, com `error` no log | `Failed` |
| | 4xx | não pegou | `Ok` |
| `RCPT TO`, por destinatário | taxa | pediu espera | `RetryAfter` |
| | 5xx com `5.1.1`, `5.1.2`, `5.1.3`, `5.1.6`, `5.1.10` ou `5.2.1`, ou 550, 551 ou 553 sem código estendido | recusou o destinatário | `Ok` |
| | 4xx, 552, `5.2.2` (caixa cheia, greylisting, destinatários demais) | adiou | `Ok` |
| | outra 5xx (relay negado para o domínio, política) | não pegou | `Ok` |
| `DATA`, antes do 354 | taxa | pediu espera | `RetryAfter` |
| | outra 4xx ou 5xx | não pegou | `Ok` |
| o corpo, até o ponto final | prazo ou erro de rede antes de o ponto final começar a sair | não pegou | `Failed` |
| a resposta ao ponto final | 250 | aceito | `Ok` |
| | taxa | pediu espera | `RetryAfter` |
| | 552, `5.3.4` | recusou a mensagem (tamanho) | `Ok` |
| | 554, `5.6.x`, `5.7.x` | recusou a mensagem (conteúdo) | `Ok` |
| | outra 4xx ou 5xx | não pegou | `Ok` |
| | prazo (`final_timeout_secs`), a conexão caiu, erro de rede | ambíguo | `Failed` |

- **O único ambíguo é a falta de resposta depois de o ponto final começar a sair.** Qualquer resposta do servidor
  quer dizer que ele não aceitou, e uma queda antes do ponto final quer dizer o mesmo: sem o ponto, o servidor
  não tem uma mensagem para aceitar.
- **Vários destinatários.** Cada `RCPT TO` tem a própria resposta. A mensagem segue para o `DATA` quando cada
  destinatário foi aceito ou "recusou o destinatário", e ao menos um foi aceito; os recusados vão para o livro
  (seção 8) e para um `warn` com a contagem. Se algum destinatário "pediu espera", "não pegou" ou "adiou", o rwfw
  manda `RSET` e a mensagem toma essa classe, nessa ordem de precedência. Um endereço de auditoria desativado em
  `Bcc` não derruba o convite de quem tem um endereço bom.
- **Os erros do cliente do lettre** (`SMTPUTF8`, `8BITMIME`) não acontecem, porque o envelope é ASCII e as partes
  não vão em 8 bits; se acontecerem, são "não pegou" com `Failed`.
- **Sem código estendido** no começo do texto da resposta (o lettre não lê o `ENHANCEDSTATUSCODES` do EHLO, e o
  rwfw procura o código no texto), um 550 no `RCPT TO` é "recusou o
  destinatário"; em outra fase, a linha do código básico vale.

**No SES:**

| Resposta | Classe | Orçamento |
|---|---|---|
| 200 | aceito; o `MessageId` do corpo vai para o livro (um corpo ilegível ainda é aceito, com `provider_id` nulo) | `Ok` |
| qualquer erro com "Daily message quota exceeded" | pediu espera, 10 min | `RetryAfter(10 min)` |
| 429 `TooManyRequestsException`, `ThrottlingException`, `LimitExceededException`, ou "Maximum sending rate exceeded" | pediu espera (o `Retry-After`, se houver, ou o `default_pause`) | `RetryAfter` ou `Throttled` |
| `MessageRejected` com "not verified" (a identidade do From, ou o destinatário no sandbox) | não pegou | `Failed` |
| `MessageRejected`, o resto | recusou a mensagem (conteúdo) | `Ok` |
| 413 `RequestEntityTooLargeException`, ou a mensagem acima de 40 MB (sem chamar) | recusou a mensagem (tamanho) | `Ok` |
| `SendingPausedException`, `AccountSuspendedException`, `MailFromDomainNotVerifiedException`, `NotFoundException` (o configuration set), 401, 403 (credencial, assinatura) | não pegou | `Failed` |
| `BadRequestException`, `ValidationError`, 408, qualquer outro 4xx | não pegou, com `error` no log | `Failed` |
| 503 | não pegou | `Failed` |
| 500, 502, 504, qualquer outro 5xx | ambíguo: um gateway que estoura o prazo pode já ter repassado o pedido | `Failed` |
| a conexão não abre, o TLS falha, prazo ou erro antes de o pedido sair inteiro | não pegou | `Failed` |
| prazo ou erro de rede depois de o pedido sair inteiro | ambíguo | `Failed` |

O tipo do erro vem do cabeçalho `x-amzn-ErrorType` (sem o que vem depois do `:`), ou do `__type`/`code` do corpo
(sem o que vem antes do `#`). A linha da cota diária vem antes da linha da taxa: o texto casa com as duas. A cota
diária é uma janela móvel de 24 h, então não há "dia seguinte" para esperar; 10 min é o que a AWS recomenda, e o
failover leva o envio ao próximo transporte enquanto isso.

**`log` e `memory`** sempre aceitam; o `memory` pode simular cada classe nos testes (seção 17).

**Um transporte do app** devolve a classe no `TransportError`: `Down(motivo)` (não pegou, por defeito do
transporte: `Failed`), `NotTaken(motivo)` (não pegou, sobre esta mensagem: `Ok`), `Throttled { retry_after,
motivo }`, `Deferred(motivo)`, `Uncertain(motivo)`, `RefusedRecipients(endereços)` ou `RefusedMessage { motivo,
too_large }`.

### 7. Um orçamento por transporte

O core declara, para cada transporte nomeado em `mail.transports`, o orçamento `rwfw.mail.<nome>`, trocando o
`limits.module` para `rwfw` na declaração, o mecanismo que o R21 usa no limite legado (que sai na alpha.23; o
mecanismo fica):

- `.concurrency(4)`: até 4 envios ao mesmo tempo pelo transporte, entre todas as instâncias;
- `.lease(5.minutes())`: a vaga de um processo que caiu volta nesse prazo, maior que a chamada mais longa. O
  lease também limita a sonda do circuito: uma sonda largada no meio (um shutdown, um fence) deixa o transporte
  recusado para todas as instâncias por até 5 min, o preço de a sonda cobrir a chamada inteira;
- `.circuit(5, 1.minutes(), 30.seconds())`: cinco falhas seguidas em um minuto pausam o transporte por 30 s,
  com a sonda do R21 na volta;
- sem taxa: o provedor que limita diz isso, e a pausa vem dele. A config põe uma taxa quando o provedor tem uma
  conhecida: `limits.budgets.rwfw.mail.ses: { rate: 14, period_secs: 1 }`.

O `memory` nomeado também tem orçamento, para os testes de failover verem a pausa e o circuito; só o `memory`
implícito dos testes e o `log` não têm. Um `limits.budgets.rwfw.mail.<nome>` de um transporte que não existe para
o boot, como qualquer nome que nenhum código declara (um erro de digitação).

**Cada envio** toma o orçamento do transporte com `acquire()`, peso 1 (uma mensagem), e acerta no fim com o
`Outcome` da coluna "Orçamento" das tabelas da seção 6. A regra por trás delas: o disjuntor conta o transporte
doente (a conexão, o TLS, o prazo, a autenticação, o remetente recusado), não a resposta do servidor sobre esta
mensagem. Cinco endereços inexistentes num lote não abrem o circuito de um relay saudável. Como os prazos de cada
fase são do rwfw, o failover não depende do disjuntor: um relay que trava dá "não pegou" no primeiro e-mail, que
segue pelo próximo, mesmo num app que manda menos de cinco e-mails por minuto.

**A recusa do orçamento:**

- **concorrência ou taxa:** o worker espera no processo até 30 s pela vaga e tenta o `acquire()` de novo; passado
  isso, o job espera pelo mesmo transporte (`JobError::wait_until`), sem gastar tentativa. O rwfw não usa o
  `max_wait` do R21 aqui, porque ele também esperaria a pausa e o circuito, que devem passar ao próximo; e sob o
  relógio controlado dos testes não há espera no processo, só a do job. Uma rajada não vaza para o transporte de reserva, que tem
  outro DKIM, outra reputação e outro custo. O guia manda casar as vagas da fila `mail` com a concorrência do
  orçamento;
- **pausa ou circuito aberto:** "não pegou", e passa ao próximo transporte;
- **todos recusam por pausa ou circuito:** o job espera até o menor `retry_at` entre as recusas, sem gastar
  tentativa, pelo caminho do R21 (`waits`), até o `expire` do Mailable;
- **o banco fora** (`Unavailable`): a tentativa falha e gasta uma tentativa, como qualquer erro.

**Peso 1 por mensagem, não por destinatário.** As cotas do SES contam destinatários, mas um e-mail pessoal tem
um. Contar destinatários pediria um `burst` do tamanho do maior envio, senão um e-mail com 2 destinatários e
`burst` 1 nunca passaria (`Impossible`). Um app que manda para muitos de uma vez ajusta a taxa.

### 8. O livro de envios, `rwfw_mails`

Uma linha por e-mail, gravada no enqueue, na transação de quem enviou:

| Coluna | O que é |
|---|---|
| `id` | o `MailId`, UUIDv7 |
| `mailable` | o nome |
| `tenant_id` | o tenant do escopo do enqueue, `''` sem tenant, como na `rwfw_jobs` |
| `job_id` | o job `mail:<nome>` |
| `message_id` | o Message-ID |
| `sender` | o From |
| `recipients` | os destinatários do enqueue, em JSON (`{"to": [..], "cc": [..], "bcc": [..]}`) |
| `sent_to` | os destinatários que o transporte aceitou, depois do `redirect_to`, do `allow_domains` e das recusas |
| `subject` | o assunto, ou `<sensitive>` (seção 10) |
| `state` | `queued`, `sending`, `sent`, `failed`, `uncertain`, `skipped` ou `cancelled` |
| `reason` | o motivo de um estado final que não é `sent`: `attempts`, `rejected`, `too_large`, `fatal`, `expired`, `uncertain`, `lost`, `skip`, `cancelled`, `abandoned` (o job morreu sem gancho) |
| `run` | a execução do job (o `runs` do R19) dona do `sending` |
| `transport` | o transporte da última chamada |
| `uncertain_on` | o transporte que ficou ambíguo, até o envio terminar |
| `provider_id` | o id do provedor (o `MessageId` do SES, a resposta do 250 no SMTP) |
| `attempts` | as chamadas que passaram do ponto sem volta |
| `last_error` | o erro da última tentativa, com o texto do provedor e os destinatários recusados |
| `created_at`, `sent_at`, `updated_at` | |

**O ponto sem volta.** O `sending` é gravado o mais perto possível do momento em que a mensagem sai, para que um
`sending` achado depois queira dizer "pode ter saído", e nada mais:

- no SMTP, depois do 354 do `DATA` e antes do corpo. O servidor espera minutos pelo corpo, e uma gravação no
  banco cabe aí. Antes disso, o worker olha o `ctx.cancelled()`: um shutdown ou um lease em risco não começam um
  corpo;
- no SES, logo antes do POST;
- num transporte do app, antes do `send`.

Uma queda antes desse ponto deixa a linha em `queued`, e a tentativa seguinte manda sem dúvida nenhuma.

**As transições.** As da execução vão pela conexão de controle dos jobs, fora da transação do job, com a escrita
com retry que o `Runner` usa nas transições do job; para isso o `JobContext` passa a levar, em `pub(crate)`, o
`runs` da execução e esse escritor. Cada transição é um `UPDATE .. WHERE id = $1` com a guarda da tabela; um
`UPDATE` que não pega uma linha quer dizer que outra execução é a dona, e esta não chama o transporte:

| Transição | Quem | Guarda | Conexão |
|---|---|---|---|
| → `queued` | o enqueue | nenhuma (`INSERT`) | a de quem envia |
| `queued` → `sending`, com o `run` próprio, o transporte e `attempts + 1` | a execução, no ponto sem volta | `state = 'queued'` | controle |
| `sending` → `sending` de outra execução (o `resend` de um `sending` achado) | a execução nova | `state = 'sending' AND run = <run lido>` | controle |
| → `sent`, com o `provider_id`, o `sent_to` e o `sent_at` | a execução que recebeu o aceite | `state IN ('queued','sending')`, sem olhar o `run`: o aceite sempre vence | controle |
| `sending` → `queued` (com `uncertain_on`, ou "não pegou" depois do ponto) | a execução | `state = 'sending' AND run = <run próprio>` | controle |
| `sending` → `uncertain` (o `skip`) | a execução | `state = 'sending' AND run = <run próprio>` | controle |
| `queued` → `skipped`, ou o `last_error` de uma falha antes do ponto | a execução | `state = 'queued'` | controle |
| `queued`/`sending` → `failed` ou `uncertain` | o gancho (seção 9) | `state IN ('queued','sending')` | a transação do gancho, que faz o commit junto com o `failed` |
| `queued`/`sending` → `cancelled`, `uncertain` ou `failed` | a reconciliação | `state IN ('queued','sending')` e o job sem gancho pendente | a da manutenção |
| `failed`/`uncertain`/`cancelled` → `queued` | o `jobs:retry` de um e-mail (seção 14) | o estado lido | a do comando |

- Um worker que congelou, voltou e recebeu o 250 grava `sent` mesmo que outra execução tenha tomado a linha; a
  outra, ao gravar o desfecho dela, não acha o `sending` próprio e lê o `sent`.
- A gravação do `sent` repete com espera até conseguir, e o worker nunca devolve um erro que tenta de novo depois
  de um aceite. Se o banco não volta, o job conclui assim mesmo, com um `error` que tem o `MailId` e o
  `provider_id`: é a conclusão que impede o reenvio. Se nem a conclusão grava, a tentativa seguinte acha `sending`
  e segue a política, que é a janela que sobra.
- No SQLite o gancho não é atômico com o `failed`, porque o `ScopedDb` faz o commit de cada statement; o gancho
  grava o livro antes de chamar o `failed`, e uma repetição acha o estado final e só chama o `failed` de novo.

**Ambíguo, ou `sending` no começo de uma tentativa.** Os dois querem dizer que a mensagem pode ter saído. O
Mailable decide:

- `on_uncertain = "resend"` (o padrão): a linha volta a `queued` com `uncertain_on` = o transporte, e a tentativa
  falha e gasta uma tentativa. A seguinte começa por esse transporte, e daí valem as regras de sempre: se ele
  certamente não pegar a cópia nova (não conectou, o circuito dele está aberto), o envio segue pelo próximo do
  `send_by`, e a duplicata possível passa a ser por dois provedores. É o que o `resend` aceita; quem não aceita usa
  o `skip`. O destinatário pode receber duas cópias: pelo SMTP, com o mesmo Message-ID, que alguns provedores juntam; pelo SES, com ids
  diferentes, porque o SES troca o Message-ID. Um `warn` registra a duplicata possível;
- `on_uncertain = "skip"`: grava `uncertain` e o job termina como morto, sem mandar; o gancho chama o `failed`
  com `maybe_delivered()` (seção 9). Para o que não pode sair duas vezes: um código de uso único que a segunda
  cópia invalidaria, uma cobrança.

**`sent` no começo de uma tentativa** quer dizer que o envio saiu e o job não concluiu: o job conclui sem
mandar.

**A reconciliação.** Algumas saídas de um job não passam pelo `run` nem pelo gancho: o `rwfw jobs cancel`, a
morte sem gancho do R19 (args que não decodificam, um escopo que não se restaura, um nome que ficou desconhecido).
A manutenção do worker acha, em lotes, as linhas `queued` ou `sending` cujo job está `cancelled`, morto ou sumiu,
e grava `cancelled` (o job cancelado), `uncertain` (a linha estava `sending`, ou `queued` com `uncertain_on`) ou
`failed`, com o motivo `abandoned`. Um job `completed` com a linha em `sending` é o aceite cuja gravação do
`sent` falhou (o job conclui assim mesmo, seção 8): a reconciliação grava `sent`, com uma nota no `last_error`. Ela pula o job morto com o gancho pendente (a condição `HOOK_PENDING` do R19):
o gancho, que entra na fila `mail` atrás dos outros e-mails, é quem decide, e a reconciliação não lhe tira o
"pode ter chegado".

**O prazo.** A mesma manutenção (`jobs::maintenance::maintain`) apaga, em lotes, as linhas em estado final cujo
`updated_at` tem mais de `mail.keep_days` (30) dias. O prazo conta da última mudança, não da criação: um e-mail
agendado para daqui a 45 dias não some logo depois de sair. Os endereços são dado pessoal: o livro não é
histórico permanente. Quem precisa de mais tempo aumenta o `keep_days`; quem precisa de prova de entrega guarda a
sua. Os backups do banco guardam o livro além do prazo, e o guia diz isso.

**Duas gravações a mais por chamada que passa do ponto sem volta** (o `sending` e o desfecho), além da do
enqueue. A tabela não entra no RLS: o worker lê entre tenants, como a `rwfw_jobs`. O papel de runtime recebe os
grants pela regra do R17.

### 9. O gancho `failed`

```rust
async fn failed(self, ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
    if !failure.maybe_delivered() {
        codes::give_back_quota(ctx.db(), &self.to).await?;
    }
    Ok(())
}
```

- Roda quando o envio morre, pelo `on_dead` do `MailJob<M>`, no `rwfw.dead_hook` do R19: o job morto enfileira o
  gancho, que acha o tipo pelo nome. Assim roda também quando o job morreu por prazo, com o processo parado no
  meio.
- **O gancho lê o livro primeiro**, pelo `id` dos argumentos, e grava o estado final na transação do gancho
  (`ctx.db()`), que faz o commit junto com o que o `failed` gravar:
  - `sent`: o envio saiu e o job morreu depois. Não grava nada e não chama o `failed`;
  - `sending`, ou `uncertain_on` preenchido, ou `uncertain` (o `skip`): grava `uncertain`, e o `failed` recebe
    `maybe_delivered() == true`;
  - o resto: grava `failed`.

  O R19 decodifica os argumentos inteiros antes de chamar o `on_dead`. Se os dados deixaram de decodificar entre
  a morte e o gancho (um deploy no meio), o gancho morre sem ler o livro, e a reconciliação o grava depois.
- `MailFailure` tem:
  - `reason()`: `Attempts` (as tentativas acabaram), `Rejected` (todos os destinatários recusados, ou a mensagem
    recusada por todos os transportes), `TooLarge`, `Fatal` (o `MailError::fatal` do `context`), `Expired` (o
    `expire`), `Uncertain` (o `skip`) ou `Lost` (o job se perdeu vezes demais). Os motivos `rejected`,
    `too_large` e `fatal` o próprio `run` grava no livro antes de devolver o erro fatal; o resto vem do
    `DeadReason` do R19;
  - `maybe_delivered()`;
  - `error()`, o motivo já limpo (seção 10);
  - `attempt()`.
- **A compensação tolera o `maybe_delivered()`**: o guia diz para marcar, não desfazer, quando o e-mail pode ter
  chegado. Um convite que o convidado recebeu não pode ser cancelado por baixo dele.
- Um `failed` que falha tenta de novo, pelas regras do `on_dead`; um que morre só gera log. O gancho é "pelo menos
  uma vez": o `failed` tem de ser idempotente, ou escrever só pelo `ctx.db()`.
- **Um e-mail mandado de dentro de um `failed`** leva uma marca nos argumentos, e o `failed` dele não roda se ele
  morrer (só um `error` no log): um aviso ao admin cujo endereço é recusado não entra em laço. O gancho põe um
  task-local enquanto chama o `failed`, e o `send_in` o lê para pôr a marca.
- Com `sensitive`, os dados ficam na linha do job até o gancho rodar, e saem depois.
- Não roda com `skipped`, nem quando um nome desconhecido ou dados ilegíveis mataram o job: não há valor para
  chamar o `failed`. A reconciliação grava o livro nesses casos.

### 10. Os dados pessoais

- **Os dados do Mailable** são `sensitive` por padrão: nunca aparecem no log nem no `rwfw jobs`, e saem da linha
  do job quando o envio conclui, é cancelado ou morre (depois do `failed`).
- **Todo erro que o job do e-mail devolve é limpo** antes de ir para o `last_error` da `rwfw_jobs` e para o
  `warn` do retry, que o `sensitive` não cobre: o do transporte (`550 5.1.1 <ana@example.com>: user unknown`), o
  do `context`, o da renderização, o da decodificação dos dados (o serde põe o valor na mensagem) e o texto de um
  panic. A limpeza troca por `<address>` cada endereço do envelope, a parte local e o nome de exibição de cada um,
  sem distinguir maiúsculas, além de tudo o que parece um endereço. O erro do MiniJinja é formatado com o
  `Display`, nunca com o `Debug`, que imprime os valores das variáveis. O texto inteiro do provedor vai só para o
  `last_error` do livro, que some com a linha.
- **O log** de cada envio leva o Mailable, o `MailId`, o transporte, a tentativa e o `provider_id` limpo; nunca
  os endereços nem o assunto, que pode ter um nome ou um código.
- **O livro** guarda os endereços em claro, para o suporte achar o envio, e apaga depois do prazo. O assunto de
  um Mailable `sensitive` vai como `<sensitive>`, porque um código de uso único costuma ir no assunto, para
  aparecer na notificação do celular; `#[mailable(ledger_subject = true)]` o grava.
- **O transporte `log`** só imprime endereços, assunto e texto no desenvolvimento posto (seção 5).
- **O lettre com `tracing`.** O rwfw não liga a feature `tracing` do lettre, mas a unificação de features do
  Cargo a liga se o app tiver o próprio lettre com ela, como no meio de uma migração. Aí o lettre loga cada
  comando em `debug`, inclusive o `AUTH PLAIN` com a senha em base64. O `logging::init` põe `lettre=error` no
  filtro, salvo quando o `log.level` do app já fala do `lettre`.
- **A config:** a senha do SMTP e as credenciais da AWS vêm só de variáveis de ambiente, por nome; nenhuma chave
  da config guarda o segredo, então o `Debug` da `AppConfig` não o mostra.

### 11. Homologação: `redirect_to`, `allow_domains` e `deliver`

```yaml
mail:
  redirect_to: "qa@example.com"
  allow_domains: [example.com, "*.example.org"]
```

- **`redirect_to`** troca todos os destinatários (To, Cc e Bcc) por esse endereço, no envelope e no cabeçalho:
  o `To` vira o `redirect_to`, o `Cc` e o `Reply-To` saem. O "responder a todos" da QA não chega ao cliente. Com
  `mail.redirect_header: true`, os originais de To e Cc (nunca o Bcc) vão no cabeçalho `X-Rwfw-Original-To`; sem
  ele, só o livro os guarda. Como o interceptor do Rails e o `alwaysTo` do Laravel.
- **`allow_domains`** tira os destinatários de fora desses domínios. A comparação é do domínio inteiro, em
  minúsculas, depois do Punycode: `example.com` não casa `evilexample.com` nem `mail.example.com`, e
  `*.example.org` casa os subdomínios. Se não sobrar nenhum destinatário, o envio vira `skipped` no livro, com um
  `info`, e o job conclui.
- Com os dois, o `redirect_to` vale e o `allow_domains` é ignorado, com um `warn` no boot.
- Os dois valem no worker, na hora do envio: uma mudança na config vale para o que está na fila. O livro guarda os
  destinatários originais em `recipients` e os de fato usados em `sent_to`.
- **A rede de proteção.** Fora de `production` e dos testes, um transporte que entrega de verdade (`smtp` fora do
  loopback, `ses`, `app`) no `send_by` pede `redirect_to`, `allow_domains` ou `mail.deliver: true`; sem nenhum, o
  boot para. Uma homologação com cópia do banco de produção e a credencial real do relay manda os lembretes para
  os clientes de verdade: é o incidente clássico, e o `deliver: true` faz quem quer isso escrever que quer.

### 12. Desenvolvimento: Mailpit, `/__rwfw/mail` e `rwfw mail send-test`

**O ambiente posto.** O ambiente é `development` também por falta de config, e um servidor de produção sem
`RWFW_ENV` cairia nele. O que expõe dados ou imprime e-mails só vale no **desenvolvimento posto**: a chave `env:`
da config ou o `RWFW_ENV` (também vindo de um `.env` lido pelo dotenvy) dizem `development`. O `rwfw dev` põe o
`RWFW_ENV`.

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
  from: "My App <noreply@example.com>"
  transports:
    mailpit: { driver: smtp, host: localhost, port: 1025, tls: none }
```

Quem muda a porta do Mailpit (dois apps na mesma máquina) muda também o `RWFW__MAIL__TRANSPORTS__MAILPIT__PORT`;
o README gerado diz que os dois andam juntos. Um app SQLite não tem compose: o `development.yaml` dele fica sem
`mail:`, e o transporte é o `log`. O `compose.yaml` de produção não tem Mailpit (o MailHog no deploy foi um bug do
lettrebox).

**`/__rwfw/mail`.** Uma página do framework, no prefixo reservado do rwfw (um módulo chamado `dev` colidiria com
`/dev`):

- lista cada Mailable registrado: nome, tipo, templates achados, idiomas, `sensitive`;
- `/__rwfw/mail/{nome}` monta o valor do `preview()`, roda o `context` numa transação que sempre volta atrás
  (nos dois bancos: o `db()` do preview é aberto já dentro de um `BEGIN`, porque o `ScopedDb` do SQLite faria o
  commit de cada statement), e
  mostra o texto, os cabeçalhos, o tamanho e o HTML num `<iframe sandbox>` que carrega
  `/__rwfw/mail/{nome}/html`. Um `context` que falha (o pedido do preview não existe no banco) mostra o erro: o
  `preview()` pode trazer nos dados o que o `context` precisa;
- `?locale=pt-BR` renderiza num idioma;
- um botão "Send to the dev transport" faz um POST com o token de CSRF (do `CsrfToken` do pedido: o
  `/__rwfw/` não passa pelas props do `View`), que enfileira o preview pelo
  `state.mail`; o Mailpit mostra o resultado. O botão só aparece quando o primeiro transporte do `send_by` não
  entrega de verdade (`log`, `memory`, ou `smtp` em loopback, o Mailpit);
- **só responde no desenvolvimento posto (ou sob o harness dos testes, que nenhuma rede alcança) e a um cliente
  de loopback** (pelo `ClientIp` do R21, que conhece os
  proxies confiáveis). Um pedido com `Forwarded` ou `X-Forwarded-For` que o `ClientIp` não resolveu (um proxy na
  mesma máquina, sem `server.trusted_proxies`) também é recusado. Fora disso, 404. Um staging posto como `development` para ter as páginas de erro de dev
  não expõe o preview de dados reais a quem chega pela rede;
- os templates da página são do rwfw (`rwfw/dev/mail.html.j2`, na camada nova), sem depender dos layouts do app.

**`rwfw mail send-test --to ana@example.com [--transport relay]`** manda uma mensagem fixa de teste direto pelo
transporte, sem fila, sem livro, sem orçamento e sem o `redirect_to` e o `allow_domains` (o destinatário é o
do `--to`), e diz a classe do resultado: confere host, porta, TLS e
credencial antes do primeiro envio de verdade. Vale para `smtp`, `ses` e `log`; um transporte `app` (que só
existe no `RwfwApp`) e o `memory` (que sumiria com o processo do comando) são recusados com uma mensagem.

### 13. Configuração

```yaml
app:
  url: https://app.example.com      # obrigatório com um Mailable, fora do dev e dos testes
mail:
  from: "Example <noreply@example.com>"
  reply_to: "support@example.com"   # opcional
  transports: { .. }                # seção 5
  send_by: [relay, ses]             # a ordem; padrão: o único transporte
  keep_days: 30
  max_attachments_mb: 10
  redirect_to: ~
  redirect_header: false
  allow_domains: []
  deliver: false                    # seção 11
jobs:
  queues: { mail: 2 }               # as vagas da fila mail em cada worker
limits:
  budgets:
    rwfw.mail.relay: { concurrency: 8 }
```

- Tudo tem padrão, e a seção é opcional, salvo o transporte fora do dev posto e dos testes (seção 5).
- `deny_unknown_fields`: uma chave errada para o boot, com o caminho.
- Pelo ambiente: `RWFW__MAIL__TRANSPORTS__RELAY__HOST=..`, `RWFW__MAIL__SEND_BY=relay,ses`,
  `RWFW__MAIL__ALLOW_DOMAINS=a.com,b.com` (as listas pelo mesmo leitor das outras listas da config).
- O boot confere: `send_by` só com transportes que existem; `driver` conhecido; `tls: none` com senha fora do
  loopback; a variável da senha nos papéis do worker; `ses` com a feature e o `endpoint` em `https`; `from`
  válido; `app.url` presente; a rede de proteção da seção 11.

### 14. Comandos

| Comando | Faz |
|---|---|
| `rwfw mail list [--state S] [--to E] [--mailable N] [--tenant T] [--since 1h]` | as linhas do livro, as mais novas primeiro |
| `rwfw mail show <id>` | uma linha, com o `last_error` e o job |
| `rwfw mail retry <id> [--force]` | um envio `failed` ou `uncertain` volta à fila |
| `rwfw mail send-test --to E [--transport T]` | seção 12 |

O `retry` acha o job da linha e chama o `jobs:retry` dele. O `jobs:retry` de um job `mail:`, por este comando ou
direto pelo `rwfw jobs retry`, devolve depois a linha do livro a `queued` (limpando o `uncertain_on`), só se o job
voltou: sem isso, o passo 1 do worker acharia `failed` e concluiria sem mandar. Ele só funciona quando os dados
ainda estão na linha do job, ou seja, num Mailable com `sensitive = false` e depois de o gancho concluir; com os
dados fora, o R19 recusa e o comando diz por quê. Num Mailable com `failed`, pede `--force`: a
compensação já rodou e não volta, e o retry manda o e-mail de algo que o app desfez. Um envio na fila se cancela
pelo `rwfw jobs cancel <job_id>` (o `show` mostra o job), e a reconciliação leva o livro a `cancelled`.

Os comandos seguem o caminho dos `rwfw cache ..`: o CLI repassa ao binário do app (`__rwfw mail:list`), que lê a
config e a tabela e, no `send-test`, monta só o transporte.

### 15. `/health` e logs

O `/health` ganha `"mail": {"transports": ["relay", "ses"], "overdue": 0}`: `overdue` conta os e-mails cujo job
venceu há mais de 15 min e ainda não saiu (pelo índice dos abertos). O estado de cada transporte (pausa,
circuito aberto) já aparece na seção `budgets`, pelos `rwfw.mail.*`. A manutenção do worker solta um `warn`
quando o `overdue` passa de zero, com o número e o transporte em pausa, se houver: uma espera longa sem gastar
tentativa (a senha do relay trocada, o circuito aberto) não fica muda.

Os logs: `info` a cada envio aceito; `warn` a cada falha, com a classe e o erro limpo; `warn` no ambíguo e no
`sending` sem desfecho; `error` quando um envio morre, quando o remetente é recusado e quando o `sent` não grava.
O alvo é `rwfw::mail`, e os campos são `mail` (o nome do Mailable), `mail_id`, `transport`, `attempt`, `class`
e `provider_id`.

### 16. O esquema

Uma migration nova do core, `202612140002_create_rwfw_mails`, nos dois bancos:

```sql
-- R22: o livro de envios de e-mail. docs/specs/r22-email.md, seção 8.
CREATE TABLE public.rwfw_mails (
    id            uuid PRIMARY KEY,
    mailable      text NOT NULL,
    tenant_id     text NOT NULL DEFAULT '',
    job_id        bigint,
    message_id    text NOT NULL,
    sender        text NOT NULL,
    recipients    jsonb NOT NULL,
    sent_to       jsonb,
    subject       text NOT NULL,
    state         text NOT NULL CHECK (state IN
                      ('queued','sending','sent','failed','uncertain','skipped','cancelled')),
    reason        text,
    run           integer,
    transport     text,
    uncertain_on  text,
    provider_id   text,
    attempts      integer NOT NULL DEFAULT 0,
    last_error    text,
    created_at    timestamptz NOT NULL,
    sent_at       timestamptz,
    updated_at    timestamptz NOT NULL
);
CREATE INDEX rwfw_mails_updated_at ON public.rwfw_mails (updated_at);
CREATE INDEX rwfw_mails_tenant_created ON public.rwfw_mails (tenant_id, created_at) WHERE tenant_id <> '';
CREATE INDEX rwfw_mails_open ON public.rwfw_mails (state, job_id) WHERE state IN ('queued', 'sending');
```

- No SQLite, o `uuid` e o JSON como `TEXT`, e o tempo como o texto do `Sql::time`, como a `rwfw_jobs`. Com os
  `.down.sql` e `.down.sqlite.sql`, como as outras migrations do core.
- As horas vêm do relógio do app (`clock::now()`), nunca do `NOW()` do banco, por causa do `travel` dos testes.
- A busca por destinatário do `rwfw mail list --to` varre o JSON dentro do prazo, sem índice: o livro é pequeno
  (30 dias) e a busca é de suporte.
- **A migration tem de rodar antes de a versão servir**, como a da alpha.22: sem a tabela, o boot loga um `error`,
  o `send_in` recusa (seção 3), e o job também.
- Muda junto: `testing/tenant_guard.rs` (a tabela tem `tenant_id`, e entra nas exceções como as do core) e
  `tests/migration.rs` (a lista das migrations do core).

### 17. Os testes do app

Nos testes, cada transporte vira um `memory` por `TestApp` (o `AppState` é de cada teste), e o `app.mail()` olha
para eles e para o livro:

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

**Os transportes do teste.** Sob o harness, cada transporte da config vira um `memory` com o mesmo nome: os nomes,
o `send_by`, os orçamentos `rwfw.mail.<nome>` e o `fail_next` por nome continuam valendo, e nenhum teste manda SMTP
de verdade por causa de um `mail.transports` no `default.yaml` ou de uma variável na CI. A troca vem antes das
checagens do boot que olham o transporte (a variável da senha, a feature `ses`, o `tls: none`), então uma CI sem
`SMTP_PASSWORD` sobe. Sem `mail:`, entra um `memory` só, chamado `memory`, sem orçamento.

| Método | Faz |
|---|---|
| `assert_queued::<T>(pred)` | há um e-mail de `T` na fila (pelo livro, `queued`) cujos dados passam no predicado. Depois do envio, os dados saem da linha do job (`sensitive`), e o predicado entra em pânico explicando isso: confira antes do `run_due()` |
| `assert_not_queued::<T>()` | nenhum e-mail de `T` foi enfileirado (pelo livro, em qualquer estado) |
| `assert_sent::<T>(pred)`, `assert_not_sent::<T>()`, `assert_nothing_sent()` | pelos `memory` |
| `sent()` | as mensagens enviadas, na ordem |
| `last_to(endereço)` | a última para o endereço; entra em pânico sem nenhuma |
| `render::<T>(valor)` | renderiza sem enviar: o `context`, os templates e a mensagem |
| `fail_next(MailFault::NotTaken)` | o próximo envio pelo `memory` falha com a classe dada (`Down`, `NotTaken`, `Throttled(d)`, `Deferred`, `Uncertain`, `RefusedRecipients`, `RefusedMessage`) |
| `transport(nome)` | um transporte só, para o `fail_next` e o `sent()` dele |
| `ledger(id)` | a linha do livro |

`SentMail` tem `mailable()`, `mail_id()`, `message_id()`, `from()`, `to()`, `cc()`, `bcc()`, `subject()`,
`html()`, `text()`, `header(nome)`, `attachments()`, `raw()`, `transport()` e `link_containing(trecho)`, que acha
um link no HTML ou no texto.

- Os templates de verdade são usados: um template que falta para o boot do teste, como em produção.
- O `app.url` dos testes é `http://localhost`.
- O `app.travel(..)` vale para o livro, para o `expire` e para os orçamentos.
- Um teste de failover declara dois transportes na config do teste e usa
  `app.mail().transport("primary").fail_next(..)`; como os `memory` nomeados têm orçamento, o teste vê a pausa e o
  circuito.
- No `another_instance`, cada instância tem a própria caixa, e o e-mail aparece na caixa de quem o mandou: o que
  a instância B enfileirou e o `run_due()` de A mandou aparece no `app.mail()` de A.

### 18. `rwfw new app` e `rwfw new module`

- **`rwfw new app`:** o Mailpit no `compose.dev.yaml` (seção 12), o `mail:` do `development.yaml`, o
  `production.yaml` com um `mail:` comentado (um `smtp` com `password_env`), o README com as portas do Mailpit e a
  variável que anda junto, e o `scripts/smoke-template.sh` sorteando as duas portas, como sorteia as do banco, e
  exportando o `RWFW__MAIL__TRANSPORTS__MAILPIT__PORT`.
- **`rwfw new module`:** um `src/mail.rs` com um Mailable de exemplo em comentário (com o `context!` e o `Value`
  do `rwfw_core::mail`) e a pasta `web/templates/mail/` com um `.gitkeep`. O `Cargo.toml` do módulo passa a ter o
  `serde` com `derive`, que hoje não tem.
- O app gerado não tem Mailable, então não ganha jobs só por ser gerado.

### 19. Dependências

| Crate | Por quê | Features |
|---|---|---|
| `lettre` 0.11.26 | a mensagem MIME e a conexão SMTP async | `default-features = false`, `builder`, `smtp-transport`, `tokio1`, `tokio1-rustls`, `ring`, `webpki-roots` |
| `html2text` 0.17 | o texto a partir do HTML | `css` |
| `css-inline` 0.27 | o CSS nos elementos | `default-features = false` |
| `aws-sigv4` 1.7, `aws-credential-types`, `aws-smithy-runtime-api` | a assinatura do SES | só com a feature `ses` do rwfw-core |
| `idna` | o domínio em Punycode | já está no lock |
| `uuid` | o `MailId` em UUIDv7 | mais `v7` |

- O TLS fica no `ring`, como o resto do rwfw (o reqwest e o sqlx): nenhum `aws-lc`. A feature `ring` do lettre
  está depreciada, e a troca de provedor, quando vier, é do rwfw inteiro.
- O html5ever 0.40 passa a entrar na build normal (hoje só entra pela feature `testing`).
- Uma terceira versão do `selectors` entra pelo `css-inline`, e o `aws-sigv4` traz o `hmac` 0.13 ao lado do 0.12.
- O MSRV segue 1.95.
- O DKIM fica fora: quem assina é o relay ou o SES (Easy DKIM).

### 20. O guia e o resto da documentação

- **`docs/MAIL.md`** (em inglês), o guia: o Mailable, os templates, o envio, os transportes e o failover, os
  orçamentos, o livro, o `failed` e o `maybe_delivered()`, homologação, dev, configuração, comandos e testes. Com
  as regras práticas: o token nasce no `send_in`; um destinatário por e-mail, e auditoria num e-mail separado;
  `display: none` no preheader; o `expire` curto num código; os workers sobem antes do web num deploy que traz um
  Mailable novo, ou o e-mail espera; um app por banco, como o R19 já pede. Link em `crates/rwfw-core/docs/`, o tópico `mail` no `rwfw docs` e no smoke.
- A skill `rwfw-mail` e a regra no `block.md` do `rwfw agents`.
- `docs/JOBS.md`: o job `mail:<nome>` e o prefixo reservado; `docs/TESTING.md`: o `app.mail()`;
  `docs/LIMITS.md`: os orçamentos `rwfw.mail.*`; `docs/DISTRIBUTION.md`: o transporte em produção, o
  `deliver` da homologação, o Mailpit em dev e o `app.url`; `docs/MODULES.md`: o `mail.rs`;
  `docs/ARCHITECTURE.md` e `docs/CLI_CONTRACT.md`.
- `CHANGELOG.md` e `UPGRADING.md` (seção "Release").

## Mensagens

Todas em inglês, como as do resto do rwfw:

- `mailable \`billing.receipt\` has no template: looked for billing/mail/receipt.html.j2 and
  billing/mail/receipt.txt.j2 (set #[mailable(template = "..")] to use another path)`
- `two mailables are named \`billing.receipt\`: mod_billing::mail::Receipt and mod_billing::mail::OldReceipt`
- `job name \`mail:billing.receipt\` is reserved for mailables (mod_billing::jobs::Receipt)`
- `mail has no transport: set mail.transports (a transport with driver: log keeps the mails off the network)`
- `mail transport \`relay\` sends a password without TLS to smtp.example.com: use tls: starttls or tls`
- `mail transport \`relay\` reads its password from SMTP_PASSWORD, which is not set`
- `mail transport \`relay\` delivers for real outside production: set mail.redirect_to, mail.allow_domains, or
  mail.deliver: true`
- `the \`ses\` driver needs the feature \`ses\` of rwfw-core`
- `app.url is required to send mail outside development and tests: links in mail must be absolute`
- `mail.send_by names \`backup\`, which is not in mail.transports`
- `mail to joão@example.com is invalid: the part before @ must be ASCII` (no enqueue)
- `the table rwfw_mails is missing: run migrate`
- `mail is not supported on desktop yet` (o `attach_app` com Mailables)
- `mail 0193b0c4.. may have been sent by relay (no reply after the end of data): sending again
  (on_uncertain = resend)` (warn)
- `mail 0193b0c4.. may have been sent by relay: not sending again (on_uncertain = skip)` (warn)
- `mail 0193b0c4.. via relay: not taken (535 5.7.8): trying ses` (warn)
- `mail 0193b0c4.. was accepted by relay but the ledger could not record it; finishing the job` (error)

## Onde o código mora

- `crates/rwfw-core/src/mail/`:
  - `mod.rs`: `Mail` (o `state.mail`), `Mailable`, `MailOptions`, `Envelope`, `Address`, `Delivery`, `MailId`,
    `MailContext`, `MailError`, `MailFailure`, e os reexports `Value` e `context!`;
  - `job.rs`: o `MailJob<M>`, que implementa o `Job` (o `run` com as tentativas, o failover, o livro e o
    orçamento; o `on_dead` com o gancho);
  - `render.rs`: templates, idioma, URL absoluta, inline do CSS, texto e a mensagem MIME;
  - `classify.rs`: as tabelas da seção 6;
  - `transport/`: `mod.rs` (o trait, `OutgoingMessage`, `TransportError`), `smtp.rs` (a conversa por fases),
    `ses.rs`, `log.rs`, `memory.rs`;
  - `ledger.rs`: o livro, as transições com fence, a reconciliação, o prazo e o SQL;
  - `scrub.rs`: a limpeza dos erros;
  - `config.rs`: a seção `mail:`, lida em dois passos;
  - `admin.rs`: os comandos;
  - `dev.rs`: o `/__rwfw/mail`.
- `crates/rwfw-core/templates/rwfw/`: a camada nova de templates do framework (`mail/layout.html.j2`,
  `mail/layout.txt.j2`, `dev/mail.html.j2`).
- `crates/rwfw-core/src/jobs/`: o prefixo `mail:` e o construtor `JobRegistration::mailable` no registro
  (`registry.rs`); o `runs` e o escritor da conexão de controle no `JobContext` (`context.rs`, `run.rs`); o
  `jobs:retry` que devolve o livro (`admin.rs`); a reconciliação e o prazo do livro chamados do
  `maintenance::maintain`.
- `crates/rwfw-core/src/view/`: a camada do framework (`framework.rs`, o fallback estático do carregador) no
  `template_sources`, o `absolute_url()` e o `route()`/`asset()` absolutos pela variável oculta.
- `crates/rwfw-core/src/app.rs`, no `build_app`: a config `mail:` e o registro dos Mailables antes do
  `Registry::load`; os orçamentos `rwfw.mail.*` declarados antes do `check_all` dos limites; a checagem dos
  templates, a da tabela e o `state.mail` depois da view; o `/__rwfw/mail` montado com as rotas de dev.
- `crates/rwfw-core/src/logging.rs`: o `lettre=error`.
- `crates/rwfw-core/src/testing/mail.rs`: o `app.mail()` e a troca dos transportes por `memory`.
- `crates/rwfw-macros/src/mailable.rs`: o `#[mailable]`; `crates/rwfw-macros/src/job.rs`: a recusa do `mail:`.
- `crates/rwfw-tauri`: a recusa no `attach_app`.
- `crates/rwfw-cli`: `rwfw mail ..`, o Mailpit no `new app`, o `mail.rs` no `new module`.
- O dogfood: o `demo.export_ready` no `mod-demo`, mandado pelo job `demo.export` ao terminar, com os templates em
  `crates/modules/demo/web/templates/mail/` e o teste em `crates/rwfw-app/tests/mail.rs`.

## O que a implementação mudou

- **`Envelope::also_to`** acrescenta destinatários: o `Envelope::to` é o construtor, e um método com o mesmo nome
  não cabe ao lado dele.
- **Os arquivos do `mail/`** ficaram mais divididos que a lista de "Onde o código mora": `send.rs` (o `Mail`, o
  `Delivery` e o enqueue), `run.rs` (a tentativa do worker), `hook.rs` (o gancho), `preview.rs` (o preview da
  página de dev e do `app.mail().render`), `boot.rs` (a config, as checagens e os orçamentos no boot) e
  `maintain.rs` (a reconciliação, o prazo, o aviso de atrasados e o `/health`), além dos listados.
- **A camada de templates do framework** é um fallback estático no carregador, depois do disco e do embed do app,
  e não um campo novo no `Layers`: nenhum `struct` público mudou.
- **A reconciliação** também conclui como `sent` a linha `sending` de um job `completed` (seção 8).
- **O `MailContext` não expõe o `JobContext`**: o que o `context` precisa está nos métodos da seção 1.
- **A página `/__rwfw/mail` abre também sob o harness dos testes**, que força o ambiente `test`: sem isso, o
  teste não teria como abri-la.
- **O `from` do Mailpit gerado** é `noreply@example.com`: a validação do endereço recusa um domínio sem ponto,
  como `localhost`.
- **O `mail:send-test`** não aplica o `redirect_to` nem o `allow_domains`: o `--to` é explícito.
- **No SES, um erro de rede antes de o pedido sair inteiro** é ambíguo, e não "não pegou" como a tabela da
  seção 6 diz: o reqwest não informa se o corpo saiu todo, e distinguir pediria um corpo em stream com uma marca
  de fim (a feature `stream` do reqwest). A conexão que não abre continua "não pegou". Um erro do SES cujo corpo
  não se lê segue o status e o tipo do cabeçalho `x-amzn-ErrorType`.
- **Os campos de log** têm os nomes da seção 15.
- **Casos da lista de testes sem teste de integração:** o prazo do job (o `timeout` mínimo do macro é 30 s, e o
  `memory` do harness não trava), a fence entre duas execuções concorrentes do mesmo job, que o `TestApp` não
  produz, a recusa de um destinatário entre dois (o `memory` não recusa parte; o SMTP a testa contra o servidor
  de teste), o `log` fora do dev posto (sem captura de log no crate) e o Mailable removido, o binário sem
  Mailable e o nome repetido, que pediriam outro binário de teste (a reconciliação do Mailable removido é a
  mesma dos dados ilegíveis, que tem teste).
- **O `security.rate_limit` que sobrou na config:** com `enabled: true`, o boot para, porque o `/auth/*` perderia
  o limite sem aviso; com `enabled: false`, só um `warn`.

## Alternativas descartadas

- **`send_now`**, o envio no processo que diz se saiu: duas semânticas, sem retry e sem orçamento. A escolha 1
  ficou só com a fila e o `failed`.
- **Um nome de job só para todo e-mail** (`rwfw.mail`, o rascunho): um worker velho mataria o e-mail de um
  Mailable novo num deploy em rolagem, e o nome embutido pedia desvios no registro, no worker, no gancho, no
  reaper, nos órfãos e no harness. Um job por Mailable usa o R19 como ele é.
- **O `send` de alto nível do lettre**, com o pool dele: sem prazo depois do connect, sem saber a fase de um
  erro, e com a conexão de um envio cancelado de volta ao pool.
- **Failover em qualquer erro**, como o Laravel e o Symfony: é a maior fonte de duplicata. Um erro ambíguo num
  transporte e o envio pelo outro mandam dois.
- **Um estado "morto" do transporte em memória por 60 s**, como o Symfony: cada instância descobriria sozinha. O
  disjuntor do orçamento, no Postgres, vale para todas, e o prazo por fase dá o failover de cada e-mail.
- **O `sending` antes do orçamento e da conexão** (o rascunho): o `skip` marcaria como incerto o e-mail que não
  saiu porque o orçamento recusou ou o deploy abortou a conexão.
- **Renderizar no enqueue**: o job levaria o HTML (até 64 KB), um retry mandaria um conteúdo velho, e os anexos
  iriam na linha. Renderizar no worker, como o Laravel e o Rails, deixa o job pequeno.
- **O SDK da AWS** para o SES: 178 pacotes, 69 s de build e o `aws-lc-sys`, contra 55 pacotes do `aws-sigv4`.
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

- A redefinição de senha e a confirmação de e-mail do mod-auth: o R22a, logo depois. Ele decide como o mod-auth
  liga os Mailables dele (um Mailable no mod-auth daria jobs e transporte obrigatórios a todo app que o linka) e
  como os templates de um módulo do registro chegam à imagem Docker.
- DKIM (o relay ou o SES assina), bounces e reclamações (o webhook do SES), lista de supressão, rastreio de
  abertura e clique, VERP.
- Templates no banco por tenant (o caso do Vizzita), o catálogo de traduções (o item do i18n).
- Imagem inline por `cid:`.
- Um ambiente MiniJinja estrito só para e-mail.
- A cadeia de credenciais da AWS (perfil, role, IMDS, credencial temporária) e a CA própria de um relay interno.
- O pool de conexões SMTP.
- O dedupe por Mailable (`unique`), que o job por Mailable passa a permitir.
- Trocar os destinatários no `context`.
- E-mail no app desktop (`rwfw-tauri`).

## Release

Sai na 0.1.0-alpha.23, junto com a saída do limitador antigo (`security.rate_limit`, `RateLimiter`,
`rate_limit_middleware`), que a alpha.22 deixou depreciado.

O UPGRADING, na seção 0.1.0-alpha.22 → 0.1.0-alpha.23:

1. **Rode o `migrate` antes de a versão servir**: a `202612140002_create_rwfw_mails` cria o livro.
2. **Um app que passa a ter Mailables passa a ter jobs:** o `main.rs` no `process::run` e um worker que sirva a
   fila `mail` (o papel `worker` ou `all`).
3. **Fora do desenvolvimento, configure um transporte** (`mail.transports`) e o `app.url`, ou o boot não sobe;
   numa homologação que entrega de verdade, o `redirect_to`, o `allow_domains` ou o `mail.deliver: true`.
4. **Troque o envio próprio** (recomendado): o `SmtpTransport` síncrono, o `tokio::spawn` com o lettre e a fila
   própria de e-mail viram Mailables; a compensação na falha vira o `failed`; o fake de SMTP dos testes vira o
   `app.mail()`.
5. **O Mailpit** no `compose.dev.yaml` e o `mail:` do `development.yaml`, copiados de um app novo.
6. **Um módulo com Mailable** precisa do `serde` com `derive` no `Cargo.toml`.
7. **Um job seu com nome `mail:..`** precisa de outro nome: o prefixo passa a ser dos Mailables.

O CHANGELOG lista o Added (o `state.mail`, o `#[mailable]`, os transportes, o livro, o `/__rwfw/mail`, os
comandos, o `app.mail()`, o Mailpit) e o Changed (o prefixo `mail:` reservado, a camada de templates do
framework e o campo novo no `Layers`, o `route()` e o `asset()` absolutos no e-mail, o `jobs:retry` de um e-mail
que devolve o livro, o `lettre=error` no log, as dependências novas).

## Testes

**No core (`crates/rwfw-core/tests/mail.rs`, SQLite e Postgres):**

- o `send_in` grava o job e a linha `queued`; no Postgres, um rollback não deixa nenhum dos dois; no SQLite, com
  `db.begin()`, também; um job sem linha (o commit do meio) recria a linha e manda;
- a validação antes de qualquer SQL: um endereço inválido no Postgres não aborta a transação de quem envia;
- o worker manda pelo `memory`: `sent` no livro, o Message-ID `<id@domínio>` igual em todas as tentativas, o
  `Date`, o `Auto-Submitted`, sem `Bcc` no cabeçalho;
- o `Address`: o JSON de ida e volta com vírgula, aspas, acento e `<>` no nome; o domínio em Punycode; a parte
  local fora do ASCII recusada; o assunto com CR/LF virando espaço;
- as partes: HTML e texto, só HTML (o texto gerado, sem o preheader, com o link em nota), só texto, anexo;
- o `.txt.j2` sem escape HTML;
- o idioma: `pt-BR`, depois `pt`, depois o base, por parte; a tag `pt-br` normalizada; o `Content-Language`;
- as URLs absolutas do `route()`, do `asset()` e do `absolute_url()`, com o `app_url` do contexto vencendo; numa
  página, o `route()` segue relativo;
- o inline do CSS com a media query mantida e o `<link>` fora;
- o job por Mailable: o nome `mail:billing.receipt`, a fila, o `sensitive` e as tentativas do tipo; um worker
  sem o Mailable não pega o e-mail; o `#[job(name = "mail:x")]` recusado;
- as classes, com transportes `memory` nomeados: "não pegou" passa ao segundo; "pediu espera" pausa o orçamento
  do primeiro e o segundo aceita; "adiou" falha a tentativa sem pausar nada; "recusou o destinatário" com um de
  dois segue com o outro e grava o recusado; com o único, morre `rejected`; "recusou a mensagem" no primeiro passa
  ao segundo, e nos dois morre;
- o orçamento: a recusa por concorrência espera pelo mesmo transporte; a pausa e o circuito aberto passam ao
  próximo sem esperar no processo; todos em pausa e o job espera sem gastar tentativa e sem rodar o `context`; o
  `expire` vencido mata com `expired` e roda o `failed`;
- a cota: o `550 5.4.5` do Google no `MAIL FROM` e o `554 5.2.0 .. SubmissionQuotaExceededException` do Office 365
  no ponto final pausam o transporte por 15 min, sem gastar tentativa e sem matar o envio;
- "recusou a mensagem" num transporte e o outro pulado pela pausa: a tentativa falha, o envio não morre;
- o disjuntor: cinco "não pegou" de conexão abrem o circuito; cinco "recusou o destinatário" não abrem;
- o ambíguo com `resend`: a linha volta a `queued` com o `uncertain_on`, e a tentativa seguinte começa por esse
  transporte, mesmo que ele não seja o primeiro do `send_by`; se ele "não pegou" a cópia nova, segue pelo próximo;
  com `skip`: `uncertain`, o job morto e o `failed` com `maybe_delivered()`;
- `sending` no começo de uma tentativa segue a política; `sent` no começo conclui sem mandar;
- a fence: um `sent` de uma execução antiga vence o `sending` de outra, e a outra não grava `queued` por cima;
  o gancho não chama o `failed` com a linha `sent`;
- a falha antes do ponto sem volta (o orçamento recusa, o connect falha) deixa `queued`, e o `skip` não entra;
- o prazo do job: com pouco tempo sobrando, a tentativa não começa outra chamada; com 50 destinatários a primeira
  chamada cabe no `timeout` padrão; o prazo vencido na última tentativa, com a linha `sending`, grava `uncertain`
  e chama o `failed` com `maybe_delivered()`;
- o `MailError::skip` grava `skipped` e não roda o `failed`; o commit do `context` antes do transporte;
- o `failed` que manda um e-mail que morre não chama o `failed` do segundo;
- a reconciliação: o `rwfw jobs cancel` leva a linha a `cancelled`; dados ilegíveis e um Mailable removido levam
  a `failed` com `abandoned`; um job morto com o gancho pendente fica para o gancho, e a linha `queued` com
  `uncertain_on` vira `uncertain`;
- o `jobs:retry` de um job `mail:` com a linha `failed` devolve a linha a `queued` e o e-mail sai; recusado pelo
  R19 (dados fora), o livro não muda;
- o `MailError::fatal` mata na hora com o motivo `fatal` e roda o `failed`;
- o `sensitive`: os dados saem ao concluir, ficam até o `failed` rodar, e o `#[mailable(sensitive = false)]` os
  mantém; o assunto vira `<sensitive>` no livro, salvo o `ledger_subject`;
- a limpeza: o erro do job sem o endereço, a parte local e o nome, vindo do transporte, do `context`, da
  renderização e da decodificação; o `last_error` do livro com o texto inteiro;
- o `log` fora do dev posto sem endereço nem texto;
- o `redirect_to` reescrevendo To e Cc e tirando o Reply-To, o `X-Rwfw-Original-To` só com o
  `redirect_header` e sem o Bcc, o `allow_domains` com `evilexample.com` e `*.example.org`, e o que tira todos
  (`skipped`);
- a rede de proteção: fora de produção, um `smtp` fora do loopback sem `redirect_to`, `allow_domains` nem
  `deliver` para o boot;
- o prazo do livro: `app.travel(31 dias)` e `app.jobs().maintain()` apagam os finais pelo `updated_at` e mantêm
  os abertos;
- o boot: template que falta, nome repetido, `send_by` com transporte que não existe, `tls: none` com senha fora
  do loopback, a variável da senha que falta no papel do worker, `ses` sem a feature e com `endpoint` em `http`,
  sem transporte fora do dev posto (inclusive o dev por falta de config), sem `app.url`, a config do transporte
  com a porta vinda do ambiente como texto;
- um binário sem Mailable continua sem jobs;
- o `/__rwfw/mail`: 404 sem o ambiente posto e de fora do loopback; a lista, o preview com a transação desfeita, e
  o POST com CSRF;
- os comandos `mail:list`, `mail:show`, `mail:retry` (a recusa com os dados fora e o `--force` com `failed`) e o
  `mail:send-test` contra o servidor SMTP de teste, com a recusa do `app` e do `memory`.

**O SMTP, contra um servidor de teste em processo** (um `TcpListener` que fala o protocolo e responde o que o
teste manda, inclusive nada): cada linha da tabela da seção 6, por fase; o servidor que não manda o 220 e o que
trava depois do ponto (o prazo da fase vence, e o teste mede que vence); a conexão que cai no meio do corpo (não
pegou) contra a que cai depois do ponto final (ambíguo), pela marca do iterador; o 354 seguido do `sending` no
livro; a recusa por tamanho no ponto final; o STARTTLS exigido e a recusa quando falta; o EHLO com o `hello_name`;
vários destinatários com um recusado; o `QUIT` no fim.

**O SES, contra um servidor HTTP de teste:** a assinatura SigV4 (o cabeçalho `Authorization` com a região e o
serviço `ses`, com a hora do sistema sob o `travel`), o corpo Raw em base64, o tipo do erro pelo cabeçalho e pelo
corpo, e cada linha da tabela da seção 6, inclusive a cota diária antes da taxa e o 504 ambíguo.

**O Mailpit, no smoke** (`scripts/smoke-template.sh`, com Docker): o app gerado manda um e-mail de teste pelo
`rwfw mail send-test` e a API do Mailpit (`/api/v1/messages`) o mostra.

**O dogfood (`crates/rwfw-app/tests/mail.rs`):** o `demo.export` termina e o `demo.export_ready` sai, com o link
absoluto para o arquivo.

**Os erros do macro**, no trybuild (`tests/ui/bad_mailable.rs`): chave desconhecida, nome inválido, `rwfw.` fora
do framework, `on_uncertain` fora de `resend`/`skip`, duração inválida; e o `#[job]` com `mail:`.

## Pronto quando

- Um módulo declara um Mailable com `#[mailable]`, os templates em `web/templates/mail/`, e o `send_in` na
  transação manda pelo worker, com o livro e o Message-ID estável.
- O SMTP tem prazo em cada fase, e um relay que trava antes do ponto final passa ao próximo transporte no primeiro
  e-mail; o que trava depois dele é ambíguo e segue a política.
- O failover passa ao próximo transporte só nas classes da seção 6, nenhum ambíguo passa adiante na mesma
  tentativa, e o orçamento de cada transporte pausa e abre o circuito entre instâncias só pelo transporte doente.
- O livro não duplica por corrida entre execuções, e o `skip` só marca como incerto o que passou do ponto sem
  volta (no SMTP, o 354 do `DATA`; num transporte do app, a chamada ao `send`).
- O `failed` roda quando o envio morre, também por prazo, e sabe quando o e-mail pode ter chegado.
- Os dados saem do log, da linha e de todo erro do job.
- O `/__rwfw/mail` mostra cada Mailable no dev posto, e o Mailpit recebe no app gerado.
- O `app.mail()` cobre os testes do app sem servidor de SMTP.
- O guia, a skill, o CHANGELOG e o UPGRADING estão escritos, e o gate passa nos dois bancos, no e2e, no vendor, no
  Windows e no smoke.
