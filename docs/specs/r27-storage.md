# R27 — Storage: disco local e S3, URLs assinadas e upload

Status: rascunho de 22/12/2026, antes da revisão adversarial. Não depende de outro item.

Os levantamentos estão em `~/trabalho/rwfw/r27/`: `pesquisa-codigo.md`, `levantamento-apps.md` e
`pesquisa-referencias.md`. As escolhas do Bruno estão em `escolhas.md`.

## Em uma página

O app guarda arquivos em discos com nome, declarados na seção `storage:` da config. Um disco é `local` (uma pasta
do servidor), `s3` (AWS, Cloudflare R2 ou outro compatível) ou `memory` (os testes). O handler usa `state.storage`:

```rust
// Grava no disco padrão, numa chave gerada sob "exports/". O objeto nasce pendente.
let pending = state.storage.put(Put::new("exports", csv).content_type("text/csv")).await?;

// Na transação que grava a linha do app, reclama o objeto. Sem commit, ele continua pendente
// e a manutenção o apaga depois de `storage.pending_hours`.
let file = pending.claim_in(&db).await?;
Export::insert(&db, export_id, file.key(), file.size()).await?;

// Link de download: URL assinada, com validade, como anexo com o nome escolhido.
let url = state.storage.url(file.key(), Serve::attachment("vendas.csv")).await?;

// Apagar junto com a linha: o job sai na mesma transação e apaga o objeto depois do commit.
state.storage.delete_in(&db, &export.key).await?;
```

O objeto chega ao storage por três caminhos:

1. **O servidor grava** o que ele mesmo produz (uma exportação, um PDF), com `put`.
2. **Formulário pelo servidor.** O extrator `storage::Form` lê o `multipart/form-data` em stream e grava cada
   arquivo direto no disco, sem pôr o arquivo inteiro na memória. No S3, o arquivo grande vai em partes (o multipart
   upload do S3) por baixo.
3. **Upload direto do navegador.** O componente `<x-upload>` pede ao app um bilhete, manda o arquivo com um `PUT`
   assinado direto ao bucket (ou à rota do disco local), com barra de progresso, e põe o token do bilhete num campo
   oculto. O formulário segue urlencoded, e o handler confirma com `storage.confirm_in(&db, &token)`, que confere
   tamanho e tipo e reclama o objeto.

O objeto nasce **pendente**. O framework anota cada objeto novo na tabela `rwfw_storage_pending` antes de gravá-lo,
e o app o reclama na transação em que guarda a chave. O que não for reclamado (a transação desfeita, o upload
abandonado, o processo que caiu no meio) é apagado pela manutenção do worker. Nome original, tipo e chave ficam nas
tabelas do app.

Para servir, o app gera uma URL assinada com validade (`storage.url`), que no S3 é a URL pré-assinada do provedor e
no disco local é uma rota do framework, `/__rwfw/storage/..`, assinada com a chave do app. Ou o app responde com os
bytes (`storage.respond`), depois de checar o acesso a cada pedido. Por padrão o arquivo sai como `attachment`. Só
imagens e PDF podem sair inline, e só se os bytes confirmarem o tipo.

Nos testes, todo disco vira `memory`, e `app.storage()` mostra e confere o que foi gravado.

## Escolhas do Bruno (22/12/2026)

1. **Upload:** formulário multipart pelo servidor, gravado em stream (o multipart do S3 por baixo para arquivo
   grande), e upload direto do navegador com um `PUT` assinado, conferido no fim, com um componente de progresso.
   Partes assinadas para o navegador ficam para depois.
2. **Órfãos:** pendentes no banco. Uma tabela pequena anota cada objeto novo até o app reclamá-lo na transação em
   que grava a chave. O não reclamado é apagado pela manutenção depois de um prazo. Apagar também vai na transação,
   por job.
3. **Cliente S3:** próprio, sobre o `aws-sigv4` que o SES já usa, com o `reqwest` 0.12 do rwfw e o `quick-xml`.
   Nenhuma crate de S3.
4. **CSRF:** o middleware lê o começo do corpo multipart até o primeiro campo, que deve ser o `_csrf`, confere e
   devolve o corpo intacto ao handler.

Decidido por mim, com aviso ao Bruno:
- o prefixo por tenant segue o `cache.for_tenant`;
- as credenciais vêm de variáveis nomeadas, como no SES;
- o arquivo servido sai como `attachment` por padrão, com `nosniff` e `CSP: sandbox`;
- o disco local também tem URL assinada;
- o desenvolvimento usa o disco local, sem contêiner S3 no compose gerado, porque o repositório do MinIO foi
  arquivado em 25/04/2026;
- imagens e antivírus ficam fora.

## O que acontece hoje

### No rwfw

- **Nada de storage.** Não há abstração de disco, URL assinada, `Range` nem `ServeDir`. Os assets saem de um
  handler próprio que lê o arquivo inteiro (`assets/mod.rs:260-291`).
- **Corpo da requisição.** A feature `multipart` do axum está desligada, e o `multer` não está no `Cargo.lock`.
  Nenhuma camada lê o corpo multipart. O `#[input]` lê só urlencoded e JSON, até 2 MiB, e responde 415 ao resto
  (`input.rs:275-300`). Não há limite de corpo por rota nem timeout de leitura.
- **CSRF.** Um formulário multipart com o header `X-CSRF-Token` (o Turbo manda) passa. Sem o header, o middleware
  só procura o `_csrf` em corpo urlencoded, e o multipart leva 403 (`csrf.rs:107-130`). Um `PUT` fora de `/api/` e
  sem JSON também exige o token (`csrf.rs:162-172`).
- **Assinatura.** HMAC-SHA256 com subchave por serviço já existe nos streams (`streams/token.rs:30-35`) e nos
  limites (`limits/mod.rs:354-359`), sempre a partir do `secret_key`. Não há rotação de chave.
- **AWS.** O driver SES assina com o `aws-sigv4`, atrás da feature `ses`, desligada por padrão
  (`mail/transport/ses.rs:181-212`). A mesma crate assina por query string e com payload não assinado. As
  credenciais vêm de variáveis com nome configurável, lidas uma vez. O endpoint aceita `https`, ou `http` só no
  loopback (`mail/boot.rs:120-139`).
- **`reqwest`** 0.12 com `json` e `rustls-tls`, sem `stream`.
- **CSP** do app gerado: `default-src 'self'` sem `connect-src` (`config.rs:44-48`). Um `fetch` ou XHR para o bucket
  é barrado. O importmap já edita a CSP no boot (`app.rs:815-824`).
- **Molde de drivers.** O e-mail tem transportes nomeados com `driver:`, lidos em duas passadas com
  `deny_unknown_fields`, e o harness troca todos por `memory` (`mail/boot.rs:52-58`).
- **Tenancy.** O `cache.for_tenant(&scope)` dá pânico com escopo sem tenant (`cache/mod.rs:312-321`). As tabelas do
  core guardam o `tenant_id` como texto, sem RLS, e o guarda de tenant as lista em `QUEUE_TABLES`.
- **Limpeza.** O laço de manutenção do worker apaga o que venceu, em lotes de 500 com teto de 10 s
  (`notifications/maintain.rs:12-52`).

### Nos apps (levantamento de 22/12)

| App | O que guarda | Onde | Como chega | Como sai |
|---|---|---|---|---|
| clia portal | Anexos de card (previstos) | MinIO no compose, sem cliente | Só registra uma `object_key` que o cliente manda, sem conferir | Nada |
| neodrive server | Só o índice; nenhum byte | Postgres | — | — |
| lettrebox | Só as URLs de XML e PDF da NFS-e | Postgres (texto) | — | Link no e-mail |
| coffrebox | Pacotes da extensão (zip, xpi) | Disco do servidor | Na imagem | Lidos inteiros na memória, com `attachment` |
| vizzita api-broker | Nada; assina o GET do instalador | S3 | — | GET pré-assinado de 300 s, SigV4 à mão |
| vizzita (NestJS, fora do rwfw) | Fotos, anexos, documentos, relatórios, gravações | MinIO e S3 compatível | PUT assinado (fotos), multipart pelo servidor (anexos), base64 | GET assinado de 3600 s ou proxy |

O que aparece em mais de um app:
- servir arquivo com os cabeçalhos certos, em stream;
- chave montada no servidor, com o tenant na frente;
- conferir o objeto antes de gravar o registro (o vizzita faz `HEAD`; o clia não confere);
- um fake de storage nos testes.

Nenhum app usa POST com política, multipart do S3 feito pelo cliente, tus, R2 ou uma crate de S3 em Rust.

## Quem usa

- **clia portal:** os anexos de card passam a usar o fluxo bilhete, envio e confirmação. A chave é montada no
  servidor por organização, e o objeto é conferido. Hoje o portal aceita qualquer `object_key` do cliente
  (`repository.rs:2346-2375`). O anexo de card apagado vira um `delete_in` na mesma transação.
- **vizzita api-broker:** a assinatura à mão do instalador do Connect (`connect_raspberry.rs:378-432`) vira
  `storage.url(..)` num disco `s3` de leitura.
- **coffrebox:** os pacotes da extensão saem por `storage.respond` de um disco local, em stream, com
  `Content-Disposition`.
- **clia studio** (sem código ainda): protótipos enviados por agentes pelo servidor e lidos por convidados com URL
  assinada.

## O que muda

### 1. Discos e configuração

```yaml
storage:
  default: files              # o disco de `state.storage`; com um disco só, ele
  disks:
    files:
      driver: local
      root: storage/files     # relativo ao diretório de trabalho do app, ou absoluto
    media:
      driver: s3
      bucket: app-media
      region: us-east-1       # no R2, `auto`
      endpoint: https://<conta>.r2.cloudflarestorage.com   # opcional; padrão https://s3.{region}.amazonaws.com
      public_endpoint: https://media.example.com           # opcional: o host das URLs que o navegador usa
      path_style: true        # padrão: true com `endpoint`, false sem
      access_key_id_env: AWS_ACCESS_KEY_ID
      secret_access_key_env: AWS_SECRET_ACCESS_KEY
      direct_upload: true     # padrão false: libera o upload direto do navegador (CSP e CORS)
      public_url: https://cdn.example.com                  # opcional: base das URLs sem assinatura
      timeout_secs: 30
      part_mb: 16
  pending_hours: 24           # depois disso o objeto não reclamado é apagado
  ticket_minutes: 60          # validade do bilhete de upload direto
  url_minutes: 60             # janela da URL assinada (seção 7)
  max_file_mb: 10             # teto padrão de um arquivo
  form_max_mb: 50             # teto do corpo de um formulário multipart
```

- Cada disco é lido em duas passadas, como os transportes do e-mail: primeiro o `driver`, depois as chaves na
  struct do driver, com `deny_unknown_fields`. Erros saem como
  `config \`storage\` is invalid: \`disks.media.region\`: ..`, e as chaves vêm do ambiente por
  `RWFW__STORAGE__..`.
- O nome do disco é `[a-z0-9_-]`, de 1 a 40 bytes.
- O `driver: s3` exige a feature `s3` do `rwfw-core`. Sem ela, o boot para com a mensagem que manda ligá-la.
- O `driver: memory` sobe em desenvolvimento e nos testes. Em produção o boot recusa.
- **Sem a seção:** nos testes, um disco `memory` implícito chamado `files`; em desenvolvimento declarado, um `local`
  implícito em `storage/`; fora disso, `state.storage` existe, mas cada chamada devolve
  `StorageError::NotConfigured`. O boot não sabe se o app usa storage, então não pode parar antes.
- **Sob o harness,** todo disco vira `memory` com o mesmo nome antes das checagens, como no e-mail. Um CI sem as
  credenciais sobe.
- **Checagens do boot:**
  - `default` nomeia um disco que existe;
  - o `root` do `local` existe ou é criado, e um arquivo de teste é criado e apagado nele;
  - no `s3`, o `bucket` é um nome válido, a `region` não é vazia, e o `endpoint` e o `public_endpoint` são `https`,
    ou `http` só no loopback, como no SES;
  - as variáveis de credencial existem, em todos os papéis (web e worker usam o storage);
  - o `part_mb` fica entre 5 e 512;
  - o `public_url` é `https`.
- O boot não fala com o provedor. O `/health` também não (seção 16).

### 2. A chave

- **Formato:** segmentos separados por `/`, cada um com `[A-Za-z0-9._-]`, sem segmento vazio, sem `.` e `..`, sem
  começar por `/`, e com até 512 bytes no total. A API confere antes de qualquer I/O e recusa com
  `StorageError::InvalidKey`.
- **Chave gerada.** `Put::new("exports", body)` grava em `exports/<uuid v7 em hex>`, com a extensão do tipo
  (`.csv`, `.png`) quando o tipo é conhecido. O nome que o cliente mandou nunca entra na chave. Ele é só um
  metadado que o app guarda e usa no `Content-Disposition`.
- **Chave explícita.** `Put::at("reports/2026/12.pdf", body)` grava naquela chave e sobrescreve o que houver. É
  para o app que monta chaves estáveis.
- **Tenant.** `state.storage.for_tenant(&scope)` devolve um `Storage` em que:
  - as chaves geradas ficam sob `tenants/<tenant>/`;
  - toda chave lida, servida, confirmada ou apagada por ele precisa estar sob esse prefixo, senão
    `StorageError::OtherTenant`. Uma chave forjada de outro tenant não passa.
  - Como no cache, dá pânico com escopo sem tenant.
  - O segmento do tenant é o próprio id quando ele casa com `[A-Za-z0-9_-]{1,64}` (UUIDs e slugs). Senão é `~`
    seguido do hex do id. O `~` não aparece em id aceito como está, então a codificação não colide.
- O isolamento no bucket é por convenção de prefixo. A RLS do Postgres não alcança o S3.

### 3. Gravar no servidor: `put` e o `Pending`

```rust
pub struct Put { .. }
impl Put {
    pub fn new(folder: &str, body: impl Into<Body>) -> Self;   // chave gerada sob `folder`
    pub fn at(key: &str, body: impl Into<Body>) -> Self;       // chave explícita
    pub fn content_type(self, mime: &str) -> Self;             // padrão: pela extensão, ou octet-stream
    pub fn filename(self, name: &str) -> Self;                 // metadado, limpo
    pub fn max_bytes(self, n: u64) -> Self;                    // padrão: storage.max_file_mb
}

impl Storage {
    pub async fn put(&self, put: Put) -> Result<Pending, StorageError>;
}
```

- O `Body` aceita `Bytes`, `Vec<u8>`, `&'static [u8]`, um `Stream` de `Bytes` e um caminho de arquivo
  (`Body::file(path)`).
- **A ordem:** (1) confere a chave, o tipo e o tamanho declarado; (2) grava a linha pendente pela pool, fora da
  transação do chamador; (3) grava o objeto. Se o processo cai entre (2) e (3), a linha aponta para um objeto que
  não existe, e a manutenção a apaga sem erro.
- **Em stream.** O `put` conta os bytes e calcula o SHA-256 enquanto grava. Passou de `max_bytes`: aborta, apaga o
  que gravou e a linha, e devolve `StorageError::TooLarge`.
- **No S3** o corpo é lido em pedaços de `part_mb`:
  - se o stream acaba antes de encher o primeiro, sai um `PutObject` só;
  - senão, `CreateMultipartUpload`, um `UploadPart` por pedaço e `CompleteMultipartUpload`. O `UploadId` vai para a
    linha pendente logo depois do `Create`, para a manutenção abortar o upload de um processo que caiu.
  - As partes saem uma de cada vez. A memória de um `put` é um pedaço de `part_mb`.
  - Cada pedaço é assinado com o SHA-256 dele (`x-amz-content-sha256`), e o S3 confere a integridade. Nenhum
    cabeçalho de checksum CRC32 é mandado, o que mantém o R2 funcionando (seção 14).
- **No disco local** o arquivo é escrito em `<root>/.rwfw-tmp/<uuid>` e renomeado para o lugar no fim. Um leitor
  nunca vê um arquivo pela metade.
- O `Pending` tem `key()`, `size()`, `content_type()`, `sha256()` e `filename()`, e dois destinos:
  - `claim_in(&conn) -> Result<StoredFile>`: apaga a linha pendente na transação do chamador;
  - `discard() -> Result<()>`: apaga o objeto e a linha agora. Serve para a validação que falhou depois de gravar.
- O `Pending` é `#[must_use]`. Soltá-lo sem reclamar não perde dados do app: o objeto é apagado pela manutenção.

### 4. Os pendentes: `rwfw_storage_pending` e o `claim_in`

```sql
CREATE TABLE rwfw_storage_pending (
    id          uuid PRIMARY KEY,           -- v7
    disk        text NOT NULL,
    key         text NOT NULL,
    tenant_id   text NOT NULL DEFAULT '',
    kind        text NOT NULL,              -- 'put' ou 'ticket'
    upload_id   text,                       -- multipart do S3 em andamento
    byte_size   bigint,                     -- do bilhete: o tamanho declarado
    content_type text,                      -- do bilhete
    filename    text,                       -- do bilhete
    created_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL,
    sweeping_at timestamptz,
    UNIQUE (disk, key)
);
CREATE INDEX rwfw_storage_pending_expires ON rwfw_storage_pending (expires_at);
```

- Quatro arquivos de migração, como no R26 (`.sql`, `.sqlite.sql` e os dois `down`), registrados no
  `migration/mod.rs`. A tabela entra no `QUEUE_TABLES` do guarda de tenant, com o porquê: quem grava é o framework,
  e a manutenção apaga entre tenants. O boot sonda a tabela, como o `notify.probe()`.
- **`claim_in(&conn)`** aceita as mesmas conexões do `enqueue_in` (`ScopedDb`, `ScopedTransaction`,
  `DatabaseTransaction`, a pool, `EventDb`). Faz
  `DELETE FROM rwfw_storage_pending WHERE id = $1 AND expires_at > $agora`.
  - Uma linha apagada: devolve o `StoredFile`.
  - Nenhuma: `StorageError::NotPending` (já reclamado, ou vencido). O vencido pode já ter sido apagado pela
    manutenção, e o app não pode guardar a chave.
  - No Postgres, a linha volta se a transação desfaz. No SQLite, o `ScopedDb` comita cada statement, e a linha some
    na hora.
- **A manutenção** roda no laço do worker, com a mesma forma da do R26:
  1. Num statement, marca até 100 linhas vencidas: `UPDATE .. SET sweeping_at = $agora WHERE id IN (SELECT id ..
     WHERE expires_at <= $agora AND (sweeping_at IS NULL OR sweeping_at < $agora - 10 min) .. FOR UPDATE SKIP
     LOCKED) RETURNING ..`. No SQLite, sem `SKIP LOCKED`.
  2. Fora de transação, para cada uma: aborta o `upload_id`, se houver, e apaga o objeto. O "não existe" conta como
     feito.
  3. Apaga as linhas feitas. As que falharam ficam marcadas e voltam depois de 10 minutos.
  - Teto de 10 s por rodada. Uma linha reclamada numa transação ainda aberta está travada, e o `SKIP LOCKED` a pula.
- O `StoredFile` tem `disk()`, `key()`, `size()`, `content_type()`, `sha256()` (`None` no upload direto) e
  `filename()`. O app guarda o que precisar.

### 5. Ler

```rust
impl Storage {
    pub async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError>;
    pub async fn exists(&self, key: &str) -> Result<bool, StorageError>;
    pub async fn get(&self, key: &str) -> Result<Object, StorageError>;          // NotFound se não existe
    pub async fn get_range(&self, key: &str, range: ByteRange) -> Result<Object, StorageError>;
    pub async fn list(&self, prefix: &str, after: Option<&str>) -> Result<Listing, StorageError>;
}
```

- O `Metadata` tem `size`, `content_type`, `etag` e `last_modified`.
- O `Object` tem o `Metadata` e o corpo, com `into_stream()` e `bytes(max)`. O `bytes(max)` recusa acima de `max`.
- O `list` devolve até 1000 entradas, em ordem de chave, e a chave para continuar. No disco local percorre a pasta
  em ordem.
- Um arquivo do storage vira anexo de e-mail no `context` do Mailable:
  `ctx.attach(nome, tipo, state.storage.get(key).await?.bytes(limite).await?)`. O limite do e-mail continua
  valendo (`mail.max_attachments_mb`).

### 6. Apagar

- `storage.delete(key)` apaga agora. O "não existe" conta como feito.
- `storage.delete_in(&conn, key)` enfileira o job `rwfw.storage.delete` (disco e chave) na transação do chamador,
  com `unique` pela chave. O objeto só é apagado depois do commit, pelo worker, com 10 tentativas.
- Apagar a linha do app e o objeto juntos é sempre `delete_in` na mesma transação. Um `ON DELETE CASCADE` do app
  não alcança o storage: o app enfileira um `delete_in` por chave (a documentação mostra).

### 7. Servir: a URL assinada e o `respond`

```rust
impl Storage {
    pub async fn url(&self, key: &str, serve: Serve) -> Result<String, StorageError>;
    pub fn public_url(&self, key: &str) -> Result<String, StorageError>;
    pub async fn respond(&self, key: &str, serve: Serve, request: &HeaderMap) -> Result<Response, StorageError>;
}

Serve::attachment("relatorio.pdf")   // download com esse nome
Serve::inline()                      // inline se o tipo deixa (seção 8); senão, attachment
Serve::default()                     // attachment com o último segmento da chave
    .minutes(15)                     // a janela, no lugar do `url_minutes`
```

- **URL estável dentro da janela.** Assinar a cada render daria uma URL nova por página, e o navegador não usaria o
  cache. A URL é assinada com o instante arredondado para baixo na janela `W` (`url_minutes`) e vale `2W` a partir
  dele. Assim, a URL é igual em toda página da mesma janela e vale ainda entre `W` e `2W`.
  - No S3, o instante arredondado vai no `X-Amz-Date`, e a validade no `X-Amz-Expires`. O máximo é 7 dias, então
    `W` vai até 5040 minutos.
- **No S3,** a URL é o GET pré-assinado do provedor, no `public_endpoint` quando há. Leva `response-content-type` e
  `response-content-disposition` assinados. O bucket é outra origem, então um arquivo malicioso servido lá não lê
  os cookies do app.
- **No disco local** (e no `memory`), a URL é `/__rwfw/storage/<disco>/<chave>?x=<expira>&d=<modo>&n=<nome>&s=<assinatura>`.
  - A assinatura é o HMAC-SHA256 com a subchave `HMAC(secret_key, "rwfw.storage:" + env)`, como a dos streams, sobre
    o método, o disco, a chave, `x`, `d` e `n`.
  - Usa o relógio do app, e o `app.travel` dos testes vence a URL.
  - Comparação em tempo constante. Assinatura errada ou vencida dá 404, sem dizer qual das duas.
  - Trocar o `secret_key` invalida as URLs ainda válidas.
- **A rota** `GET /__rwfw/storage/{disco}/{*chave}` serve em stream:
  - um `Range` de um intervalo só (`bytes=a-b`, `a-`, `-n`), com 206 e `Content-Range`; vários intervalos, ou
    `If-Range`, dão a resposta inteira;
  - `ETag` e `If-None-Match`, com 304;
  - `Cache-Control: private, max-age=<o que falta da validade>`;
  - os cabeçalhos da seção 8.
- **`respond`** serve pelo app, depois de o handler checar o acesso a cada pedido, como os documentos cifrados do
  vizzita. Lê os cabeçalhos do pedido para o `Range` e o `If-None-Match`. No S3, faz o GET e repassa em stream.
  `Cache-Control: private, no-cache` por padrão.
- **`public_url`** só funciona num disco com `public_url` na config: devolve `<public_url>/<chave>`, sem assinatura.
  É para avatar e imagem pública atrás de um CDN, com o bucket público configurado pelo operador. Sem a opção,
  `StorageError::NotPublic`.

### 8. Os cabeçalhos do arquivo servido

Valem para a rota do disco local e para o `respond`. No S3, só `Content-Type` e `Content-Disposition` passam (pela
query assinada).

- **Tipos inline** (a lista do Rails): `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/avif`,
  `image/bmp`, `image/tiff`, `image/vnd.microsoft.icon`, `image/vnd.adobe.photoshop`, `application/pdf`. O
  `Serve::inline()` só serve inline esses tipos.
- **Tipos servidos como binário**: `text/html`, `image/svg+xml`, `text/xml`, `application/xml`,
  `application/xhtml+xml`, `application/mathml+xml`, `application/javascript`, `text/javascript`. Saem como
  `application/octet-stream` e `attachment`, qualquer que seja o `Serve`.
- O resto sai com o tipo gravado e `attachment`.
- `Content-Disposition` com `filename="<ASCII>"` e `filename*=UTF-8''<percent-encoded>` (RFC 6266). O nome é limpo:
  sem caminho, sem caractere de controle, sem aspas nem barra invertida, até 255 bytes.
- `X-Content-Type-Options: nosniff`.
- `Content-Security-Policy: default-src 'none'; sandbox`, no lugar da CSP do app (a camada de segurança respeita o
  cabeçalho que o handler põe, `security.rs:3-4`).

### 9. Upload direto: o bilhete e o `confirm_in`

O app escreve a rota que emite o bilhete. Ela decide quem pode enviar, para onde e o quê:

```rust
#[post("/posts/uploads")]
async fn ticket(State(state): State<AppState>, user: CurrentUser, Json(req): Json<TicketRequest>)
    -> AppResult<Json<UploadTicket>>
{
    let ticket = state.storage
        .direct_upload(DirectUpload::new("covers", &req)
            .max_bytes(5 * 1024 * 1024)
            .content_types(["image/png", "image/jpeg", "image/webp"]))
        .await?;
    Ok(Json(ticket))
}
```

- O `TicketRequest` é o que o `<x-upload>` manda: `filename`, `content_type` e `byte_size`. O app pode usar o tipo
  do framework ou o seu.
- **O `direct_upload`:**
  1. confere o tamanho declarado contra o `max_bytes` e o tipo contra a lista (aceita `image/*`). Recusa com
     `TooLarge` ou `TypeNotAllowed`, que viram 422;
  2. gera a chave e grava a linha pendente `kind = 'ticket'`, com o tamanho, o tipo, o nome e
     `expires_at = agora + ticket_minutes`;
  3. devolve o `UploadTicket`: `{ url, method: "PUT", headers, token }`.
- **A URL:**
  - no S3, o `PUT` pré-assinado no `public_endpoint`, com `content-type` e `content-length` entre os cabeçalhos
    assinados. O provedor recusa um corpo de outro tamanho ou de outro tipo. O disco precisa de `direct_upload: true`;
  - no disco local e no `memory`, `PUT /__rwfw/storage/<disco>/<chave>?x=..&l=<tamanho>&c=<tipo>&s=..`, com a
    mesma assinatura da seção 7 e o método no texto assinado. A rota confere `Content-Length` e `Content-Type`,
    grava em stream com o teto do tamanho declarado e renomeia no fim.
- **O token** é `<id da linha>.<HMAC(subchave, "ticket:" + id)>`. Ele não dá acesso a nada sozinho: só aponta a
  linha.
- **`storage.confirm_in(&conn, token) -> Result<StoredFile, StorageError>`**, no handler do formulário:
  1. confere o HMAC do token;
  2. lê a linha na transação, travada (`FOR UPDATE` no Postgres). Vencida ou ausente: `NotPending`. De outro tenant
     (no `for_tenant`): `OtherTenant`;
  3. faz `HEAD` do objeto. Ausente: `UploadMissing`. Tamanho diferente do declarado: `UploadMismatch`;
  4. lê os primeiros 4 KiB e confere o tipo pelos bytes (seção 13);
  5. apaga a linha na transação e devolve o `StoredFile`.
  - Se (3) ou (4) falha, apaga o objeto e a linha na hora. Não há o que reclamar depois.
- **Erros no formulário.** `StorageError::field("cover")` vira um `AppError::Validation` daquele campo, e o
  formulário volta com a mensagem pelo caminho de sempre (redirect com `errors`).
- O mesmo token confirmado duas vezes: a segunda dá `NotPending`.
- O formulário que falha na validação do app depois de confirmar desfaz a transação, e a linha volta. O usuário
  reenvia o formulário com o mesmo token, sem reenviar o arquivo, enquanto o bilhete vale.
- **CSRF:** a rota do bilhete é um `POST` JSON do app. Ela fica fora do CSRF pela regra de hoje (JSON), e o
  `<x-upload>` manda o `X-CSRF-Token` mesmo assim. O `PUT` da rota local `/__rwfw/storage/` fica isento: a
  assinatura da URL é a credencial, e um site de fora não a forja.

### 10. O componente `<x-upload>`

```html
<form method="post" action="{{ route('/posts') }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-upload name="cover" :url="route('/posts/uploads')" accept="image/png,image/jpeg" />
  <button>Salvar</button>
</form>
```

- O template `components/upload/index.html.j2` do framework, sobrescrevível pelo app como o `bell`. Ele mostra:
  - o `<input type="file">` sem `name`, para o arquivo não ir no formulário;
  - o `<input type="hidden" name="cover">`, que recebe o token;
  - um `<progress>`;
  - um `<output>` para a mensagem.
  - Ele carrega o `upload.js`, com `rwfw_asset('upload.js')`.
- **O `upload.js`** (módulo escrito à mão, sem npm). Ao escolher o arquivo:
  1. faz `POST` JSON ao `url` com `filename`, `content_type` e `byte_size`, mais o `X-CSRF-Token` da meta;
  2. manda o arquivo com `XMLHttpRequest` (o `upload.onprogress` é Baseline desde 2015; o `fetch` não dá progresso
     de envio), com o método e os cabeçalhos do bilhete;
  3. num 2xx, põe o token no campo oculto e mostra o nome;
  4. num erro, mostra a mensagem no `<output>` e limpa o campo.
  - Enquanto envia, segura o submit do formulário e marca `aria-busy`.
  - Com `multiple`, faz um bilhete por arquivo e um campo oculto por token, com o mesmo `name`. O `#[input]` lê os
    tokens como `Vec<String>`.
- **CSP.** Um disco `s3` com `direct_upload: true` põe a origem do `public_endpoint` (ou do `endpoint`) no
  `connect-src` da CSP no boot. Se a CSP do app não tem `connect-src`, o boot acrescenta `connect-src 'self' <origem>`,
  que mantém o que o `default-src 'self'` já deixava. O disco local é a mesma origem e não muda nada.
- **CORS.** O bucket precisa aceitar o `PUT` da origem do app e expor o `ETag`. O framework não configura o bucket.
  O guia traz o JSON pronto para AWS e R2.

### 11. Formulário pelo servidor: `storage::Form`

Para o cliente que manda o arquivo no corpo (um agente, o app móvel, o formulário sem JS):

```rust
#[post("/tickets")]
async fn create(State(state): State<AppState>, db: ScopedDb, form: storage::Form) -> AppResult<Redirect> {
    let mut form = form
        .read(&state.storage.for_tenant(db.scope()), Rules::new()
            .file("attachment", FileRule::new("tickets").max_mb(10).types(["application/pdf", "image/*"]))
            .optional())
        .await?;
    let input: TicketInput = form.parse()?;              // os campos de texto, com serde e validator
    let ticket = Ticket::insert(&db, &input).await?;
    if let Some(file) = form.take("attachment") {
        let file = file.claim_in(&db).await?;
        Attachment::insert(&db, ticket.id, &file).await?;
    }
    Ok(Redirect::to(..))
}
```

- O extrator lê o corpo com o `multer`. É o último extrator da assinatura, como o `Multipart` do axum.
- **O `read(storage, rules)`** percorre as partes em ordem:
  - um campo de texto vai para a memória, até 64 KiB cada e 1 MiB somados;
  - um arquivo com regra vai em stream para o storage, como um `put` (seção 3). O resultado é um `Pending`;
  - um arquivo sem regra, ou acima do `max_count` da regra, recusa com 422 naquele campo;
  - um arquivo vazio, sem nome, num campo opcional (o `<input type=file>` sem escolha), é ignorado.
- **Limites:**
  - o corpo inteiro até `storage.form_max_mb`, contado no stream (um corpo `chunked` não tem `Content-Length`);
  - um `Content-Length` acima do teto recusa antes de ler;
  - cada arquivo até o `max_mb` da regra, ou o `storage.max_file_mb`;
  - até 100 partes.
- **Uma regra que falha no meio** (tamanho, tipo pelos bytes) apaga o que já foi gravado por esse formulário e
  devolve o erro do campo. O resto do corpo não é lido.
- **`form.parse::<T>()`** desserializa os campos de texto como o `#[input]` faz com urlencoded
  (`serde_html_form`). Quando `T: Validate`, roda o `validator`, e os erros voltam como `AppError::Validation`.
- Um formulário que falha na validação do app depois do `read` chama `form.discard().await` (apaga os `Pending`), ou
  deixa para a manutenção.
- O `DefaultBodyLimit` do axum não vale aqui: o extrator lê o corpo cru com o próprio teto.

### 12. CSRF do formulário multipart

O `submitted_token` (`csrf.rs:107-130`) ganha um terceiro caminho. Sem o header, e com o corpo
`multipart/form-data; boundary=..`:

1. lê o corpo em stream até o fim da primeira parte, com teto de 16 KiB;
2. a primeira parte tem de ser `Content-Disposition: form-data; name="_csrf"`, sem `filename`. O valor é o token;
3. devolve ao handler um corpo que começa com os bytes já lidos e continua com o resto do stream. Nada é bufferizado
   além dos 16 KiB.

- Se a primeira parte não é o `_csrf`, ou o teto estoura antes do fim dela: 403, com a mensagem
  `CSRF token missing: put the _csrf field first in a multipart form`.
- O navegador manda as partes na ordem do documento. Os formulários gerados já põem o `_csrf` no topo.
- O header continua valendo e vem primeiro. O Turbo e o `<x-upload>` mandam o header.
- O parser aceita os nomes de cabeçalho em qualquer caixa, o `name` com ou sem aspas, e `\r\n` como separador.
  Qualquer outra coisa recusa.

### 13. O tipo pelos bytes

O framework confere os bytes dos tipos que podem sair inline (seção 8). Ele lê os primeiros 4 KiB:

| Tipo | Começo |
|---|---|
| `image/png` | `89 50 4E 47 0D 0A 1A 0A` |
| `image/jpeg` | `FF D8 FF` |
| `image/gif` | `GIF87a` ou `GIF89a` |
| `image/webp` | `RIFF` .. `WEBP` no byte 8 |
| `image/avif` | caixa `ftyp` no byte 4, com a marca `avif` ou `avis` |
| `image/bmp` | `BM` |
| `image/tiff` | `II*\0` ou `MM\0*` |
| `image/vnd.microsoft.icon` | `00 00 01 00` |
| `image/vnd.adobe.photoshop` | `8BPS` |
| `application/pdf` | `%PDF-` |

- Um arquivo declarado com um desses tipos cujos bytes não batem é recusado (`TypeMismatch`), no `put` do
  formulário e no `confirm_in`.
- Os outros tipos são aceitos como declarados e saem como `attachment`.
- A tabela é do framework, sem crate nova.

### 14. O cliente S3

Um módulo `storage/s3/` atrás da feature `s3`, que liga o `aws-sigv4`, o `aws-credential-types`, o
`aws-smithy-runtime-api` (os mesmos do `ses`), o `quick-xml` e a feature `stream` do `reqwest`.

- **Operações:** `PutObject`, `CreateMultipartUpload`, `UploadPart`, `CompleteMultipartUpload`,
  `AbortMultipartUpload`, `GetObject` (com `Range`), `HeadObject`, `DeleteObject`, `ListObjectsV2`, e o
  pré-assinado de `GetObject` e `PutObject`.
- **Assinatura:** o `aws-sigv4` com as `SigningSettings` do S3:
  - `payload_checksum_kind: XAmzSha256`;
  - `uri_path_normalization_mode: Disabled`;
  - `percent_encoding_mode: Single`.
  - Pedidos do servidor vão assinados nos headers, com o SHA-256 do corpo (os pedaços estão na memória), ou
    `UNSIGNED-PAYLOAD` no GET.
  - O pré-assinado vai na query, com `UNSIGNED-PAYLOAD`.
  - O relógio é o do sistema, como no SES. O arredondamento da janela (seção 7) usa o relógio do app só para
    escolher o instante.
- **Endereço:** virtual-host (`https://<bucket>.s3.<região>.amazonaws.com/<chave>`) sem `endpoint`; path-style
  (`<endpoint>/<bucket>/<chave>`) com `endpoint`, a menos que `path_style: false`. O `public_endpoint` muda só o host
  das URLs pré-assinadas. O servidor fala com o `endpoint`.
- **R2:** `region: auto`. Partes do mesmo tamanho, menos a última, o que o `part_mb` fixo já cumpre. Nenhum
  cabeçalho de checksum CRC. Nada de POST com política, nem ACL.
- **XML:** o `quick-xml` com `serde` lê `InitiateMultipartUploadResult`, `CompleteMultipartUploadResult`,
  `ListBucketResult` e `Error`. O `CompleteMultipartUpload` pode responder 200 com um `Error` no corpo, e o cliente
  trata isso como erro.
- **Erros:** 404 e `NoSuchKey` viram `NotFound`. O resto vira `StorageError::Provider { status, code, message }`,
  sem a URL assinada no texto.
- **Retentativas:** `GET`, `HEAD`, `DELETE`, `List`, `PutObject` e `UploadPart` (o pedaço está na memória) tentam de
  novo até 3 vezes em 5xx, 429 e erro de conexão, com espera de 200 ms e 800 ms. O `Complete` repetido que volta
  `NoSuchUpload` confere com `HEAD` se o objeto existe com o tamanho certo.
- **Prazos:** conexão em 5 s; cada pedido em `timeout_secs` mais 1 s por MB do corpo, como no SES.
- **Sem orçamento de saída.** O `budgets` faz uma ida ao banco por chamada, e o storage chama no caminho da
  requisição. O disjuntor fica para quando alguém precisar.
- **Credenciais:** as duas variáveis, lidas uma vez no boot. Credencial temporária, perfil e role da AWS ficam fora,
  como no SES.

### 15. O disco local

- O `root` é criado no boot com permissão `0700`. Os arquivos ficam `0600`.
- A chave vira caminho sob o `root`, depois da checagem da seção 2. O caminho montado é conferido de novo, contra o
  `root` (sem `canonicalize`, que exige que o arquivo exista), e um link simbólico no caminho recusa. O Rails teve um
  CVE de path traversal no disco dele em março de 2026 (CVE-2026-33195).
- A escrita vai para `<root>/.rwfw-tmp/` e é renomeada. O `.rwfw-tmp` tem arquivos com mais de `pending_hours`
  apagados pela manutenção.
- O `list` pula o `.rwfw-tmp`.
- No contêiner, o `root` precisa de um volume. O `compose.yaml` gerado ganha o volume `storage-data`.

### 16. Limpeza, saúde e a tabela ausente

- A manutenção (seção 4) entra no laço do worker, ao lado da do e-mail e da das notificações.
- O `/health` ganha `storage`: os discos com o driver, e a contagem de pendentes vencidos (`expired`) com a idade do
  mais velho (`oldest_secs`), com o prazo de 2 s das outras contagens. Nenhuma chamada ao provedor.
- Sem a tabela (a migração não rodou), o `put`, o `direct_upload` e o `Form` devolvem `StorageError::Database`
  com a mensagem que manda rodar `migrate`. O boot avisa, como o do R26.

### 17. Os testes do app

```rust
#[rwfw::test]
async fn the_cover_is_stored(app: TestApp) {
    let ticket = app.post("/posts/uploads").json(&json!({
        "filename": "capa.png", "content_type": "image/png", "byte_size": PNG.len()
    })).send().await.json::<UploadTicket>();
    app.storage().upload(&ticket, PNG).await;                 // o PUT do navegador
    app.post("/posts").form(&[("title", "Oi"), ("cover", &ticket.token)]).send().await.assert_redirect();

    let post = Post::last(&app.db).await;
    app.storage().assert_stored(&post.cover_key).await;
    app.storage().assert_no_pending().await;
}
```

- **`app.storage()`** devolve `TestStorage`:
  - `files(disk)`: as chaves gravadas, com tamanho e tipo;
  - `bytes(key)`;
  - `assert_stored(key)` e `assert_missing(key)`;
  - `pending()` e `assert_no_pending()`;
  - `upload(&ticket, bytes)`, que faz o `PUT` do bilhete contra a rota do framework;
  - `sweep()`, que roda a manutenção com o relógio do app. Com `app.travel(..)`, apaga o que venceu;
  - `fail_next(op)`, que faz a próxima operação falhar.
- **`TestRequest::multipart(..)`:**
  `app.post("/tickets").multipart(Multipart::new().text("title", "x").file("attachment", "a.pdf", "application/pdf", bytes))`.
  - Por padrão manda o header de CSRF, como o Turbo.
  - `.csrf_in_body()` põe o `_csrf` como primeira parte e tira o header, como o formulário sem JS.
- **As URLs funcionam nos testes:** a URL de um disco `memory` é a rota do framework, e `app.get(url)` a segue.
- **O S3 nos testes do framework** roda contra um stub com `testing::serve`, que fala o protocolo e confere os
  cabeçalhos. A assinatura tem testes com os vetores fixos da documentação da AWS. Um teste de contrato contra um
  provedor de verdade roda quando `RWFW_S3_TEST_ENDPOINT` e as credenciais estão no ambiente, fora do gate.

### 18. Dogfood

- **A exportação do demo** grava o CSV no disco padrão. O job faz `put` e `claim_in(ctx.db())`, e a página da
  exportação dá o link com `storage.url(.., Serve::attachment("export-<data>.csv"))`. A notificação do R26 continua
  apontando para a página.
- **`/demo/files`**, com a tabela `demo_files` (chave, nome, tamanho, tipo, data):
  - um formulário `multipart` com `data-turbo="false"`, pelo `storage::Form`, que exercita o CSRF da primeira parte;
  - um `<x-upload>` com progresso;
  - a lista com o link assinado e o botão de apagar, que faz `delete_in`.
- **e2e no Chromium:** escolher o arquivo pelo CDP (`DOM.setFileInputFiles`), ver o progresso, salvar, abrir o link
  e comparar os bytes; o formulário sem Turbo; o link vencido com `travel`.

### 19. Documentação, CLI e exports

- `docs/STORAGE.md` (e o link em `crates/rwfw-core/docs/`), no `rwfw docs storage`.
- A skill `rwfw-storage`, e o bloco do agente com a regra: "objeto novo é reclamado na transação; apagar é
  `delete_in`".
- O `rwfw new app`:
  - `/storage/` no `.gitignore`;
  - um `storage:` comentado no `production.yaml`;
  - o volume `storage-data` no `compose.yaml`.
  - Nenhum serviço S3 no `compose.dev.yaml`. O desenvolvimento usa o disco local implícito.
- Exports: `rwfw_core::storage::{Storage, Put, Pending, StoredFile, Serve, DirectUpload, UploadTicket, Form, Rules,
  FileRule, Metadata, Object, Listing, StorageError}`.
- UPGRADING e CHANGELOG da 0.1.0-alpha.29.

## Mensagens

| Erro | Quando | HTTP padrão |
|---|---|---|
| `NotConfigured` | Sem a seção, fora do desenvolvimento e dos testes | 500 |
| `UnknownDisk` | `storage.disk("x")` sem o disco | 500 |
| `InvalidKey` | A chave fora do formato | 500 |
| `OtherTenant` | A chave fora do prefixo do `for_tenant` | 404 |
| `NotFound` | O objeto não existe | 404 |
| `NotPublic` | `public_url` num disco sem a opção | 500 |
| `TooLarge` | Acima do teto | 422 no campo (413 sem campo) |
| `TypeNotAllowed` | O tipo fora da lista | 422 no campo |
| `TypeMismatch` | Os bytes não batem com o tipo | 422 no campo |
| `NotPending` | O pendente já reclamado ou vencido | 422 no campo |
| `InvalidTicket` | O token com HMAC errado | 422 no campo |
| `UploadMissing`, `UploadMismatch` | A confirmação não achou o objeto, ou o tamanho difere | 422 no campo |
| `Provider` | O S3 respondeu erro | 502 |
| `Io`, `Database` | Disco ou banco | 500 |

## Onde o código mora

- `crates/rwfw-core/src/storage/`:
  - `mod.rs`: `Storage`, `for_tenant`, `disk`;
  - `config.rs`, `boot.rs`;
  - `key.rs`;
  - `put.rs`: `Put`, `Pending`, `StoredFile`;
  - `pending.rs`: a tabela, o `claim_in` e a manutenção;
  - `serve.rs`: `Serve`, a URL, o `respond`, os cabeçalhos e o `Range`;
  - `route.rs`: `/__rwfw/storage/`;
  - `direct.rs`: bilhete e confirmação;
  - `form.rs`: `Form`, `Rules`;
  - `sniff.rs`;
  - `local.rs`, `memory.rs`, `s3/`;
  - `job.rs`: `rwfw.storage.delete`.
- `crates/rwfw-core/src/csrf.rs`: a primeira parte do multipart.
- `crates/rwfw-core/src/migrations/<data>_create_rwfw_storage_pending.*`.
- `crates/rwfw-core/templates/components/upload/index.html.j2` e `static/upload.js`.
- `crates/rwfw-core/src/testing/storage.rs` e o `multipart` em `testing/request.rs`.
- `crates/modules/demo/`: a exportação, `/demo/files` e a tabela `demo_files`.
- `crates/rwfw-app/tests/e2e.rs`: os e2e.

## Alternativas descartadas

- **Tabela de arquivos completa, como o Active Storage** (escolha 2). Os apps já têm as próprias tabelas de anexos,
  e o modelo polimórfico prenderia o desenho.
- **Sem tabela** (escolha 2). Deixaria o órfão com o app, como hoje no clia e no vizzita.
- **`rusty-s3`** (escolha 3). Traria `hmac` 0.13, `sha2` 0.11 e `base64` 0.23 ao lado dos nossos, mais `jiff` e
  `instant-xml`.
- **`object_store`** (escolha 3). Traria o `reqwest` 0.13 ao lado do 0.12, e a API dele moldaria o desenho.
- **`aws-sdk-s3`.** Pesado, e o checksum CRC32 padrão desde 2025 quebra o R2.
- **POST com política** para limitar o tamanho. O R2 não aceita. O `content-length` assinado no `PUT` limita o
  tamanho exato, e a confirmação confere de novo.
- **Partes assinadas para o navegador** (escolha 1). Nenhum app pede arquivo de vários GB pelo navegador. Um `PUT`
  vai até 5 GB.
- **tus.** Pediria um protocolo próprio no servidor.
- **CSRF pela origem do navegador** (`Sec-Fetch-Site`) (escolha 4). Mudaria o modelo de confiança só nesse caso.
- **Orçamento de saída por operação.** Uma ida ao banco por chamada ao S3, no caminho da requisição.
- **URL assinada a cada render, sem janela.** O navegador não usaria o cache.

## Fora do R27

- Partes assinadas para o navegador e retomada.
- Imagens (variantes, miniaturas, tirar EXIF) e antivírus. A confirmação e o `put` deixam o tipo e o tamanho prontos
  para um job do app.
- Copiar e mover objetos.
- O trait de driver público (GCS, Azure, um driver do app).
- Credencial temporária, perfil e role da AWS.
- Configurar o bucket por código (CORS, ciclo de vida, versões).
- Cifra de conteúdo pelo framework. O app que cifra (o vizzita) grava o texto cifrado.
- Campo de arquivo no `#[input]`.

## O que fica aberto

- Se o R2 respeita `response-content-disposition` e `response-content-type` na URL pré-assinada. O teste de
  contrato confere. Se não respeitar, o R2 serve pelo `respond` quando o nome importa.
- Se o R2 e a AWS recusam o `PUT` pré-assinado cujo `Content-Length` difere do assinado. O teste de contrato
  confere. A confirmação confere de qualquer jeito.
- Qual S3 compatível roda o teste de contrato localmente (RustFS, Garage, a última imagem do MinIO). Subir um
  contêiner pede a autorização do Bruno.
- O desktop (`rwfw-tauri`): se o disco local fica no diretório de dados do app, e se a rota `/__rwfw/storage/` serve
  pelo protocolo do Tauri.
- O texto final das mensagens.

## Release

0.1.0-alpha.29, junto com a correção do `drain()` que já está na main. O que pode mudar para quem já usa:
- `migrate` cria `rwfw_storage_pending`;
- `storage` passa a ser seção da config do core. Um módulo chamado `storage` que lê a seção de mesmo nome com
  `module_config` precisa de outro nome;
- o CSRF aceita um formulário multipart sem header quando a primeira parte é o `_csrf` certo. Antes era sempre 403.
  Nada que passava deixa de passar;
- um componente `upload` do app vence o do framework;
- as rotas `/__rwfw/storage/` e o job `rwfw.storage.delete` passam a existir;
- a feature `s3` do `rwfw-core` é nova e desligada por padrão;
- nenhum app muda de comportamento sem usar o storage.

## Testes

- **Chave:** cada forma recusada (`..`, `.`, vazio, `/` no começo, byte fora da lista, acima de 512 bytes); a
  codificação do tenant, com o `~`; o `OtherTenant` em ler, servir, confirmar e apagar.
- **`put`:**
  - o pendente e o `claim_in` nos dois bancos;
  - a transação desfeita deixa o pendente, e o `sweep` depois do `travel` apaga o objeto;
  - o `claim_in` de um vencido dá `NotPending`;
  - o `TooLarge` no meio do stream apaga o que gravou;
  - o SHA-256 e o tamanho batem;
  - o local nunca mostra o arquivo pela metade;
  - o `discard`.
- **S3 (stub):**
  - o `PutObject` abaixo de uma parte; o multipart acima, com o `UploadId` na linha;
  - o `Complete` com 200 e `Error` no corpo;
  - o `Complete` repetido;
  - o processo que "cai" no meio, e o `sweep` que aborta o upload;
  - nenhum cabeçalho CRC;
  - os vetores da AWS para a assinatura e para o pré-assinado;
  - o path-style e o virtual-host;
  - o `public_endpoint` só nas URLs;
  - as retentativas, e a URL assinada fora das mensagens de erro.
- **Servir:**
  - a URL estável na janela e diferente na seguinte;
  - a URL vencida e a adulterada dão 404;
  - o `Range` (um intervalo, vários, `If-Range`);
  - o 304;
  - os cabeçalhos da seção 8 para cada grupo de tipo, inclusive o SVG como binário;
  - o `filename*` com acento e aspas;
  - o `respond` com `Range`;
  - o `public_url`.
- **Upload direto:**
  - o bilhete recusa o tamanho e o tipo;
  - o `PUT` local recusa o tamanho, o tipo e a assinatura;
  - o `confirm_in` com tudo certo, com o objeto ausente, com o tamanho diferente, com o PNG que é HTML, com o token
    adulterado, duas vezes, vencido e de outro tenant;
  - a transação desfeita depois da confirmação permite confirmar de novo;
  - a CSP ganha o `connect-src` só com `direct_upload: true`.
- **Formulário:**
  - texto e arquivo, em ordens diferentes;
  - o arquivo sem regra;
  - o `max_count`;
  - o teto do corpo sem `Content-Length`;
  - o `Content-Length` acima do teto antes de ler;
  - a regra que falha no meio apaga o que gravou;
  - o campo opcional vazio;
  - o `parse` com validator.
- **CSRF:**
  - o `_csrf` na primeira parte passa, e o corpo chega inteiro ao handler, inclusive um arquivo maior que 16 KiB;
  - o `_csrf` na segunda parte, ausente, errado ou com `filename` dá 403;
  - a primeira parte maior que 16 KiB dá 403;
  - o header continua valendo;
  - o urlencoded não muda.
- **Limpeza e saúde:** o `sweep` com falha do provedor deixa a linha marcada e volta depois de 10 min; o
  `.rwfw-tmp` velho é apagado; o `/health` com vencidos.
- **Boot:** cada checagem da seção 1; o `s3` sem a feature; o `memory` em produção; o harness troca tudo por
  `memory`.
- **Os dois bancos** em tudo o que grava.
- **e2e** da seção 18.

## Pronto quando

- O `put`, o `claim_in`, a leitura, o `delete_in` e a manutenção funcionam nos três drivers e nos dois bancos.
- A URL assinada e o `respond` servem com os cabeçalhos certos, no local e no S3 (stub).
- O upload direto funciona no Chromium contra o disco local, com progresso, e o `confirm_in` confere.
- O `storage::Form` grava em stream, e o CSRF aceita o formulário sem Turbo.
- O demo usa tudo isso.
- O gate passa, com a documentação, a skill e o CHANGELOG.

## Etapas

0. **O CSRF do multipart**, com os testes. É independente e mexe em segurança, então vem primeiro.
1. **O núcleo:**
   - a config e o boot;
   - a chave e o `for_tenant`;
   - os drivers `local` e `memory`;
   - o `put` em stream, o `Pending`, a tabela, o `claim_in` e o `discard`;
   - a leitura e o `list`;
   - o `delete` e o `delete_in`;
   - a manutenção e o `/health`;
   - o começo do `app.storage()`.
2. **Servir:** a URL assinada com a janela, a rota local com `Range` e cache, o `respond`, o `public_url`, os
   cabeçalhos e a tabela de tipos.
3. **O S3:** o cliente, o multipart do `put`, o pré-assinado, o `public_endpoint`, o path-style, as retentativas, o
   stub e os vetores.
4. **O upload direto:** o bilhete, o `PUT` local, o `confirm_in`, a CSP, o `<x-upload>` e o `upload.js`, com o e2e.
5. **O formulário:** o `storage::Form` com o `multer` e o `multipart` do `TestRequest`.
6. **O dogfood** do demo e os e2e.
7. **A documentação:** o guia, a skill, o `new app`, o CHANGELOG e o UPGRADING.
