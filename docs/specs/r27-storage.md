# R27 — Storage: disco local e S3, URLs assinadas e upload

Status: pronta em 23/12/2026, saiu na 0.1.0-alpha.29; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada em 22/12/2026 (segunda versão, reescrita depois da revisão
adversarial). Não depende de outro item.

Os levantamentos estão em `~/trabalho/rwfw/r27/`: `pesquisa-codigo.md`, `levantamento-apps.md` e
`pesquisa-referencias.md`. As escolhas do Bruno estão em `escolhas.md`. As revisões estão em `revisao-fatos.md`,
`revisao-codigo.md` e `revisao-falhas.md`, e a resposta a cada achado, em `resolucoes.md`.

## Em uma página

O app guarda arquivos em discos com nome, declarados na seção `storage:` da config. Um disco é `local` (uma pasta
do servidor), `s3` (AWS, Cloudflare R2 ou outro compatível) ou `memory` (os testes). Sem a seção, nada muda no app.
Com ela, o handler usa `state.storage`:

```rust
// Grava no disco padrão, numa chave nova sob "exports/". O objeto nasce pendente.
let pending = state.storage.put(Put::new("exports", csv).content_type("text/csv")).await?;

// Na transação que grava a linha do app, reclama o objeto. Se a transação desfaz, ele continua
// pendente, e a manutenção o apaga depois de `storage.pending_hours`.
let tx = db.begin().await?;
let file = pending.claim_in(&tx).await?;
Export::insert(&tx, export_id, file.locator(), file.size()).await?;
tx.commit().await?;

// Link de download: URL assinada, que vale no máximo `url_minutes`, como anexo com o nome escolhido.
let url = state.storage.url(&export.file, Serve::attachment("vendas.csv"))?;

// Apagar junto com a linha, na mesma transação. A manutenção apaga o objeto depois do commit.
let tx = db.begin().await?;
Export::delete(&tx, export.id).await?;
state.storage.delete_in(&tx, &export.file).await?;
tx.commit().await?;
```

O objeto chega ao storage por três caminhos:

1. **O servidor grava** o que ele mesmo produz (uma exportação, um PDF), com `put`.
2. **Formulário pelo servidor.** O extrator `storage::Form` lê o `multipart/form-data` em stream e grava cada
   arquivo direto no disco, sem pôr o arquivo inteiro na memória. No S3, o arquivo grande vai em partes (o multipart
   upload do S3) por baixo.
3. **Upload direto do navegador.** O componente `<x-upload>` pede ao app um bilhete, manda o arquivo com um `PUT`
   assinado direto ao bucket (ou à rota do disco local), com barra de progresso, e põe o token do bilhete num campo
   oculto. O formulário segue urlencoded. O handler confere o envio com `storage.confirm(&scope, &token)` e reclama
   o objeto como nos outros caminhos.

O objeto nasce **pendente**. O framework anota cada objeto novo na tabela `rwfw_storage_pending` antes de gravá-lo,
e o app o reclama com `claim_in` na transação em que guarda a referência. A manutenção do worker apaga o que não
for reclamado: a transação desfeita, o upload abandonado, o processo que caiu no meio. **Apagar** também passa pela
tabela: o `delete_in` anota o objeto na transação do app, e a manutenção o apaga depois do commit, tentando até
conseguir.

**Uma chave não muda de conteúdo.** O `put` nunca sobrescreve. Para trocar um arquivo, o app grava uma chave nova,
reclama a nova e apaga a antiga na mesma transação. Isso fecha os casos em que desfazer uma transação apagaria o
arquivo que o app usa, e deixa o navegador guardar a URL em cache sem servir conteúdo velho.

Para servir, o app gera uma URL assinada que vale no máximo a janela pedida (`storage.url`). No S3 é a URL
pré-assinada do provedor. No disco local é uma rota do framework, `/__rwfw/storage/..`, assinada com a chave do
app. O app também pode responder com os bytes (`storage.respond`), depois de checar o acesso a cada pedido. Por
padrão o arquivo sai como `attachment`. Só imagens e PDF podem sair inline, e só se os bytes confirmarem o tipo.

Nos testes, todo disco declarado vira `memory`, e `app.storage()` mostra e confere o que foi gravado.

## Escolhas do Bruno (22/12/2026)

1. **Upload:** formulário multipart pelo servidor, gravado em stream (o multipart do S3 por baixo para arquivo
   grande), e upload direto do navegador com um `PUT` assinado, conferido no fim, com um componente de progresso.
   Partes assinadas para o navegador ficam para depois.
2. **Órfãos:** pendentes no banco. Uma tabela pequena anota cada objeto novo até o app reclamá-lo na transação em
   que grava a referência. O não reclamado é apagado pela manutenção depois de um prazo. Apagar também vai na
   transação.
3. **Cliente S3:** próprio, sobre o `aws-sigv4` que o SES já usa, com o `reqwest` 0.12 do rwfw e o `quick-xml`.
   Nenhuma crate de S3.
4. **CSRF:** o middleware lê o começo do corpo multipart até o primeiro campo, que deve ser o `_csrf`, confere e
   devolve o corpo intacto ao handler.

Decidido por mim, com aviso ao Bruno:
- o prefixo por tenant segue o `cache.for_tenant`;
- as credenciais vêm de variáveis nomeadas, como no SES, sem credencial temporária;
- o arquivo servido sai como `attachment` por padrão, com `nosniff` e `CSP: sandbox`;
- o disco local também tem URL assinada;
- o compose de desenvolvimento não ganha contêiner S3, porque o repositório do MinIO foi arquivado em 25/04/2026;
- imagens e antivírus ficam fora.

Mudanças que a revisão trouxe, e que mexem na API (detalhes em `resolucoes.md`):
- **Sem disco implícito.** A primeira versão ligava um disco local em desenvolvimento e um `memory` nos testes, o
  que subiria o worker e criaria pastas em todo app. Agora o storage só existe com a seção `storage:`.
- **Chave imutável.** O `Put::at` sobrescrevia, e desfazer a transação depois apagava o arquivo do app.
- **Apagar por linha na tabela, e não por job.** O job morria depois de 10 tentativas, e a chave `unique` dele
  passava do teto da fila.
- **`confirm` devolve um `Pending`.** A primeira versão confirmava e reclamava junto, com uma trava segura durante a
  conversa com o S3. Agora há um caminho só para reclamar, o `claim_in`.
- **`delete_in` só em transação.** Fora dela, o objeto seria apagado mesmo se o `DELETE` do app falhasse.
- **O localizador** (`files:exports/0193...csv`) é o que o app guarda. Trocar o disco padrão não quebra as
  referências antigas.

## O que acontece hoje

### No rwfw

- **Nada de storage.** Não há abstração de disco, URL assinada, `Range` nem `ServeDir`. Os assets saem de um
  handler próprio que lê o arquivo inteiro (`assets/mod.rs:260-291`).
- **Corpo da requisição.** A feature `multipart` do axum está desligada, e o `multer` não está no `Cargo.lock`.
  Nenhuma camada lê o corpo multipart. O `#[input]` lê só urlencoded e JSON e responde 415 ao resto
  (`input.rs:275-300`). O teto de 2 MiB é o `DefaultBodyLimit` padrão do axum (`input.rs:197`). Não há timeout de
  leitura.
- **CSRF.** Um formulário multipart com o header `X-CSRF-Token` (o Turbo manda) passa. Sem o header, o middleware
  só procura o `_csrf` em corpo urlencoded, e o multipart leva 403 (`csrf.rs:107-130`). Um `PUT` fora de `/api/` e
  `/sso/` e sem JSON também exige o token (`csrf.rs:162-172`). O `method_override` só lê `_method` de corpo
  urlencoded (`method_override.rs:32-37`).
- **Assinatura.** HMAC-SHA256 com subchave por serviço já existe nos streams (`streams/token.rs:30-35`) e nos
  limites (`limits/mod.rs:354-359`). Os streams resolvem a chave base em cinco casos, um deles aleatório por
  processo (`streams/mod.rs:279-330`). Não há rotação de chave.
- **AWS.** O driver SES assina com o `aws-sigv4`, atrás da feature `ses`, desligada por padrão
  (`mail/transport/ses.rs:181-212`). A mesma crate assina por query string e com payload não assinado. As
  credenciais vêm de variáveis com nome configurável, lidas uma vez. O endpoint aceita `https`, ou `http` só no
  loopback (`mail/boot.rs:120-139`).
- **`reqwest`** 0.12 com `json` e `rustls-tls`, sem `stream`.
- **CSP** do app gerado: `default-src 'self'` sem `connect-src` (`config.rs:44-48`). Um XHR para o bucket é barrado.
  O import map recebe a string da CSP no boot e reescreve a CSP de cada resposta HTML com ela
  (`app.rs:814-825`, `assets/importmap.rs:540-556`).
- **Molde de drivers.** O e-mail tem transportes nomeados com `driver:`, lidos em duas passadas com
  `deny_unknown_fields`, e o harness troca todos por `memory` (`mail/boot.rs:52-58`).
- **Banco.** A pool do SQLite tem uma conexão só, com espera de 8 s (`db.rs:66-73`). O `ScopedDb` do SQLite comita
  cada statement (`scope/request.rs:186-188`). Os serviços têm uma pool própria no Postgres, com `lock_timeout` por
  statement e o relógio do banco (`services.rs:76-88`, `services.rs:119-184`).
- **Worker.** Com o registro de jobs vazio, o worker e a manutenção não sobem (`jobs/worker.rs:69-71`). O
  `into_router` e o `desktop::attach` recusam app com job (`app.rs:896-908`, `rwfw-tauri/src/desktop.rs:66`).
- **Tenancy.** O `cache.for_tenant(&scope)` dá pânico com escopo sem tenant (`cache/mod.rs:312-321`). As tabelas do
  core guardam o `tenant_id` como texto, sem RLS, e o guarda de tenant as lista em `QUEUE_TABLES`.
- **Limpeza.** O laço de manutenção do worker apaga o que venceu, em lotes com teto de 10 s
  (`notifications/maintain.rs:12-52`, `jobs/worker.rs:691-708`).

### Nos apps (levantamento de 22/12)

| App | O que guarda | Onde | Como chega | Como sai |
|---|---|---|---|---|
| clia portal | Anexos de card (previstos) | MinIO no compose, sem cliente; a tabela guarda `object_bucket` por linha | Só registra uma `object_key` que o cliente manda, sem conferir | Nada |
| neodrive server | Só o índice; nenhum byte | Postgres | — | — |
| lettrebox | Só as URLs de XML e PDF da NFS-e | Postgres (texto) | — | Link no e-mail |
| coffrebox | Pacotes da extensão (zip, xpi) | Disco do servidor | Na imagem | Lidos inteiros na memória; o `.xpi` sai como `application/x-xpinstall`, sem `attachment`, com cache público (`extensao.rs:269-295`) |
| vizzita api-broker | Nada; assina o GET do instalador | S3 | — | GET pré-assinado de 300 s, SigV4 à mão |
| vizzita (NestJS, fora do rwfw) | Fotos, anexos, documentos, relatórios, gravações | MinIO e S3 compatível | PUT assinado (fotos), multipart pelo servidor (anexos), base64 | GET assinado de 3600 s ou proxy |

O que aparece em mais de um app:
- servir arquivo com os cabeçalhos certos, em stream;
- chave montada no servidor, com o tenant na frente;
- conferir o objeto antes de gravar o registro (o vizzita faz `HEAD`; o clia não confere);
- um fake de storage nos testes.

Nenhum app usa POST com política, multipart do S3 feito pelo cliente, tus, R2 ou uma crate de S3 em Rust.

## Quem usa

- **clia portal:** os anexos de card passam a usar o fluxo bilhete, envio, confirmação e `claim_in`. A chave é
  montada no servidor por organização, e o objeto é conferido. Hoje o portal aceita qualquer `object_key` do
  cliente (`repository.rs:2346-2375`). O anexo de card apagado vira um `delete_in` na mesma transação. Migrar os
  anexos existentes mapeia o `object_bucket` de cada linha para um disco.
- **vizzita api-broker:** a assinatura à mão do instalador do Connect (`connect_raspberry.rs:378-432`) vira
  `storage.url(.., Serve::attachment(..).minutes(5))` num disco `s3`. A URL nunca vale mais que 5 minutos.
- **coffrebox:** os pacotes da extensão saem por `storage.respond(.., Serve::trusted().cache_public(..))` de um disco
  local, em stream. O `.xpi` sai com o tipo dele e sem `attachment`, como o Firefox pede para instalar.
- **clia studio** (sem código ainda): protótipos enviados por agentes pelo servidor e baixados por convidados com
  URL assinada. Mostrar o HTML renderizado de um protótipo pede uma origem separada e fica fora do R27.

## O que muda

### 1. Discos e configuração

```yaml
# config/default.yaml
storage:
  default: files              # o disco de `state.storage`; com um disco só, ele
  disks:
    files:
      driver: local
      root: storage/files     # relativo ao diretório de trabalho no boot, ou absoluto
    media:
      driver: s3
      bucket: app-media
      region: us-east-1       # no R2, `auto`
      endpoint: https://<conta>.r2.cloudflarestorage.com   # opcional; padrão https://s3.{region}.amazonaws.com
      path_style: true        # padrão: true com `endpoint`, false sem
      access_key_id_env: AWS_ACCESS_KEY_ID
      secret_access_key_env: AWS_SECRET_ACCESS_KEY
      direct_upload: true     # padrão false: libera o upload direto do navegador (CSP e CORS)
      public_url: https://media-cdn.example.net            # opcional: base das URLs sem assinatura
      timeout_secs: 30
      part_mb: 16
  pending_hours: 24           # o objeto não reclamado e o bilhete vivem isso
  ticket_minutes: 15          # validade da URL de envio do bilhete
  url_minutes: 60             # validade máxima da URL assinada (seção 7)
  max_file_mb: 10             # teto padrão de um arquivo
  form_max_mb: 50             # teto do corpo de um formulário multipart
  upload_memory_mb: 256       # memória somada das partes em trânsito, no processo
  read_idle_secs: 30          # leitura do cliente sem progresso
  open_tickets_per_user: 50   # bilhetes sem confirmar por usuário
```

Outras chaves do disco: `public_endpoint` (s3) e `ephemeral` (local), descritos abaixo.

- Cada disco é lido em duas passadas, como os transportes do e-mail: primeiro o `driver`, depois as chaves na
  struct do driver, com `deny_unknown_fields`. Erros saem como
  `config \`storage\` is invalid: \`disks.media.region\`: ..`. As chaves também vêm do ambiente, por
  `RWFW__STORAGE__..`.
- O nome do disco é `[a-z0-9_]`, de 1 a 40 bytes, para caber num nome de variável de ambiente.
- O `driver: s3` exige a feature `s3` do `rwfw-core`. Sem ela, o boot para com a mensagem que manda ligá-la.
- O `driver: memory` só sobe em `development` e `test`.
- **Sem a seção, o storage fica desligado** em todo ambiente, nos testes inclusive. O `state.storage` existe, e cada
  chamada devolve `StorageError::NotConfigured`. Nenhuma rota, pasta, tabela consultada ou worker muda. O guia põe a
  seção no `config/default.yaml`, e o `production.yaml` só troca o que muda (o driver, o `root`). Com a seção no
  arquivo base, a falta dela aparece já em desenvolvimento.
- **O storage pede o worker.** Com a seção, a manutenção (seção 4) precisa rodar. O worker sobe mesmo sem job do
  app. O `into_router` recusa como recusa app com job, e o `desktop::attach` recusa: o app desktop chama
  `attach_app`.
- **Sob o harness,** o boot roda primeiro as checagens que não dependem do ambiente: o nome e o `default`, o nome
  do bucket, a `region`, o `part_mb`, o esquema do `endpoint`, o `public_url`, a feature `s3`. Depois todo disco
  vira `memory` com o mesmo nome. As credenciais e o `root` só são conferidos fora do harness. Um CI sem as
  credenciais sobe, e um `part_mb: 4` no `production.yaml` falha no CI.
- **Checagens do boot:**
  - `default` nomeia um disco que existe;
  - o `local`: as da seção 15 (o `root`, a camada do contêiner, a identidade);
  - no `s3`:
    - o `bucket` é um nome válido de 3 a 63 bytes;
    - um bucket com `.` exige path-style, porque o certificado curinga cobre um nível só;
    - a `region` não é vazia;
    - o `endpoint` e o `public_endpoint` são `https`, ou `http` só no loopback, como no SES;
    - o `public_endpoint` com um `endpoint` em `*.r2.cloudflarestorage.com` recusa (seção 14);
  - as variáveis de credencial existem, em todos os papéis (web e worker usam o storage);
  - o `part_mb` fica entre 5 e 64;
  - o `public_url` é `https`. O boot avisa quando o host dele, ou o do `public_endpoint`, termina com os dois
    últimos rótulos do host do `app.url` (o mesmo domínio pode ler e gravar cookies do app).
- **A chave de assinatura** das URLs locais e dos bilhetes sai de `storage::resolve_key`, nesta ordem:
  1. o `secret_key`;
  2. a chave que o desktop dá;
  3. uma chave derivada da pasta do app, em `development` e `test` declarados;
  4. senão, o boot para com `storage: RWFW_SECRET_KEY is required when env is <env>`.
  Nunca uma chave aleatória por processo: o bilhete emitido pela web é conferido em outra instância, e a URL que um
  job assina no worker abre na web. A subchave é `HMAC(base, "rwfw.storage:" + env)`.
- O boot não fala com o provedor. O comando `storage:check` fala (seção 16).

### 2. A chave e o localizador

- **Formato:** segmentos separados por `/`. Cada segmento:
  - começa por `[A-Za-z0-9]` e segue com `[A-Za-z0-9._-]`;
  - não termina com `.`;
  - tem até 255 bytes;
  - não é um nome reservado do Windows (`CON`, `PRN`, `AUX`, `NUL`, `COM1` a `COM9`, `LPT1` a `LPT9`, em qualquer
    caixa, com ou sem extensão).
  - A chave tem até 512 bytes no total. A API confere antes de qualquer I/O e recusa com `StorageError::InvalidKey`.
  - Como nenhum segmento começa por `.`, os nomes do framework no disco local (`.rwfw-tmp`, `.rwfw-disk`) nunca
    são chaves, e nem `.git` ou `.htaccess`.
- **O localizador** é `<disco>:<chave>`, dado por `StoredFile::locator()`. Toda função que recebe uma chave aceita
  também um localizador (a chave não tem `:`). Uma chave sem disco vai ao disco padrão. O app guarda o localizador:
  trocar o `default` depois não quebra as referências antigas.
- **Chave gerada.** `Put::new("exports", body)` grava em `exports/<uuid v7 em hex>.<extensão>`. A extensão sai do
  tipo pela tabela do framework (seção 8); um tipo sem extensão conhecida gera a chave sem extensão. O nome que o
  cliente mandou nunca entra na chave. Ele é um metadado que o app guarda e usa no `Content-Disposition`.
- **Chave escolhida, só para criar.** `Put::at("reports/2026/12.pdf", body)` grava naquela chave se ela está livre.
  Se o objeto existe, ou se a chave tem uma linha na tabela (um envio em curso, um apagar na fila), o `put` devolve
  `StorageError::Exists`. Trocar o arquivo de uma referência é gravar uma chave nova, reclamá-la e chamar
  `delete_in` da antiga na mesma transação.
- **O tipo e a extensão andam juntos.** O tipo servido sai da extensão da chave (seção 8), igual no local e no S3.
  O `Put::at` com um `content_type` que não bate com a extensão recusa com `TypeMismatch`. Uma chave sem extensão
  só aceita `application/octet-stream`.
- **Tenant.** `state.storage.for_tenant(&scope)` devolve um `Storage` em que:
  - as chaves geradas ficam sob `tenants/<segmento>/`, e a chave do `Put::at` é relativa a esse prefixo;
  - toda chave lida, servida, confirmada ou apagada por ele precisa começar por `tenants/<segmento>/`, com a barra,
    senão `StorageError::OtherTenant`. Uma chave forjada de outro tenant não passa, e `acme` não lê `acme2`.
  - Como no cache, dá pânico com escopo sem tenant.
  - O segmento é o próprio id quando ele casa com `[a-z0-9][a-z0-9_-]{0,63}` (UUIDs em minúsculas, slugs). Qualquer
    outro id vira `h.` seguido dos 32 primeiros caracteres hex do SHA-256 dele. A forma com hash cabe no formato,
    tem tamanho fixo e não revela o id. Ela não colide com um id simples, que não tem `.`, nem com outro id que só
    difere na caixa.
- O isolamento no bucket é por convenção de prefixo. A RLS do Postgres não alcança o S3.

### 3. Gravar no servidor: `put` e o `Pending`

```rust
pub struct Put { .. }
impl Put {
    pub fn new(folder: &str, body: impl Into<Body>) -> Self;   // chave nova sob `folder`
    pub fn at(key: &str, body: impl Into<Body>) -> Self;       // chave escolhida, que precisa estar livre
    pub fn content_type(self, mime: &str) -> Self;             // padrão: o da extensão, ou octet-stream
    pub fn filename(self, name: &str) -> Self;                 // metadado, limpo
    pub fn max_bytes(self, n: u64) -> Self;                    // padrão: storage.max_file_mb
}

// `From<Bytes>`, `From<Vec<u8>>` e `From<&'static [u8]>`, mais construtores para o resto.
impl Body {
    pub fn stream(s: impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static) -> Self;
    pub fn reader(r: impl AsyncRead + Send + 'static) -> Self;
    pub fn file(path: impl Into<PathBuf>) -> Self;
}

impl Storage {
    pub async fn put(&self, put: Put) -> Result<Pending, StorageError>;
}
```

- O tipo é normalizado antes de tudo: `tipo/subtipo` em minúsculas, sem parâmetros, na gramática de token.
  `image/x-icon` vira `image/vnd.microsoft.icon`.
- **A ordem:**
  1. confere a chave, o tipo contra a extensão e o tamanho declarado;
  2. grava a linha pendente pela pool dos serviços, fora da transação do chamador. Uma linha da mesma chave já na
     tabela dá `Exists`;
  3. grava o objeto e confere os bytes dos tipos que podem sair inline (seção 13).
  - Se o processo cai entre (2) e (3), a linha aponta para um objeto que não existe, e a manutenção a apaga sem
    erro.
- **A pool.** No Postgres, a linha vai pela pool dos serviços, com `lock_timeout` de 2 s, e não pela pool do app:
  um handler com `state.db.begin()` aberto não disputa conexão com o `put`. No SQLite, a conexão é uma só. O `put`
  espera por ela até 1 s e, se uma transação do chamador a segura, devolve `StorageError::Busy`
  (`on SQLite, store files before db.begin()`). O `put` vem antes do `begin()`, e o guia mostra essa ordem.
- **Em stream.** O `put` conta os bytes e calcula o SHA-256 enquanto grava. Passou de `max_bytes`: aborta, apaga o
  que gravou e a linha, e devolve `StorageError::TooLarge`. Num corpo que vem do cliente (o `Form`, o `PUT` local),
  uma leitura parada por mais de `read_idle_secs` aborta do mesmo jeito.
- **Erro no meio.** O `put` apaga o que gravou e a linha. Se o apagar falha, a linha fica (com o `upload_id`, no
  S3), e a manutenção termina o serviço.
- **No S3** o corpo é lido em pedaços de `part_mb`:
  - se o stream acaba antes de encher o primeiro, sai um `PutObject` só;
  - senão, `CreateMultipartUpload`, um `UploadPart` por pedaço e `CompleteMultipartUpload`. O `UploadId` vai para a
    linha logo depois do `Create`, para a manutenção abortar o envio de um processo que caiu.
  - Um `max_bytes` acima de `part_mb` × 10 000 recusa antes de começar (o S3 aceita até 10 000 partes).
  - As partes saem uma de cada vez. A memória de cada pedaço vem de um semáforo do processo
    (`upload_memory_mb`). Sem vaga, o `put` espera e para de ler o cliente, em vez de alocar.
  - Cada pedaço é assinado com o SHA-256 dele, e o S3 confere a integridade. Nenhum cabeçalho de checksum CRC é
    mandado.
  - O `Put::at` manda `If-None-Match: *` no `PutObject` e no `CompleteMultipartUpload`: a chave ocupada dá 412, que
    vira `Exists`.
  - O objeto é gravado com os cabeçalhos de servir (seção 8).
- **No disco local** o arquivo é escrito em `<root>/.rwfw-tmp/<uuid>`, com `sync_all` no fim, e ligado ao lugar
  com `link`, que falha se o destino existe (`Exists`). Depois vêm o `sync_all` da pasta de destino (e das pastas
  criadas) e a remoção do temporário. Um leitor nunca vê um arquivo pela metade, e depois de uma queda a linha
  comitada do app aponta para um arquivo inteiro.
- O `Pending` tem `key()`, `locator()`, `size()`, `content_type()`, `sha256()` e `filename()`, e dois destinos:
  - `claim_in(&conn) -> Result<StoredFile>`: reclama na transação do chamador (seção 4);
  - `discard() -> Result<()>`: apaga o objeto e a linha agora.
- O `Pending` é `#[must_use]`. Solto sem reclamar, ele dispara o `discard` numa tarefa em segundo plano, como melhor
  esforço, e a linha cobre o que falhar. A exceção é o `Pending` do `confirm` (seção 9): solto, ele deixa o envio
  como está, para o formulário ser reenviado com o mesmo token.

### 4. Os pendentes: `rwfw_storage_pending`, o `claim_in` e a manutenção

```sql
CREATE TABLE public.rwfw_storage_pending (
    id           uuid PRIMARY KEY,           -- v7; no SQLite, texto
    disk         text NOT NULL,
    key          text NOT NULL,              -- no 'delete_prefix', o prefixo, terminado em '/'
    kind         text NOT NULL,              -- 'put', 'ticket', 'delete' ou 'delete_prefix'
    tenant_id    text NOT NULL DEFAULT '',
    user_id      text,                       -- do bilhete
    upload_id    text,                       -- multipart do S3 em andamento
    byte_size    bigint,                     -- do bilhete: o tamanho declarado
    content_type text,                       -- do bilhete
    filename     text,                       -- do bilhete
    cursor       text,                       -- do 'delete_prefix': a última chave apagada
    attempts     integer NOT NULL DEFAULT 0,
    last_error   text,
    created_at   timestamptz NOT NULL,
    expires_at   timestamptz NOT NULL,
    sweeping_at  timestamptz,
    UNIQUE (disk, key)
);
CREATE INDEX rwfw_storage_pending_expires ON public.rwfw_storage_pending (expires_at);
CREATE INDEX rwfw_storage_pending_tickets ON public.rwfw_storage_pending (user_id) WHERE kind = 'ticket';

CREATE TABLE public.rwfw_storage_disks (    -- a identidade do disco local (seção 15)
    disk       text PRIMARY KEY,
    local_id   uuid NOT NULL,
    created_at timestamptz NOT NULL
);
```

- Quatro arquivos de migração, como no R26 (`.sql`, `.sqlite.sql` e os dois `down`), registrados no
  `migration/mod.rs`. No SQLite os tempos e o `uuid` são texto, como em `notifications/database.rs:145-151`. As
  duas tabelas entram no `QUEUE_TABLES` do guarda de tenant (`testing/tenant_guard.rs:46-57`), com o porquê: quem
  grava é o framework, e a manutenção trabalha entre tenants. O boot sonda as tabelas, como o `notify.probe()`.
- **O relógio e as travas.** Os statements do storage usam o `Store` dos serviços. O `{agora}` é o do banco no
  Postgres (o do teste quando ele é controlado), e no SQLite o do app, pelo `Sql::time`. Assim, web e worker
  comparam pelo mesmo relógio. No Postgres, cada statement leva `lock_timeout` de 2 s. Um `Put::at` na chave que o
  próprio pedido acabou de reclamar, numa transação ainda aberta, falha em 2 s em vez de esperar para sempre.
- **`claim_in(&conn)`** aceita as mesmas conexões do `enqueue_in` (`ScopedDb`, `ScopedTransaction`,
  `DatabaseTransaction`, a pool, `EventDb`), por um trait selado do storage com mensagem de erro própria. Faz
  `DELETE FROM public.rwfw_storage_pending WHERE id = $1 AND sweeping_at IS NULL AND expires_at > {agora}`.
  - Uma linha apagada: devolve o `StoredFile`.
  - Nenhuma: `StorageError::NotPending`. A linha já foi reclamada, venceu ou está sendo varrida. O app não pode
    guardar a referência.
  - **Dentro de uma transação**, a linha volta se ela desfaz. Fora dela (a pool, ou o `ScopedDb` do SQLite, que
    comita cada statement), o `claim_in` comita na hora. Se o `INSERT` do app falha depois, o objeto fica sem linha
    nenhuma: bytes perdidos no bucket, nunca um arquivo do app apagado. O guia mostra sempre o `db.begin()`.
- O `StoredFile` tem `disk()`, `key()`, `locator()`, `size()`, `content_type()`, `sha256()` (`None` no upload
  direto) e `filename()`. O app guarda o que precisar.
- **A manutenção** roda no laço do worker, ao lado da do e-mail e da das notificações. O `app.jobs().maintain()` e
  o `app.storage().sweep()` chamam a mesma função.
  1. Num statement, marca até 100 linhas com trabalho: as `delete` e `delete_prefix`, e as outras vencidas
     (`expires_at <= {agora}`), desde que sem marca ou com marca de mais de 10 minutos. No Postgres, com
     `FOR UPDATE SKIP LOCKED`. A marca é `sweeping_at = {agora}` e `attempts + 1`.
  2. Fora de transação, processa até 8 linhas por vez. Cada chamada ao provedor tem prazo de 5 s e nenhuma
     retentativa. Por tipo de linha:
     - `put`: aborta o `upload_id`, se houver, e apaga o objeto. Num disco S3, uma linha `put` sem `upload_id`
       também faz `ListMultipartUploads` com o prefixo da chave e aborta o que achar, porque o processo pode ter
       caído entre o `Create` e a gravação do `UploadId`;
     - `ticket` e `delete`: apaga o objeto;
     - `delete_prefix`: lista até 1000 chaves depois do `cursor`, apaga cada uma e grava o `cursor`. A linha só sai
       quando a lista volta vazia.
     - O "não existe" conta como feito.
  3. Apaga as linhas feitas. As que falharam ganham o `last_error`, ficam marcadas e voltam em 10 minutos. Nenhuma
     linha desiste: o `/health` mostra as que falham (seção 16).
  - A rodada repete lotes até o teto de 10 s e, no fim, tira a marca do que marcou e não processou.
  - Um `info` por rodada, por disco, com os apagados, os "não existe" e as falhas. Uma linha de um disco que saiu
    da config dá um aviso por rodada e aparece no `/health`.
  - No disco local, a rodada também apaga os arquivos de `.rwfw-tmp` com mais de `pending_hours`.
  - **A marca é a fronteira entre reclamar e varrer.** Uma linha reclamada numa transação ainda aberta está travada,
    e o `SKIP LOCKED` a pula. Uma linha já marcada não é mais reclamada, porque o `claim_in` exige
    `sweeping_at IS NULL`.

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

- O `Metadata` tem `size`, `content_type`, `etag` e `last_modified`. No local, o `content_type` é o da extensão, e o
  `etag` sai do tamanho, do mtime e do inode.
- O `Object` tem o `Metadata` e o corpo, com `into_stream()` e `bytes(max)`. O `bytes(max)` recusa acima de `max`.
- O `list` devolve até 1000 entradas em ordem de bytes da chave, como o S3, e a chave para continuar.
  - No local, uma pasta conta como `nome/` na ordem dos irmãos. Por isso `a.c` vem antes de `a/b`, como no S3.
  - O `list` local pula os nomes que começam por `.` e tem teto de 5 s: devolve o que achou e a chave para
    continuar.
- **`KeyConflict`.** No local e no `memory`, uma chave não pode ser pasta de outra (`a` e `a/b`). O S3 aceita as
  duas. O `memory` recusa como o local, para os testes acharem o problema.
- Um arquivo do storage vira anexo de e-mail no `context` do Mailable:
  `ctx.attach(nome, tipo, state.storage.get(key).await?.bytes(limite).await?)`. O limite do e-mail continua
  valendo (`mail.max_attachments_mb`).

### 6. Apagar

- **`storage.delete_in(&tx, key)`** é o jeito normal. Grava uma linha `delete` com `expires_at = {agora}` na
  transação do chamador (`ON CONFLICT (disk, key) DO NOTHING`). Depois do commit, a manutenção apaga o objeto, em
  segundos, e tenta até conseguir. Se a transação desfaz, nada é apagado.
  - **Só em transação.** A pool e o `ScopedDb` do SQLite recusam com `StorageError::NeedsTransaction`. Fora de
    transação, a linha comitaria antes do `DELETE` do app, e um `DELETE` que falhasse depois deixaria a linha do app
    apontando para um arquivo apagado.
  - A chave inteira vai na linha. Não há teto de fila (a primeira versão usava um job, cuja chave `unique` tem 200
    bytes).
- **`storage.delete(key)`** apaga agora, fora de qualquer transação. É para ferramentas e testes. O "não existe"
  conta como feito.
- **`storage.delete_prefix_in(&tx, prefix)`** e **`storage.for_tenant(&scope).delete_all_in(&tx)`** apagam tudo
  sob um prefixo (terminado em `/`), em lotes, pela manutenção (seção 4). É o caminho para excluir os dados de um
  tenant ou de um usuário.
- Apagar a linha do app e o objeto juntos é sempre `delete_in` na mesma transação. Um `ON DELETE CASCADE` do app
  não alcança o storage: o app chama um `delete_in` por referência, e o guia mostra como.
- O guia avisa que apagar não alcança as versões antigas de um bucket com versionamento, as cópias de backup nem o
  cache de um CDN no `public_url`.

### 7. Servir: a URL assinada e o `respond`

```rust
impl Storage {
    pub fn url(&self, key: &str, serve: Serve) -> Result<String, StorageError>;
    pub fn public_url(&self, key: &str) -> Result<String, StorageError>;
    pub async fn respond(&self, key: &str, serve: Serve, request: &HeaderMap) -> Result<Response, StorageError>;
}

Serve::default()                     // attachment, sem nome na URL: o navegador usa o fim da chave
Serve::attachment("relatorio.pdf")   // download com esse nome
Serve::inline()                      // inline se o tipo deixa (seção 8); senão, attachment
Serve::trusted()                     // arquivo do próprio app: o tipo da chave, sem forçar attachment (seção 8)
    .minutes(15)                     // a validade máxima, no lugar do `url_minutes`
    .absolute()                      // disco local: com o `app.url` na frente (link num e-mail)
    .cache_public(max_age)           // só no `respond`
```

- **A validade.** Com `W` minutos (`url_minutes` ou `.minutes(W)`), a URL é assinada no instante `agora`
  arredondado para baixo em múltiplos de `W/2`, e vale `W` a partir dele. Ela vale então entre `W/2` e `W`, nunca
  mais que `W`, e é a mesma URL em todo render durante `W/2`. O navegador aproveita o cache entre páginas.
  - Como uma chave nunca muda de conteúdo (seção 2), guardar em cache pelo resto da validade é seguro.
  - No S3, o instante arredondado vai no `X-Amz-Date`, e a validade no `X-Amz-Expires`. O máximo é 7 dias, então
    `W` vai até 10 080 minutos.
  - O `url` não faz I/O: é só cálculo, e cabe num template.
- **No S3,** a URL é o GET pré-assinado do provedor, no host do `public_endpoint` quando há, já assinado com esse
  host. Leva `response-content-type` (o tipo da seção 8) e, quando o `Serve` pede, `response-content-disposition`,
  com `%20` e nunca `+`. O bucket é outra origem, então um arquivo malicioso servido lá não lê os cookies do app.
- **No disco local** (e no `memory`), a URL é `/__rwfw/storage/<disco>/<chave>?x=<expira>&d=<modo>&n=<nome>&s=<assinatura>`.
  - O `d` é `a` (attachment), `i` (inline) ou `t` (trusted). O `n` só aparece com `Serve::attachment(nome)`. O
    guia avisa que o nome vai na URL e, com ela, para o histórico e os logs.
  - A assinatura é o HMAC-SHA256 com a subchave da seção 1, em base64url sem `=`, sobre o texto
    `GET\n<disco>\n<chave>\n<x>\n<d>\n<n>`. Nenhum campo aceita `\n`.
  - Usa o relógio do app, e o `app.travel` dos testes vence a URL.
  - A rota confere a assinatura primeiro, em tempo constante, e o prazo depois. Assinatura errada dá 404.
    Assinatura certa e vencida dá 410, com o texto "o link venceu; recarregue a página". Isso não revela nada,
    porque só quem recebeu o link chega ali.
  - O `HEAD` confere como `GET` (o axum o manda ao handler do `GET`).
  - Trocar o `secret_key` invalida as URLs ainda válidas.
- **A rota** `GET /__rwfw/storage/{disco}/{*chave}` só existe com a seção `storage`. Ela serve em stream, escrita à
  mão porque o `ServeFile` do tower-http não confere assinatura, não põe o `Content-Disposition` e não lê o
  `memory`:
  - um `Range` de um intervalo só (`bytes=a-b`, `a-`, `-n`), com 206 e `Content-Range`; vários intervalos, ou
    `If-Range`, dão a resposta inteira;
  - `ETag` e `If-None-Match`, com 304;
  - `Cache-Control: private, max-age=<o que falta da validade>`;
  - os cabeçalhos da seção 8.
  - O prefixo `/__rwfw/storage/` entra no `is_static` do CSRF (`csrf.rs:152-157`): o `PUT` do bilhete fica isento,
    e nenhum arquivo servido ganha `Set-Cookie`.
- **`respond`** serve pelo app, depois de o handler checar o acesso a cada pedido, como os documentos cifrados do
  vizzita.
  - Lê os cabeçalhos do pedido para o `Range` e o `If-None-Match`.
  - No S3, faz o GET e repassa em stream, com o `Content-Length`. O prazo é de conexão e de leitura sem progresso,
    sem prazo total, para não cortar um download grande.
  - `Cache-Control: private, no-cache` por padrão; `.cache_public(max_age)` troca por `public, max-age=..`.
- **`public_url`** só funciona num disco com `public_url` na config: devolve `<public_url>/<chave>`, sem
  assinatura. Sem a opção, `StorageError::NotPublic`. É para avatar e imagem pública atrás de um CDN, com o bucket
  público configurado pelo operador. O guia avisa:
  - um disco público expõe todo objeto dele a quem souber a chave, então só vai para lá o que é público;
  - o `public_url` deve ficar num domínio registrável separado do app, e não num subdomínio irmão, porque um
    arquivo do usuário servido lá poderia gravar cookies no domínio do app.

### 8. Os cabeçalhos do arquivo servido

**O tipo servido** sai da extensão da chave, pela tabela do framework: os tipos inline e os binários abaixo, e o
`mime_guess` (já no lock) para o resto. Uma chave sem extensão, ou com extensão desconhecida, sai como
`application/octet-stream`.

- **Tipos inline** (a lista do Rails): `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/avif`,
  `image/bmp`, `image/tiff`, `image/vnd.microsoft.icon`, `image/vnd.adobe.photoshop`, `application/pdf`. O
  `Serve::inline()` e o `Serve::trusted()` servem esses tipos inline.
- **Tipos servidos como binário:** a lista do Rails (`text/html`, `image/svg+xml`, `text/xml`, `application/xml`,
  `application/xhtml+xml`, `application/mathml+xml`, `text/cache-manifest`, `application/postscript`,
  `application/x-shockwave-flash`) mais `application/javascript` e `text/javascript`. Saem como
  `application/octet-stream` e `attachment`, qualquer que seja o `Serve`, o `trusted` inclusive.
- **O resto** sai com o tipo e `attachment`. Com `Serve::trusted()`, sai com o tipo e sem `attachment`: é para
  arquivo que o próprio app produziu, como o `.xpi` do coffrebox (`application/x-xpinstall`).
- **Gravado no objeto.** No S3, o `put` e o `PUT` do bilhete gravam no objeto o `Content-Type` servido (o
  `octet-stream`, para os binários) e `Content-Disposition: attachment` para todo tipo fora da lista inline. Assim
  o `public_url`, um CDN e um provedor que ignore os parâmetros `response-*` servem do jeito seguro.
- `Content-Disposition` com `filename="<ASCII>"` e `filename*=UTF-8''<percent-encoded>` (RFC 6266). O nome é limpo:
  sem caminho, sem caractere de controle, sem os caracteres Unicode de formato, linha e parágrafo (as categorias
  `Cf`, `Zl` e `Zp`, que incluem os de direção), sem aspas nem barra invertida, até 255 bytes.
- `X-Content-Type-Options: nosniff`.
- `Content-Security-Policy: default-src 'none'; sandbox`, no lugar da CSP do app. A camada de segurança respeita o
  cabeçalho que o handler põe (`security.rs:3-4`), e o `csp_layer` do import map pula resposta que não é HTML
  (`assets/importmap.rs:540-544`).
- Valem para a rota do disco local e para o `respond`. No S3, só o tipo e o `Content-Disposition` passam, pelo que
  foi gravado e pela query assinada.

### 9. Upload direto: o bilhete e o `confirm`

O app escreve a rota que emite o bilhete. Ela decide quem pode enviar, para onde e o quê:

```rust
#[post("/posts/uploads")]
async fn ticket(State(state): State<AppState>, scope: Scope, Json(req): Json<TicketRequest>)
    -> AppResult<Json<UploadTicket>>
{
    let ticket = state.storage
        .direct_upload(&scope, DirectUpload::new("covers", &req)
            .max_bytes(5 * 1024 * 1024)
            .content_types(["image/png", "image/jpeg", "image/webp"]))
        .await?;
    Ok(Json(ticket))
}
```

- O `TicketRequest` é o que o `<x-upload>` manda: `filename`, `content_type` e `byte_size`.
- **O `direct_upload`:**
  1. normaliza o tipo. Vazio ou `application/octet-stream`: deduz pela extensão do nome (o navegador manda vazio
     para extensões que o sistema não conhece);
  2. confere o tamanho contra o `max_bytes` e o teto de um `PUT` só (4,99 GiB), e o tipo contra a lista. O
     `image/*` cobre só as imagens da lista inline; o SVG só entra listado por extenso e sai sempre como binário.
     Recusa com `TooLarge` ou `TypeNotAllowed`;
  3. com usuário no escopo, recusa com `TooManyTickets` (429) quando ele já tem `open_tickets_per_user` bilhetes
     sem confirmar. Sem usuário, não há teto, e o guia manda pôr uma regra do `limits` na rota;
  4. gera a chave e grava a linha `ticket`, com o tamanho, o tipo, o nome, o `tenant_id` e o `user_id` do escopo,
     e `expires_at = {agora} + pending_hours`;
  5. devolve o `UploadTicket` (`Serialize` e `Deserialize`): `{ url, method: "PUT", headers, token, expires_at }`.
     A URL vale `ticket_minutes`.
- **A linha vive mais que a URL.** Um `PUT` que começa no fim da validade da URL e termina minutos depois ainda
  acha a linha. Nenhum objeto enviado fica sem linha.
- **A URL:**
  - **no S3**, o `PUT` pré-assinado, com estes cabeçalhos assinados: `content-type`, `content-disposition` (quando o
    tipo grava `attachment`), `if-none-match: *` e `content-length`. O `headers` do bilhete lista os três
    primeiros. O `content-length` fica de fora, porque o navegador o põe sozinho e recusa quem tenta pô-lo. O
    `if-none-match` faz o segundo envio na mesma URL dar 412: o objeto conferido não é trocado depois. O disco
    precisa de `direct_upload: true`;
  - **no disco local** e no `memory`, `PUT /__rwfw/storage/<disco>/<chave>?x=..&l=<tamanho>&c=<tipo>&s=..`,
    assinado sobre `PUT\n<disco>\n<chave>\n<x>\n<l>\n<c>`. A rota:
    - confere a assinatura e o prazo;
    - exige o `Content-Length` igual a `l` (sem ele, 411) e o `Content-Type` igual a `c`;
    - exige a linha `ticket` da chave, sem marca, e o arquivo ainda inexistente;
    - grava em stream com o teto `l` e o prazo de leitura parada;
    - antes do `link`, confere a linha de novo. Se ela sumiu ou foi marcada, apaga o temporário e responde 410;
    - responde 201.
- **O token** é `<id da linha>.<HMAC(subchave, "ticket:" + id)>`. Ele não dá acesso a nada sozinho: só aponta a
  linha.
- **`storage.confirm(&scope, &token) -> Result<Pending, StorageError>`**, no handler do formulário, antes do
  `db.begin()`:
  1. confere o HMAC do token. Errado: `InvalidTicket`;
  2. lê a linha pela pool, sem trava. Ausente, vencida ou marcada: `NotPending`. Outro tenant ou outro usuário que
     o do escopo: `InvalidTicket`. No `for_tenant`, uma chave fora do prefixo: `OtherTenant`;
  3. faz um `GET` com `Range: bytes=0-4095`. Ausente: `UploadMissing`. O tamanho total (do `Content-Range`)
     diferente do declarado: `UploadMismatch`. Um tipo inline cujos bytes não batem: `TypeMismatch` (seção 13);
  4. devolve um `Pending`, com `sha256()` vazio.
  - O app reclama com `pending.claim_in(&tx)`, como nos outros caminhos. É o único lugar em que o envio vira do
    app. A segunda reclamação do mesmo token dá `NotPending`.
  - Se o passo 3 falha, o `confirm` apaga o objeto, como melhor esforço, e deixa a linha. Enquanto a URL vale, o
    usuário pode enviar de novo. Quando a linha vence, a manutenção apaga o que houver.
  - Nenhuma trava fica segura durante a conversa com o S3, e o `confirm` não depende da transação do pedido.
  - O formulário que falha na validação do app depois do `claim_in` desfaz a transação, e a linha volta. O usuário
    reenvia o formulário com o mesmo token, sem reenviar o arquivo, enquanto a linha vale. Isso vale nos dois
    bancos.
- **Erros no formulário.** `.map_err(|e| e.field("cover"))?` transforma o erro num `AppError::Validation` daquele
  campo, e o formulário volta com a mensagem pelo caminho de sempre (redirect com `errors`). O
  `From<StorageError> for AppError` cobre o resto, com o status da tabela de mensagens.
- **CSRF:** a rota do bilhete é um `POST` JSON do app. Ela fica fora do CSRF pela regra de hoje (JSON), e o
  `<x-upload>` manda o `X-CSRF-Token` mesmo assim. O `PUT` da rota local fica isento pelo `is_static`: a assinatura
  da URL é a credencial, e um site de fora não a forja.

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
  - um `<output>` para a mensagem;
  - um `<noscript>` que avisa que o envio precisa de JavaScript.
  - Ele carrega o `upload.js` com `rwfw_asset('upload.js')`.
- **O `upload.js`** é um módulo escrito à mão, sem npm. Como o `bell.js`, deixa os ouvintes no `document`:
  `change`, e `submit` na fase de captura, para o Turbo ver o `defaultPrevented`. Assim ele continua ligado depois
  de uma visita do Turbo. Ao carregar, envia os inputs que já têm arquivo escolhido. Para cada arquivo:
  1. um arquivo vazio mostra a mensagem própria e para ali;
  2. faz `POST` JSON ao `url` com `filename`, `content_type` (`application/octet-stream` quando o navegador manda
     vazio) e `byte_size`, mais o `X-CSRF-Token` da meta ou do campo `_csrf` do formulário;
  3. manda o arquivo com `XMLHttpRequest` (o `upload.onprogress` é Baseline desde 2015; o `fetch` não dá progresso
     de envio), com o método e os cabeçalhos do bilhete, pulando qualquer cabeçalho proibido;
  4. num 2xx, põe o token no campo oculto e mostra o nome;
  5. num erro, mostra a mensagem no `<output>` e limpa o campo.
  - Se o `expires_at` do bilhete está perto e o envio ainda não começou, pede outro bilhete.
  - Enquanto envia, segura o submit do formulário e marca `aria-busy`. Se o usuário clicou em salvar, o
    formulário sai sozinho (`requestSubmit()`) quando o último envio termina.
  - Com `multiple`, faz um bilhete por arquivo e um campo oculto por token, com o mesmo `name`. Um arquivo que
    falha aparece com o erro, e o submit fica preso até o usuário tirá-lo ou mandar de novo. O `#[input]` lê os
    tokens como `Vec<String>`.
  - No `turbo:before-cache`, limpa o progresso e o `aria-busy`, para a página guardada em cache não voltar presa.
- **CSP.** Um disco `s3` com `direct_upload: true` põe no `connect-src` a origem da URL que o pré-assinado produz
  (virtual-host ou path-style, `public_endpoint` ou `endpoint`). A edição vai na string de
  `security.content_security_policy` antes de ela chegar ao `csp_layer` do import map (`app.rs:814`), lendo a
  config de antes da troca do harness. Em cada política separada por vírgula:
  - se há `connect-src`, a origem entra nele;
  - senão, se há `default-src`, nasce um `connect-src` com as fontes do `default-src` e a origem;
  - senão, nada muda.
  - Sem CSP, ou com os cabeçalhos de segurança desligados, nada muda. O disco local é a mesma origem e não muda
    nada.
  - O framework só mexe no `connect-src`. Mostrar no app uma prévia do bucket num `<iframe>` ou `<video>` pede o
    `frame-src` ou o `media-src`, que ficam com o app.
- **CORS.** O bucket precisa aceitar o `PUT` da origem do app, com `Content-Type`, `Content-Disposition` e
  `If-None-Match` em `AllowedHeaders`. O framework não configura o bucket. O guia traz o JSON pronto para AWS e R2,
  e, na AWS, a regra de ciclo de vida `AbortIncompleteMultipartUpload`.

### 11. Formulário pelo servidor: `storage::Form`

Para o cliente que manda o arquivo no corpo (um agente, o app móvel, o formulário sem JS):

```rust
#[post("/tickets")]
async fn create(State(state): State<AppState>, db: ScopedDb, form: storage::Form) -> AppResult<Redirect> {
    let storage = state.storage.for_tenant(db.scope());
    let mut form = form
        .read(&storage, Rules::new()
            .file("attachment", FileRule::new("tickets").max_mb(10).types(["application/pdf", "image/*"]).optional()))
        .await?;
    let input: TicketInput = form.parse()?;              // serde e validator, como o `#[input]`
    let tx = db.begin().await?;
    let ticket = Ticket::insert(&tx, &input).await?;
    if let Some(file) = form.take("attachment") {
        let file = file.claim_in(&tx).await?;
        Attachment::insert(&tx, ticket.id, file.locator()).await?;
    }
    tx.commit().await?;
    Ok(Redirect::to(..))
}
```

- O extrator lê o corpo com o `multer` 3, dependência nova (a etapa 5 precisa de rede para baixá-la). É o último
  extrator da assinatura, como o `Multipart` do axum.
- **O `read(storage, rules)`** percorre as partes em ordem:
  - um campo de texto vai para a memória, até 64 KiB cada e 1 MiB somados, lido em pedaços com o teto;
  - um arquivo com regra vai em stream para o storage, como um `put` (seção 3). O resultado é um `Pending`. Uma
    parte com `filename` ou `filename*` é arquivo;
  - um arquivo sem regra, ou acima do `max_count` da regra, é um erro daquele campo;
  - um arquivo vazio e sem nome num campo opcional (o `<input type=file>` sem escolha) é ignorado.
  - `form.take(nome)` devolve um `Option<Pending>`, e `form.take_all(nome)` devolve o `Vec<Pending>` de uma regra
    com `max_count` maior que 1.
- **Limites:**
  - o corpo inteiro até `storage.form_max_mb`, contado no stream (um corpo `chunked` não tem `Content-Length`);
  - um `Content-Length` acima do teto recusa com 413 antes de ler;
  - cada arquivo até o `max_mb` da regra, ou o `storage.max_file_mb`;
  - até 100 partes, contadas à mão (o `multer` não conta);
  - uma leitura parada por mais de `read_idle_secs` aborta.
- **Um erro de campo no meio** (o tamanho, o tipo pelos bytes, o `max_count`) descarta o que esse formulário já
  gravou. Depois, o `Form` lê e joga fora o resto do corpo, até o `form_max_mb`, e só então responde. Responder antes
  faria o hyper fechar a conexão com dados ainda chegando, e o navegador mostraria "conexão reiniciada" no lugar do
  formulário com o erro. Só dois casos respondem 413 sem ler o resto: o `Content-Length` acima do teto e o estouro
  do teto do corpo. O guia avisa que, nesses dois, o navegador pode mostrar um erro de conexão.
- **O formulário volta com o que foi digitado.** O `Form` põe os campos de texto que leu numa extensão da resposta,
  e as props compartilhadas os usam como `old`. O redirect usa o `Referer`, porque o `_back` de um multipart não é
  lido.
- **`form.parse::<T>()`**, com `T: DeserializeOwned + Validate`, recodifica os campos de texto em urlencoded e os lê
  com o `serde_html_form`, como o `#[input]`. Roda o `validator`, e os erros voltam como `AppError::Validation`. O
  `check` do `#[input]` não roda, porque pede as `Parts` do pedido, que o `Form` já consumiu.
- Um formulário que falha na validação do app depois do `read` pode chamar `form.discard().await`. Se não chamar,
  os `Pending` soltos se descartam sozinhos (seção 3).
- O `_method` de um corpo multipart não é lido (o `method_override` só lê urlencoded): um formulário com arquivo
  vai a uma rota `POST`. Para formulário de navegador, o caminho recomendado é o `<x-upload>`, que deixa o
  formulário urlencoded.
- O `DefaultBodyLimit` do axum não vale aqui: o extrator lê o corpo cru com o próprio teto.
- No SQLite, o `read` vem antes do `db.begin()`, como o `put`.

### 12. CSRF do formulário multipart

O `submitted_token` (`csrf.rs:107-130`) ganha um terceiro caminho. Sem o header, e com o corpo
`multipart/form-data` com um único parâmetro `boundary`:

1. lê o corpo em stream até o fim da primeira parte. Essa parte precisa terminar dentro dos primeiros 16 KiB do
   corpo. O teto é sobre a posição, e não sobre o que foi lido, porque o hyper entrega quadros de dezenas de KiB e o
   `TestRequest` entrega o corpo inteiro num quadro só;
2. o corpo começa pela primeira fronteira, sem preâmbulo. A primeira parte tem de ser
   `Content-Disposition: form-data; name="_csrf"`, sem `filename` nem `filename*`. O valor é o token;
3. devolve ao handler um corpo próprio, `Prefixed { prefix, inner }`, que entrega primeiro os bytes já lidos e
   depois o resto do stream. Ele soma o prefixo ao `size_hint` e repassa os quadros e os trailers. As extensões do
   pedido seguem pelo `Request::from_parts`, como hoje (`csrf.rs:129`).

- Qualquer falha dá 403, com a mensagem `CSRF token missing: put the _csrf field first in a multipart form`, sem ler
  o resto do corpo: o framework não gasta tempo com pedido sem token. As falhas são: a primeira parte não é o
  `_csrf`, ela termina depois dos 16 KiB, há preâmbulo, há `boundary` repetido, ou a leitura fica parada mais que
  `read_idle_secs`.
- O navegador manda as partes na ordem do documento. Os formulários gerados já põem o `_csrf` no topo.
- O header continua valendo e vem primeiro. O Turbo e o `<x-upload>` mandam o header.
- O parser aceita os nomes de cabeçalho em qualquer caixa, o `name` com ou sem aspas, e `\r\n` como separador.
  Qualquer outra coisa recusa. Um teste passa os mesmos corpos pelo leitor do CSRF e pelo `multer`, que precisam
  concordar.

### 13. O tipo pelos bytes

O framework confere os bytes dos tipos que podem sair inline (seção 8), em todos os caminhos: o `put` do servidor,
o `Form` e o `confirm`. Ele lê os primeiros 4 KiB:

| Tipo | Começo |
|---|---|
| `image/png` | `89 50 4E 47 0D 0A 1A 0A` |
| `image/jpeg` | `FF D8 FF` |
| `image/gif` | `GIF87a` ou `GIF89a` |
| `image/webp` | `RIFF` .. `WEBP` no byte 8 |
| `image/avif` | caixa `ftyp` no byte 4, com `avif` ou `avis` como marca principal ou na lista de marcas compatíveis |
| `image/bmp` | `BM` |
| `image/tiff` | `II*\0` ou `MM\0*` |
| `image/vnd.microsoft.icon` | `00 00 01 00` |
| `image/vnd.adobe.photoshop` | `8BPS` |
| `application/pdf` | `%PDF-` nos primeiros 1024 bytes |

- Um arquivo declarado com um desses tipos cujos bytes não batem é recusado com `TypeMismatch`. Um arquivo vazio
  tem mensagem própria.
- Os outros tipos são aceitos como declarados e saem como `attachment`.
- A assinatura de 2 bytes do BMP é fraca. Ela basta porque o que o BMP abre é só o navegador mostrando uma imagem,
  sem script.
- A tabela é do framework, sem crate nova.

### 14. O cliente S3

Um módulo `storage/s3/` atrás da feature `s3`:

```toml
s3 = ["dep:aws-sigv4", "dep:aws-credential-types", "dep:aws-smithy-runtime-api", "dep:quick-xml", "reqwest/stream"]
```

O `quick-xml` entra com a feature `serialize`. As três primeiras são as mesmas do `ses`.

- **Operações:** `PutObject`, `CreateMultipartUpload`, `UploadPart`, `CompleteMultipartUpload`,
  `AbortMultipartUpload`, `ListMultipartUploads`, `GetObject` (com `Range`), `HeadObject`, `DeleteObject`,
  `ListObjectsV2`, e o pré-assinado de `GetObject` e `PutObject`.
- **Assinatura:** o `aws-sigv4` 1.7 com as `SigningSettings` do S3:
  - `payload_checksum_kind: XAmzSha256`;
  - `uri_path_normalization_mode: Disabled`;
  - `percent_encoding_mode: Single`.
  - Os pedidos do servidor vão assinados nos headers. Cada parte vai com o SHA-256 que o `put` já calculou
    (`SignableBody::Precomputed`), e o `GET` vai com `UNSIGNED-PAYLOAD`.
  - O pré-assinado vai na query, com `UNSIGNED-PAYLOAD`. Os cabeçalhos passados entram no `X-Amz-SignedHeaders`
    junto com o `host`.
  - O host entra na assinatura, então a URL do navegador já é assinada com o host do `public_endpoint`. Trocar o
    host depois invalida a URL.
  - A query sai com `%20`, nunca com `+`. O assinador relê a query como formulário e trocaria o `+` por espaço, e o
    S3 não.
  - O relógio é o do sistema, como no SES. O arredondamento da validade (seção 7) usa o relógio do app só para
    escolher o instante.
- **Endereço:** virtual-host (`https://<bucket>.s3.<região>.amazonaws.com/<chave>`) sem `endpoint`; path-style
  (`<endpoint>/<bucket>/<chave>`) com `endpoint`, a menos que `path_style: false`. Um bucket com `.` sempre usa
  path-style.
- **`public_endpoint`** é o nome externo do mesmo servidor S3 (o caso do vizzita, com o MinIO atrás de um proxy):
  o mesmo `Host` precisa chegar a ele. Ele muda só o host das URLs pré-assinadas, e o servidor continua falando com
  o `endpoint`. Não é CDN: o CDN é o `public_url`. No R2, a URL pré-assinada não funciona em domínio próprio, e o
  boot recusa o `public_endpoint` com um `endpoint` do R2.
- **R2:** `region: auto`. Partes do mesmo tamanho, menos a última, o que o `part_mb` fixo já cumpre. Nada de POST
  com política, nem ACL. O desenho não manda nenhum checksum CRC. A quebra de 2025 veio do CRC32 padrão do SDK da
  AWS, que o R2 passou a aceitar depois.
- **XML:** o `quick-xml` lê `InitiateMultipartUploadResult`, `CompleteMultipartUploadResult`,
  `ListMultipartUploadsResult`, `ListBucketResult` e `Error`, com o `xmlns`. O `CompleteMultipartUpload` pode
  responder 200 com um `Error` no corpo, e o cliente trata isso como erro. Ele também pode mandar espaços em branco
  enquanto junta as partes, e o parser os pula antes do XML.
- **Erros:** 404 e `NoSuchKey` viram `NotFound`. 412 de um `If-None-Match` vira `Exists`. O resto vira
  `StorageError::Provider { status, code, message }`, sem a URL assinada no texto.
- **Retentativas:** `GET`, `HEAD`, `DELETE`, `List`, `PutObject` e `UploadPart` (o pedaço está na memória) tentam de
  novo até 3 vezes em 5xx, 429 e erro de conexão, com espera de 200 ms e 800 ms. O `Complete` repetido que volta
  `NoSuchUpload` confere com `HEAD` se o objeto existe com o tamanho certo. A manutenção não repete (seção 4).
- **Prazos:**
  - conexão em 5 s;
  - pedido em `timeout_secs` mais 1 s por MiB do corpo;
  - `Complete` em `timeout_secs` × 2 mais 1 s por 100 MiB do objeto, até 15 minutos;
  - `GET` em stream: conexão e leitura sem progresso por `timeout_secs`, sem prazo total;
  - na manutenção, 5 s por chamada.
- **Sem orçamento de saída.** O `budgets` faz uma ida ao banco por chamada, e o storage chama no caminho da
  requisição. O disjuntor fica para quando alguém precisar.
- **Credenciais:** as duas variáveis, lidas uma vez no boot. Credencial temporária, perfil e role da AWS ficam fora,
  como no SES.
- **Vetores de teste:** copiados das páginas da documentação da AWS na implementação (o exemplo de GET
  pré-assinado do `examplebucket`, por exemplo), conferidos contra a página e nunca escritos de memória. A suíte do
  `aws-sigv4` não serve, porque não é do S3.

### 15. O disco local

- **O `root`** é resolvido uma vez no boot para um caminho absoluto (um relativo parte do diretório de trabalho do
  processo), seguindo os links dele, e vai para o log em `info`. É criado com `0700` se não existe, e os arquivos
  ficam `0600`. O boot cria e apaga um arquivo de teste nele.
- **A camada do contêiner.** Em produção, no Linux, o boot acha a montagem do `root` em `/proc/self/mountinfo`.
  Numa `overlay` (a camada gravável do contêiner), recusa com "o disco `files` está na camada do contêiner: os
  arquivos somem no próximo deploy; monte um volume em <caminho>", a menos que o disco tenha `ephemeral: true`.
- **A identidade do disco.** Web, worker e réplicas precisam ver a mesma pasta. Sem isso, o arquivo que o worker
  exporta dá 404 na web, e a manutenção "apaga" no disco dela um arquivo que só existe no outro.
  - No primeiro boot, o processo cria `<root>/.rwfw-disk` com um UUID (criação exclusiva) e grava o mesmo UUID em
    `rwfw_storage_disks`.
  - Nos boots seguintes, ele confere os dois. Se a pasta tem um UUID e a tabela outro, ou se a tabela tem o disco e
    a pasta não tem o arquivo, o boot de produção recusa com "o disco `files` deste processo não é o mesmo dos
    outros: monte o mesmo volume em todos os papéis e réplicas". A mensagem diz também como adotar uma pasta nova
    de propósito (apagar a linha do disco). Fora de produção, só avisa e adota.
  - Se a pasta tem o arquivo e a tabela não tem o disco (um banco novo), o boot grava a linha.
- **O caminho.** A chave vira caminho sob o `root` depois da checagem da seção 2. Nenhum componente abaixo do `root`
  pode ser link simbólico: o caminho é conferido parte por parte, sem `canonicalize`, que exige o arquivo. O Rails
  teve um CVE de path traversal no disco dele em 2026 (CVE-2026-33195).
- **A escrita** vai para `<root>/.rwfw-tmp/` e é ligada ao lugar com `link`, que nunca sobrescreve, com `sync_all`
  no arquivo e nas pastas (seção 3). Um `link` entre dispositivos (`EXDEV`, uma montagem abaixo do `root`) vira um
  erro claro.
- **Caixa.** Num disco que não distingue maiúsculas (o padrão do macOS), duas chaves que só diferem na caixa dão
  `Exists` na segunda, sem perda, porque a chave não é sobrescrita. O guia avisa.
- O `list` pula o `.rwfw-tmp` e o `.rwfw-disk`.
- **No contêiner,** o `root` precisa de um volume, o mesmo para web e worker. O `compose.yaml` gerado traz o volume
  comentado, montado no mesmo `root` do `production.yaml` gerado.
- **O desktop** serve por HTTP no loopback (`rwfw-tauri/src/lib.rs:146`), então a rota `/__rwfw/storage/` funciona
  lá como no servidor. O `root` segue a config do app, como o arquivo do SQLite.

### 16. Limpeza, saúde e o comando de conferência

- A manutenção (seção 4) entra no laço do worker (`jobs/worker.rs:691-708`) e no `app.jobs().maintain()`
  (`testing/jobs.rs:170-186`).
- O `/health` ganha `storage`, só com a seção:
  - os discos, com o driver;
  - os pendentes vencidos (`expired`), com a idade do mais velho (`oldest_secs`);
  - as linhas que falham (`failing`), com a idade da mais velha;
  - o último erro do provedor por disco, guardado no processo, como o `failing` do cache;
  - os discos que saíram da config e ainda têm linhas.
  - As contagens do e-mail, das notificações e do storage passam a rodar juntas (`tokio::join!`), com o prazo de
    2 s cada. Uma depois da outra, somariam 6 s.
- Sem a tabela (a migração não rodou), o `put`, o `direct_upload` e o `Form` devolvem `StorageError::Database`
  com a mensagem que manda rodar `migrate`. O boot avisa, como o do R26.
- **`rwfw storage:check [disco]`** (no app, `__rwfw storage:check`) fala com o provedor:
  - grava, lê e apaga um objeto de prova em `rwfw-check/<uuid>.txt`;
  - no S3, faz `HEAD` do bucket e, com `direct_upload`, o preflight CORS do `PUT` a partir da origem do `app.url`;
  - no local, confere também a identidade do disco.
  - Uma credencial sem permissão de apagar, ou um CORS errado, aparece aqui, e não no primeiro upload de um
    usuário.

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
    app.storage().assert_stored(&post.cover).await;
    app.storage().assert_no_pending().await;
}
```

- Os testes têm storage quando a config tem a seção, e cada disco vira `memory`.
- **`app.storage()`** devolve `TestStorage`:
  - `files(disk)`: as chaves gravadas, com tamanho e tipo;
  - `bytes(key)`;
  - `assert_stored(key)` e `assert_missing(key)`;
  - `pending()` e `assert_no_pending()`;
  - `upload(&ticket, bytes)`, que faz o `PUT` do bilhete contra a rota do framework, com `Content-Length`;
  - `sweep()`, que roda a manutenção com o relógio do app. Com `app.travel(..)`, apaga o que venceu e o que foi
    apagado com `delete_in`;
  - `fail_next(op)`, que faz a próxima operação falhar.
- **`TestRequest::multipart(..)`:**
  `app.post("/tickets").multipart(Multipart::new().text("title", "x").file("attachment", "a.pdf", "application/pdf", bytes))`.
  - Põe o `Content-Length`.
  - Por padrão manda o header de CSRF, como o Turbo.
  - `.csrf_in_body()` gera o token no jar, como o caminho do header faz, põe o `_csrf` como primeira parte e não
    manda o header, como o formulário sem JS.
- **As URLs funcionam nos testes:** a URL de um disco `memory` é a rota do framework, e `app.get(url)` a segue.
- **Os testes do framework** montam o `Storage` direto quando precisam de outro driver, porque sob o harness todo
  disco vira `memory`:
  - o `local` com uma pasta temporária;
  - o `s3` contra um stub com `testing::serve`, que fala o protocolo e confere os cabeçalhos, e um banco do
    `testing::database`, como os testes do SES fazem com o transporte (`mail/transport/ses_tests.rs:161-165`).
  - A assinatura tem testes com os vetores da documentação da AWS.
  - Um teste de contrato contra um provedor de verdade roda quando `RWFW_S3_TEST_ENDPOINT` e as credenciais estão
    no ambiente, fora do gate.

### 18. Dogfood

- **A config do demo** ganha a seção `storage` com um disco `local`.
- **A exportação do demo** grava o CSV no disco padrão. O job faz `put`, abre a transação e chama `claim_in`. A
  página da exportação dá o link com `storage.url(.., Serve::attachment("export-<data>.csv"))`. A notificação do
  R26 continua apontando para a página.
- **`/demo/files`**, com a tabela `demo_files` (localizador, nome, tamanho, tipo, data):
  - um formulário `multipart` com `data-turbo="false"`, pelo `storage::Form`, que exercita o CSRF da primeira parte;
  - um `<x-upload>` com progresso;
  - a lista com o link assinado e o botão de apagar, que faz `delete_in` na transação.
- **e2e no Chromium:**
  - escolher o arquivo pelo CDP (`DOM.setFileInputFiles`), ver o progresso, salvar, abrir o link e comparar os
    bytes;
  - o formulário sem Turbo;
  - um arquivo grande demais no formulário sem Turbo volta com o erro do campo, sem "conexão reiniciada";
  - o link vencido com `travel` mostra o 410;
  - um PDF inline abre com a CSP `sandbox` (seção 8 e "O que fica aberto").

### 19. Documentação, CLI e exports

- `docs/STORAGE.md` (e o link em `crates/rwfw-core/docs/`), no `rwfw docs storage`. O teste de tópicos do
  `docs.rs` ganha o tópico.
- A skill `rwfw-storage`, e o bloco do agente com a regra: "objeto novo é reclamado com `claim_in` na transação;
  apagar é `delete_in` na transação; uma chave não muda de conteúdo; o app guarda o localizador".
- O `rwfw new app`:
  - `/storage/` no `.gitignore`;
  - a seção `storage:` comentada no `config/default.yaml`, com um disco `local`;
  - a troca comentada no `production.yaml`;
  - o volume comentado no `compose.yaml`, no mesmo `root`.
  - Nenhum serviço S3 no `compose.dev.yaml`.
- A CLI: `rwfw storage:check`.
- Exports: `rwfw_core::storage::{Storage, Put, Body, Pending, StoredFile, Serve, DirectUpload, TicketRequest,
  UploadTicket, Form, Rules, FileRule, Metadata, Object, Listing, ByteRange, StorageError}`.
- UPGRADING e CHANGELOG da 0.1.0-alpha.29, com o passo a passo para ligar o storage: a seção, o `migrate`, o
  volume, o `.gitignore` e, para o upload direto, o CORS do bucket.

## Mensagens

| Erro | Quando | HTTP padrão |
|---|---|---|
| `NotConfigured` | Sem a seção `storage` | 500 |
| `UnknownDisk` | `storage.disk("x")` ou um localizador sem o disco | 500 |
| `InvalidKey` | A chave fora do formato | 500 |
| `KeyConflict` | No local e no `memory`, a chave é pasta de outra, ou o contrário | 500 |
| `Exists` | O `Put::at` numa chave ocupada | 409 |
| `NeedsTransaction` | O `delete_in` fora de transação | 500 |
| `Busy` | No SQLite, o `put` com a conexão presa numa transação | 500 |
| `OtherTenant` | A chave fora do prefixo do `for_tenant` | 404 |
| `NotFound` | O objeto não existe | 404 |
| `NotPublic` | `public_url` num disco sem a opção | 500 |
| `TooLarge` | Acima do teto | 422 no campo; 422 JSON na rota do bilhete; 413 para o corpo acima do teto |
| `TypeNotAllowed` | O tipo fora da lista | 422 no campo |
| `TypeMismatch` | Os bytes, ou a extensão, não batem com o tipo | 422 no campo |
| `NotPending` | O pendente já reclamado, vencido ou sendo varrido | 422 no campo |
| `InvalidTicket` | O token com HMAC errado, ou de outro usuário ou tenant | 422 no campo |
| `UploadMissing`, `UploadMismatch` | A confirmação não achou o objeto, ou o tamanho difere | 422 no campo |
| `TooManyTickets` | Bilhetes demais sem confirmar | 429 |
| `Provider` | O S3 respondeu erro | 502 |
| `Io`, `Database` | Disco ou banco | 500 |

A rota do bilhete responde os erros como JSON `{errors: {file: [..]}}`, que o `<x-upload>` mostra.

## Onde o código mora

- `crates/rwfw-core/src/storage/`:
  - `mod.rs`: `Storage`, `for_tenant`, `disk`, o localizador;
  - `config.rs`;
  - `boot.rs`: as checagens, o `resolve_key`, a camada do contêiner, a identidade do disco;
  - `key.rs`;
  - `body.rs`;
  - `put.rs`: `Put`, `Pending`, `StoredFile`, o semáforo das partes;
  - `pending.rs`: as tabelas, o `claim_in`, o `delete_in` e a manutenção;
  - `serve.rs`: `Serve`, a URL, o `respond`, os cabeçalhos e o `Range`;
  - `route.rs`: `/__rwfw/storage/`;
  - `direct.rs`: bilhete e confirmação;
  - `form.rs`: `Form`, `Rules`, `FileRule`;
  - `sniff.rs` e `types.rs` (as listas e a extensão);
  - `csp.rs`: o `connect-src`;
  - `local.rs`, `memory.rs`, `s3/`;
  - `admin.rs`: o `storage:check`.
- `crates/rwfw-core/src/csrf.rs`: a primeira parte do multipart, o `Prefixed` e o `is_static`.
- `crates/rwfw-core/src/app.rs`: o campo no `AppState`, a CSP antes do `csp_layer`, o `/health` e o
  `refuse_without_worker`.
- `crates/rwfw-core/src/jobs/worker.rs` e `testing/jobs.rs`: a manutenção.
- `crates/rwfw-core/src/view/shared.rs`: o `old` do `Form`.
- `crates/rwfw-core/src/migrations/<data>_create_rwfw_storage.*`.
- `crates/rwfw-core/templates/components/upload/index.html.j2` e `static/upload.js`, registrados em
  `view/framework.rs`.
- `crates/rwfw-core/src/testing/storage.rs` e o `multipart` em `testing/request.rs`.
- `crates/rwfw-tauri/src/desktop.rs`: o `attach` recusa com storage.
- `crates/modules/demo/`: a exportação, `/demo/files` e a tabela `demo_files`.
- `crates/rwfw-app/tests/e2e.rs`: os e2e.

## O que a implementação mudou

- **Os textos de erro estão em inglês**, como os outros corpos de erro do framework: o 410 (`the link expired; reload
  the page`), o `PUT` local e as mensagens do `Form` (`choose a file`, `this field does not take a file`, `send one
  file`). A spec citava algumas em português.
- **Três variantes novas no `AppError`:** `Conflict` (409), `BadGateway` (502, o corpo diz só `Bad gateway`) e
  `PayloadTooLarge` (413). A tabela de mensagens pedia esses status, e o `AppError` não os tinha. Ele já era
  `#[non_exhaustive]`, então nada deixa de compilar.
- **Erros novos no `StorageError`:** `NoAppUrl` (o `Serve::absolute()` sem `app.url`) e `DirectUploadOff` (o
  `direct_upload` num disco S3 sem `direct_upload: true`, lido da config antes da troca do harness).
- **Servir:**
  - um `Range` que começa depois do fim dá o arquivo inteiro com 200, e não 416. A RFC 9110 permite;
  - a query da rota recusa campo desconhecido ou repetido com 404.
- **A rota `PUT` local** está em `upload.rs`, e o `GET` em `serve.rs` (a spec dizia `route.rs`). Ela responde 400 para
  o arquivo que não bate com o ticket, 409 para o segundo envio, 410 para o vencido ou sem linha e 408 para a
  leitura parada.
- **O `open_tickets_per_user`** conta por tenant e usuário. Assim, ids iguais em tenants diferentes não se bloqueiam.
- **O `confirm`** só apaga o objeto quando o tamanho ou o tipo não bate. Num erro do provedor, deixa o objeto.
- **A pendência:**
  - um `delete_prefix_in` repetido recomeça do início, porque o `DO UPDATE` zera o cursor;
  - o `Put::at` faz `head` antes da linha, para não receber o corpo à toa;
  - os statements usam a pool dos serviços direto, sem o disjuntor do `Store`;
  - `rwfw_storage_disks` não entra no `QUEUE_TABLES`, porque não tem `tenant_id`.
- **O segmento de tenant:** um nome de dispositivo do Windows (`con`, `nul`) também vai para a forma `h.` com hash. Sem
  isso, o tenant `con` daria uma chave recusada.
- **A config:**
  - um arquivo de ambiente pode trocar o driver de um disco. Os arquivos se fundem, e a chave do outro driver que
    vem do `default.yaml` (o `root` de um disco `local` que vira `s3`) é descartada;
  - a chave que nenhum driver tem continua parando o boot;
  - sem isso, a troca que a spec descreve ("o `production.yaml` só troca o driver") não subia.
- **O `rwfw new app`** gera um `config/default.yaml` com a seção comentada. Os testes leem `default` e `test`, e não
  leem `development`.
- **O formulário (`storage::Form`):**
  - o resultado do `read` se chama `FormData`, e o `FileRule` também tem `max_bytes`;
  - o `Content-Disposition` de cada parte é lido pelo parser do CSRF, e não pelo do `multer`, que não reconhece
    `filename*` nem aceita maiúsculas nos parâmetros. O parser do CSRF aceita a `\` dos navegadores e decodifica
    `%22`, `%0D` e `%0A`;
  - **o cabeçalho de cada parte, e o preâmbulo, têm até 1 MiB de leitura**, e o leitor lê até o fim cada campo, mesmo
    o que o `put` largou no meio. Sem isso, um cabeçalho forjado faria o `multer` guardar até o `form_max_mb` em
    memória;
  - a leitura parada responde 400, porque o `AppError` não tem 408. As 101 partes respondem 413 depois de ler o
    resto, e o corpo malformado responde 400;
  - uma parte de texto com o nome de um campo de arquivo é texto, e a regra obrigatória então pede o arquivo. Um
    arquivo escolhido e vazio dá `Empty`;
  - o `old` vem por um slot no pedido (`FormFields`), que o extrator preenche, porque o extrator não alcança a
    resposta. Com isso o `_back` de um multipart também é lido; a spec dizia que só o `Referer` valia.
- **O CSRF:** o router do app usa o `storage.read_idle_secs` como prazo da leitura da primeira parte. O
  `csrf_middleware` público continua com 30 s.
- **Os testes de assinatura:** os vetores das páginas da AWS não entraram, porque elas saíram do ar e o Internet
  Archive não respondeu. No lugar entraram 5 casos da suíte oficial de assinatura da AWS (aws-c-auth, que vem dentro
  do `aws-sigv4` 1.7.1), e o stub do S3 confere toda assinatura do `Signer`.
- **O teste de contrato** (`storage::s3::contract`) tem sete verificações: o `If-None-Match` no `PutObject` e no
  `CompleteMultipartUpload`, os `response-*` da URL pré-assinada, o `PUT` pré-assinado que assina o tamanho e
  funciona uma vez, e o `storage check`. No gate, elas rodam contra o stub. Contra um provedor, só rodam com
  `RWFW_S3_TEST_*` no ambiente. O driver ainda não rodou contra a AWS nem contra o R2, e as perguntas sobre o R2
  continuam em aberto até alguém rodar o contrato contra um bucket.
- **O PDF inline com `sandbox`:** o e2e confere os cabeçalhos e que a navegação do Chromium termina, mas não que o
  visualizador abre. O guia diz isso e indica `Serve::attachment`.
- **O build script do `rwfw-app`** lê o `CARGO_MANIFEST_DIR` quando roda, e não quando compila. Um script compilado em
  outra worktree com o mesmo diretório de build copiava os arquivos daquela worktree.
- **O `<x-upload>` e o refresh de um stream:**
  - o gate achou no Postgres que a lacuna do bus (`Resumed`, quando ele passa a escutar) faz toda página logada se
    buscar de novo, por causa do stream do sininho;
  - o morph devolvia vazio o campo oculto do token, porque num input hidden o `value` é o atributo e ele nunca conta
    como "digitado";
  - o `stream.js` agora deixa o `<rwfw-upload>` inteiro durante o refresh do stream, e um teste e2e injeta a lacuna
    depois do upload.
- **Os e2e esperam a folga do "changed since".** Um app de teste novo abria a primeira página antes de o bus
  completar 2 s, o stream recarregava a página e o refresh levava o flash ou os erros do formulário. No PG o primeiro
  `LISTEN` também manda um gap. Com o `e2e.rs` em série, o `a_sign_up_confirmed_by_its_link_in_the_browser` falhava
  3 de 3 no `main`. Agora o `TestApp` de `tests/common`, o `served()` do `e2e.rs` e o do `e2e_upload.rs` esperam,
  como os testes live do R23/R24. Em produção, a mesma perda acontece só nos 2 s depois do boot.
- **O gate:**
  - o `check-sqlite-only` continua vermelho nos testes `sql` e `schedule`, que o R27 não tocou, como no R26;
  - no Postgres, o `a_round_a_few_seconds_late_logs_at_debug` falhou uma vez, e já era conhecido do R26;
  - numa rodada inteira do `e2e.rs` em série no Postgres, o `live_validation_shows_and_clears_the_error_of_a_touched_field`
    falhou uma vez: o campo com foco ficou com o erro, e a mensagem sumiu. Sozinho, passou 10 de 10. O gate roda o
    `e2e.rs` em paralelo, como no R26, e passou nos dois bancos.

## Alternativas descartadas

- **Tabela de arquivos completa, como o Active Storage** (escolha 2). Os apps já têm as próprias tabelas de anexos,
  e o modelo polimórfico prenderia o desenho.
- **Sem tabela** (escolha 2). Deixaria o órfão com o app, como hoje no clia e no vizzita.
- **`rusty-s3`** (escolha 3). Traria `hmac` 0.13, `sha2` 0.11 e `base64` 0.23 ao lado dos nossos, mais `jiff` e
  `instant-xml`.
- **`object_store`** (escolha 3). Traria o `reqwest` 0.13 ao lado do 0.12, e a API dele moldaria o desenho.
- **`aws-sdk-s3`.** Pesado, e o checksum CRC32 padrão de 2025 quebrou o R2 na época.
- **POST com política** para limitar o tamanho. O R2 não aceita. O `content-length` assinado no `PUT` e a
  confirmação limitam o tamanho.
- **Partes assinadas para o navegador** (escolha 1). Nenhum app pede arquivo de vários GB pelo navegador. Um `PUT`
  vai até 5 GiB.
- **tus.** Pediria um protocolo próprio no servidor.
- **CSRF pela origem do navegador** (`Sec-Fetch-Site`) (escolha 4). Mudaria o modelo de confiança só nesse caso.
- **Orçamento de saída por operação.** Uma ida ao banco por chamada ao S3, no caminho da requisição.
- **URL assinada a cada render, sem janela.** O navegador não usaria o cache.
- **Disco implícito em desenvolvimento e nos testes** (primeira versão). Subiria o worker e criaria uma pasta em
  todo app, use ele o storage ou não.
- **`Put::at` que sobrescreve** (primeira versão). Uma transação desfeita depois da sobrescrita apagaria o arquivo
  que o app usa, e um apagar na fila apagaria o arquivo novo.
- **Apagar por job** (primeira versão). O job morre depois das tentativas, e a chave `unique` da fila tem 200 bytes.
- **`confirm_in` com `FOR UPDATE` na transação do pedido** (primeira versão). Segurava a trava durante a conversa
  com o S3, e o apagar do caminho de erro esperava a própria transação.
- **`put_in(&tx)` gravando a linha na transação do chamador no SQLite.** Um rollback deixaria o objeto sem linha.
- **O segmento `~` + hex do id do tenant** (primeira versão). Ficava fora do formato da chave, revelava o id e
  colidia por caixa no macOS.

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
- Mostrar HTML de usuário renderizado (o clia studio). Pede uma origem separada.
- O prefixo `__Host-` no cookie do CSRF. É do CSRF, e não do storage, e fica anotado como item próprio.

## O que fica aberto

- **O R2 e o `If-None-Match`** no `PutObject`, no `PUT` pré-assinado e no `CompleteMultipartUpload`. A AWS aceita
  desde 2024. O teste de contrato confere. Se o R2 não aceitar:
  - o `Put::at` no R2 faz `HEAD` antes, com uma janela de corrida, que o guia descreve;
  - a URL do bilhete continua valendo depois da confirmação, por até `ticket_minutes`, e o guia diz isso.
- Se o R2 respeita `response-content-disposition` e `response-content-type` na URL pré-assinada. O que foi gravado
  no objeto (seção 8) já cobre o caso seguro. Se o R2 ignorar, o nome escolhido no `Serve::attachment` sai pelo
  `respond`.
- Se o R2 e a AWS recusam o `PUT` pré-assinado cujo `Content-Length` difere do assinado. O provedor deve recusar,
  mas a garantia é a confirmação.
- Se o visualizador de PDF do Chromium abre com `CSP: sandbox`. O e2e confere. Se não abrir, o PDF sai só com
  `default-src 'none'`.
- Qual S3 compatível roda o teste de contrato localmente (RustFS, Garage, a última imagem do MinIO). Subir um
  contêiner pede a autorização do Bruno.
- O texto final das mensagens.

## Release

0.1.0-alpha.29, junto com a correção do `drain()` que já está na main. O que pode mudar para quem já usa:
- o `migrate` cria `rwfw_storage_pending` e `rwfw_storage_disks`;
- `storage` passa a ser seção da config do core. Um módulo chamado `storage` que lê a seção de mesmo nome com
  `module_config` precisa de outro nome;
- o CSRF aceita um formulário multipart sem header quando a primeira parte é o `_csrf` certo. Antes era sempre 403.
  Nada que passava deixa de passar;
- um componente `upload` do app vence o do framework;
- o `/health` roda as contagens juntas;
- a feature `s3` do `rwfw-core` é nova e desligada por padrão;
- **sem a seção `storage`, nada mais muda.** Com ela: a rota `/__rwfw/storage/` passa a existir, o worker sobe
  para a manutenção, e o `into_router` e o `desktop::attach` recusam o app sem worker.

## Testes

- **Chave:**
  - cada forma recusada: `..`, `.`, vazio, `/` no começo, byte fora da lista, segmento começando ou terminando com
    `.`, nome reservado do Windows, segmento acima de 255 bytes, chave acima de 512;
  - o segmento do tenant, simples e com hash (`a.b`, `Acme`, um id de 65 bytes), e `acme` contra `acme2`;
  - o `OtherTenant` em ler, servir, confirmar e apagar;
  - o localizador em todas as funções, e a troca do `default`.
- **`put`:**
  - o pendente e o `claim_in`, nos dois bancos;
  - a transação desfeita deixa o pendente, e o `sweep` depois do `travel` apaga o objeto;
  - o `claim_in` de um vencido, e o de um marcado pela manutenção, dão `NotPending`;
  - o `TooLarge` no meio do stream apaga o que gravou;
  - o SHA-256 e o tamanho batem;
  - o local nunca mostra o arquivo pela metade;
  - o `discard`, e o `Pending` solto que se descarta sozinho;
  - o `Put::at` numa chave ocupada dá `Exists` no local, no `memory` e no S3 (412 do stub), e também numa chave com
    um apagar na fila;
  - no Postgres, o `Put::at` na chave reclamada na transação aberta do próprio pedido falha em 2 s;
  - no SQLite, o `put` dentro de `db.begin()` dá `Busy`;
  - o tipo que não bate com a extensão dá `TypeMismatch`;
  - os bytes dos tipos inline são conferidos no `put` do servidor.
- **Apagar:**
  - o `delete_in` desfeito não apaga; comitado, o `sweep` apaga;
  - o `delete_in` com a pool, e com o `ScopedDb` do SQLite, dá `NeedsTransaction`;
  - a falha do provedor deixa a linha com `last_error`, que volta depois de 10 minutos e nunca desiste;
  - o `delete_prefix_in` em lotes, com o `cursor`;
  - uma chave de 512 bytes.
- **Manutenção:**
  - reclamar depois da marca dá `NotPending`;
  - o que foi marcado e não processado perde a marca no fim da rodada;
  - o `.rwfw-tmp` velho é apagado;
  - a linha `put` sem `upload_id` num disco S3 lista e aborta o multipart;
  - o aviso do disco que saiu da config.
- **S3 (stub):**
  - o `PutObject` abaixo de uma parte; o multipart acima, com o `UploadId` na linha;
  - o `Complete` com 200 e `Error` no corpo, e com espaços antes do XML;
  - o `Complete` repetido;
  - o processo que "cai" no meio, e o `sweep` que aborta o envio;
  - nenhum cabeçalho CRC;
  - o `If-None-Match`;
  - os vetores da AWS para a assinatura e para o pré-assinado;
  - o path-style, o virtual-host e o bucket com `.`;
  - o `public_endpoint` só nas URLs, e assinado com o host dele;
  - a query com `%20`;
  - o teto de `part_mb` × 10 000;
  - as retentativas, e a URL assinada fora das mensagens de erro.
- **Servir:**
  - a URL é a mesma durante `W/2`, muda depois, e nunca vale mais que `W`;
  - a URL vencida dá 410, e a adulterada dá 404;
  - o `HEAD`;
  - o `Range` (um intervalo, vários, `If-Range`);
  - o 304;
  - os cabeçalhos da seção 8 para cada grupo de tipo: o SVG como binário, o `trusted`;
  - o `filename*` com acento, aspas e um caractere de direção;
  - o `respond` com `Range`, e o `cache_public`;
  - o `public_url`;
  - os cabeçalhos gravados no objeto do S3;
  - o `absolute()`.
- **Upload direto:**
  - o bilhete recusa o tamanho e o tipo, deduz o tipo pelo nome quando ele vem vazio, só aceita SVG listado por
    extenso, e dá `TooManyTickets`;
  - o `PUT` local recusa o tamanho, o tipo, a assinatura, a falta de `Content-Length`, o segundo envio, e o envio
    depois de a linha ser varrida (410);
  - o `confirm` com tudo certo, com o objeto ausente, com o tamanho diferente, com o PNG que é HTML, com o token
    adulterado, de outro usuário, de outro tenant e vencido;
  - a segunda reclamação dá `NotPending`;
  - a transação desfeita depois do `claim_in` permite confirmar e reclamar de novo, nos dois bancos;
  - o `Pending` do `confirm` solto não apaga o envio;
  - a CSP ganha o `connect-src` só com `direct_upload: true`: numa página com import map, com um `connect-src` que
    já existe, e com várias políticas.
- **Formulário:**
  - texto e arquivo, em ordens diferentes;
  - o arquivo sem regra;
  - o `max_count` e o `take_all`;
  - o teto do corpo sem `Content-Length`;
  - o `Content-Length` acima do teto antes de ler;
  - a regra que falha no meio apaga o que gravou, lê o resto e responde o 303 com o erro;
  - o campo opcional vazio;
  - o `parse` com validator;
  - o `old` volta;
  - as 100 partes;
  - a leitura parada.
- **CSRF:**
  - o `_csrf` na primeira parte passa, e o corpo chega inteiro ao handler, inclusive um arquivo maior que 16 KiB,
    num quadro só e em vários;
  - o `_csrf` na segunda parte, ausente, errado, ou com `filename` ou `filename*`, dá 403;
  - a primeira parte que termina depois dos 16 KiB dá 403;
  - o preâmbulo e o `boundary` repetido dão 403;
  - o leitor e o `multer` concordam nos mesmos corpos;
  - o header continua valendo;
  - o urlencoded não muda;
  - o `PUT` em `/__rwfw/storage/` passa sem token, e nenhum arquivo servido ganha `Set-Cookie`.
- **Boot:**
  - cada checagem da seção 1;
  - o `s3` sem a feature, fora do harness;
  - o `memory` fora de `development` e `test`;
  - o harness troca por `memory` depois das checagens que não dependem do ambiente;
  - a `overlay` recusa, e o `ephemeral` libera;
  - a identidade do disco: duas pastas diferentes recusam em produção, e um banco novo adota;
  - sem `secret_key` em produção, o boot para;
  - o worker sobe com storage e sem job, e o `into_router` recusa sem worker;
  - sem a seção, nada muda: sem rota, sem worker, sem pasta.
- **Saúde e comando:** as contagens, o `failing`, o último erro do provedor, as contagens juntas; o `storage:check`
  contra o local e o stub.
- **Os dois bancos** em tudo o que grava.
- **e2e** da seção 18.

## Pronto quando

- O `put`, o `claim_in`, a leitura, o `delete_in` e a manutenção funcionam nos três drivers e nos dois bancos.
- A URL assinada e o `respond` servem com os cabeçalhos certos, no local e no S3 (stub).
- O upload direto funciona no Chromium contra o disco local, com progresso, e o `confirm` confere.
- O `storage::Form` grava em stream, devolve o erro de campo sem derrubar a conexão, e o CSRF aceita o formulário
  sem Turbo.
- Um app sem a seção `storage` não muda em nada.
- O demo usa tudo isso.
- O gate passa, com a documentação, a skill e o CHANGELOG.

## Etapas

0. **O CSRF do multipart**, com os testes, usando um corpo multipart montado à mão, `.without_csrf()` e o cookie,
   como em `csrf.rs:212-235`. É independente e mexe em segurança, então vem primeiro.
1. **O núcleo:**
   - a config e o boot: sem disco implícito, o worker pedido pelo storage, o `resolve_key`;
   - a chave, o `for_tenant` e o localizador;
   - os drivers `local` (a identidade, a camada do contêiner, o `sync_all`) e `memory`;
   - as tabelas e as migrações;
   - o `put` em stream, o `Pending` (com o descarte ao soltar), o `claim_in` e o `discard`;
   - a leitura e o `list`;
   - o `delete`, o `delete_in` e o `delete_prefix_in`;
   - a manutenção e o `/health`;
   - o começo do `app.storage()`.
2. **Servir:** a URL assinada com a meia janela, a rota local com `Range`, cache e 410, o `respond` no local e no
   `memory`, o `public_url`, os cabeçalhos, as tabelas de tipo e a conferência pelos bytes.
3. **O S3:** o cliente, a assinatura e os vetores, o multipart do `put`, o `If-None-Match`, o pré-assinado, o
   `respond` no S3, o `public_endpoint`, o path-style, as retentativas, os prazos, a manutenção no S3, o stub e o
   `storage:check`.
4. **O upload direto:** o bilhete, o `PUT` local, o `confirm`, a CSP, o `<x-upload>` e o `upload.js`. A página
   `/demo/files` nasce aqui só com o `<x-upload>`, para o e2e do componente.
5. **O formulário:** o `storage::Form` com o `multer` (rede para baixar a crate), a leitura do resto do corpo no
   erro, o `old`, e o `multipart` e o `csrf_in_body` do `TestRequest`.
6. **O dogfood** do demo e os e2e restantes.
7. **A documentação:** o guia, a skill, o `new app`, a CLI, o CHANGELOG e o UPGRADING.
