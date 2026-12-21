# R25 — O hub de devices: `streams::Socket`, chamadas do cliente e presença

Status: pronta em 21/12/2026, saiu na 0.1.0-alpha.27; o que a implementação mudou está em "O que a implementação
mudou", antes das alternativas descartadas. Aprovada pelo Bruno em 21/12/2026, depois da revisão adversarial
(20/12/2026). Depende do R18 (barramento), do R19 (jobs, o `ScopedDb` dos jobs) e do R23 (canais e
`streams::Data`), prontos na 0.1.0-alpha.25.

Os levantamentos estão em `~/trabalho/rwfw/r25/`: `pesquisa-codigo.md`, `levantamento-apps.md` e
`pesquisa-referencias.md`. As revisões estão em `revisao-fatos.md`, `revisao-codigo.md` e `revisao-falhas.md`, e
`resolucoes.md` diz como cada achado foi resolvido. As escolhas do Bruno estão em `escolhas.md`.

## Em uma página

Uma rota do app abre um WebSocket para um cliente fora do navegador, como um desktop ou um agente. A autenticação é a
da própria rota, como no `streams::Data`:

```rust
// crates/modules/wired/src/routes/api/wired/socket.rs
pub async fn get(device: DeviceAuth, socket: streams::Socket) -> Result<Response, AppError> {
    let id = device.id;
    Ok(socket
        .channels([channel!("wired.device.{id}", id = id)?])
        .key(format!("device:{id}"))
        .user(device.user_id)
        .presence([channel!("wired.workspace.{ws}", ws = device.workspace_id)?])
        .with(device)
        .on("wired.hello", hello)
        .on("wired.pending", pending)
        .on("wired.done", done)
        .recheck(move |state| async move {
            DeviceRepository::new(state.db.clone()).is_active(id).await
        })
        .response())
}

async fn done(call: Call<DeviceAuth>, done: Done) -> Result<(), AppError> {
    // call.db(): o ScopedDb da chamada, comitado pelo rwfw se o handler devolver Ok
    TaskRepository::new(call.db()).finish(call.who().id, done.task_id).await
}
```

Pela mesma conexão passam três coisas:

1. **Do servidor ao cliente:** o aviso de cada mensagem dos canais, como no `streams::Data`, mais `resync`, `tick` e
   `stop`. O barramento continua levando só canal e id. O conteúdo vem por uma chamada.
2. **Do cliente ao servidor:** chamadas com nome, que a rota registra com `.on(..)`. Cada uma tem `ref` e resposta, e
   roda como uma requisição: com escopo, transação e reconferência da credencial. O erro de uma chamada volta como
   resposta, e a conexão continua aberta.
3. **Presença:** com `.presence(canais)`, a chave da conexão (`device:7`) fica viva em `rwfw_presence` enquanto a
   conexão vive. Quem mantém essa linha é um ator por instância, não a conexão. Quando a chave entra ou sai, os
   canais recebem um aviso. A página que os ouve faz o refresh e lê `state.streams.online(&db, chave)`. A reconexão
   dentro da carência não pisca.

Para mandar uma tarefa a um device, o app grava a linha e publica no canal do device na mesma transação. Depois
pergunta `connected`, e a resposta diz a quem pediu se havia conexão. Quem garante a entrega é a linha do banco. Ao
abrir, e a cada `resync`, o cliente pede o que está pendente.

As páginas continuam no SSE (`<x-stream>`), sem mudança.

## Escolhas do Bruno (20/12/2026)

1. **Escopo: hub de devices.** WebSocket para clientes fora do navegador, autenticado pela rota do app como o
   `streams::Data`. Mensagens do cliente declaradas pela rota do módulo, com regra. Envio do servidor a um device em
   qualquer instância, pelo barramento. As páginas continuam no SSE. Ficaram fora: o `<x-stream>` por WebSocket, o
   transporte das páginas sem chamadas do cliente, e adiar o R25.
2. **Presença do hub entra.** Tabela com TTL renovada pelo servidor; entra na primeira conexão da chave e sai na
   última, com carência contra a reconexão; aviso por canal para as páginas; Postgres e SQLite. A presença de pessoas
   nas páginas ficou fora.
3. **Entrega: aviso e "não conectado".** O app sabe se havia conexão em alguma instância. A garantia fica numa linha
   do banco do app. Ficaram fora o ack do cliente no rwfw e a fila durável no rwfw.
4. **`v.blocks()`** (o handler saber quais blocos o refresh pediu): vai para "Ainda não discutido" na ROADMAP. Fora
   do R25.
5. **Reentrega: o device pede** (segunda rodada, antes da revisão). Ao conectar e a cada `resync`, o device faz uma
   chamada (como `wired.pending`) e recebe o pendente, deduplicando. Isso substitui o "gancho na conexão" da escolha 3.
6. **Presença também no `streams::Data`** (SSE), não só no socket.

## O que acontece hoje

### No rwfw

- **O stream.** Em `crates/rwfw-core/src/streams/`, uma máquina só (`machine.rs:401`, `run`) serve a página e o
  `streams::Data`. Ela cuida das regras, da reconferência, das vagas, da taxa de aberturas, do "mudou desde", das
  paradas e do fim da vida. O SSE está só na escrita: o `Writer` (`machine.rs:387`) recebe `String` já em SSE, e
  `sse()`, `Stop::event`, `Batch::event`, `resync_event` e `refusal` montam o texto. Há 35 testes em
  `tests/streams.rs` e 26 unitários em `src/streams/`.
- **O `streams::Data`** (`data.rs`) é o protocolo das páginas numa rota do app, para cliente fora do navegador.
  - A rota autentica com o próprio extrator.
  - O `Data` confere a origem (`check_origin`, `endpoint.rs:128`, que deixa passar quando não há `Origin`), lê o
    `since` e conta a vaga no balde do usuário ou do IP.
  - O tipo obriga `.recheck(..)` ou `.no_recheck()`.
  - `recheck_key("device:7")` reconfere as conexões abertas com essa chave em todas as instâncias.
- **Bug do `max_total`.** Com `streams.max_total` em `auto`, o teto da instância vira **1** quando o app só declara
  canais `nobody` (`streams/mod.rs:118-122`, `has_listenable`). É o caso do guia do `Data`. A segunda conexão
  recebe `full`.
- **Do cliente ao servidor** não existe caminho na conexão. O cliente fora do navegador usa a rota do app por HTTP.
- **O handler HTTP** recebe um `ScopedDb` cuja transação o `scope_middleware` abre no primeiro statement, com o
  `rwfw_scope` aplicado. Ela comita no `Ok` e desfaz no erro (`scope/request.rs`). O job tem o mesmo pelo `ctx.db()`
  (`ScopedDb::for_job`).
- **Dependências.** O axum está com `macros` e `http1` só, sem `ws` e sem `http2`. Não há `tokio-tungstenite` nem
  `futures-util` direto no `rwfw-core`. O `serde_path_to_error` já está lá.
- **O desligamento.** `process::serve` (`process.rs:183`) fecha o barramento (`:253`), espera o servidor HTTP e o
  worker, fecha os pools e dá `exit(0)`. O `with_graceful_shutdown` do axum **não** espera uma conexão que já fez
  upgrade: a tarefa da conexão solta o `close_rx` quando o `serve_connection_with_upgrades` resolve, e ele resolve no
  upgrade (`axum-0.8.9/src/serve/mod.rs:386-415`). O `axum::serve` também não configura timer, então o
  `header_read_timeout` do hyper não vale para nenhuma rota. Isso é anterior ao R25.
- **O "agora" gravado.** Os jobs e a agenda usam `COALESCE($now, statement_timestamp())`
  (`schedule/driver/postgres.rs`): o relógio do teste quando o `Clock` está controlado, senão o do banco
  (`jobs::now()`, `is_controlled`).
- **As tabelas do framework** vêm em `crates/rwfw-core/src/migrations/`, com `.sql`, `.sqlite.sql` e `down`, e entram
  em `migration/mod.rs`. As que mudam a cada rodada indexam só colunas que não mudam e usam `fillfactor = 50`, para
  o `UPDATE` ficar HOT.

### Nos apps (levantamento de 20/12)

- **clia portal:** é o único app rwfw com WebSocket, com o axum `ws`, em `GET /app/api/wired/ws`. O portal ainda
  está no rwfw alpha.3.
  - **Clientes.** O desktop (`tungstenite` síncrono) entra com Bearer `clia_wired_…`, e o navegador do board, com
    cookie.
  - **Protocolo:**
    - device → servidor: `device.hello` e `presence.heartbeat`;
    - servidor → device: `task.requested` e `device.revoked`;
    - servidor → navegador: `presence.snapshot`, `presence.updated` e `task.updated`;
    - o status da tarefa volta por `POST /tasks/{id}/status`.
  - **Bugs que persistem no código de hoje:**
    - na reconexão, o socket antigo, ao fechar, apaga a entrada nova e marca o device offline (`wired.rs:40-44` e
      `86-96`);
    - o `REGISTRY` é do processo;
    - a presença fica velha quando o socket morre sem fechar;
    - o `delivered` não é ack;
    - nada reentrega a tarefa;
    - o socket do navegador não é revalidado;
    - não há conferência de `Origin`;
    - a fila por socket é `unbounded`.
- **vizzita Connect:** tem WebSocket maduro, em NestJS, fora do rwfw, com handshake por token e nonce, ack, outbox
  com `offset`, ping de 30 s, a sessão substituída por identidade e reconexão de 5 s. Serve de referência; não migra.
- **neodrive, lettrebox, vizzita api-broker e coffrebox** fazem polling. O que lhes falta é acordar o cliente, e o
  SSE (`streams::Data`) já faz isso. Nenhum precisa de bidirecional.

## Quem usa

O clia, para trocar o hub WIRED próprio. A spec cobre o que o levantamento listou em "O que o R25 precisa cobrir para
o clia":

- o Bearer do device na rota;
- canais com regra;
- chamadas do cliente;
- presença com expiração no servidor;
- várias instâncias;
- o "não conectado";
- o protocolo simples para um cliente `tungstenite`;
- os limites;
- o proxy.

A troca é do clia, e o aviso da release diz o caminho:

1. A rota nova (`/app/api/wired/socket`) convive com a antiga (o `ws` próprio) por uma versão do desktop.
2. O desktop novo fala o protocolo novo, reconecta e cai na rota antiga se a nova der 404.
3. O servidor sobe com as duas rotas.
4. A antiga sai quando nenhum desktop velho restar.
5. O board passa ao SSE (`<x-stream>` e `online_keys`).

O rwfw não ganha modo de compatibilidade com o protocolo velho.

## O que muda

### 0. Correções prévias

- **`max_total` auto.** Usa `open_files()` quando há qualquer canal declarado, e não só os que uma página escuta.
  Corrige o `Data` hoje e entra no CHANGELOG como correção.
- **`AppError::parts(&self)`.** Devolve `(StatusCode, serde_json::Value, Option<Duration>)`, e o `into_response` passa
  a usá-lo. O quadro de erro do socket sai do mesmo lugar que o corpo JSON das rotas.
- **`ScopedDb::for_call(scope, ..)`.** É como o `for_job`, com o `finish` chamável pelo supervisor da chamada.

### 1. O extrator `streams::Socket` e o construtor

`streams::Socket` é um extrator, como o `streams::Data`. Ele lê o pedido de upgrade, o `since`, o endereço, a sessão
do cookie (quando há) e a conferência de origem. Quando falta o upgrade, repassa a rejeição do `WebSocketUpgrade`
(400 ou 426). A rota autentica antes, com o próprio extrator, e o 401 dela sai como resposta HTTP, antes do upgrade.

```rust
socket
    .channels(names)                    // ChannelName de channel!, padrões declarados (rules::nobody serve)
    .key("device:7")                    // obrigatória: vaga, taxa, presença, recheck_key, log
    .user(user_id)                      // opcional: recheck_user e o escopo padrão
    .scope(scope)                       // opcional: o escopo das chamadas
    .presence(canais)                   // opcional: a presença da chave (item 4)
    .with(identidade)                   // opcional, antes do primeiro .on: o call.who()
    .on("wired.hello", handler)         // as chamadas aceitas (item 3)
    .recheck(|state| async { .. })      // ou .no_recheck(); obrigatório pelo tipo, como no Data
    .response()                         // 101, ou 403 da origem, ou 500 do erro de programação
```

**O tipo.** `SocketStream<I, C, R>`:

- `I`: a identidade do `.with`, `Send + Sync + 'static`, guardada num `Arc`.
- `C`: `Fresh` antes do primeiro `.on`, `Taken` depois. O `.with` só existe em `Fresh`, porque um `.with` tardio
  trocaria o `I` dos handlers já guardados.
- `R`: `RecheckMissing` ou `RecheckSet`, como no `Data`.

O handler é uma função (`async fn x(call: Call<I>, dado: T)`). Uma closure sem anotação não infere `T`, e o guia
mostra a função. O esboço compilado está em `~/trabalho/rwfw/r25/proto-revisao/`.

**Recusas antes do upgrade.** Todas são síncronas e não pegam vaga.

| Caso | Resposta |
|---|---|
| `Sec-Fetch-Site` diferente de `same-origin`, ou `Origin` de outro host | 403, com o aviso de log do `Data` |
| Sem `Origin` e sem `Sec-Fetch-Site`, mas com `Cookie` | 403 |
| Sem `.key`, ou chave com mais de 190 bytes ou com caractere de controle | 500 |
| Sem canal e sem chamada; canal sem padrão declarado | 500 |
| Nome de chamada repetido, começando por `rwfw.`, ou fora de `[a-z0-9_.:-]{1,100}` | 500 |
| `.presence` com a tabela `rwfw_presence` ausente | 500 com "run the app's `migrate` command" |

Sobre as duas primeiras linhas: um navegador conforme sempre manda `Origin` no handshake (RFC 6455, 4.1), e o
cliente nativo com Bearer não manda cookie. A regra do cookie fecha o cross-site WebSocket hijacking mesmo atrás de um
proxy que remova o `Origin`. O 500 é erro de programação: o log diz qual, e o cliente vê o status.

Passar de `streams.max_channels` corta a lista, como no `Data`.

**Depois do upgrade.** A vaga cheia, a taxa de aberturas e a falha do barramento ao assinar viram um quadro `stop` e
o código de fechamento do item 6. O cliente trata essas recusas num caminho só.

**Vaga e taxa por chave.** O socket não usa o balde do usuário das páginas:

- Ele conta vaga e taxa de aberturas por **chave**. O padrão é `streams.socket_max_per_key` (2), para a conexão velha
  e a nova conviverem na reconexão. A terceira da mesma chave despeja a mais velha **da mesma chave**, e nunca uma
  conexão de outra chave ou uma página. É "a mais nova vence" dentro da instância.
- O teto da instância (`max_total`) continua valendo para todos.
- Com `.key`, o teto por IP não se aplica, porque vários devices atrás do mesmo NAT não podem se barrar.

**Sessão.** Quando o pedido traz cookie de sessão com usuário, o socket guarda a sessão, como a página. A
reconferência confere que a sessão ainda é do mesmo usuário (`session_user`), e o logout dá `signed_out`. O socket
autenticado por cookie fecha no logout sem API nova.

**Avisos.** O `.response()` chama `hear_notices`, para o `recheck_key` e o `recheck_user` chegarem a esta instância.
As aberturas de socket não entram no `opens_last_minute` das páginas, que espalha o refresh depois de uma lacuna.

### 2. O protocolo

Cada quadro é um texto com um JSON. Quadro binário fecha com `invalid`.

**Limites:**

- **Mensagem:** `streams.socket_max_message_bytes` (16 KiB). O `max_frame_size` é igual a ele, para o
  `tungstenite` não reservar o padrão de 16 MiB.
- **Quando o limite estoura:** o `tungstenite` devolve `Capacity`, sem mandar Close. O rwfw manda o Close 1009. Para
  UTF-8 inválido, manda o 1007.
- **Compressão e versão:** não há `permessage-deflate`. A versão vai no `open`, e subprotocolos não são negociados.

**Do servidor ao cliente:**

| Quadro | Quando |
|---|---|
| `{"t":"open","v":1,"at":1734700000000}` | Primeiro quadro, depois da assinatura no barramento. `at` é o instante em ms, como o `id` do SSE, ou `null` quando a instância não sabe se está em dia |
| `{"t":"message","channel":"wired.device.7","id":"981","at":…}` | Cada mensagem dos canais, na hora. `id` é o texto da mensagem do barramento |
| `{"t":"resync","at":…}` | Na abertura com `since` atrasado ou desconhecido, e quando uma lacuna do barramento fecha |
| `{"t":"tick","at":…}` | A cada `streams.tick_secs` (15) sem outro quadro |
| `{"t":"reply","ref":7,"data":…}` | O sucesso de uma chamada. `data` é o que o handler devolveu, ou `null` |
| `{"t":"reply","ref":7,"status":422,"error":"…",…}` | O erro de uma chamada. O corpo sai do `AppError::parts`, com `retry` em ms quando há |
| `{"t":"stop","reason":"denied"}` | Antes do Close. Os motivos e o `retry` do item 6 |

`at: null` quer dizer "sem garantia": a instância está numa lacuna do barramento, e o `resync` vem quando ela fechar.
Mesmo com a falha do aviso, o quadro `stop` manda; o código de fechamento é só a reserva, porque um proxy pode
reescrever o Close.

O servidor manda um Ping do protocolo a cada `tick_secs`, num timer próprio que a escrita de outros quadros não
adia. O Ping mantém vivos NAT e proxy. O Pong **não** conta como sinal de vida, porque um proxy L7 pode responder o
Ping no lugar do cliente.

**Do cliente ao servidor:**

| Quadro | O quê |
|---|---|
| `{"t":"ping"}` | O sinal de vida do cliente, a cada `tick_secs` no máximo. Não tem resposta |
| `{"call":"wired.hello","ref":7,"data":{…}}` | Uma chamada. `ref` é obrigatório: inteiro de 1 a 2^53 − 1, escolhido pelo cliente. `data` é opcional e vale `null` por padrão |

**Sinal de vida.** O "último visto" conta só texto do cliente: o `ping` ou uma chamada. Sem nenhum por
`2 × tick_secs + min(5 s, tick_secs)` (35 s no padrão), a conexão é dada como morta e termina sem quadro. O
`tungstenite` síncrono do clia já manda heartbeat a cada 15 s.

Um quadro que não é JSON, uma chamada sem `ref` ou um `t` desconhecido é bug do cliente: fecha com `invalid`. Já a
chamada que o servidor recusa recebe resposta de erro, e a conexão continua:

| Caso | `status` | Corpo |
|---|---|---|
| Nome não registrado | 404 | `{"error":"unknown call"}` |
| `data` que não desserializa no tipo | 422 | `{"error":"invalid data","field":"workspace.id","kind":"type"}`. `kind` é `type`, `missing`, `unknown` ou `syntax`. Nem o valor nem a mensagem do serde voltam ao cliente ou vão ao log |
| Fila cheia, semáforo da instância esgotado, ou a conexão fechando | 503 | `{"error":"busy"}` ou `{"error":"closing"}` |
| Acima da taxa | 429 | `{"error":"too many calls","retry":ms}` |
| A reconferência antes da chamada disse não | 403 | `{"error":"revoked"}`, seguido do `stop denied` |
| A reconferência falhou | 503 | `{"error":"recheck failed"}`, sem rodar o handler |
| Handler acima de `streams.socket_call_secs` (30) | 504 | `{"error":"timeout"}`: **resultado desconhecido** |
| Resposta acima de `streams.socket_max_reply_bytes` (256 KiB) | 500 | `{"error":"reply too large"}`, com o nome da chamada no log |
| `AppError` do handler | o do erro | o de `AppError::parts`; o 5xx sai como `Internal server error` |
| Pânico no handler | 500 | `Internal server error`, com o pânico no log |

Toda chamada tem resposta, a menos que a conexão caia. Sem resposta, o resultado é desconhecido, e o cliente repete
com o mesmo dado depois de reconectar. A chamada que escreve deve ser idempotente pelo id do próprio dado (a
tarefa). O guia mostra como.

### 3. As chamadas: `.on(nome, handler)`

```rust
async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<HelloReply, AppError>
```

- **Assinatura.** `Fn(Call<I>, T) -> Future<Output = Result<O, AppError>>`, com `T: DeserializeOwned` e
  `O: Serialize`. `()` como `T` aceita `data` ausente ou `null`; `()` como `O` responde `null`.
- **O `Call<I>`.** Vai por valor, com um `Arc` dentro. Dá:
  - `state()`;
  - `who() -> &I`;
  - `user()` e `key()`;
  - `db() -> &ScopedDb`;
  - `scope()`;
  - `presence()`, para trocar os canais (item 4).
- **Como uma requisição.** O `call.db()` é um `ScopedDb` da chamada, com o escopo do construtor (`.scope(..)`, ou
  `Scope::new().user(id)` com `.user`, ou `Scope::new()`):
  - a transação abre no primeiro statement;
  - o rwfw a comita quando o handler devolve `Ok` e a desfaz no erro, como o `ctx.db()` dos jobs;
  - o `state.dispatch(call.db(), ..)` e o `enqueue_in` funcionam;
  - o handler que precisa de outro escopo (o hello do clia alega um workspace) abre o seu com
    `call.scope().clone().tenant(..).begin(..)`;
  - no SQLite o pool tem uma conexão só, e o guia diz o que isso implica.
- **Relógio.** A chamada roda com o `Clock` do app (`clock.scope`).
- **Uma de cada vez.** As chamadas de uma conexão rodam numa tarefa própria, uma por vez, na ordem de chegada. A
  leitura, os avisos e o `tick` não esperam por ela.
- **Fila e taxa.** A fila é limitada por `streams.socket_queue` (16) chamadas **e** por 128 KiB. O balde de taxa é
  **por chave**, na instância: `streams.socket_calls_per_minute` (120), com rajada de 20. Muitas conexões da mesma
  chave não somam taxa.
- **Semáforo da instância.** `streams.socket_calls_in_flight` (32) chamadas simultâneas na instância. Esgotado, a
  chamada recebe `busy`, e o socket não esgota o pool do banco.
- **Reconferência antes da chamada.** Se a última conferência da conexão tem mais de
  `streams.socket_call_recheck_secs` (5), o `.recheck` roda de novo antes do handler, com prazo de 5 s. Assim a
  janela da revogação nas chamadas fica em 5 s, mesmo numa lacuna do barramento. Nos avisos e na reconferência
  periódica, a janela é até 2 s depois do aviso com o barramento ouvindo, ou `streams.recheck_secs` numa lacuna.
- **Prazo sem cancelar.** Cada chamada roda num `tokio::spawn`, com o `JoinError` de pânico virando 500. Passado o
  `socket_call_secs`, sai o 504 e o handler **continua** até terminar. O supervisor comita ou desfaz o `ScopedDb`
  quando ele termina, fora da região que pode ser solta. A próxima chamada da fila espera, e a ordem fica.
- **Fim da conexão.** Na parada (`renew`, `denied`, `slow`, desligamento):
  1. a leitura para;
  2. as chamadas da fila recebem 503 `closing`;
  3. a chamada em curso tem até `streams.socket_drain_secs` (5) para terminar, e a resposta dela sai antes do `stop`;
  4. passado o prazo, ela segue solta, sem resposta, contada no desligamento do processo.
- **Autorização.** Só são aceitas as chamadas que a rota registrou para esta conexão. O handler recebe a identidade
  autenticada (`call.who()`) e confere o que depende do dado.
- **Pânico.** O log de pânico é agregado por nome, com uma linha por minuto. Com `panic = "abort"` no perfil do app,
  o processo cai, como numa rota HTTP, e o guia diz isso.

### 4. A presença: `.presence(canais)`

A tabela `rwfw_presence` (`.sql` e `.sqlite.sql`; no SQLite, `TEXT` para tempo e UUID e `INTEGER` para o booleano):

```sql
-- A presença do R25: uma linha por conexão com .presence, mantida pelo ator de presença da instância. O guia é
-- docs/SOCKETS.md. Sem row-level security: a chave é global ao app e não tem tenant. Só colunas que não mudam são
-- indexadas, para a renovação ficar HOT.
CREATE TABLE public.rwfw_presence (
    id          UUID PRIMARY KEY,          -- a conexão
    key         TEXT NOT NULL,             -- device:7
    channels    TEXT NOT NULL,             -- JSON: os canais avisados quando a chave entra ou sai
    instance    UUID NOT NULL,             -- o processo que a mantém
    closing     BOOLEAN NOT NULL DEFAULT FALSE,
    opened_at   TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
) WITH (fillfactor = 50);
CREATE INDEX rwfw_presence_key ON public.rwfw_presence (key);
CREATE INDEX rwfw_presence_instance ON public.rwfw_presence (instance);
```

**O ator.** Cada instância tem um ator de presença, dono de todas as escritas na tabela. O estado desejado fica em
memória: o conjunto das conexões vivas da instância, com id, chave e canais. A conexão só mexe no conjunto:

- **entra** depois do `open`, e não antes, para não ficar linha de quem nunca abriu;
- **sai** por um guard `Drop` síncrono, que não depende de código `async` depois do laço.

O ator reconcilia o conjunto com o banco em rodadas.

**O "agora".** É o do banco (`statement_timestamp()` no Postgres, o equivalente no SQLite), ou o relógio do teste
quando o `Clock` está controlado, como nos jobs. Uma instância com relógio errado não apaga a presença das outras.

**A rodada.** Roda a cada `ttl / 3` com jitter, e logo depois de entradas e saídas, com espera de até 100 ms para
juntar as de um deploy. Cada passo é uma transação com `publish_in`: o aviso sai junto com a escrita, ou nenhum dos
dois.

1. **Entradas.** `INSERT` das conexões novas. Toda entrada avisa os canais, com `Message::new(canal, "")`, sem a
   chave, uma mensagem por canal na rodada (mil devices de um deploy no mesmo workspace dão um aviso). Não há conferência de "já estava online": a página relê a tabela, e um refresh a mais não pisca. Isso
   também tira a corrida entre duas instâncias.
2. **Renovação.** Só dos ids do conjunto (`id = ANY($1)`; no SQLite, `id IN (SELECT value FROM json_each($1))`):
   `expires_at = LEAST(agora + ttl, opened_at + 1,2 × max_lifetime_secs)`. O teto absoluto mata a linha mesmo com
   um erro de contabilidade. O id do conjunto que não voltou do `UPDATE` (outra instância o varreu durante uma
   queda) é **reinserido**, com aviso.
3. **Saídas.** Os ids que saíram do conjunto ganham `closing = true, expires_at = LEAST(expires_at, agora + grace)`.
   Não há aviso nessa hora.
4. **Varredura.** `DELETE … WHERE expires_at <= agora RETURNING key, channels`, num CTE que devolve só as chaves sem
   outra linha **viva** (`expires_at > agora`), deduplicadas, com o mesmo `agora`. Os canais dessas chaves recebem o aviso, um por canal.
   O `DELETE` trava a linha, então cada linha sai por uma instância só. A linha expirada de outra instância não conta
   como viva, e por isso uma corrida dá no máximo um aviso a mais, nunca um a menos.

**Falha e ciclo de vida do ator:**

- **Rodada que falha.** Repete em 2 a 5 s com jitter, sem esperar o próximo `ttl/3`. A conexão continua aberta: a
  presença nunca derruba uma conexão nem atrasa o `open`.
- **Subida.** O ator sobe na primeira conexão com presença da instância e fica até o fim do processo. Toda instância
  web faz uma varredura na subida, ignorada se a tabela não existe. Nos testes o ator não sobe sozinho: o teste
  chama `app.streams().sweep()`.
- **Desligamento.** No item 8.

**Padrões:** `streams.presence_ttl_secs` (60) e `streams.presence_grace_secs` (15), com `grace < ttl`. O que isso dá:

| Situação | Resultado |
|---|---|
| Reconexão dentro da carência (vida máxima, deploy, troca de rede) | Não pisca |
| Fechamento limpo | Offline em até `grace + ttl/3` (35 s) |
| Conexão morta sem fechar | O sinal de vida detecta em até 35 s, e a carência soma 15 s: cerca de 70 s |
| Instância que cai | As linhas dela vencem no TTL e outra instância varre: até 80 s. Com uma instância só, a varredura vem quando ela volta |
| Banco fora por mais que o TTL | As linhas vencem e são varridas. Quando o banco volta, a rodada reinsere as conexões vivas e avisa |

**API de leitura.** Todas recebem `C: ConnectionTrait + ?Sized`: o pool, o `ScopedDb` ou a transação.

```rust
state.streams.online(&db, "device:7").await?          // bool: conta a carência; para a página não piscar
state.streams.connected(&db, "device:7").await?       // bool: só conexão que não está fechando; para o "delivered"
state.streams.online_keys(&db, ["device:7", "device:9"]).await? // HashSet<String>, com a carência
```

Nenhuma delas é ack. `connected` ainda é verdadeiro para uma conexão morta que o sinal de vida não detectou: até
35 s.

**Trocar os canais.** `call.presence().channels([..]).await?` troca os canais da linha da conexão. É para o hello do
clia, em que o device diz em qual workspace está. O guia diz que o canal vem do banco, nunca do `data` do cliente. O
rwfw só confere que o padrão é declarado.

**O que a presença não faz:**

- não guarda estado do device (como "ocupado" ou a versão): isso é dado do app;
- não tem `info` nem lista de quem está num canal;
- não faz presença de pessoas.

**A chave.** É global ao app, e o guia recomenda UUID. O aviso não leva a chave, para o NOTIFY não expor ids
sequenciais.

**No `streams::Data`.** O `Data` (SSE) ganha `.presence(canais)` com a chave do `.key` (escolha 6). Sem `.key` é 500.

### 5. Mandar ao device e reentregar

Nada novo na API:

```rust
// na transação que cria a tarefa
let task = repo.create_task(&db, ..).await?;
state.bus.publish_in(&db, Message::new(channel!("wired.device.{id}", id = device_id)?, task.id)).await?;
let connected = state.streams.connected(&db, &format!("device:{device_id}")).await?;
// devolve { task_id, connected } a quem pediu; a tarefa fica na tabela de qualquer jeito
```

O socket do device, em qualquer instância, recebe `{"t":"message","channel":"wired.device.7","id":"981"}`.

**Pendente na reconexão** (escolha 5). O guia documenta o padrão:

1. O socket assina os canais antes do `open`. Daí em diante, nada se perde sem um `resync`.
2. Ao receber o `open`, e a cada `resync`, o cliente chama `wired.pending`.
3. Ao receber `message`, o cliente chama `wired.pending` uma vez, com espera de 200 ms para juntar uma rajada. Não
   faz uma chamada por mensagem, que bateria na taxa.
4. Uma tarefa criada entre a assinatura e a leitura chega na lista e no aviso. A ordem entre `message` e `reply` não
   é garantida. O cliente deduplica pelo id **e** pelo estado da tarefa na lista.
5. Com `at: null`, o cliente pode chamar `wired.pending` a cada `tick` até o `resync`.

É o contrato do `streams::Data` e do barramento: a mensagem é uma dica, e quem recebe lê o estado.

**Revogação.** Na transação que revoga, o app chama `streams::recheck_key(&state.bus, &db, "device:7")`. Toda
instância com uma conexão dessa chave reconfere em até 2 s. O `.recheck` devolve `false`, a conexão recebe
`stop denied` e fecha com 4003. Numa lacuna do barramento, a reconferência antes de cada chamada (item 3) limita o
que o device revogado consegue fazer a 5 s.

### 6. Paradas e códigos de fechamento

| `reason` | Código | Quando | `retry` | O cliente |
|---|---|---|---|---|
| `invalid` | 4000 | Quadro malformado, binário, sem `ref` ou com `t` desconhecido | — | Não reconecta: é bug; loga |
| `signed_out` | 4001 | A sessão do cookie mudou de usuário ou saiu | — | Não reconecta sem nova credencial |
| `denied` | 4003 | A reconferência disse não | — | Não reconecta sem nova credencial |
| `slow` | 4008 | Um quadro esperou mais de `streams.socket_write_secs` (10) para sair | — | Reconecta com espera |
| `full` | 4029 | Instância sem vaga | 60 a 300 s | Reconecta depois de `retry` |
| `full` | 4029 | Taxa de aberturas da chave | 1 a 5 s | Reconecta depois de `retry` |
| `renew` | 4012 | Vida máxima, barramento fechado (desligamento) ou assinatura que falhou | 1 a 10 s | Reconecta depois de `retry` |
| (nenhum) | 1009 / 1007 / 1006 | Mensagem grande demais, UTF-8 inválido, conexão caída ou morta | — | Reconecta com espera |

**Fechamento.** Depois de mandar o Close, o servidor espera o Close do cliente por até 2 s antes de largar o TCP. Um
RST imediato poderia perder o `stop`.

**Espera recomendada.** É a do `stream.js`: 1 s, dobrando até 30 s, com ±30%, e volta a 1 s depois de 60 s
conectado. O guia traz um cliente de exemplo em Rust com `tokio-tungstenite`, como referência, não como biblioteca.

**Buffers do `tungstenite`:**

- `read_buffer_size` de 4 KiB;
- `write_buffer_size` 0;
- `max_write_buffer_size` igual a `socket_max_reply_bytes` + 64 KiB.

A fila de saída é de 16 quadros, como no SSE. A medida do levantamento (de 137 KB para 6 a 8 KB por conexão
ociosa) é só do socket do axum e do `tungstenite`, sem o estado do rwfw. O guia não promete número por conexão do
rwfw.

### 7. A máquina com dois transportes

O `run` passa a produzir eventos tipados (`Out::Open`, `Message`, `Resync`, `Refresh(Batch)`, `Tick`, `Stop`) para um
`Transport`, no lugar do `mpsc::Sender<Bytes>`:

- **SSE** (página e `Data`): serializa byte a byte igual ao de hoje. O primeiro envio junta o padding, o `open` e o
  `resync` num `Bytes`, e o `retry` do `Stop` é sorteado na criação do `Out`. O `refusal` e os encoders viram
  funções do módulo SSE.
- **Socket:** três tarefas.
  - **Leitora.** Lê o `WebSocket`, marca o "último visto" num `AtomicU64`, aplica a taxa e a fila, responde 429 e 503
    sem bloquear e devolve o motivo do fim.
  - **Escritora.** Dona do `SplitSink`, com fila de 16, prazo `socket_write_secs` por quadro e o timer do Ping.
  - **Chamadas** (item 3).

  O encoder do socket descarta o `Refresh`, que o `finish` do `Data` manda antes do `stop`: o protocolo do socket não
  tem esse quadro.

O `run` ganha:

- o prazo do "último visto", dentro do braço do timer;
- o `quiesce` antes do `Stop`, para a resposta da chamada em curso sair antes;
- o despejo pelo mesmo caminho do `finish`.

A leitura **não** entra no `select!`. Com o `biased`, um cliente que inunda adiaria o barramento e os timers, e um
canal quente adiaria a leitura. Hoje um canal quente já adia os timers do SSE. Isso fica anotado e não muda no R25.

### 8. Desligamento

O `process::serve` ganha dois passos depois do `bus.close()` e antes de fechar os pools:

1. **Espera os sockets terminarem.** Cada socket, ao ver o barramento fechado, manda `stop renew` com 4012, faz o
   drain da chamada em curso e solta a conexão do conjunto da presença. O registro conta os sockets vivos (um
   `AtomicUsize` com `Notify`, que também alimenta o `/health`). O prazo é `socket_drain_secs` + 2 s.
2. **O ator de presença fecha a instância num statement:**
   `UPDATE rwfw_presence SET closing = true, expires_at = LEAST(expires_at, agora + grace) WHERE instance = $1`.

Só então os pools fecham e o processo sai. As conexões reconectam noutra instância dentro da carência, e o board não
pisca. O id da instância é aleatório por processo (por `Streams`). O `rwfw-tauri` tem o próprio `serve`, sem socket
nem presença, e não muda.

### 9. Dependências

- A feature `ws` do axum (0.8.9 puxa `tokio-tungstenite` 0.29), **ligada sempre** no `rwfw-core`, sem feature de
  Cargo nova: os streams do R23 também não têm feature. O código só é alcançado por uma rota que o app escreve. O
  tamanho do vendor é conferido no gate.
- `futures-util` direto (já na árvore pelo axum), para o `split`.
- `tokio-tungstenite` 0.29 direto, opcional, ligado pela feature `testing`, com
  `default-features = false, features = ["handshake"]`, para o `client_async` do teste.
- Sem `http2` e sem WebSocket sobre HTTP/2 (RFC 8441). O axum só aceita o CONNECT estendido com `http2`, e o nginx
  não suporta.

### 10. Configuração

Chaves novas em `streams`, com faixa no `StreamsConfig::check` e piso baixo no harness de teste:

| Chave | Padrão | Faixa |
|---|---|---|
| `socket_max_message_bytes` | 16384 | 1 KiB a 16 MiB |
| `socket_max_reply_bytes` | 262144 | 1 KiB a 16 MiB |
| `socket_queue` | 16 | 1 a 1024 |
| `socket_calls_per_minute` | 120 | 1 a 100.000 |
| `socket_calls_in_flight` | 32 | 1 a 10.000 |
| `socket_call_secs` | 30 | 1 a 300 |
| `socket_call_recheck_secs` | 5 | 0 a 300 (0 confere toda chamada) |
| `socket_drain_secs` | 5 | 0 a 60 |
| `socket_write_secs` | 10 | 1 a 300 |
| `socket_max_per_key` | 2 | 1 a 100 |
| `presence_ttl_secs` | 60 | 15 a 3600 |
| `presence_grace_secs` | 15 | 0 a 600, menor que o TTL |

A rajada de 20 chamadas é constante, e o guia diz. O exemplo YAML de `docs/STREAMS.md` e o teste de `config.rs`
ganham as chaves.

### 11. Os testes do app

```rust
let mut socket = app.socket("/api/demo/devices/socket")
    .header("authorization", format!("Bearer {token}"))
    .open()
    .await;
socket.assert_open().await;
let reply: HelloReply = socket.call("demo.hello", json!({ "machine": "m1" })).await.unwrap();
let error = socket.call::<Value>("demo.nope", json!(null)).await.unwrap_err(); // CallError { status: 404, .. }
socket.assert_message("demo.devices.7").await;
app.streams().sweep().await;                          // a rodada do ator agora
app.streams().assert_online("device:7").await;
socket.close().await;
app.travel(chrono::Duration::seconds(20));
app.streams().sweep().await;
app.streams().assert_offline("device:7").await;
```

- **`app.socket(path)`** serve o app (`serve()`), faz o handshake com o `client_async` e lê quadro a quadro. Tem
  `header`, `since`, `open`, `call`, `ping`, `send_raw` (para os quadros malformados), `next`, `assert_message`,
  `assert_resync`, `assert_stop`, `assert_closed(code)` e `close`. Cada leitura espera até 5 s, como no
  `TestStream`.
- **`app.streams()`** devolve um `TestStreams`, do módulo `testing`, com `sweep()`, `assert_online(chave)`,
  `assert_connected(chave)` e `assert_offline(chave)`. Não acrescenta `pub` ao `Streams`.
- **O relógio.** O `travel` move o "agora" da presença. Os timers do tokio (Ping, sinal de vida, `tick`, prazos) usam
  os pisos baixos do harness.
- **Duas instâncias.** O `another_instance` compartilha o `Clock`. Os testes de duas instâncias são só no Postgres,
  como os do barramento.

### 12. Dogfood: o demo

O módulo demo ganha um device de mentira, com o que o rwfw não tem pronto:

- **O extrator.** `DemoDevice`, com Bearer, `auth::token_hash` e 401 em JSON.
- **As tabelas.** `demo_devices` (hash do token, nome da máquina, `revoked_at`) e `demo_device_jobs`.
- **A página `/demo/devices`:**
  - cria o device e mostra o token uma vez;
  - revoga, com `recheck_key`;
  - manda um trabalho, que grava, publica e mostra `connected`;
  - lista os devices com quem está online (`online_keys`), num `<x-stream block="devices">` no canal `demo.devices`.
- **A rota** `GET /api/demo/devices/socket`, com três chamadas:
  - `demo.hello`, que grava o nome da máquina;
  - `demo.pending`, que devolve os trabalhos pendentes;
  - `demo.done`, que marca um trabalho como feito, de forma idempotente.
- **Os canais.** `demo.devices.{id}`, com `rules::nobody`, e `demo.devices`, para a página.

Os testes de integração do demo cobrem:

- a presença, que avisa a página aberta pelo SSE;
- a revogação, que fecha o socket;
- o pendente na reconexão;
- duas instâncias no Postgres: o socket na A e o trabalho na B; a presença lida na B; a varredura na B depois que a
  A some.

O e2e do Chromium não muda, porque a página é SSE.

### 13. Documentação, CLI e exports

- **`docs/SOCKETS.md`**, servido por `rwfw docs sockets`, com o link simbólico em `crates/rwfw-core/docs/`. Entra
  também na lista do `docs.rs` e no laço do smoke. O guia cobre:
  - quando usar o socket e quando o `Data` basta;
  - a rota;
  - o protocolo com as tabelas;
  - as chamadas, a idempotência e o "resultado desconhecido";
  - a presença e o `online` × `connected`;
  - mandar ao device e reentregar;
  - a revogação e a janela real;
  - os limites e a conta atrás de NAT;
  - o desligamento;
  - o proxy;
  - o que não logar (`Authorization`, `Cookie`, token em query);
  - os testes;
  - o cliente de exemplo em Rust;
  - a lacuna do ator (uma instância só com páginas não varre).
- **`docs/STREAMS.md`**: o `.presence` no `Data`, a correção do `max_total` e o link para o SOCKETS.
- **`docs/DISTRIBUTION.md`**: o proxy.
  - No nginx: `proxy_http_version 1.1`, `Upgrade $http_upgrade`, `Connection "upgrade"` e `proxy_read_timeout`
    acima de `tick_secs`.
  - Traefik e Cloudflare, sem número que não tenha fonte oficial. O tick de 15 s e o ping do cliente fazem o papel de
    heartbeat.
- **Skill `rwfw-sockets`**, registrada no `agents.rs`. A `rwfw-streams` ganha um ponteiro para ela.
- **Exports:**
  - `rwfw_core::streams::{Socket, SocketStream, Call, CallPresence}` e os marcadores de tipo;
  - `testing::{TestSocket, TestStreams, CallError}`;
  - o resto (`Out`, `Transport`, o ator) fica `pub(crate)`.
- **`CHANGELOG`, `UPGRADING` e `ROADMAP`.** Na ROADMAP:
  - o R25 vira ✅;
  - a decisão da rodada 4 ganha a linha do socket;
  - "Canais de presença" sai de "Fora desta leva", e entra lá "presença de pessoas nas páginas";
  - em "Ainda não discutido" entram o timer do `axum::serve` (o `header_read_timeout`) e o canal quente que adia os
    timers do stream.

## Mensagens

| Onde | Texto |
|---|---|
| Log, origem ou cookie recusado (`warn`, `rwfw::streams`) | O do `Data`, com `socket` no lugar de `data stream`, e "a cookie without Origin" no caso novo |
| Log, socket aberto e encerrado (`debug`, `rwfw::streams`) | `stream opened` e `stream ended` com `kind = "socket"`, chave, instância, IP, motivo, segundos e contagens (mensagens, chamadas, `busy`, 429) |
| Log, chamada (`debug`, `rwfw::sockets`) | `socket call`, com nome, ms e status. Sem o `data` |
| Log, 422 (`debug`, `rwfw::sockets`) | `socket call with invalid data`, com nome, campo e `kind` |
| Log, pânico (`error`, `rwfw::sockets`) | `a socket call panicked`, com nome e mensagem, agregado por minuto |
| Log, resposta grande (`warn`, `rwfw::sockets`) | `a socket call's reply is over streams.socket_max_reply_bytes`, com nome e tamanho |
| Log, erro de programação (`error`) | `a socket {problem}` (nome repetido, sem chave e os outros casos da tabela do item 1) |
| Log, presença (`warn`, `rwfw::presence`) | `presence round failed; trying again in {s}s`, com o erro |
| Log, saída (`debug`, `rwfw::presence`) | `presence left`, com o motivo (`expired`, `closing`) e a idade da linha |
| Resposta 500, tabela ausente | `the rwfw_presence table is missing: run the app's migrate command` |

## Onde o código mora

- `crates/rwfw-core/src/streams/socket.rs` (novo): o extrator, o construtor, o upgrade, a leitora, a escritora, a
  tarefa de chamadas e o `Call`.
- `crates/rwfw-core/src/streams/presence/` (novo): o ator, o conjunto, as rodadas, `online`, `connected`,
  `online_keys`, e o SQL dos dois bancos em `driver/postgres.rs` e `driver/sqlite.rs`, no formato do
  `schedule/driver/`.
- `crates/rwfw-core/src/streams/machine.rs`: o `Out`, o `Transport`, o encoder SSE e o `quiesce`.
- `crates/rwfw-core/src/streams/registry.rs`: o balde por chave, a contagem de sockets e o `drained`.
- `crates/rwfw-core/src/streams/mod.rs`: o `max_total` auto e o `/health`.
- `crates/rwfw-core/src/streams/data.rs`: o `.presence`.
- `crates/rwfw-core/src/process.rs`: os dois passos do desligamento.
- `crates/rwfw-core/src/error.rs`: o `AppError::parts`.
- `crates/rwfw-core/src/scope/request.rs`: o `ScopedDb::for_call`.
- `crates/rwfw-core/src/config.rs`: as chaves e as faixas.
- `crates/rwfw-core/src/migrations/202612210001_create_rwfw_presence.{sql,sqlite.sql,down.sql,down.sqlite.sql}`, e
  `migration/mod.rs`.
- `crates/rwfw-core/src/testing/socket.rs` (novo) e o `TestStreams`.
- `crates/rwfw-core/tests/sockets.rs` e `tests/presence.rs` (novos), com `required-features`.
- `crates/modules/demo/`: o extrator, as tabelas, as chamadas, a página e os testes.
- Docs, skill e CLI do item 13.

## O que a implementação mudou

- **A tabela `rwfw_presence` ganhou `ends_at`**, o teto (`opened_at` + 1,2 × `max_lifetime_secs`) gravado na
  entrada. A renovação faz `expires_at = LEAST(agora + ttl, ends_at)`: no SQLite o tempo é texto, e somar segundos a
  `opened_at` em SQL seria frágil.
- **O teto vale também no conjunto.** A entrada mais velha que o teto sai do conjunto na rodada completa, com um
  `warn`. Sem isso, a reinserção (a linha que outra instância varreu volta) anularia o teto de uma conexão que
  nunca saiu.
- **A conexão entra no conjunto logo antes do `open`**, e não depois. Assim a primeira chamada já acha a conexão
  para o `call.presence().channels(..)`. O ator junta por 100 ms antes de escrever, e o cliente que some antes do
  `open` não deixa linha.
- **As rodadas disparadas por entrada e saída** fazem só entradas, canais e saídas. A renovação e a varredura vêm
  na rodada do timer (`ttl/3`) e no `app.streams().sweep()`. As rodadas usam o pool do app (`state.db`).
- **A tabela ausente** é conhecida por uma consulta no boot e por uma rodada que falha com a tabela ausente. A
  marca sai com uma rodada que rodou um comando, ou com uma nova consulta, que a recusa dispara em segundo plano a
  cada 5 s no máximo: o `migrate` feito depois do boot vale na próxima tentativa do cliente, sem reiniciar. O `/health` mostra `streams.presence` com `connections`, `table` e `failing`.
- **O código da presença** ficou em `streams/presence/{mod,postgres,sqlite}.rs`, sem a pasta `driver/`.
- **O `max_total` auto** é lido no boot quando o app declara qualquer canal, e na primeira vaga quando não declara
  nenhum (o socket só de chamadas).
- **O `Socket`** é um alias de `SocketStream<(), Fresh, RecheckMissing>`. Os erros de leitura são classificados
  pelo `tungstenite` (`Capacity` e `Utf8`), que entrou como dependência direta.
- **O harness:** `TestSocket::next_frame` no lugar de `next` (o clippy confunde com o `Iterator`), e ainda
  `pings()`, `listen(..)`, `send_invalid_utf8()` e `TestStreams::try_sweep()`. O `Refused` traz o corpo como texto.
- **O teste do logout com cookie** saiu do `tests/sockets.rs` do core, que precisaria das migrações do `mod-auth`,
  e foi para os testes do demo no `rwfw-app`.
- **Não testado:** o "agora" do banco com o `Clock` não controlado, porque o harness sempre controla o relógio.
- **O gate:** o `check-sqlite-only` continua vermelho em `tests/schedule.rs:1413`, que o R25 não tocou. O
  `notices_in_a_burst_make_one_check` (R23) falhou uma vez no Postgres com a máquina em carga 30 e passou em 10
  rodadas depois: o primeiro aviso pode disparar a conferência antes de os outros chegarem.
- **Achado na implementação:** a tarefa que ouve os avisos se inscreve um instante depois do primeiro stream da
  instância, e um aviso publicado nesse intervalo só chega na reconferência periódica. Vem do R23 e ficou em "Ainda
  não discutido" na ROADMAP.

## Alternativas descartadas

- **O `<x-stream>` por WebSocket** (escolha 1). Custaria de 800 a 1.200 linhas sem consumidor.
- **Falar o protocolo do Pusher ou do Phoenix.** O Pusher traz a dupla codificação do `data`, os client events e a
  superfície toda. O Phoenix exige `join` por canal. O protocolo próprio tem poucos quadros e cabe num cliente
  `tungstenite` de cem linhas.
- **Canais assinados pelo cliente (`join`).** A rota decide os canais na abertura, como no `Data`.
- **Mensagem do cliente a outros clientes** (whisper, client events). O AnyCable avisa de injeção de HTML pelo whisper
  com nome do Turbo.
- **O conteúdo pelo barramento.** O NOTIFY limita a 8 KB, e todo papel do banco vê a mensagem.
- **Gancho do servidor na abertura para reentregar** (escolha 5).
- **Ack do cliente e fila durável no rwfw** (escolha 3). As referências tratam o transporte como "no máximo uma vez".
- **Presença por CRDT** (`Phoenix.Presence`). Com um banco central, a tabela com TTL resolve, e funciona no SQLite.
- **Presença escrita pela conexão.** O rascunho gravava a entrada antes do `open` e o `closing` depois do laço, e
  renovava por instância (`WHERE instance = $1`). Isso deixava online para sempre a linha de uma conexão que morreu
  sem o `closing`, não repunha a linha varrida numa queda do banco, entrava em laço de `renew` no SQLite ocupado e
  perdia o fechamento no desligamento. O ator com o conjunto em memória resolve os quatro.
- **Renovar a presença com um `UPDATE` por conexão.** Com 10.000 devices seriam 500 `UPDATE` por segundo.
- **O relógio do app em produção para a presença.** Uma instância com NTP quebrado apagaria a presença das outras.
- **O aviso de entrada só quando a chave estava offline.** Tinha corrida entre instâncias e podia não avisar. O aviso
  sempre custa um refresh a mais e não pisca.
- **`ref` opcional.** A chamada sem `ref` sumia sem rastro na parada. Com `ref` obrigatório, "sem resposta" quer dizer
  "resultado desconhecido".
- **Cancelar o handler no prazo.** O cancelamento no meio do commit tem resultado ambíguo e não desfaz o que não é do
  banco. O 504 responde e o handler termina.
- **O Pong como sinal de vida.** Um proxy L7 responde o Ping no lugar do cliente. O cliente manda `ping`.
- **Taxa de chamadas por conexão e vaga no balde do usuário.** Muitas conexões somariam taxa, e um usuário com mais de
  30 devices despejaria os próprios em carrossel. A taxa e a vaga são por chave.
- **Feature de Cargo `ws`.** Cada feature dobra a matriz de testes, e a dependência é pequena.
- **Recusar toda conexão sem `Origin`,** como o ActionCable. Quebraria o cliente nativo. Só o cookie sem `Origin` é
  recusado.
- **WebSocket sobre HTTP/2, `permessage-deflate`, quadro binário.** Nenhum app pede. A compressão abre o CRIME.
- **Modo de compatibilidade com o protocolo velho do clia.** A rota antiga do clia convive com a nova por uma versão,
  sem código no rwfw.

## Fora do R25

- **A presença de pessoas nas páginas.**
- **"A mais nova vence" entre instâncias.** Dentro da instância, o `socket_max_per_key` já faz isso.
- **Uma biblioteca cliente em Rust** (ou no `rwfw-tauri`). O guia traz o exemplo.
- **O `stream.js` por WebSocket, o `join` de canais e o fallback.**
- **Origens extras para WebView** (`streams.allowed_origins`). O WebSocket do navegador não manda Bearer, e a WebView
  usa o SSE.
- **O `header_read_timeout` do `axum::serve`** e **o canal quente que adia os timers do stream.** São anteriores ao
  R25 e vão para "Ainda não discutido".
- **O `v.blocks()`** (escolha 4).

## O que fica aberto

- **Os números.** Vêm das referências (Centrifuge, OWASP, AnyCable) e da revisão, e o guia diz que são ponto de
  partida.
- **O teste de carga** com o estado real do rwfw (memória por conexão, o pool com mil reconexões) fica para depois do
  R25, e o guia não promete números.

## Release

0.1.0-alpha.27. O que pode mudar para quem já usa:

- **Migração.** A tabela `rwfw_presence` precisa do `migrate`. O app que não usa presença fica com a tabela vazia.
- **`max_total` auto.** Num app que só tem canais `nobody`, passa de 1 para o teto pelo limite de arquivos abertos.
- **`/health`.** Ganha `streams.sockets` e `presence`.
- **Dependências.** O `rwfw-core` passa a ter a feature `ws` do axum e o `futures-util`. O app que já liga `ws` no
  próprio `Cargo.toml` (o clia) continua igual.

## Testes

- **Correções prévias:**
  - o app só com `nobody` abre duas conexões;
  - o `AppError::parts` dá o mesmo corpo do `into_response`.
- **SSE sem mudança:** os 35 testes de `tests/streams.rs` e os unitários de `src/streams/` passam iguais.
- **Protocolo:**
  - o `open` depois da assinatura;
  - `message`, `resync` (na abertura e no fim da lacuna) e `tick` com `at: null` na lacuna;
  - o `ping` do cliente e a conexão morta sem ele;
  - o Ping do servidor com o canal publicando sem parar;
  - o binário, o JSON malformado, a chamada sem `ref` e o `t` desconhecido;
  - a mensagem acima do limite (1009) e o UTF-8 inválido (1007);
  - o Close do servidor seguido da espera pelo do cliente.
- **Origem:**
  - o `Origin` de outro host e o `Sec-Fetch-Site` `cross-site` dão 403 sem upgrade;
  - sem `Origin` e sem cookie passa;
  - sem `Origin` com cookie dá 403;
  - o mesmo host passa;
  - o log do upgrade não traz cabeçalhos.
- **Construtor:**
  - os casos de 500 da tabela do item 1;
  - a rejeição de um GET sem upgrade;
  - o `max_channels`;
  - a vaga por chave com o despejo da mais velha da mesma chave, sem tocar páginas nem outras chaves;
  - a taxa de aberturas por chave;
  - o teto da instância.
- **Chamadas:**
  - a resposta pelo `ref`;
  - o nome desconhecido;
  - o 422 com campo e `kind`, sem o valor;
  - o `AppError` 4xx e 5xx, com `retry`;
  - o pânico;
  - o 504 com o handler terminando e comitando;
  - a ordem;
  - a fila cheia por número e por bytes;
  - o semáforo da instância;
  - a taxa por chave com duas conexões;
  - a reconferência antes da chamada (403 e `stop`, 503 na falha);
  - a resposta grande;
  - o drain na parada;
  - o `call.db()` comitado no `Ok` e desfeito no erro;
  - o escopo padrão e o `.scope`;
  - o `dispatch` dentro da chamada.
- **Reconferência e sessão:**
  - `recheck_key` e `recheck_user` dão `denied` em até 2 s;
  - o logout de um socket com cookie dá `signed_out`.
- **Presença**, em SQLite e em Postgres, com `travel`:
  - a entrada com aviso;
  - a segunda conexão (aviso a mais, sem piscar);
  - a saída na carência;
  - a reconexão dentro da carência sem estado offline;
  - a varredura com aviso de saída, um por chave;
  - a conexão solta sem `closing` (o guard);
  - a linha apagada à mão, reposta na rodada com aviso;
  - o teto absoluto;
  - a rodada que falha e repete;
  - a tabela ausente (500);
  - `online`, `connected` e `online_keys`;
  - a troca de canais;
  - o `.presence` no `Data`.
- **Várias instâncias** (Postgres, duas `TestApp` no mesmo banco):
  - o aviso cruza;
  - a presença lida na outra;
  - a varredura na outra;
  - o `recheck_key` cruza;
  - a corrida de entrada nas duas;
  - o "agora" do banco com o `Clock` não controlado.
- **Desligamento** (`tests/process.rs`, com `serve` de verdade): o `stop renew` com 4012 sai, e a linha fica em
  `closing` com a carência antes do `exit`.
- **Dogfood:** os testes do demo do item 12.

## Pronto quando

- O demo tem um device de mentira com socket, chamadas, presença na página, mandar trabalho e revogação, com testes em
  SQLite e em Postgres, inclusive com duas instâncias.
- O SSE das páginas e do `Data` sai igual ao da alpha.26.
- O desligamento manda `renew` aos sockets e deixa a presença na carência.
- `rwfw docs sockets` serve o guia, e a skill `rwfw-sockets` vai no `agents sync`.
- O gate passa inteiro:
  - fmt e clippy;
  - testes em SQLite e em Postgres;
  - e2e;
  - vendor e smoke.

## Etapas

A revisão de código estima cerca de 2.700 a 3.700 linhas de produção e 1.700 a 2.100 de teste.

| Etapa | O que entra | Produção | Testes |
|---|---|---|---|
| 0 | **Correções prévias.** `max_total` auto, `AppError::parts`, `ScopedDb::for_call`. Pode ir sozinha | 80 a 130 | 60 |
| 1 | **A máquina com o `Out` e o `Transport`.** O SSE sem mudar um byte | 350 a 450 | 40 |
| 2 | **O socket sem chamadas:** <br>• extrator, construtor, upgrade; <br>• leitora, escritora, Ping, sinal de vida; <br>• paradas e códigos, sessão, vaga por chave; <br>• desligamento, config, `/health`; <br>• `app.socket` | 900 a 1.200 | 500 a 650 |
| 3 | **As chamadas:** <br>• `.on` e `Call` com `call.db()`; <br>• fila, taxa, semáforo, reconferência; <br>• prazo, drain, erros | 350 a 500 | 350 a 450 |
| 4 | **A presença:** <br>• migração, ator e rodadas; <br>• desligamento do ator; <br>• `online` e `connected`; <br>• `.presence` no `Data`; <br>• `TestStreams` | 600 a 800 | 450 a 600 |
| 5 | **O demo** | 500 a 700 | 250 a 350 |
| 6 | **A documentação,** a skill, o CHANGELOG, o UPGRADING e o ROADMAP | — | — |
