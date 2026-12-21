# R25 — O hub de devices: `streams::Socket`, chamadas do cliente e presença

Status: rascunho de 20/12/2026, antes da revisão adversarial. Depende do R18 (barramento), do R20 (relógio do app
nos jobs) e do R23 (canais e `streams::Data`), prontos na 0.1.0-alpha.25.

Os levantamentos estão em `~/trabalho/rwfw/r25/`: `pesquisa-codigo.md`, `levantamento-apps.md` e
`pesquisa-referencias.md`. As escolhas do Bruno estão em `escolhas.md`.

## Em uma página

Uma rota do app abre um WebSocket para um cliente fora do navegador, como um desktop ou um agente. A autenticação é a
da própria rota, como no `streams::Data`:

```rust
// crates/modules/wired/src/routes/api/wired/ws.rs
pub async fn get(socket: streams::Socket, device: DeviceAuth) -> Result<Response, AppError> {
    let device_id = device.id;
    let key = format!("device:{device_id}");
    Ok(socket
        .channels([channel!("wired.device.{id}", id = device_id)?])
        .user(device.user_id)
        .key(&key)
        .presence(&key, [channel!("wired.workspace.{id}", id = device.workspace_id)?])
        .with(device)
        .on("wired.hello", hello)
        .on("wired.pending", pending)
        .recheck(move |state| async move {
            DeviceRepository::new(state.db.clone()).is_active(device_id).await
        })
        .response())
}

async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<(), AppError> {
    // a request like any other: its transaction, its rules, state.dispatch
}
```

Pela mesma conexão passam três coisas:

1. **Do servidor ao cliente:** o aviso de cada mensagem dos canais, como no `streams::Data`, mais `resync`, `tick` e
   `stop`. O barramento continua levando só canal e id. O cliente busca o conteúdo com uma chamada ou por HTTP.
2. **Do cliente ao servidor:** chamadas com nome, que a rota registra com `.on(..)`. Cada uma é tratada por uma
   função com dados tipados e tem resposta pelo `ref`. Chamada sem nome registrado, com dados inválidos ou com erro
   do handler recebe resposta de erro, e a conexão continua aberta.
3. **Presença:** com `.presence(chave, canais)`, a conexão mantém viva uma linha em `rwfw_presence`. Quando a chave
   entra ou sai, os canais recebem um aviso, e a página que os ouve faz o refresh e lê
   `state.streams.online(&db, chave)`. A reconexão dentro da carência não pisca.

Para mandar uma tarefa a um device, o app grava a linha, publica no canal do device na mesma transação e pergunta
`online` para dizer a quem pediu se havia conexão. A garantia de entrega é a linha do banco. Ao abrir, e a cada
`resync`, o cliente pede o que está pendente.

As páginas continuam no SSE (`<x-stream>`), sem mudança.

## Escolhas do Bruno (20/12/2026)

1. **Escopo: hub de devices.** WebSocket para clientes fora do navegador, autenticado pela rota do app como o
   `streams::Data`. Mensagens do cliente declaradas pela rota do módulo, com regra. Envio do servidor a um device em
   qualquer instância, pelo barramento. As páginas continuam no SSE. Ficaram fora: o `<x-stream>` por WebSocket, o
   transporte das páginas sem chamadas do cliente, e adiar o R25.
2. **Presença do hub entra.** Tabela com TTL renovada pelo servidor. Entra na primeira conexão da chave, sai na
   última, com carência contra a reconexão. Aviso por canal para as páginas. Postgres e SQLite. A presença de pessoas
   nas páginas ficou fora.
3. **Entrega: aviso e "não conectado".** O app sabe se havia conexão em alguma instância. A garantia fica numa linha
   do banco do app, e o pendente volta quando o device conecta. Ficaram fora o ack do cliente no rwfw e a fila
   durável no rwfw.
4. **`v.blocks()`** (o handler saber quais blocos o refresh pediu): vai para "Ainda não discutido" na ROADMAP. Fora
   do R25.

Na escolha 3, a entrevista falava de "um gancho na conexão do device" que reentrega o pendente. O rascunho troca o
gancho do servidor pela chamada do cliente depois do `open` e do `resync`; o motivo está em "Alternativas
descartadas". Isso precisa da aprovação do Bruno.

## O que acontece hoje

### No rwfw

- O stream (`crates/rwfw-core/src/streams/`) tem uma máquina só (`machine.rs:401`, `run`) para a página e para o
  `streams::Data`. Ela cuida das regras, da reconferência, das vagas, da taxa de aberturas, do "mudou desde", das
  paradas e do fim da vida. O SSE está só na escrita: o `Writer` (`machine.rs:387`) recebe `String` já em SSE, e os
  construtores `sse()`, `Stop::event`, `Batch::event` e `resync_event` montam o texto.
- O `streams::Data` (`data.rs`) é o protocolo das páginas numa rota do app, para cliente fora do navegador. A rota
  autentica com o próprio extrator. O `Data` confere a origem (`check_origin`, `endpoint.rs:127`; sem `Origin` passa),
  lê o `since`, conta a vaga no balde do usuário ou do IP e obriga `.recheck(..)` ou `.no_recheck()` pelo tipo.
  `recheck_key("device:7")` reconfere as conexões abertas com essa chave em todas as instâncias.
- Não existe caminho do cliente ao servidor na conexão. O cliente fora do navegador usa a rota do app por HTTP.
- O axum está com `macros` e `http1` só, sem `ws` e sem `http2`. Não há `tokio-tungstenite` no workspace. O
  `tungstenite 0.23` só aparece como dependência de teste, pelo `chromiumoxide`.
- O desligamento (`process.rs:183`) fecha o barramento. As conexões vivas recebem `renew` e terminam.
- As tabelas do framework vêm em `crates/rwfw-core/src/migrations/`, com `.sql` e `.sqlite.sql`
  (`rwfw_jobs`, `rwfw_schedules`, `rwfw_mails` e outras). Os jobs e a agenda usam o relógio do app (`Clock`) para o
  "agora" gravado.

### Nos apps (levantamento de 20/12)

- **clia portal:** é o único app rwfw com WebSocket, com o axum `ws`, em `GET /app/api/wired/ws`.
  - **Clientes.** O desktop entra com Bearer `clia_wired_…` e o navegador do board com cookie.
  - **Protocolo.** Device → servidor: `device.hello` e `presence.heartbeat`. Servidor → device: `task.requested` e
    `device.revoked`. Servidor → navegador: `presence.snapshot`, `presence.updated` e `task.updated`. O status da
    tarefa volta por `POST /tasks/{id}/status`.
  - **Bugs que persistem no código de hoje:**
    - na reconexão, o socket antigo, ao fechar, apaga a entrada nova e marca o device offline (`wired.rs:40-44` e
      `86-96`);
    - o `REGISTRY` é do processo;
    - a presença fica velha quando o socket morre sem fechar;
    - o `delivered` não é ack;
    - nada reentrega a tarefa na reconexão;
    - o desktop não reconecta;
    - o socket do navegador não é revalidado;
    - não há conferência de `Origin`;
    - a fila por socket é `unbounded`.
- **vizzita Connect:** tem um WebSocket maduro, mas em NestJS, fora do rwfw. O handshake leva token e nonce. Tem
  ack, outbox com `offset`, ping de 30 s, a sessão substituída por identidade e reconexão de 5 s. Serve de
  referência; não migra.
- **neodrive, lettrebox, vizzita api-broker, coffrebox:** fazem polling. O que lhes falta é acordar o cliente, e o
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

A mudança no clia (o desktop fala o protocolo novo e reconecta) é do clia. O aviso da release explica o caminho.

## O que muda

### 1. O extrator `streams::Socket` e o construtor

`streams::Socket` é um extrator como o `streams::Data`. Ele lê o pedido de upgrade, o `since`, o endereço e a
conferência de origem. A rota autentica antes, com o próprio extrator, e um 401 da rota sai como resposta HTTP comum,
antes do upgrade.

```rust
socket
    .channels(names)               // ChannelName de channel!, padrões declarados (rules::nobody serve)
    .user(user_id)                 // a vaga conta no balde do usuário; os avisos do usuário reconferem
    .key("device:7")               // recheck_key("device:7") reconfere esta conexão
    .presence("device:7", canais)  // presença (item 4)
    .with(identidade)              // o valor que cada chamada recebe em call.who(); Clone + Send + Sync
    .on("wired.hello", handler)    // chamadas aceitas (item 3)
    .recheck(|state| async { .. }) // ou .no_recheck(); obrigatório pelo tipo, como no Data
    .response()                    // 101 e a conexão, ou 403 da origem
```

Regras do construtor, conferidas no `.response()`:

- **Canal.** Lista vazia, ou canal que nenhum padrão declara, é `invalid`. Passar de `streams.max_channels` corta a
  lista, como no `Data`. O socket pode não ter canal nenhum, mas só se tiver ao menos uma chamada; sem canal e sem
  chamada é `invalid`.
- **Chamada.** O nome segue a regra do canal: ASCII `[a-z0-9_.:-]`, de 1 a 100 bytes. Um nome repetido em `.on` é
  erro de programação: `response()` dá 500 e o log diz o nome.
- **`.with`.** Sem `.with`, o `call.who()` é `()`.
- **Origem.** `Sec-Fetch-Site` diferente de `same-origin`, ou um `Origin` de outro host, recebe 403 **antes** do
  upgrade, com o aviso de log do `Data`. Um `Origin` ausente passa: o navegador sempre manda `Origin` no handshake
  de WebSocket (RFC 6455, 4.1), e o cliente nativo não tem o cookie da vítima. Isso fecha o cross-site WebSocket
  hijacking mesmo para a rota que autentica por cookie.
- **Depois do upgrade.** Qualquer outra recusa (canal, vaga, taxa de aberturas, barramento que não assina, presença
  que não grava) acontece depois do upgrade: um quadro `stop` com o motivo e o fechamento com o código do item 6. O
  cliente trata as recusas num caminho só.

O socket conta como um stream: usa as mesmas vagas (`streams.max_per_user`, `max_per_ip`, `max_total`), a mesma taxa
de aberturas, a vida máxima (`streams.max_lifetime_secs`, espalhada), a reconferência e o fechamento do barramento no
desligamento. O `/health` passa a separar `streams.sockets` dentro de `streams.open`.

### 2. O protocolo

Quadros de texto, cada um com um JSON. Um quadro binário fecha a conexão com `invalid`. O tamanho máximo de mensagem
é `streams.socket_max_message_bytes` (64 KiB); acima disso, o `tungstenite` fecha com 1009. Não há
`permessage-deflate`. A versão vai no `open`; subprotocolos não são negociados.

**Do servidor ao cliente:**

| Quadro | Quando | Campos |
|---|---|---|
| `{"t":"open","v":1,"at":1734700000000}` | Primeiro quadro, depois da assinatura no barramento e da presença gravada | `at` como o `id` do SSE: o instante em ms, ou `null` quando a instância não sabe se está em dia |
| `{"t":"message","channel":"wired.device.7","id":"981","at":…}` | Cada mensagem dos canais, na hora | `id` é o texto da mensagem do barramento, até 200 bytes |
| `{"t":"resync","at":…}` | Na abertura com `since` atrasado ou desconhecido, e depois de uma lacuna do barramento | "Busque de novo pelo seu cursor" |
| `{"t":"tick","at":…}` | A cada `streams.tick_secs` (15) sem outro quadro | Mostra ao cliente que o servidor está vivo |
| `{"t":"reply","ref":7,"data":…}` | A resposta de uma chamada com `ref` | `data` é o que o handler devolveu, ou `null` |
| `{"t":"reply","ref":7,"status":422,"error":"…","errors":{…}}` | O erro de uma chamada com `ref` | O mesmo corpo do `AppError` nas rotas JSON; 5xx sai como `"Internal server error"` |
| `{"t":"stop","reason":"denied"}` | Antes de fechar | Os motivos do item 6, com `retry` em ms quando há |

Junto com o `tick`, o servidor manda um Ping do protocolo. O `tungstenite`, o navegador e o `ws` do Node respondem
sozinhos. Sem nenhum quadro do cliente (Pong, texto ou Close) por `2 × tick_secs + 5 s`, o servidor dá a conexão como
morta e encerra sem quadro.

**Do cliente ao servidor:**

```json
{"call": "wired.hello", "ref": 7, "data": {"workspace": "…"}}
```

- **`call`**: um nome registrado com `.on`.
- **`ref`**: inteiro de 1 a 2^53 − 1, opcional. Com `ref`, há sempre uma resposta, com sucesso ou com erro. Sem `ref`,
  o resultado não volta; o erro vai ao log em `debug`.
- **`data`**: opcional, `null` por padrão.

O `ref` é do cliente. O servidor não confere se ele se repete.

Um quadro que não é JSON, ou é JSON sem `call`, é bug do cliente: fecha com `invalid`. Já uma chamada que o servidor
não conhece recebe uma resposta de erro e a conexão continua. Os casos:

| Caso | `status` | `error` |
|---|---|---|
| Nome não registrado | 404 | `unknown call` |
| `data` que não desserializa no tipo do handler | 422 | a mensagem do serde, sem o valor |
| Fila de chamadas cheia (item 3) | 503 | `busy` |
| Acima da taxa | 429 | `too many calls`, com `retry` em ms |
| Handler acima de `streams.socket_call_secs` (30) | 504 | `timeout` |
| `AppError` do handler | o do erro | o do erro |
| Pânico no handler | 500 | `Internal server error`, com o pânico no log em `error` |

### 3. As chamadas: `.on(nome, handler)`

```rust
async fn hello(call: Call<DeviceAuth>, hello: Hello) -> Result<HelloReply, AppError>
```

- **Assinatura.** O handler é `Fn(Call<I>, T) -> Future<Output = Result<R, AppError>>`, com `T: DeserializeOwned` e
  `R: Serialize`. `()` como `T` aceita `data` ausente ou `null`; `()` como `R` responde `null`.
- **O que o `Call<I>` dá:** `state()`, `who() -> &I`, `user()`, `key()`, e `presence()` para trocar os canais da
  presença (item 4).
- **Igual a uma requisição.** A chamada roda com o `Clock` do app. O handler abre a própria transação, usa as regras
  do app e dispara eventos com `state.dispatch`. O rwfw não abre transação por chamada: o handler do HTTP também não
  abre.
- **Uma de cada vez, na ordem de chegada.** As chamadas de uma conexão rodam numa tarefa própria, uma por vez. A
  leitura, os avisos dos canais e o `tick` não esperam por ela. As que chegam enquanto uma roda esperam numa fila de
  `streams.socket_queue` (16). Com a fila cheia, a chamada nova recebe `busy`, sem rodar.
- **Taxa.** Um balde por conexão, com `streams.socket_calls_per_minute` (120) e rajada de 20. Acima disso, a chamada
  recebe 429 com `retry`, sem rodar. Quadros inválidos contam no balde.
- **Autorização.** Só são aceitas as chamadas que a rota registrou para esta conexão. Um nome que outra rota
  registra não serve aqui. O handler recebe a identidade que a rota autenticou (`call.who()`) e confere o que depende
  dos dados, como o hello do clia, que alega um workspace. Entre a revogação e a reconferência (até 2 s com
  `recheck_key`), uma chamada ainda pode rodar. O handler que não pode aceitar isso confere a revogação ele mesmo.
- **Fim da conexão.** Na parada (`renew`, `denied`, desligamento), a leitura para. A chamada em curso tem até
  `streams.socket_drain_secs` (5) para terminar, e a resposta dela sai antes do `stop`. As da fila recebem 503
  `closing`. Passado o prazo, a chamada em curso é cancelada (o drop do future desfaz a transação aberta) e não tem
  resposta. O cliente repete na reconexão. Por isso a chamada que escreve deve ser idempotente, por exemplo pelo id da
  tarefa.
- **Log.** Cada chamada sai em `debug` no alvo `rwfw::sockets`, com nome, ms e status, sem o `data`.

### 4. A presença: `.presence(chave, canais)`

A tabela nova `rwfw_presence`, com migração `.sql` e `.sqlite.sql`:

```sql
CREATE TABLE public.rwfw_presence (
    id          UUID PRIMARY KEY,      -- a conexão
    key         TEXT NOT NULL,         -- device:7
    channels    TEXT NOT NULL,         -- JSON: os canais avisados quando a chave entra ou sai
    instance    UUID NOT NULL,         -- a instância que renova
    closing     BOOLEAN NOT NULL DEFAULT FALSE,
    opened_at   TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX rwfw_presence_key ON public.rwfw_presence (key, expires_at);
CREATE INDEX rwfw_presence_expires ON public.rwfw_presence (expires_at);
```

O "agora" vem do `Clock` do app, como nos jobs e na agenda, e não do `NOW()` do banco. Assim os testes avançam o
relógio. A diferença de relógio entre instâncias, de poucos segundos, cabe com folga no TTL.

**Online.** A chave está online quando tem alguma linha com `expires_at > agora`.

**Ciclo de vida:**

1. **Abertura.** A linha entra com `expires_at = agora + ttl`, antes do `open`. Se nenhuma outra linha viva tem a
   mesma chave, os canais recebem `Message::new(canal, chave)`. Uma falha do banco aqui é `renew`, porque um device
   conectado e dado como offline engana mais do que uma reconexão.
2. **Renovação.** Uma tarefa por instância, que só sobe quando há presença declarada, renova a cada `ttl / 3`, com
   jitter, todas as linhas da instância que não estão fechando, num `UPDATE` só:
   `UPDATE rwfw_presence SET expires_at = agora + ttl WHERE instance = $1 AND NOT closing`. Isso dá um statement por
   instância a cada 20 s, não um por conexão.
3. **Fechamento.** Quando a conexão termina, por qualquer motivo, a linha passa a
   `closing = true, expires_at = min(expires_at, agora + grace)`. Não há aviso nessa hora.
4. **Varredura.** Na mesma tarefa, depois da renovação:
   `DELETE FROM rwfw_presence WHERE expires_at <= agora RETURNING key, channels`. Para cada chave devolvida que não
   tem mais linha viva, os canais recebem o aviso. O `DELETE` trava a linha, então cada linha sai por uma instância só.

Padrões: `streams.presence_ttl_secs` (60) e `streams.presence_grace_secs` (15). O que isso dá:

- **Reconexão dentro da carência** (a vida máxima, um deploy, uma troca de rede): a linha velha ainda está viva quando
  a nova entra, então não há aviso de entrada. Quando a velha sai na varredura, a nova está viva, então não há aviso
  de saída. Não pisca.
- **Fechamento limpo:** offline em até `grace + ttl/3` (35 s).
- **Conexão morta sem fechar:** o Ping detecta em até 35 s e a carência soma 15 s; offline em até cerca de 70 s.
- **Instância que cai:** as linhas dela param de ser renovadas e outra instância varre depois do TTL; offline em até
  80 s. Com uma instância só, a varredura acontece quando ela volta.

**Ordem dos avisos.** A ordem entre um aviso de entrada e um de saída não importa. A mensagem é só uma dica: a página
faz o refresh e lê a tabela. Uma corrida entre duas instâncias custa no máximo um refresh a mais.

**API de leitura:**

```rust
state.streams.online(&db, "device:7").await?                 // bool
state.streams.online_keys(&db, ["device:7", "device:9"]).await? // HashSet<String>
```

`call.presence().channels([..]).await?` troca os canais da linha da conexão. É para o hello do clia, em que o device
diz em qual workspace está. Os avisos seguintes vão aos canais novos. O handler que troca o workspace publica nos
canais velhos e nos novos, como em qualquer mudança dos dados dele.

**O que a presença não faz:**

- não guarda estado do device, como "ocupado" ou a versão: isso é dado do app, na tabela do app;
- não tem `info` nem a lista de quem está online num canal;
- não faz presença de pessoas nas páginas.

O `streams::Data` (SSE) também ganha `.presence(..)`. A máquina é a mesma, e o neodrive pode querer "outros devices
online" sem WebSocket.

### 5. Mandar ao device e reentregar

Nada novo na API:

```rust
// na transação que cria a tarefa
let task = repo.create_task(&txn, ..).await?;
state.bus.publish_in(&txn, Message::new(channel!("wired.device.{id}", id = device_id)?, task.id)).await?;
let online = state.streams.online(&txn, &format!("device:{device_id}")).await?;
// devolve { task_id, delivered: online } a quem pediu; a tarefa fica na tabela de qualquer jeito
```

O socket do device, em qualquer instância, recebe `{"t":"message","channel":"wired.device.7","id":"981"}`. O cliente
busca a tarefa com uma chamada (`wired.task` ou `wired.pending`) ou por HTTP.

**Pendente na reconexão.** O guia documenta este padrão:

1. O socket assina os canais antes de mandar o `open`. Daí em diante, nada se perde sem um `resync`.
2. Ao receber o `open`, o cliente chama `wired.pending`, que devolve as tarefas pendentes dele.
3. Ao receber um `resync`, o cliente chama de novo.
4. Uma tarefa criada entre a assinatura e a leitura chega duas vezes: na lista e no aviso. O cliente deduplica pelo id.

É o mesmo contrato do `streams::Data` e do barramento: a mensagem é uma dica, e quem recebe lê o estado.

**Revogação.** Na transação que revoga, o app chama `streams::recheck_key(&state.bus, &txn, "device:7")`. Toda
instância com uma conexão dessa chave reconfere em até 2 s. O `.recheck` devolve `false`, e a conexão recebe
`stop denied` e fecha com 4003. A presença sai na varredura seguinte.

**Duas conexões com a mesma chave** (dois desktops com o mesmo token, ou a velha que ainda não morreu): as duas
recebem as mensagens e as duas contam na presença. Isso é do app; "a mais nova vence" está em "Fora do R25".

### 6. Paradas e códigos de fechamento

O `stop` diz o motivo. O código de fechamento repete o motivo para o cliente que só olha o código.

| `reason` | Código | Quando | O cliente |
|---|---|---|---|
| `invalid` | 4000 | Quadro malformado ou binário, canal sem padrão, socket sem canal e sem chamada | Não reconecta: é bug; loga |
| `signed_out` | 4001 | Aviso de logout do usuário (`.user`) | Não reconecta sem nova credencial |
| `denied` | 4003 | A reconferência disse não (revogação) | Não reconecta sem nova credencial |
| `slow` | 4008 | O cliente não leu: um quadro esperou mais de `streams.socket_write_secs` (10) | Reconecta com espera |
| `full` | 4029 | Sem vaga, taxa de aberturas, ou uma conexão mais nova levou a vaga | Reconecta depois de `retry` (60 a 300 s) |
| `renew` | 4012 | Vida máxima, barramento fechado (desligamento), assinatura ou presença que falhou | Reconecta depois de `retry` |
| (nenhum) | 1009 / 1006 | Mensagem grande demais, ou conexão caída | Reconecta com espera |

A espera recomendada é a do `stream.js`: 1 s, dobrando até 30 s, com ±30%, e volta a 1 s depois de 60 s conectado. O
guia traz um cliente de exemplo em Rust com `tokio-tungstenite`, como referência, não como biblioteca.

**Fila de saída.** Por conexão, limitada a 16 quadros, como no SSE. A escrita ao socket tem prazo de
`streams.socket_write_secs`; passou do prazo, a conexão para com `slow`. Os buffers do `tungstenite` ficam pequenos:
`read_buffer_size` de 4 KiB, `write_buffer_size` 0 e `max_write_buffer_size` de 1 MiB. Pela medida do levantamento,
uma conexão ociosa cai de 137 KB para 6 a 8 KB, sem contar o estado do rwfw.

### 7. A máquina com dois transportes

O `run` passa a produzir eventos tipados (`Out::Open`, `Message`, `Resync`, `Refresh(Batch)`, `Tick`, `Stop`) em vez
de `String` SSE. Dois escritores serializam:

- **SSE:** página e `Data`, byte a byte igual ao de hoje. Os cerca de 80 testes de `tests/streams.rs` garantem.
- **Socket:** JSON e Ping.

O socket acrescenta ao `select!` do `run`:

- **a leitura:** Pong e texto marcam o "último visto"; texto vai às chamadas; Close encerra;
- **o prazo do "último visto"**;
- **o fim da tarefa de chamadas.**

A página continua com `Refresh`; o `Data` e o socket, com `Message` e `Resync`. A presença entra pelo `Live`: a
linha é gravada antes do `open` e fechada depois do fim do loop.

### 8. Dependências

- A feature `ws` do axum (0.8.9 puxa `tokio-tungstenite` 0.29), **ligada sempre** no `rwfw-core`, sem feature de
  Cargo nova. Os streams do R23 também não têm feature. As dependências são poucas e pequenas. O código só é
  alcançado por uma rota que o app escreve.
- O cliente de teste usa o `tokio_tungstenite::client_async` sobre um `TcpStream`, que vem com a feature `handshake`
  que o axum já liga.
- Sem `http2` e sem WebSocket sobre HTTP/2 (RFC 8441). O axum só aceita o CONNECT estendido com a feature `http2`, e
  o nginx não suporta.

### 9. Os testes do app

```rust
let mut socket = app.socket("/api/wired/ws").header("authorization", format!("Bearer {token}")).open().await;
socket.assert_open().await;
let reply: HelloReply = socket.call("wired.hello", json!({ "workspace": "w1" })).await.unwrap();
let error = socket.call::<Value>("wired.nope", json!(null)).await.unwrap_err(); // CallError { status: 404, .. }
socket.assert_message("wired.device.7").await;          // o aviso de um canal
app.streams().assert_online("device:7").await;
socket.close().await;
app.clock().advance(Duration::from_secs(20));
app.streams().sweep().await;                             // renovação e varredura agora, sem esperar a tarefa
app.streams().assert_offline("device:7").await;
socket.assert_stop("denied").await;                      // depois de recheck_key
```

- **`app.socket(path)`** serve o app (`serve()`), faz o handshake com o `client_async` e lê quadro a quadro. Os
  métodos: `header`, `since`, `open`, `call`, `send_raw` (para os testes de quadro malformado), `next`,
  `assert_message`, `assert_resync`, `assert_stop`, `assert_closed(code)` e `close`.
- **`app.streams()`**: `sweep()`, `assert_online(chave)` e `assert_offline(chave)`.
- **Leitura com prazo.** Cada leitura espera até 5 s, como no `TestStream`.

### 10. Dogfood: o demo

O módulo demo ganha um "device" de mentira:

- **A tabela** `demo_devices`, com o hash do token e `revoked_at`.
- **A rota de socket** `GET /api/demo/devices/socket`, com Bearer, e três chamadas:
  - `demo.hello`, que grava o nome da máquina;
  - `demo.pending`, que devolve os trabalhos pendentes;
  - `demo.done`, que marca um trabalho como feito, de forma idempotente.
- **A página** `/demo/devices`, com `<x-stream block="devices">` no canal `demo.devices`, que mostra quem está online
  com `online_keys`.
- **A ação** "mandar trabalho", que grava, publica e devolve `delivered`.

Os testes de integração do demo cobrem:

- a presença, que avisa a página aberta pelo SSE;
- a revogação, que fecha o socket;
- o pendente na reconexão;
- duas instâncias no Postgres: o socket na A e a publicação na B; a presença lida na B; a varredura na B depois que
  a A some.

O e2e do Chromium não muda, porque a página é SSE.

### 11. Documentação, CLI e exports

- **`docs/SOCKETS.md`**, servido por `rwfw docs sockets`, com o link simbólico em `crates/rwfw-core/docs/`. A lista do
  `docs.rs` e o laço do smoke também entram. O guia cobre:
  - quando usar (cliente fora do navegador que fala e escuta);
  - a rota;
  - o protocolo com as tabelas;
  - as chamadas;
  - a presença;
  - mandar ao device e reentregar;
  - a revogação;
  - os limites;
  - o proxy;
  - os testes;
  - o cliente de exemplo em Rust.
- **`docs/STREAMS.md`**: o `.presence` no `Data`, o `online`, e o link para o SOCKETS.
- **`docs/DISTRIBUTION.md`**: o proxy.
  - No nginx, `proxy_http_version 1.1`, `Upgrade $http_upgrade`, `Connection "upgrade"` e `proxy_read_timeout`
    acima de `tick_secs` (o padrão de 60 s serve com o tick de 15 s).
  - O Traefik do Coolify passa o upgrade sem configuração.
  - Atrás da Cloudflare, o tick de 15 s fica abaixo do limite ocioso.
- **Skill `rwfw-sockets`**, registrada no `agents.rs`. A `rwfw-streams` ganha um ponteiro para ela.
- **Exports:** `rwfw_core::streams::{Socket, Call, CallPresence}` e o `streams::presence` interno.
- **`CHANGELOG`, `UPGRADING` e `ROADMAP`.** Na ROADMAP:
  - o R25 vira ✅;
  - a decisão da rodada 4 ganha a linha do socket;
  - "Canais de presença" sai de "Fora desta leva", e entra lá "presença de pessoas nas páginas";
  - o `v.blocks()` entra em "Ainda não discutido".

## Mensagens

| Onde | Texto |
|---|---|
| Log, origem recusada (`warn`, `rwfw::streams`) | O do `Data`, com `socket` no lugar de `data stream` |
| Log, socket aberto e encerrado (`debug`, `rwfw::sockets`) | `socket opened` e `socket ended`, com canais, chamadas, presença, segundos e motivo |
| Log, chamada (`debug`, `rwfw::sockets`) | `socket call`, com nome, ms e status |
| Log, pânico no handler (`error`, `rwfw::sockets`) | `a socket call panicked`, com nome e a mensagem do pânico |
| Log, presença que falhou (`warn`, `rwfw::presence`) | `presence could not be renewed; the rows expire at their ttl unless the next round works`, com o erro |
| Log, nome repetido em `.on` (`error`) | `a socket registers the call {name} twice` |

## Onde o código mora

- `crates/rwfw-core/src/streams/socket.rs` (novo): o extrator, o construtor, o upgrade, a leitura e a escrita de
  quadros, a tarefa de chamadas, o `Call`.
- `crates/rwfw-core/src/streams/presence.rs` (novo): a tarefa da instância, a abertura e o fechamento da linha,
  `online` e `online_keys`, o SQL dos dois bancos.
- `crates/rwfw-core/src/streams/machine.rs`: o `Out` e os dois escritores, o `select!` com a leitura do socket.
- `crates/rwfw-core/src/streams/data.rs`: o `.presence`.
- `crates/rwfw-core/src/config.rs`: as chaves novas de `streams`.
- `crates/rwfw-core/src/migrations/2026122xxxxx_create_rwfw_presence.{sql,sqlite.sql,down.sql,down.sqlite.sql}`.
- `crates/rwfw-core/src/testing/socket.rs` (novo) e o `app.streams()`.
- `crates/rwfw-core/tests/sockets.rs` (novo) e `tests/presence.rs` (novo).
- `crates/modules/demo/`: a tabela, a rota, as chamadas, a página e os testes.
- Docs, skill e CLI do item 11.

## Alternativas descartadas

- **O `<x-stream>` por WebSocket** (escolha 1). Custaria 800 a 1.200 linhas sem consumidor. As páginas ficam no SSE.
- **Falar o protocolo do Pusher ou do Phoenix.** O Pusher daria clientes prontos, mas traz a dupla codificação do
  `data`, os client events e a superfície toda. O Phoenix exige o `join` por canal. O protocolo próprio tem seis
  quadros e cabe num cliente `tungstenite` de cem linhas.
- **Canais assinados pelo cliente (`join`).** A rota decide os canais na abertura, como no `Data`. Trocar exige
  reconectar. Para um device isso basta, e evita uma regra por canal na hora do `join`.
- **Mensagem do cliente a outros clientes (whisper, client events).** O AnyCable avisa de injeção de HTML pelo
  whisper com nome do Turbo. O cliente só fala com o servidor, por chamada registrada.
- **O conteúdo pelo barramento.** O NOTIFY limita a 8 KB, e todo papel do banco vê a mensagem. O barramento leva o
  id; o conteúdo vem pela chamada.
- **Gancho do servidor na abertura (`on_open`) para reentregar.** Seria um segundo caminho para o mesmo fim. A
  abertura, o `resync` depois de uma lacuna e o `since` atrasado pedem a mesma releitura. Com a chamada do cliente,
  os três casos usam um mecanismo só, e o servidor não guarda nada. É o desvio da escolha 3 que precisa de aprovação.
- **Ack do cliente e fila durável no rwfw** (escolha 3). Todas as referências tratam o transporte como "no máximo uma
  vez". A garantia é a linha do banco do app.
- **Presença por CRDT, como o `Phoenix.Presence`.** Com um banco central, a tabela com TTL e a varredura resolvem.
  Funciona no SQLite e cabe no barramento de hoje.
- **Renovar a presença por conexão.** Com 10.000 devices seriam 500 `UPDATE` por segundo. O `UPDATE` por instância
  faz um statement a cada 20 s.
- **Feature de Cargo `ws`.** A pesquisa sugeriu uma, para quem não usa não pagar. Mas cada feature dobra a matriz de
  testes, e a dependência é pequena.
- **Recusar a conexão sem `Origin`, como o ActionCable.** Quebraria o cliente nativo e não protege nada a mais: o
  navegador sempre manda `Origin`.
- **WebSocket sobre HTTP/2, `permessage-deflate`, quadro binário.** Nenhum app pede. A compressão abre o CRIME, e o
  `tungstenite` não a tem.

## Fora do R25

- **A presença de pessoas nas páginas**, como "quem está vendo". Precisaria do socket nas páginas, ou de um
  heartbeat por POST.
- **"A mais nova vence"** para a mesma chave em várias instâncias. Hoje as duas conexões vivem; a velha morre pelo
  Ping.
- **Uma biblioteca cliente em Rust** (ou no `rwfw-tauri`). O guia traz o exemplo.
- **O `stream.js` por WebSocket, o `join` de canais e o fallback.**
- **O `v.blocks()`** (escolha 4).

## O que fica aberto

- **Desligamento.** Ainda falta confirmar se o `with_graceful_shutdown` do axum 0.8.9 ignora as conexões já em
  upgrade. A spec supõe que sim. As conexões terminam pelo fechamento do barramento (`renew`) e a presença fica na
  carência. Se o axum esperar por elas, o desligamento espera até `jobs.shutdown_secs`, sem quebrar.
- **CSP.** Não é preciso mexer no `connect-src`: o socket não é aberto por página.
- **Os números.** Os padrões (64 KiB, 120 chamadas por minuto, fila de 16, TTL de 60 s, carência de 15 s) vêm das
  referências (Centrifuge, OWASP, AnyCable). A revisão pode mexer neles.

## Release

0.1.0-alpha.27. O que pode mudar para quem já usa:

- A migração `rwfw_presence` precisa do `migrate`. O app que não declara presença tem a tabela vazia.
- O axum passa a ter a feature `ws` no `rwfw-core`. O app que já liga `ws` no próprio `Cargo.toml` (o clia) continua
  igual.
- O `/health` ganha `streams.sockets`.

## Testes

- **Protocolo:**
  - o `open` depois da assinatura;
  - `message`, `resync` e `tick`;
  - o Ping e a conexão morta sem Pong;
  - o quadro binário, o JSON malformado e o quadro sem `call`;
  - a mensagem acima de 64 KiB.
- **Origem:**
  - o `Origin` de outro host e o `Sec-Fetch-Site` `cross-site` dão 403 sem upgrade;
  - sem `Origin` passa;
  - o mesmo host passa.
- **Chamadas:**
  - a resposta pelo `ref`, e sem `ref` não há resposta;
  - o nome desconhecido, o `data` inválido e o `AppError` 4xx e 5xx;
  - o pânico;
  - o `timeout`;
  - a ordem de execução;
  - a fila cheia (`busy`) e a taxa (429);
  - o drain na parada;
  - o nome repetido em `.on`.
- **Construtor:**
  - sem canal e sem chamada;
  - o canal sem padrão;
  - o `max_channels`;
  - a vaga cheia e a taxa de aberturas;
  - o `full` com despejo.
- **Reconferência:** `recheck_key` e `recheck_user` dão `denied` em até 2 s; o logout dá `signed_out`.
- **Presença**, em SQLite e Postgres, com o relógio do app:
  - a entrada com aviso;
  - a segunda conexão sem aviso;
  - o fechamento na carência;
  - a reconexão dentro da carência sem aviso nenhum;
  - a varredura com aviso de saída;
  - a instância que some;
  - `online` e `online_keys`;
  - a troca de canais pelo `call.presence()`;
  - o `.presence` no `Data`.
- **Várias instâncias** (Postgres, duas `TestApp` no mesmo banco):
  - o aviso cruza;
  - a presença lida na outra;
  - a varredura na outra;
  - o `recheck_key` cruza.
- **Desligamento:** o barramento fechado dá `renew` com 4012; a presença fica na carência.
- **SSE sem mudança:** os testes de `tests/streams.rs` passam iguais, byte a byte.
- **Dogfood:** os testes do demo do item 10.

## Pronto quando

- O demo tem um device de mentira com socket, chamadas, presença na página e revogação, com testes em SQLite e em
  Postgres, inclusive com duas instâncias.
- O SSE das páginas e do `Data` sai igual ao da alpha.26.
- `rwfw docs sockets` serve o guia, e a skill `rwfw-sockets` vai no `agents sync`.
- O gate passa inteiro:
  - fmt e clippy;
  - testes em SQLite e em Postgres;
  - e2e;
  - vendor e smoke.

## Etapas

1. **A máquina com o `Out`.** Os eventos tipados e o escritor SSE, sem mudar um byte. Os testes de streams passam.
2. **O socket sem chamadas.** O extrator, o construtor, o upgrade, os quadros do servidor, o Ping, as paradas e os
   códigos, a reconferência, o `app.socket`. Testes.
3. **As chamadas.** O `.on`, o `Call`, a tarefa, a fila, a taxa, o prazo, o drain, os erros. Testes.
4. **A presença.** A migração, a tarefa da instância, a abertura e o fechamento, o `online`, o `.presence` no `Data`,
   o `app.streams()`. Testes em SQLite, em Postgres e com duas instâncias.
5. **O demo**, com testes.
6. **A documentação**, a skill, o CHANGELOG, o UPGRADING e o ROADMAP.
