# R18 — Barramento: driver em memória e Postgres LISTEN/NOTIFY

Status: proposta de 10/12/2026, esperando aprovação. Antes de escrevê-la, quatro escolhas foram feitas:

- **no Postgres, o aviso vai na transação de quem publica.** O `publish_in(&tx, ..)` faz `pg_notify` na própria
  transação. O aviso sai no commit e some no rollback, do mesmo jeito no `ScopedDb`, no `Scope::begin` e numa
  transação crua. É o que o R19 pede: o job e o aviso de que ele existe entram juntos. O custo é que os commits
  que publicam passam um por vez no cluster (veja [o que foi verificado](#verificado-num-postgres-16));
- **o driver em memória não roda com Postgres.** O `driver: auto` escolhe pelo banco: LISTEN/NOTIFY no
  Postgres, memória no SQLite. Pedir memória com Postgres é recusado no boot, porque o driver em memória não vê
  o commit de uma transação crua e entregaria o aviso antes do dado;
- **o `AppState.broadcaster` fica depreciado nesta alpha e sai na próxima.** O blog e o `FRONTEND.md` passam
  para o barramento já;
- **os testes usam o driver do banco do teste e gravam o que foi entregue.** O `app.bus()` do `TestApp` vê só
  o que fez commit, espera por um canal e injeta uma lacuna. Não existe um fake que grava cada publish na
  hora.

Item R18 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o banco por teste
e o relógio). O R19, o R20, o R21, o R23 e o R24 dependem dele.

## O que acontece hoje

Lido no código do rwfw e dos apps em 10/12/2026.

1. **O rwfw tem um broadcast global de HTML.** O `AppState.broadcaster` é um
   `tokio::sync::broadcast::Sender<String>` de capacidade 256, criado no `build` (`app.rs:287`). Só o módulo
   blog do rwfw usa:
   - o `POST /blog/posts` renderiza o card e manda o `<turbo-stream>` pronto (`posts/index.rs:47-61`);
   - o `GET /blog/posts/stream` assina tudo e manda cada fragmento por SSE (`posts/stream.rs:16-20`). Quando
     o assinante fica para trás, o `Lagged` é descartado calado, e a página perde o card sem saber.

   O HTML só chega à instância que tratou o POST. Com duas instâncias, metade das páginas não vê o post novo.
   E o HTML não pode cruzar instâncias de qualquer jeito: depende de quem vê a página, e o NOTIFY tem limite de
   8 KB.
2. **O `dev_reload` é outro broadcast, de capacidade 16** (`app.rs:288`). Avisa o navegador do dev que um
   arquivo mudou. É local por natureza e fica fora do barramento.
3. **Não há tarefa de fundo com ciclo de vida.** O `axum::serve` do `main.rs` gerado não tem
   `with_graceful_shutdown`, e a única tarefa de fundo do core é o observador do `dev_reload`, um laço sem fim.
   O `TestApp` derruba o banco do teste com `DROP DATABASE .. WITH (FORCE)` quando termina.

**Nos apps (levantamento de 10/12/2026):**

| App | Tempo real hoje | Laços e esperas | Instâncias | O que quebra com duas |
|---|---|---|---|---|
| Coffrebox | nenhum. O SSE do livereload saiu porque cada página abria uma conexão que não fechava e esgotava as 6 por host do navegador | nenhum laço no servidor. Os SDKs perguntam pelo snapshot a cada 5 min, no mínimo 30 s, com `If-None-Match` | uma (Coolify) | o rate limit em memória conta por instância (R21) |
| api-broker | nenhum. Feeds por cursor (`/v1/pagamentos/eventos?apos=<seq>`) | laços de 10 s (pagamentos, inbox), 30 s, 1 h e 24 h. A espera do lock por documento olha a cada 50 ms, até 65 s | uma, mas o código é escrito para várias réplicas (CAS, `SKIP LOCKED`, advisory locks) | circuit breaker, semáforo, cache do JWKS e cotas de download, todos por processo |
| lettrebox | nenhum | worker de 5 s com `SKIP LOCKED` e heartbeat de 15 s | uma | os jobs periódicos são enfileirados com um `SELECT` e depois um `INSERT`, sem lock, então duas instâncias podem enfileirar o mesmo |
| neodrive | nenhum. O desktop puxa o `change_log` com cursor a cada 30 s | nenhum no servidor | uma | nada em memória |
| portal do clia | WebSocket com hub em memória (`wired.rs:18-36`): presença e tarefas para o desktop e o navegador | heartbeat de 15 s do desktop | uma | a tarefa só chega se o POST cair na instância que segura o socket do device; o navegador só vê o que passou pela instância dele |

- **Ninguém usa o `broadcaster`, LISTEN/NOTIFY ou um broker.** O único Redis citado é uma alternativa
  descartada numa ADR do Vizzita. Fora dos apps rwfw, o `connect-nuvem` do Vizzita já faz LISTEN com um
  `tokio::sync::Notify` para juntar os avisos, um laço de 13 s de reserva e a regra "sem confiar em payload
  de NOTIFY": acorda e relê tudo.
- **Todo app espera por tempo fixo.** Um job novo do lettrebox espera até 5 s. Um webhook de pagamento do
  api-broker espera até 10 s para virar evento, embora o guia dele diga que o webhook é "o caminho imediato".
- **O portal do clia é o único com tempo real, e quebra com duas instâncias.** O barramento resolve isso:
  a instância que recebe o POST publica, e a que segura o socket entrega.

### Verificado num Postgres 16

Num container com o Postgres 16.15, no código do sqlx-postgres 0.8.6 (o que o sea-orm 1.1.20 traz) e no
`async.c` do Postgres:

- **o NOTIFY numa transação só sai no commit.** O rollback descarta. O `ROLLBACK TO SAVEPOINT` descarta os
  avisos do savepoint, e o `RELEASE` os passa para a transação de fora;
- **avisos iguais (canal e payload) na mesma transação viram um só**, mesmo que não estejam em sequência.
  Avisos de transações diferentes nunca se juntam. Dentro da transação a ordem é a do envio; entre transações,
  a do commit;
- **o payload vai até 7999 bytes.** Com 8000 o `pg_notify` dá erro (SQLSTATE 22023), e o erro aborta a
  transação inteira, com as escritas do request;
- **o `pg_notify` aceita canal de 1 a 63 bytes,** sensível a maiúsculas, e dá erro acima disso. O comando
  `NOTIFY` não aceita parâmetro (só literal), dobra maiúsculas e corta o nome em 63 bytes com um `NOTICE`;
- **o papel de execução do R17 faz LISTEN e `pg_notify` sem nenhum grant.** Qualquer papel do mesmo banco
  também faz: lê os avisos de todos e pode forjar qualquer um. O aviso não passa pelo RLS. Bancos diferentes
  não se veem;
- **todo commit que fez NOTIFY pega um lock global do cluster** (`LockSharedObject` no "database 0",
  `PreCommit_Notify`) e o segura durante o fsync e a espera da réplica síncrona. Esses commits passam um por
  vez, em todos os bancos do servidor, mesmo sem ninguém ouvindo. Medido local: 732 tps de commits que
  publicam contra 2636 sem. O Postgres 17, 18 e 19 têm o mesmo lock. Uma transação que só faz `pg_notify` não
  faz fsync segurando o lock;
- **a fila de avisos é do cluster, com 8 GB.** Uma sessão que fez LISTEN e fica parada numa transação segura a
  limpeza da fila para todos. Com a fila cheia, todo commit que faz NOTIFY falha. O
  `pg_notification_queue_usage()` mostra a fração usada, e o papel de execução pode chamá-lo;
- **quem faz LISTEN recebe os próprios avisos,** mas o publicador do rwfw é uma conexão do pool, e o ouvinte é
  outra, então o PID não identifica a instância;
- **não há replay.** O que fez commit antes do LISTEN, ou enquanto a conexão caiu, se perde. A ordem certa é
  LISTEN, commit, ler o estado e só então aplicar os avisos;
- **o `PgListener` do sqlx:**
  - reconecta sozinho e refaz o LISTEN de cada canal;
  - no `try_recv`, a reconexão aparece como `Ok(None)`, e o `recv` a esconde;
  - uma reconexão que falha vira `Err`, e o `ConnectionReset` deixa a conexão morta no lugar. Depois de um
    `Err`, o certo é jogar o ouvinte fora e montar outro;
  - não há keepalive: uma conexão meio aberta nunca dá erro;
  - os avisos esperam num canal sem limite até o `try_recv` ler, e o socket só é lido enquanto ele roda;
  - o `connect_with(&pool)` prende uma conexão do pool para sempre;
- **as opções de conexão do pool do app (`connect_options()`) levam a opção `role`.** Um pool de uma conexão
  montado com elas age como o papel de execução, também depois de reconectar;
- **LISTEN não passa por PgBouncer em modo transação** (o NOTIFY passa) e não roda numa réplica de leitura;
- **com o NOTIFY em cada banco de teste, os testes paralelos não se veem.** O `TestApp` dá commit de verdade
  no banco dele, então o driver do Postgres funciona nos testes.

## Quem usa

- **O dev do app:**
  - publica `orders.42` quando o pedido muda, na transação que o muda;
  - assina canais num handler de SSE ou numa tarefa, e relê o estado quando chega uma lacuna.
- **O R19:** enfileira e publica `rwfw.jobs` na mesma transação. O worker assina e, a cada aviso ou lacuna,
  procura jobs com `SKIP LOCKED`.
- **O R20:** pode publicar a soltura do lease no desligamento, para outra instância assumir sem esperar o TTL.
- **O R21:** a invalidação do cache em memória entre instâncias, e a lacuna esvazia o cache local.
- **O R23 e o R24:** o endpoint SSE único assina os canais da página, e o evento publica `orders.{id}`. Cada
  instância manda `<turbo-stream action="refresh">` às conexões dela.
- **Os apps:** veja os avisos na seção [Release](#release).

## O que muda

1. **`state.bus`, um barramento por app.**

   ```rust
   use rwfw_core::bus::Message;

   // na transação do request: sai no commit, some no rollback
   state.bus.publish_in(&db, Message::new("orders.42", "42")).await?;

   // fora de transação, sai já
   state.bus.publish(Message::new("catalog", "prices")).await?;
   ```

   - **`Message`** tem o canal, o id e uma origem opcional:
     - **o canal** é o nome lógico (`orders.42`, `blog.posts`, `rwfw.jobs`): letras ASCII, dígitos, `.`, `_`,
       `:` e `-`, de 1 a 200 bytes. O prefixo `rwfw.` é do framework, e `rwfw.bus.` é recusado;
     - **o id** é um texto opaco de até 200 bytes, sem caractere de controle. Pode ser vazio. O barramento não
       o interpreta;
     - **a origem**, com `Message::new(..).with_origin(request_id)`, tem até 100 bytes. Serve para a aba que fez
       a mudança não se recarregar (R24). O R18 só a carrega.

     Esses limites deixam o payload abaixo de 1 KB, longe dos 7999 bytes, então nunca há erro do Postgres por
     tamanho. O nome errado é recusado antes do SQL, com um `BusError`, e a transação de quem publica continua
     inteira.
   - **`publish_in(&conn, message)`** aceita qualquer `ConnectionTrait`: o `ScopedDb`, a transação do
     `Scope::begin`, uma transação crua ou o próprio `state.db`. No Postgres faz
     `SELECT pg_notify($1, $2)` nessa conexão, com os valores como parâmetros.
   - **`publish(message)`** é o `publish_in(&state.db, ..)`: um comando sozinho, que sai na hora.
   - Erro do banco ao publicar volta como `BusError::Database`. Dentro de uma transação, o Postgres já a
     abortou, como acontece com qualquer erro de SQL.

2. **`subscribe`: assinatura por nome exato, local ao processo.**

   ```rust
   use rwfw_core::bus::Delivery;

   let mut sub = state.bus.subscribe(["orders.42", "orders.43"]).await?;
   // agora leia o estado; daqui em diante nada se perde sem aviso
   while let Some(delivery) = sub.recv().await {
       match delivery {
           Delivery::Message(m) => { /* m.channel(), m.id(), m.origin() */ }
           Delivery::Gap(_) => { /* pode ter perdido mensagens: leia o estado de novo */ }
           _ => {}
       }
   }
   ```

   - **Uma assinatura tem um ou mais canais,** fixos ao criar. O R23 abre uma por conexão SSE com os canais da
     página. Assinar não faz SQL: o barramento guarda um mapa de canal para assinaturas, e o Postgres só vê um
     LISTEN por processo.
   - **A assinatura é um `Stream` de `Delivery`,** e sai do mapa quando é largada (quando a conexão SSE fecha,
     por exemplo).
   - **`Delivery::Gap`** quer dizer "pode ter perdido mensagens desde a última entrega". Chega quando:
     - o ouvinte reconectou, ou o heartbeat não voltou;
     - a assinatura encheu: cada uma guarda até `bus.buffer` mensagens (256 por padrão) e, cheia, descarta e
       marca a lacuna. O ouvinte nunca espera um assinante lento;
     - a assinatura foi criada antes de o barramento estar ouvindo (abaixo);
     - um teste a injetou.

     O motivo vem no `Gap`, e o enum é `#[non_exhaustive]`.
   - **A regra para não perder nada:** assine, depois leia o estado, depois aplique as mensagens; numa lacuna,
     leia o estado de novo. O `subscribe` só volta quando o LISTEN já vale. Na primeira assinatura, ele espera o
     barramento começar a ouvir por até 5 s. Se não der, volta mesmo assim, com um `warn`, e a assinatura recebe
     uma lacuna quando o barramento começar a ouvir.
   - **`Subscription::recv` devolve `None`** quando o app acabou (o barramento foi largado).

3. **O que o barramento promete.**
   - **É um aviso, e a verdade está no banco.** A entrega é no máximo uma vez, com o sinal de lacuna. Quem
     consome relê a fonte: a tabela de jobs, o lease, o cache ou a página. Nenhum consumidor precisa de "pelo
     menos uma vez", porque todos têm a sua fonte.
   - **Não conte mensagens.** Avisos iguais na mesma transação viram um só no Postgres.
   - **A ordem:** a do commit entre instâncias, porque a fila do Postgres é uma só. Numa assinatura, a ordem em
     que o ouvinte recebeu.
   - **O payload é público dentro do banco.** Qualquer papel do banco lê e forja avisos. Nunca ponha dado de
     tenant ou segredo no canal ou no id. Quem recebe relê com o escopo dele (R17), e o R23 assina o canal que o
     navegador ouve. O barramento não carrega tenant.

4. **Driver do Postgres.**
   - **Um canal do Postgres por app, fixo:** `bus.channel`, `rwfw_bus` por padrão. O canal lógico vai dentro do
     payload. Assim o limite de 63 bytes vale só para esse nome, e assinar não faz LISTEN. Dois apps (ou dois
     ambientes) no mesmo banco precisam de `bus.channel` diferentes. Com bancos separados, o padrão serve.
   - **O formato do payload é estável e documentado,** para um trigger ou outro serviço publicar:

     ```sql
     SELECT pg_notify('rwfw_bus', json_build_object('c', 'orders.' || NEW.id, 'i', NEW.id::text)::text);
     ```

     As chaves são `c` (canal), `i` (id) e `o` (origem, opcional). Chave desconhecida é ignorada. Um payload
     que não é JSON ou não tem `c` válido vai para o log em `debug` e é descartado. O payload não tem nada que
     mude a cada envio, para os avisos iguais se juntarem.
   - **A entrega na própria instância vem pelo eco do Postgres.** O ouvinte recebe o que a própria instância
     publicou, depois do commit e na ordem do commit. Não há entrega local na hora do publish, porque ela
     chegaria antes do commit e também nos rollbacks.
   - **O ouvinte:**
     - tem um pool próprio de uma conexão, montado com as opções de conexão do pool do app. Age como o papel de
       execução e não toma lugar do pool dos requests;
     - nasce na primeira assinatura. Um app que não assina nunca abre essa conexão;
     - roda numa tarefa que lê sempre com `try_recv`, nunca entra em transação e entrega sem esperar ninguém;
     - no `Ok(None)` (reconectou), manda uma lacuna a todas as assinaturas;
     - num `Err`, manda a lacuna, espera de 1 s a 30 s (dobrando a cada falha) e monta ouvinte e pool de novo;
     - termina quando o barramento é largado, e fecha o pool dele.
   - **O heartbeat:** a cada `bus.heartbeat_secs` (30 por padrão), o ouvinte publica um ping na própria conexão
     e lê o `pg_notification_queue_usage()` na mesma volta. O ping vai no canal reservado `rwfw.bus.ping`, que
     não chega a nenhuma assinatura. Se o ping não volta no mesmo prazo, o ouvinte é refeito e as assinaturas
     recebem a lacuna. Isso pega a conexão meio aberta, que o sqlx não percebe. Com a fila acima de 50%, vai um
     `warn`.
   - **PgBouncer:** o publish passa por qualquer modo, mas o LISTEN precisa de conexão direta com o primário.
     `bus.listen_url` dá uma URL só para o ouvinte, com o mesmo `runtime_role` do app. O boot confere que ela
     cai no mesmo banco (`current_database()`) e recusa se não cai.

5. **Driver em memória.**
   - É o do SQLite: dev, desktop e testes no SQLite. Entrega na hora, no mesmo processo.
   - Não junta avisos iguais e só dá lacuna quando a assinatura enche.
   - No SQLite o `ScopedDb` grava sem transação, então o publish vem depois do dado. Numa transação crua do
     SQLite (o `Scope::begin`, o `begin()` aninhado), o aviso sai antes do commit. Mas o pool do SQLite tem uma
     conexão só, e quem relê espera o commit; num rollback, o aviso fica sem mudança, o que um aviso pode ter.

6. **A configuração.**

   ```yaml
   bus:
     driver: auto          # auto | postgres | memory
     channel: rwfw_bus     # o canal do Postgres: [a-z0-9_], até 63 bytes
     listen_url: ~         # opcional: o primário direto, para o LISTEN atrás de um PgBouncer
     heartbeat_secs: 30
     buffer: 256           # mensagens por assinatura antes da lacuna
   ```

   A seção toda é opcional. O boot recusa:
   - `memory` com Postgres e `postgres` com SQLite;
   - um `channel` inválido;
   - `listen_url` sem Postgres, ou em outro banco.

7. **`AppState.bus`, e o `broadcaster` depreciado.**
   - O `AppState` ganha o campo `bus: Bus`, montado no `build` depois do banco. É um por app, nunca global: o
     R14 roda muitos apps no mesmo processo.
   - O `broadcaster` ganha `#[deprecated]` com a nota "use `state.bus` (docs/BUS.md)" e sai na 0.1.0-alpha.20.
     Enquanto existe, funciona como hoje.
   - O `dev_reload` não muda.

8. **O blog do rwfw passa para o barramento.**
   - O `POST /blog/posts` publica `Message::new("blog.posts", post.id)` depois de gravar. Um erro ao publicar
     vai para o log e não falha o request, porque o post já foi gravado.
   - O `GET /blog/posts/stream` assina `blog.posts`. A cada mensagem, carrega o post e renderiza o card, na
     instância e na conexão de quem vê. Na lacuna, manda `<turbo-stream action="refresh">`: o Turbo 8.0.13
     vendorizado recarrega a página por morph.
   - O template não muda.

9. **Testes: `app.bus()`.**

   ```rust
   let bus = app.bus().await;          // começa a gravar a partir daqui
   app.post("/orders/42/pay").send().await.assert_redirect();
   bus.wait_for("orders.42").await;    // espera até 5 s e falha com o que chegou
   bus.settle().await;                 // tudo o que fez commit até aqui já chegou
   assert_eq!(bus.delivered().len(), 1);
   bus.gap().await;                    // manda uma lacuna a todas as assinaturas do app
   ```

   - O teste usa o driver do banco do teste: Postgres no banco do teste, memória no SQLite. Grava só o que foi
     entregue, então um rollback não aparece.
   - `app.bus()` assina tudo e começa a gravar dali em diante. No Postgres, abre o ouvinte só nos testes que o
     chamam, para não gastar conexão nos outros.
   - **`settle()`** publica um marcador e espera por ele. Como a ordem é a do commit, tudo o que fez commit antes
     já chegou. Assim "não publicou nada" se testa sem `sleep`.
   - O `TestBus` chega ao app como o relógio do R14: um task-local no `build_router`.

10. **O guia `docs/BUS.md`,** em inglês e servido por `rwfw docs bus`. Cobre:
    - os dois drivers e a escolha;
    - o `publish_in`, o `publish` e o `subscribe`;
    - a regra da lacuna;
    - as garantias e os limites;
    - o formato do payload para triggers;
    - o PgBouncer e a réplica;
    - o custo do lock no commit: publique no máximo uma vez por canal e id por transação;
    - a segurança;
    - os testes.

    O `FRONTEND.md` troca a seção "Real-time" pelo exemplo novo do blog. O `TESTING.md` ganha a seção do
    `app.bus()` e tira o barramento de "What is not here yet".

## Mensagens

Ao subir:

- "bus.driver is `memory`, but the database is Postgres; the memory bus cannot see when a transaction
  commits, so subscribers would hear of changes before they are visible. Use `auto` or `postgres`";
- "bus.driver is `postgres`, but the database is SQLite; use `auto` or `memory`";
- "bus.channel `Orders` is not a valid Postgres channel: use lower-case letters, digits and `_`, up to 63
  bytes";
- "bus.listen_url reaches database `x`, but the app uses `y`; the listener would hear nothing";
- "bus.listen_url needs the Postgres driver".

Na execução:

- canal inválido: "bus channel `orders 42` is not valid: use ASCII letters, digits, `.`, `_`, `:` and `-`,
  1 to 200 bytes";
- canal reservado: "bus channel `rwfw.bus.ping` is reserved for the bus itself";
- id ou origem inválidos: "bus message id is longer than 200 bytes" e "bus message id has a control
  character";
- sem permissão no `pg_notify`: "the app's role cannot call pg_notify; run as a database admin: `GRANT
  EXECUTE ON FUNCTION pg_notify(text, text) TO <role>`";
- fila cheia: "the Postgres notification queue is full; a session that ran LISTEN is stuck in a transaction
  (see pg_stat_activity)".

No log (`warn`, alvo `rwfw::bus`):

- "the bus listener lost its connection; subscribers get a gap, and it reconnects in 2s";
- "the bus heartbeat did not come back in 30s; rebuilding the listener";
- "the Postgres notification queue is 62% full; a session that ran LISTEN may be stuck in a long
  transaction";
- "the bus is not listening yet after 5s; this subscription gets a gap when it is".

## Onde o código mora

- `crates/rwfw-core/src/bus/`:
  - `mod.rs`: `Bus`, `Message`, `Subscription`, `Delivery`, `Gap`, `BusError` e o mapa de assinaturas;
  - `wire.rs`: o payload JSON, nos dois sentidos;
  - `memory.rs`: o driver em memória;
  - `postgres.rs`: o ouvinte, o heartbeat e a reconexão, com `#[cfg(feature = "postgres")]`. Usa o
    `sea_orm::sqlx`, sem dependência própria do sqlx.
- `crates/rwfw-core/src/config.rs`: `BusConfig`, opcional, como o `security()`.
- `crates/rwfw-core/src/db.rs`: o `with_role` passa a `pub(crate)` para o `listen_url`.
- `crates/rwfw-core/src/app.rs`:
  - o campo `bus`, montado depois do banco;
  - as recusas;
  - o `broadcaster` depreciado.

  Ninguém monta o `AppState` à mão, então o campo novo não quebra nada.
- `crates/rwfw-core/src/testing/`: o `TestBus` e o `app.bus()`.
- `crates/modules/blog`: o POST e o stream.
- `crates/rwfw-cli/src/commands/docs.rs`: o guia `bus`.
- `docs/BUS.md` (com o link em `crates/rwfw-core/docs/`), `FRONTEND.md`, `FRONTEND_NPM_FREE.md`,
  `TESTING.md`, `ARCHITECTURE.md`, `MODULES.md`, as skills, CHANGELOG, UPGRADING e ROADMAP.

## Alternativas descartadas

- **Um canal do Postgres por canal lógico.** `orders.<uuid>` com prefixo de app passa de 63 bytes, cada
  conexão SSE faria LISTEN e UNLISTEN no banco, e assinar custaria SQL. Um canal fixo com o nome no payload
  não tem nenhum dos três problemas.
- **Mandar o aviso depois do commit, numa transação só de NOTIFY.** Seguraria o lock por menos tempo, mas só
  funciona onde o rwfw vê o commit. Numa transação crua não há gancho, e uma queda entre o commit e o envio
  perde o aviso. Foi a escolha descartada na entrevista.
- **Entregar local na hora e ignorar o próprio eco por um id de instância,** como o Phoenix. O Phoenix não tem
  transação. Aqui, a página leria antes do commit, e o rollback também avisaria.
- **Tabela de mensagens com polling,** como o Solid Cable, ou tabela com cursor, como o pg-bus. Dariam replay
  (o `Last-Event-ID` do SSE), mas custam uma escrita por aviso e um laço de leitura. Quem precisa de histórico
  já tem a tabela dele, e o navegador que reconecta recarrega a página.
- **O driver em memória com Postgres,** para um app de uma instância só. Foi recusado na entrevista: o aviso
  sairia antes do commit numa transação crua.
- **Um fake que grava cada publish na hora nos testes.** Gravaria os rollbacks e não exercitaria o
  LISTEN/NOTIFY.
- **O `recv` ou o `into_stream` do `PgListener`.** O primeiro esconde a reconexão, e o segundo morre no
  primeiro erro.
- **O ouvinte no pool do app.** Prenderia um lugar dos requests para sempre, e a reconexão esperaria na fila
  deles.
- **Um barramento global (`static`).** O R14 roda muitos apps, cada um num banco, no mesmo processo.
- **Assinatura por prefixo ou curinga.** Nenhum consumidor precisa: o `channels.rs` do R23 autoriza um nome
  concreto na conexão. Dá para pôr depois sem quebrar nada.
- **Redis.** O roadmap tira o Redis desta leva. Seria um terceiro driver atrás do mesmo `Bus`.

## Fora do R18

- O endpoint SSE único, o `<x-stream>` assinado e o `channels.rs` (R23). O WebSocket (R25).
- O `#[derive(Event)]`, o refresh por morph como padrão e o preenchimento da origem pelo
  `X-Turbo-Request-Id` (R24).
- O worker, os papéis `web`/`worker`/`all`, o intervalo de reserva da fila e o desligamento gracioso (R19). O
  lease (R20). A invalidação do cache e o rate limit (R21).
- Tenant e principal nos canais (R33). Métricas e OpenTelemetry (R32). O painel da fila (R30).
- Replay, presença e Redis.

## Release

0.1.0-alpha.19. Nada quebra:

- a seção `bus` é opcional;
- o ouvinte só abre conexão quando alguém assina;
- quem usa o `broadcaster` ganha um aviso de depreciação, e ele sai na alpha.20.

**No UPGRADING:**

1. trocar o `broadcaster` pelo barramento, com o exemplo do blog: publicar canal e id, e renderizar na
   conexão de quem vê;
2. atrás de um PgBouncer em modo transação, pôr `bus.listen_url` com o primário direto;
3. dois apps ou ambientes no mesmo banco: um `bus.channel` para cada.

**Avisos aos apps, pela inbox do ai-memory:**

- **Coffrebox:** nada a fazer. Quando o R23 chegar, o polling de 5 min dos SDKs pode virar um aviso.
- **api-broker:**
  - nada a fazer agora;
  - a espera do lock por documento, que olha a cada 50 ms até 65 s, pode assinar `doc.<id>` e acordar quando
    quem segura o lock publica ao soltar;
  - com o R19, o inbox de pagamentos deixa de esperar o laço de 10 s.
- **lettrebox:**
  - o worker de 5 s fica para o R19;
  - com duas instâncias, os jobs periódicos podem ser enfileirados duas vezes (um `SELECT` e depois um
    `INSERT`, sem lock), e o R20 resolve com o lease.
- **neodrive:**
  - nada a fazer agora;
  - se um dia o servidor avisar o desktop para puxar, o cursor por `BIGSERIAL` do `change_log` pode pular uma
    revisão que fez commit fora de ordem: duas pushes do mesmo usuário ao mesmo tempo. O aviso imediato deixa
    isso mais provável.
- **portal do clia:** não tem inbox; recebe pela main.
  - o hub do WIRED quebra com duas instâncias. Com o R18, o POST da tarefa publica `wired.device.<id>`, e a
    instância que segura o socket entrega; o mesmo vale para o navegador;
  - dois achados no hub de hoje: os senders do navegador não saem quando o socket fecha (só no `retain` do
    próximo envio), e a desconexão do device remove a entrada pelo `device_id`, o que derruba uma conexão mais
    nova do mesmo device.

## Testes

**Core, sem banco:**

- `Message`: os limites do canal, do id e da origem, os caracteres, o prefixo reservado e o erro de cada um;
- o payload: ida e volta, as chaves desconhecidas, o JSON do `json_build_object` (com espaços), o lixo
  descartado;
- `BusConfig`: o padrão, os drivers e o canal inválido;
- a assinatura: entrega, vários canais, saída do mapa ao largar, a lacuna quando enche e o `None` quando o
  barramento acaba.

**Core, no SQLite (memória):**

- `publish` e `publish_in` pelo `ScopedDb` chegam à assinatura;
- o `postgres` com SQLite e o `listen_url` são recusados no boot.

**Core, no Postgres:**

- **entrega:**
  - o `publish` chega à própria instância pelo eco;
  - dois apps no mesmo banco e no mesmo canal recebem os dois, o que simula duas instâncias;
  - com `bus.channel` diferentes, não se veem;
- **transação:**
  - o `publish_in` no `ScopedDb` só chega depois do commit;
  - nada chega no `Err`, no 5xx e no rollback de um savepoint; chega no `RELEASE`;
  - o mesmo no `Scope::begin`;
- **ordem e junção:** avisos iguais na mesma transação chegam uma vez; a ordem dentro da transação e entre
  transações;
- **limites:** um canal inválido no `publish_in` é recusado antes do SQL, e a transação ainda faz commit;
- **papel:** o app de teste já roda como o papel de execução e publica e assina sem grant;
- **reconexão:**
  - `pg_terminate_backend` no ouvinte dá a lacuna, e as mensagens seguintes chegam;
  - o banco que some (`DROP DATABASE`) não deixa a tarefa em laço depois que o app acaba;
- **heartbeat:** com um prazo curto, o ping vai e volta, e não chega a nenhuma assinatura;
- **fila cheia de uma assinatura:** com `buffer: 2`, a lacuna;
- **SQL de fora:** o formato de trigger da seção 4 chega à assinatura;
- **boot:** a memória com Postgres é recusada, e o `listen_url` para outro banco também;
- **ciclo de vida:** quando o app acaba, a conexão do ouvinte some do `pg_stat_activity`;
- **`pg_notify` sem permissão:** a mensagem com o `GRANT`.

**Testes do `TestApp`:** o `wait_for`, o `settle`, o `delivered`, o `gap` e a falha do `wait_for` com o que
chegou, nos dois bancos.

**Blog:** pelo `app.serve()`, o stream recebe o card de um post novo, e a lacuna manda o refresh.

**O que já existe continua passando:** a suíte inteira nos dois bancos, mais o e2e e o smoke.

## Pronto quando

- O `state.bus` existe com o `publish`, o `publish_in` e o `subscribe`, nos dois drivers, com a lacuna e as
  recusas do boot.
- O ouvinte do Postgres reconecta, faz o heartbeat, avisa da fila e termina com o app.
- O `app.bus()` existe nos testes.
- O `broadcaster` está depreciado, e o blog usa o barramento.
- O guia `rwfw docs bus`, o `FRONTEND.md`, o `TESTING.md`, as skills, o CHANGELOG, o UPGRADING e o ROADMAP
  estão atualizados.
- O gate passa.
