# R18 — Barramento: driver em memória e Postgres LISTEN/NOTIFY

Status: pronta em 10/12/2026, saiu na 0.1.0-alpha.19. A implementação acrescentou mensagens de log e o mapa
em `registry.rs` (veja [Mensagens](#mensagens) e [Onde o código mora](#onde-o-código-mora)). Antes de escrevê-la,
quatro escolhas foram feitas:

- **no Postgres, o aviso vai na transação de quem publica.** O `publish_in(&tx, ..)` faz `pg_notify` na própria
  transação. O aviso sai no commit e some no rollback, do mesmo jeito no `ScopedDb`, no `Scope::begin` e numa
  transação crua. É o que o R19 pede: o job e o aviso de que ele existe entram juntos. O custo é que as
  transações que publicam fazem commit uma por vez no servidor (veja [o que foi
  verificado](#verificado-num-postgres-16));
- **o driver em memória não roda com Postgres.** O `driver: auto` escolhe pelo banco: LISTEN/NOTIFY no
  Postgres, memória no SQLite. Pedir memória com Postgres é recusado no boot, porque o driver em memória não vê
  o commit de uma transação crua e entregaria o aviso antes do dado;
- **o `AppState.broadcaster` fica depreciado nesta alpha e sai na próxima.** O blog e o `FRONTEND.md` passam
  para o barramento já;
- **os testes usam o driver do banco do teste e gravam o que foi entregue.** No Postgres o `app.bus()` vê só o
  que fez commit. Ele também espera por um canal e injeta uma lacuna. Não existe um fake que grava cada
  publish na hora.

A spec passou por uma revisão adversarial antes de ir para aprovação: quatro leituras (fatos, código, itens
seguintes, falhas), cada uma com um verificador que tentou refutá-la. O que ela achou já está no texto.

Item R18 do [ROADMAP](../ROADMAP.md), onda 3 (Postgres como infraestrutura). Depende do R14 (o banco por teste
e o relógio). O R19 e o R23 dependem dele, e o R20, o R22, o R24 e o R25 dependem através deles. O R21 só o usa
se o cache ganhar uma camada em memória na frente do Postgres; nesse caso a linha dele no ROADMAP ganha o R18.

## O que acontece hoje

Lido no código do rwfw e dos apps em 10/12/2026.

1. **O rwfw tem um broadcast global de HTML.** O `AppState.broadcaster` é um
   `tokio::sync::broadcast::Sender<String>` de capacidade 256, criado no `build` (`app.rs:287`). Só o módulo
   blog do rwfw usa:
   - o `POST /blog/posts` renderiza o card e manda o `<turbo-stream>` pronto (`posts/index.rs:47-61`);
   - o `GET /blog/posts/stream` assina tudo e manda cada fragmento por SSE (`posts/stream.rs:16-20`). Quando
     o assinante fica para trás, o `Lagged` é descartado calado, e a página perde o card sem saber.

   O HTML só chega à instância que tratou o POST. Com duas instâncias, parte das páginas não vê o post novo.
   E o HTML não pode cruzar instâncias de qualquer jeito: depende de quem vê a página, e o NOTIFY tem limite de
   8 KB.
2. **O `dev_reload` é outro broadcast, de capacidade 16** (`app.rs:288`). Avisa o navegador do dev que um
   arquivo mudou. É local por natureza e fica fora do barramento.
3. **Não há tarefa de fundo com ciclo de vida.** O `axum::serve` do `main.rs` gerado não tem
   `with_graceful_shutdown`, e a única tarefa de fundo do core é o observador do `dev_reload`, um laço sem fim.
   O `TestApp` apaga o banco do teste com `DROP DATABASE .. WITH (FORCE)` quando termina.
4. **O `TurboStream::render` não escapa os atributos** (`view/turbo.rs:57-77`): `target` e `method` entram no
   HTML com `format!`. Hoje eles vêm do código do app. O R24 vai pôr ali a origem de um aviso, que vem de fora.

**Nos apps (levantamento de 10/12/2026):**

| App | Tempo real hoje | Laços e esperas | Instâncias | O que quebra com duas |
|---|---|---|---|---|
| Coffrebox | nenhum. O SSE do livereload saiu porque cada página abria uma conexão que não fechava e esgotava as 6 por host do navegador | nenhum laço no servidor. Os SDKs perguntam pelo snapshot a cada 5 min, no mínimo 30 s, com `If-None-Match` | uma (Coolify) | o rate limit em memória conta por instância (R21) |
| api-broker | nenhum. Feeds por cursor (`/v1/pagamentos/eventos?apos=<seq>`) | laços de 10 s (pagamentos, inbox), 30 s, 1 h e 24 h. A espera do lock por documento olha a cada 50 ms, até 65 s | uma, mas o código é escrito para várias réplicas (CAS, `SKIP LOCKED`, advisory locks) | circuit breaker, semáforo, cache do JWKS e cotas de download, todos por processo |
| lettrebox | nenhum | worker de 5 s com `SKIP LOCKED` e heartbeat de 15 s | uma | os jobs periódicos são enfileirados com um `SELECT` e depois um `INSERT`, sem lock, então duas instâncias podem enfileirar o mesmo |
| neodrive | nenhum. O desktop puxa o `change_log` com cursor a cada 30 s | nenhum no servidor | uma | nada em memória |
| portal do clia | WebSocket com hub em memória (`clia-wks/portal/crates/modules/app/src/wired.rs:18-36`): presença e tarefas para o desktop e o navegador | heartbeat de 15 s do desktop | uma | a tarefa só chega se o POST cair na instância que segura o socket do device; o navegador só vê o que passou pela instância dele |

- **Ninguém usa o `broadcaster`, LISTEN/NOTIFY ou um broker.** O único Redis citado é uma alternativa
  descartada numa ADR do Vizzita. Fora dos apps rwfw, o `connect-nuvem` do Vizzita já faz LISTEN com um
  `tokio::sync::Notify` para juntar os avisos, um laço de 13 s de reserva e a regra "sem confiar em payload
  de NOTIFY": acorda e relê tudo.
- **Os que esperam, esperam por tempo fixo.** Um job novo do lettrebox espera até 5 s. Um webhook de
  pagamento do api-broker espera até 10 s para virar evento, embora o guia dele diga que o webhook é "o caminho
  imediato".
- **O portal do clia é o único com tempo real, e quebra com duas instâncias.** O barramento resolve isso:
  a instância que recebe o POST publica, e a que segura o socket entrega.

### Verificado num Postgres 16

Num container com o Postgres 16.15, no código do sqlx-postgres 0.8.6 (o que o sea-orm 1.1.20 traz) e no
`async.c` do Postgres. O que veio só da documentação ou só da leitura do código está marcado.

- **o NOTIFY numa transação só sai no commit.** O rollback descarta. O `ROLLBACK TO SAVEPOINT` descarta os
  avisos do savepoint, e o `RELEASE` os passa para a transação de fora;
- **avisos iguais (canal e payload, byte a byte) na mesma transação viram um só**, mesmo que não estejam em
  sequência. Avisos de transações diferentes nunca se juntam. Dentro da transação a ordem é a do envio; entre
  transações, a do commit;
- **o payload vai até 7999 bytes.** Com 8000 o `pg_notify` dá erro (SQLSTATE 22023), e o erro aborta a
  transação inteira, com as escritas do request;
- **o `pg_notify` aceita canal de 1 a 63 bytes,** sensível a maiúsculas, e dá erro acima disso. O comando
  `NOTIFY` não aceita parâmetro (só literal), dobra maiúsculas e corta o nome em 63 bytes com um `NOTICE`;
- **o papel de execução do R17 faz LISTEN e `pg_notify` sem nenhum grant.** Qualquer papel do mesmo banco
  também faz: lê os avisos de todos e pode forjar qualquer um. O aviso não passa pelo RLS. Bancos diferentes
  não se veem;
- **toda transação que fez NOTIFY pega, no commit, um lock global do servidor** (`LockSharedObject` no
  "database 0", em `PreCommit_Notify`) e o segura durante o fsync e a espera da réplica síncrona. Essas
  transações fazem commit uma por vez, em todos os bancos do servidor, mesmo sem ninguém ouvindo. O lock é um
  por transação, não por aviso. Medido local: 732 tps de transações que publicam contra 2636 sem. O Postgres 17,
  18 e 19 têm o mesmo lock (leitura do código). Uma transação que só faz `pg_notify` não faz fsync segurando o
  lock;
- **a fila de avisos é do servidor, com 8 GB.** Uma sessão que fez LISTEN e fica parada numa transação, ou que
  não lê o socket, segura a limpeza da fila para todos. Com a fila cheia, o COMMIT de toda transação que fez
  NOTIFY falha (SQLSTATE 54000); o `pg_notify` em si não falha. O `pg_notification_queue_usage()` mostra a
  fração usada, e o papel de execução pode chamá-lo;
- **quem faz LISTEN recebe os próprios avisos,** mas o publicador do rwfw é uma conexão do pool, e o ouvinte é
  outra, então o PID não identifica a instância;
- **não há replay.** O que fez commit antes do LISTEN, ou enquanto a conexão caiu, se perde. A ordem certa é
  LISTEN, commit, ler o estado e só então aplicar os avisos;
- **o `PgListener` do sqlx (leitura do código):**
  - reconecta sozinho e refaz o LISTEN de cada canal;
  - no `try_recv`, a reconexão aparece como `Ok(None)`, depois que o LISTEN já foi refeito; o `recv` a
    esconde;
  - uma reconexão que falha vira `Err`, e o `ConnectionReset` deixa a conexão morta no lugar. Depois de um
    `Err`, o certo é jogar o ouvinte fora e montar outro;
  - cancelar um `try_recv` no meio da reconexão deixa o ouvinte num estado que reconecta calado na próxima
    consulta. Um ouvinte interrompido não pode ser reaproveitado;
  - não há keepalive: uma conexão meio aberta nunca dá erro;
  - o `try_recv` lê o socket direto. Fora de uma consulta na conexão do ouvinte, os avisos esperam no socket e,
    atrás dele, na fila do servidor: um ouvinte parado segura a fila de todos;
  - o `payload()` entra em pânico com bytes que não são UTF-8, o que um banco `SQL_ASCII` deixa um trigger
    mandar;
  - o `connect_with(&pool)` prende uma conexão do pool para sempre;
- **as opções de conexão do pool do app (`connect_options()`) levam a opção `role`.** Um pool de uma conexão
  montado com elas age como o papel de execução, também depois de reconectar;
- **LISTEN não passa por PgBouncer em modo transação** (o NOTIFY passa) e não roda numa réplica de leitura
  (documentação);
- **com o NOTIFY em cada banco de teste, os testes paralelos não se veem.** O `TestApp` dá commit de verdade
  no banco dele, então o driver do Postgres funciona nos testes.

O `SELECT pg_notify($1, $2)` com parâmetros pelo sea-orm, dentro do `ScopedDb`, não chegou a rodar no spike. O
primeiro teste do Postgres a ser escrito é esse, antes do ouvinte.

## Quem usa

- **O dev do app:**
  - publica `orders.42` quando o pedido muda, na transação que o muda;
  - assina canais num handler de SSE ou de WebSocket, e relê o estado quando chega uma lacuna.
- **O R19:** enfileira e publica `rwfw.jobs` na mesma transação. O worker assina e, a cada aviso ou lacuna,
  procura jobs com `SKIP LOCKED`. É ele que dá ao worker um jeito de pegar o barramento fora de um request.
- **O R20:** pode publicar a soltura do lease no desligamento, para outra instância assumir sem esperar o TTL.
- **O R21:** se o cache tiver camada em memória, invalida as chaves nas outras instâncias, e a lacuna esvazia
  o cache local.
- **O R23 e o R24:** o endpoint SSE único assina os canais da página, e o evento publica `orders.{id}`. Cada
  instância manda `<turbo-stream action="refresh">` às conexões dela.
- **Os apps:** veja os avisos na seção [Release](#release).

## O que muda

1. **`state.bus`, um barramento por app.**

   ```rust
   use rwfw_core::bus::Message;

   // na transação do request: sai no commit, some no rollback
   state.bus.publish_in(&db, Message::new("orders.42", order.id)).await?;

   // fora de transação, sai já
   state.bus.publish(Message::new("catalog", "prices")).await?;
   ```

   - **`Message::new(channel: impl Into<String>, id: impl Display)`** e
     **`.with_origin(impl Into<String>)`**. O `Message` tem campos privados e se lê por `channel()`, `id()` e
     `origin()`:
     - **o canal** é o nome lógico (`orders.42`, `blog.posts`, `rwfw.jobs`): letras ASCII, dígitos, `.`, `_`,
       `:` e `-`, de 1 a 200 bytes. Os nomes que começam por `rwfw.` são do framework, por convenção; só
       `rwfw.bus.` é recusado, porque é do próprio barramento. O app usa o nome do módulo como prefixo;
     - **o id** é um texto opaco de até 200 bytes, sem caractere de controle. Pode ser vazio. O barramento não
       o interpreta;
     - **a origem** é `[A-Za-z0-9_-]`, de 1 a 64 bytes, o formato do request id do Turbo. Serve para a aba que
       fez a mudança não se recarregar (R24); o R18 só a carrega. O conjunto fechado é porque ela vai parar
       num atributo HTML de outras páginas.

     O pior caso desses limites fica abaixo de 700 bytes de payload (o id com aspas escapadas dobra), longe
     dos 7999. O `wire.rs` escreve UTF-8 cru e ainda confere o tamanho final. O valor errado é recusado antes do SQL, com um `BusError`, e a
     transação de quem publica continua inteira.
   - **`publish_in(&conn, message)`** aceita qualquer `ConnectionTrait` que chegue ao banco do app: o
     `ScopedDb`, a transação do `Scope::begin`, uma transação crua ou o próprio `state.db`. No Postgres faz
     `SELECT pg_notify($1, $2)` nessa conexão, com os valores como parâmetros. Uma conexão com outro banco
     publicaria lá, e ninguém ouviria.
   - **`publish(message)`** é o `publish_in(&state.db, ..)`: um comando sozinho, que sai na hora. Dentro de
     um request que grava pelo `ScopedDb`, use o `publish_in(&db, ..)`: o `publish` chegaria às outras
     instâncias antes do commit, e elas releriam o estado velho.
   - **Erros:**
     - erro do banco volta como `BusError::Database`, e o `?` num handler o converte em `AppError` pelo
       mesmo caminho do `DbErr`;
     - dentro de uma transação, o Postgres já a abortou, como com qualquer erro de SQL. Propague com `?`.
       Logar e seguir só serve para o `publish`, fora de transação: com a transação abortada, o commit do fim
       do request vira rollback calado;
     - a fila cheia não aparece no `publish_in` dentro de uma transação: aparece no commit dela (veja
       [Mensagens](#mensagens)). Em autocommit (o `publish`, ou o `publish_in(&state.db, ..)`), volta como
       `BusError`.
   - **`BusError` é `#[non_exhaustive]`.**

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

   - **`subscribe(channels: impl IntoIterator<Item = impl Into<String>>)`.** Uma assinatura tem um ou mais
     canais, fixos ao criar. Canal repetido conta uma vez, e a lista vazia é um `BusError`. O R23 abre uma por
     conexão SSE, com os canais da página.
   - **Assinar não faz SQL.** O barramento guarda um mapa de canal para assinaturas, e o Postgres vê um LISTEN
     por app. A assinatura é um `Stream` de `Delivery` e sai do mapa quando é largada (quando a conexão SSE
     fecha, por exemplo).
   - **`Delivery` é `#[non_exhaustive]`:** `Message(Message)` ou `Gap(Gap)`. O `Gap` tem `reason()`, um
     `GapReason` também `#[non_exhaustive]`.
   - **`Delivery::Gap`** quer dizer "pode ter perdido mensagens desde a última entrega". Chega quando:
     - o barramento voltou a ouvir depois de uma queda (seção 4);
     - a assinatura encheu: cada uma guarda até `bus.buffer` mensagens (256 por padrão). Cheia, ela descarta e
       marca a lacuna, porque o barramento nunca espera um assinante lento;
     - a assinatura foi criada enquanto o barramento não ouvia (abaixo);
     - um teste a injetou.
   - **A regra para não perder nada:** assine, depois leia o estado, depois aplique as mensagens; numa lacuna,
     leia o estado de novo.
   - **Quando o barramento não está ouvindo,** no começo ou numa queda, o `subscribe` espera até 5 s. Se der,
     volta sem lacuna, e quem chamou lê o estado depois. Se não der, volta mesmo assim, e a assinatura recebe a
     lacuna quando o barramento voltar a ouvir. O `warn` sai uma vez por queda, não por assinatura.
   - **`bus.close()`** encerra o barramento: as assinaturas terminam (`recv` devolve `None`), o ouvinte
     para, e assinar de novo dá `BusError::Closed`. Pode ser chamado mais de uma vez. O `TestApp` o chama ao
     terminar, e o R19 no desligamento gracioso. Quem segura o `AppState` (um handler de SSE, um worker)
     mantém o barramento vivo, então largar o app não basta para encerrá-lo.

3. **O que o barramento promete.**
   - **É um aviso, e a verdade está no banco.** A entrega é no máximo uma vez, com o sinal de lacuna. Quem
     consome relê a fonte: a tabela de jobs, o lease, o cache ou a página. Nenhum consumidor precisa de "pelo
     menos uma vez", porque todos têm a sua fonte.
   - **Não conte mensagens.** O Postgres junta avisos iguais da mesma transação, e o driver em memória não.
   - **A ordem:** a do commit entre instâncias, porque a fila do Postgres é uma só. Numa assinatura, a ordem em
     que o barramento recebeu.
   - **O payload é público dentro do banco.** Qualquer papel do banco lê e forja avisos.
     - Ids (de tenant, de usuário, de registro) podem ir no canal e no id: todos os papéis os veem, mas não
       são segredo. Conteúdo, dado pessoal e segredo nunca vão.
     - Quando os ids não são únicos entre tenants, ponha o tenant no canal (`t:9.orders.42`). Sem isso, uma
       página de outro tenant recarrega à toa; ela não vê nada a mais, porque relê com o escopo dela (R17).
     - O id e a origem que chegam são texto não confiável: escape ao pôr em HTML.
     - O R23 assina o canal que o navegador ouve. O barramento não carrega tenant nem principal (R33).
   - **O custo:** toda transação que publica faz commit uma por vez no servidor, com o fsync. Publique de
     transações que já gravam, ponha vários avisos na mesma transação em vez de chamar o `publish` várias
     vezes, e nunca publique de um caminho só de leitura: a transação ganharia um XID e o lock.

4. **Driver do Postgres.**
   - **Um canal do Postgres por app, fixo:** `bus.channel`, `rwfw_bus` por padrão. O canal lógico vai dentro do
     payload. Assim o limite de 63 bytes vale só para esse nome, e assinar não faz LISTEN. Dois apps (ou dois
     ambientes) no mesmo banco precisam de `bus.channel` diferentes. Com bancos separados, o padrão serve.
   - **O formato do payload é estável e documentado,** para um trigger ou outro serviço publicar:

     ```sql
     CREATE FUNCTION orders_notify() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN
       PERFORM pg_notify('rwfw_bus', json_build_object('c', 'orders.' || NEW.id, 'i', NEW.id::text)::text);
       RETURN NEW;
     END $$;
     CREATE TRIGGER orders_notify AFTER INSERT OR UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION orders_notify();
     ```

     - As chaves são `c` (canal), `i` (id) e `o` (origem, opcional), e uma chave desconhecida é ignorada.
     - O payload não tem nada que mude a cada envio, para os avisos iguais se juntarem. Só se juntam avisos
       iguais byte a byte: um trigger e o rwfw publicando o mesmo par chegam duas vezes, o que um aviso pode ter.
     - **Ao receber,** os canais `rwfw.bus.*` vêm antes de tudo: o barramento consome o próprio ping e o
       próprio marcador do `settle`, e descarta calado os das outras instâncias. Nos outros canais, só o `c` é
       conferido com as regras do publish. O `i` vale até o limite do Postgres (sem
       `i`, fica vazio), para um limite maior no futuro não derrubar avisos num deploy com versões misturadas.
       Um `o` fora do formato é tirado, e a mensagem chega sem origem.
     - Um payload que não é JSON ou não tem `c` válido é descartado com um `warn`, no máximo um por minuto,
       para um trigger mal escrito aparecer.
   - **A entrega na própria instância vem pelo eco do Postgres.** O ouvinte recebe o que a própria instância
     publicou, depois do commit e na ordem do commit. Não há entrega local na hora do publish, porque ela
     chegaria antes do commit e também nos rollbacks.
   - **A conexão do ouvinte:**
     - fica num pool próprio de uma conexão, montado com as opções de conexão do pool do app. Age como o papel
       de execução e não toma lugar do pool dos requests;
     - usa `application_name=rwfw_bus`, para aparecer no `pg_stat_activity`;
     - ao conectar, antes do LISTEN, faz os ajustes da sessão no `after_connect` do pool dele, que vale também
       nas reconexões do próprio sqlx:
       - desliga o `idle_session_timeout`, só no Postgres 14 ou mais novo, onde ele existe. O ouvinte não manda
         comando nenhum depois do LISTEN, e o servidor o derrubaria por ocioso;
       - põe o `tcp_user_timeout` em 60 s e liga o keepalive de TCP do servidor. O backend de um ouvinte meio
         aberto sai em cerca de um minuto, em vez de uns 15, e não segura a fila do servidor. O keepalive cobre
         a conexão parada; o `tcp_user_timeout` cobre a que tem aviso sem resposta;
     - nasce na primeira assinatura. Um app que não assina nunca abre essa conexão.
   - **Os estados: começando, ouvindo e fora.** "Ouvindo" quer dizer que o LISTEN vale e que um ping publicado
     pelo pool do app voltou. Isso prova o caminho todo: o que o app publica chega ao ouvinte.
     - **A lacuna sai em toda entrada em "ouvindo",** uma vez, para todas as assinaturas, inclusive as criadas
       enquanto o barramento estava fora. A troca de estado e o envio acontecem sob o mesmo lock. Quem ainda
       está esperando no `subscribe` não recebe a lacuna: volta agora e lê o estado depois. Tentativa que falha
       não manda lacuna, então uma queda dá uma lacuna só.
     - **`Ok(None)` do `try_recv`:** o sqlx reconectou e refez o LISTEN. O barramento volta a "começando",
       manda um ping e entra em "ouvindo" quando o ping volta. O `eager_reconnect` do sqlx fica ligado, como é
       por padrão.
     - **`Err`, ou o ping que não voltou no prazo:** vai para "fora". Larga o `PgListener` e o pool dele, e
       monta os dois de novo, esperando de 1 s a 30 s entre as tentativas (dobrando).
     - **Um ouvinte novo cujo primeiro ping não volta** nunca ouviu o app. É o caso do PgBouncer em modo
       transação sem `listen_url` (abaixo), em que cada LISTEN novo piora as coisas. O barramento para de
       tentar: fica "fora", loga o `error` na hora e tenta de novo só a cada 10 min.
     - **Duas tarefas.** Uma só lê o `try_recv`, em laço, e nunca roda SQL na conexão do ouvinte depois do
       LISTEN. A outra faz o heartbeat e vigia o prazo. Quando o prazo vence, ela aborta a primeira, e o
       `PgListener` interrompido vai fora inteiro, nunca é reaproveitado. A chegada de cada ping fica
       registrada pelo id e pelo número, então conta também o ping que chega antes de o commit dele voltar a
       quem publicou.
     - **O fim:** o `close()`, o barramento largado e um `Err` de pool fechado encerram as tarefas. O banco que
       não existe mais (SQLSTATE 3D000, como no fim de um teste) encerra o barramento como o `close()`: as
       assinaturas terminam, e assinar dá `BusError::Closed`. As tarefas e as assinaturas guardam só uma
       referência fraca ao barramento, para não o manterem vivo.
     - **Pânico:** a decodificação de cada aviso roda protegida (`catch_unwind`), e o aviso que entra em pânico
       é descartado com um `warn`. Se a tarefa de leitura termina de outro jeito, o barramento vai para "fora"
       e a monta de novo, com a mesma espera.
   - **O heartbeat:**
     - a cada `bus.heartbeat_secs` (30 por padrão), o barramento publica pelo pool do app um ping no canal
       reservado `rwfw.bus.ping`, com um id da instância e um número de sequência. No mesmo comando lê o
       `pg_notification_queue_usage()`. Em "começando", o ping se repete a cada segundo até voltar;
     - se o ping não volta em `heartbeat_secs`, contados do commit dele, o ouvinte é refeito. Isso pega a
       conexão meio aberta, que o sqlx não percebe;
     - o ping espera uma conexão do pool do app por até metade do `heartbeat_secs`. Se não consegue, ou se dá
       erro, a rodada é pulada sem refazer nada: o problema é do pool, não do ouvinte. Três rodadas puladas
       seguidas dão um `warn`;
     - as outras instâncias recebem o ping e o descartam, e ele não chega a nenhuma assinatura;
     - com a fila acima de 50%, sai um `warn`.
   - **PgBouncer e réplica:** o publish passa por qualquer modo, mas o LISTEN precisa de conexão direta com o
     primário.
     - **Atrás de um PgBouncer em modo transação, o `bus.listen_url` é obrigatório.** O rwfw não tem como
       perceber o PgBouncer antes do primeiro LISTEN.
     - **Sem ele, o LISTEN fica preso numa conexão do servidor que o PgBouncer empresta a outros clientes.**
       Ela passa a mandar avisos a quem a pega, e o sqlx desses clientes falha com "unexpected message" no
       meio de um request (`stream.rs:133-139` e `executor.rs:366-370` do sqlx-postgres).
     - **O barramento para no primeiro ping que não volta** (acima), mas o LISTEN que ficou só sai quando o
       PgBouncer recicla aquela conexão. O guia explica como limpar: `RECONNECT` no console do PgBouncer, ou
       `server_reset_query_always = 1`.

     O `bus.listen_url` dá uma URL só para o ouvinte, com o mesmo `runtime_role` do app. Quando ela existe, o
     boot faz uma prova de ponta a ponta:
     1. abre uma conexão pela `listen_url` e faz LISTEN num canal de prova;
     2. publica um valor aleatório pelo pool do app;
     3. espera esse valor voltar por até 5 s.

     Uma réplica de leitura recusa o LISTEN, outro servidor ou outro banco não ouve o valor, e o boot recusa
     nos dois casos. É a única conexão que o barramento abre no boot.

5. **Driver em memória.**
   - É o do SQLite: dev, desktop e testes no SQLite. Entrega na hora, no mesmo processo.
   - Não junta avisos iguais e só dá lacuna quando a assinatura enche.
   - No SQLite o `ScopedDb` grava sem transação, então o publish vem depois do dado.
   - **Numa transação crua do SQLite** (o `Scope::begin`, o `begin()` aninhado), o aviso sai antes do commit, e
     sai também se a transação voltar atrás. Quem relê pelo `state.db` ou pelo `ScopedDb` em outra tarefa
     espera o commit, porque o pool do app tem uma conexão só. Quem relê por outro pool não espera: o
     `app.db()` dos testes, com o WAL, lê o último commit na hora.

6. **A configuração.**

   ```yaml
   bus:
     driver: auto          # auto | postgres | memory
     channel: rwfw_bus     # o canal do Postgres: [a-z0-9_], até 63 bytes
     listen_url: ~         # opcional: o primário direto, para o LISTEN atrás de um PgBouncer
     heartbeat_secs: 30
     buffer: 256           # mensagens por assinatura antes da lacuna
     refresh_jitter_ms: 5000  # a espera aleatória do refresh de uma lacuna no SSE (seção 8)
   ```

   A seção toda é opcional. O `AppConfig::bus()` devolve `Result`: a seção ausente vira o padrão, e a seção que
   não se lê é um erro com o nome da chave. Ela não vira o padrão calada, como o `security()` faz. O boot
   recusa:
   - uma seção que não se lê;
   - `memory` com Postgres e `postgres` com SQLite;
   - um `channel` inválido;
   - `heartbeat_secs` ou `buffer` menores que 1;
   - `listen_url` sem Postgres, ou que não passa na prova.

7. **`AppState.bus`, e o `broadcaster` depreciado.**
   - O `AppState` ganha o campo `bus: Bus`, montado no `build` depois do banco. É um por app, nunca global: o
     R14 roda muitos apps no mesmo processo.
   - O `broadcaster` ganha `#[deprecated(since = "0.1.0-alpha.19", note = "use `state.bus` (docs/BUS.md)")]`
     e sai na 0.1.0-alpha.20. Enquanto existe, funciona como hoje. O `let state = AppState { .. }` do `build`
     leva `#[allow(deprecated)]`; o derive não precisa.
   - O `dev_reload` não muda.

8. **O padrão do SSE, e o blog do rwfw no barramento.** O `<turbo-stream-source>` é um `EventSource`: o
   navegador reconecta sozinho, sem recarregar a página, e a página lê o estado antes de o stream assinar. O
   stream cobre essas duas janelas assim:
   1. assina antes de devolver o `Sse`, para os headers só saírem com a assinatura no mapa;
   2. manda primeiro um evento com nome, id e dados (`event: rwfw-open`, `id: 0`, `data: 0`), e repete o
      mesmo id nos seguintes. O Turbo ignora evento com nome, e todo navegador grava o `lastEventId` dele. Um
      evento só com `id:` não serve: o Firefox e o Safari não gravam o id de um evento sem dados. Assim toda
      reconexão chega com o header `Last-Event-ID`;
   3. com `Last-Event-ID`, o request é uma reconexão, e o stream manda `<turbo-stream action="refresh">`
      depois de assinar;
   4. na primeira conexão, a página põe no `src` o que já mostrou, e o stream confere depois de assinar. No
      blog, `/blog/posts/stream?total={{ total }}`: se o total de posts mudou, manda o refresh. O total pega
      o post que fez commit fora da ordem dos ids, que um "maior id" perderia, e pega também uma exclusão;
   5. o refresh da lacuna e o da reconexão saem depois de uma espera aleatória de até
      `bus.refresh_jitter_ms`, que o `state.bus.refresh_delay()` sorteia (5000 por padrão; o `TestApp` põe 0). Uma queda manda a lacuna a todas as
      conexões ao mesmo tempo, bem quando o banco volta, e o debounce do Turbo é por aba. O refresh do passo 4
      sai na hora.

   No blog:
   - o `POST /blog/posts` grava pelo `state.db`, sem transação, e depois publica
     `Message::new("blog.posts", post.id)` com o `publish`. Um erro ao publicar vai para o log e não falha o
     request, porque o post já foi gravado;
   - a cada mensagem, o stream carrega o post e renderiza o card, na instância e na conexão de quem vê. Um id
     que não converte ou um post que não existe mais é pulado, porque o aviso pode ser forjado;
   - o refresh vem de `rwfw_core::view::turbo::refresh()`. O Turbo 8.0.13 vendorizado recarrega a página por
     morph. O `TurboStream::render` passa a escapar os atributos;
   - o template muda o `src` do `<turbo-stream-source>`.

   O R23 faz disso o endpoint único; o blog é o exemplo que o `FRONTEND.md` ensina até lá.

9. **Testes: `app.bus()`.**

   ```rust
   let bus = app.bus().await;          // começa a gravar a partir daqui
   app.post("/orders/42/pay").send().await.assert_redirect();
   bus.wait_for("orders.42").await;    // espera até 5 s e falha com o que chegou
   bus.assert_delivered("orders.42");
   bus.settle().await;                 // tudo o que fez commit até aqui já chegou
   bus.assert_not_delivered("orders.43");
   bus.gap().await;                    // manda uma lacuna a todas as assinaturas do app
   bus.delivered();                    // tudo o que foi gravado, na ordem da entrega
   bus.app_bus();                      // o próprio `Bus` do app, para assinar ou publicar no teste
   ```

   - O teste usa o driver do banco do teste: Postgres no banco do teste, memória no SQLite.
     - **No Postgres** o `app.bus()` grava só o que foi entregue, e um rollback não aparece.
     - **No SQLite** grava na hora do publish, inclusive o de uma transação crua que depois volta atrás, e o
       `app.db()` pode ler antes do commit dessa transação. Teste de "rollback não publica", e teste que lê logo
       depois do `wait_for` numa transação crua, ficam só no Postgres.
     - O número de entregas muda de um driver para o outro, então os asserts não contam.
   - **`app.bus()`** assina tudo e grava dali em diante, sem limite, no próprio caminho da entrega. No
     Postgres, abre o ouvinte só nos testes que o chamam: uma conexão a mais nesses, além das 4 + 4 + 2 do
     `TestApp`. Falha o teste se o barramento não estiver ouvindo em 5 s.
   - **`settle()`** espera o barramento estar ouvindo, publica pelo pool do app um marcador no canal reservado
     `rwfw.bus.settle`, com um valor aleatório por chamada, e espera por ele. Falha o teste em 5 s, com o
     estado do barramento. Como a ordem é a do commit, tudo o que fez commit antes já chegou
     ao gravador e às assinaturas. Ele não cobre o que um consumidor (um handler de SSE) faz depois de
     receber. O marcador não chega a nenhuma assinatura nem ao `delivered()`.
   - **`app.another_instance(build_router).await`** sobe outra instância do mesmo app no mesmo banco.
     - Divide com a primeira o relógio e o estado das factories (as sequências), para não criar
       `user1@example.test` de novo, e tem o próprio `app.bus()` e cookies.
     - O banco só é apagado quando a última instância acaba.
     - É o que testa duas instâncias aqui, e os vários workers e o lease no R19 e no R20.
     - A entrega de uma instância para a outra só existe no Postgres. No SQLite cada uma tem o próprio
       barramento em memória, e esses testes ficam só no Postgres.
   - **Como o `TestBus` chega ao app:** o harness abre um lugar num task-local em volta do `build_router`, como
     faz com o relógio. O `RwfwApp::build` registra ali o `Bus` que montou com o pool do app, então o ouvinte
     dos testes também age como o papel de execução. Ao terminar, o `TestApp` chama o `close()` antes de apagar
     o banco.

10. **O guia `docs/BUS.md`,** em inglês e servido por `rwfw docs bus`. Cobre:
    - os dois drivers e a escolha;
    - o `publish_in`, o `publish`, quando usar cada um, e os erros (inclusive a fila cheia no commit);
    - o `subscribe`, a regra da lacuna e o `close`;
    - o padrão do SSE da seção 8;
    - as garantias, os limites e o custo do lock;
    - o formato do payload, com o trigger;
    - o PgBouncer e a réplica;
    - a segurança;
    - os testes.

    O `FRONTEND.md` troca a seção "Real-time" pelo exemplo novo do blog. O `TESTING.md` ganha a seção do
    `app.bus()` e do `another_instance`. A linha de "What is not here yet" não cita o barramento e fica como
    está; a do `r14-testes.md` que lista "eventos" entre os fakes por vir ganha a nota de que o barramento
    chegou no R18.

## Mensagens

Ao subir:

- "bus.driver is `memory`, but the database is Postgres; the memory bus cannot see when a transaction
  commits, so subscribers would hear of changes before they are visible. Use `auto` or `postgres`";
- "bus.driver is `postgres`, but the database is SQLite; use `auto` or `memory`";
- "bus.channel `Orders` is not a valid Postgres channel: use lower-case letters, digits and `_`, up to 63
  bytes";
- "config `bus` is invalid: `buffer`: invalid type: string \"abc\", expected an integer" (o erro do serde, com a
  chave);
- "bus.heartbeat_secs must be at least 1" (e o mesmo para `buffer`);
- "bus.listen_url needs the Postgres driver";
- "bus.listen_url cannot LISTEN: <erro do Postgres>; point it at the primary, not a read replica";
- "bus.listen_url does not hear what the app publishes: a probe sent through database.url (server
  10.0.0.5, database `app`) did not reach bus.listen_url (server 10.0.0.9, database `app`) in 5s; point both at
  the same primary".

Na execução (`BusError`):

- "bus channel `orders 42` is not valid: use ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to 200 bytes";
- "bus channel `rwfw.bus.ping` is reserved for the bus itself";
- "bus message id is longer than 200 bytes" e "bus message id has a control character";
- "bus message origin is not valid: use ASCII letters, digits, `_` and `-`, 1 to 64 bytes";
- "subscribe needs at least one channel";
- "the bus was closed";
- sem permissão no `pg_notify`: "the app's role cannot call pg_notify; run as a database admin: `GRANT
  EXECUTE ON FUNCTION pg_notify(text, text) TO <role>`";
- a fila cheia, no `publish` (que faz o próprio commit): "the Postgres notification queue is full; a session
  that ran LISTEN is stuck in a transaction or not reading (pg_stat_activity: state 'idle in transaction', or
  wait_event ClientWrite; the bus's own listener is application_name rwfw_bus)".

No commit do request: quando o commit falha com "too many notifications in the NOTIFY queue", o
`scope_middleware` loga, com alvo `rwfw::bus`, a mesma explicação da fila cheia. A resposta continua o 500 de
hoje. Numa transação do `Scope::begin` ou crua, o `commit()` devolve o erro do Postgres, e o guia explica.

No log (alvo `rwfw::bus`):

- `warn`, uma vez por queda: "the bus listener lost its connection; subscribers get a gap when it listens
  again";
- `warn`: "the bus heartbeat did not come back in 30s; rebuilding the listener";
- `error`, quando o primeiro ping de um ouvinte novo não volta: "the bus listener did not hear its own ping:
  it may sit behind a transaction-mode pooler, where LISTEN breaks other clients' connections; set
  bus.listen_url to the primary (docs/BUS.md). Retrying in 10 minutes";
- `warn`, depois de três rodadas puladas: "the bus heartbeat could not get a connection from the app's pool 3
  times in a row";
- `warn`, uma vez por queda: "the bus is not listening after 5s; subscriptions get a gap when it is";
- `warn`: "the Postgres notification queue is 62% full; a session that ran LISTEN may be stuck in a long
  transaction or not reading";
- `warn`, no máximo um por minuto: "ignored a message on `rwfw_bus` with an invalid channel `x`";
- `warn`: "a bus message could not be decoded and was dropped: <pânico>";
- `warn`, uma vez por queda, quando o ouvinte não conecta: "the bus listener could not connect: <erro>";
- `warn`, uma vez por queda, quando a tarefa de leitura termina sem dizer por quê (um pânico): "the bus
  listener stopped; rebuilding it";
- `warn`, no máximo um por minuto: "ignored a message on `rwfw_bus` that is not a bus payload (a JSON object
  with `c`)".

O texto da fila cheia no commit do request sai com nível `error`.

## Onde o código mora

- `crates/rwfw-core/src/bus/`:
  - `mod.rs`: `Bus`, `Message`, `Delivery`, `Gap`, `GapReason`, `BusError`, o `close`, o driver em memória
    (que é só entregar no mapa, sem arquivo próprio) e os ganchos `pub(crate)` dos testes: o gravador de tudo,
    a lacuna injetada, o marcador do `settle` e o lugar do task-local onde o `build` deixa o `Bus`;
  - `registry.rs`: o mapa de assinaturas, as fases (começando, ouvindo, fora, fechado), a lacuna e a
    `Subscription`;
  - `wire.rs`: o payload JSON, nos dois sentidos, com `#[cfg(feature = "postgres")]`;
  - `postgres.rs`: o ouvinte, os estados, o heartbeat, a reconexão e a prova do `listen_url`, com
    `#[cfg(feature = "postgres")]`. Usa o `sea_orm::sqlx`, sem dependência própria do sqlx.
- `crates/rwfw-core/src/config.rs`: `BusConfig` e o `AppConfig::bus()` com `Result`.
- `crates/rwfw-core/src/db.rs`: o `with_role` passa a `pub(crate)`, para o `listen_url`.
- `crates/rwfw-core/src/app.rs`:
  - o campo `bus`, montado depois do banco;
  - as recusas;
  - o `broadcaster` depreciado.

  Ninguém monta o `AppState` à mão, então o campo novo não quebra nada.
- `crates/rwfw-core/src/error.rs`: `From<BusError> for AppError`. O `Database` passa pelo `From<DbErr>`, e o
  resto vira `Internal`.
- `crates/rwfw-core/src/scope/request.rs`: a explicação da fila cheia quando o commit falha.
- `crates/rwfw-core/src/view/turbo.rs`: o `refresh()` e o escape dos atributos.
- `crates/rwfw-core/src/testing/`: o `TestBus`, o `app.bus()`, o `another_instance`, o banco e as factories
  compartilhados, o `refresh_jitter_ms` em 0 e o `close()` no fim.
- `crates/modules/blog` e `crates/rwfw-app/tests/blog.rs`: o POST, o stream e o template.
- `crates/rwfw-cli/src/commands/docs.rs`: o guia `bus`.
- `docs/BUS.md` (com o link em `crates/rwfw-core/docs/`), `FRONTEND.md`, `FRONTEND_NPM_FREE.md`,
  `TESTING.md`, `ARCHITECTURE.md`, `MODULES.md`, `specs/r14-testes.md`, as skills, CHANGELOG, UPGRADING e
  ROADMAP.

## Alternativas descartadas

- **Um canal do Postgres por canal lógico.** `orders.<uuid>` com o prefixo de app e de ambiente, ou com o
  tenant (R33), passa de 63 bytes, e os canais lógicos de até 200 bytes não caberiam. Cada conexão SSE faria
  LISTEN e UNLISTEN no banco, e assinar custaria SQL. Um canal fixo com o nome no payload não tem esses
  problemas.
- **Mandar o aviso depois do commit, numa transação só de NOTIFY.** Seguraria o lock por menos tempo, mas só
  funciona onde o rwfw vê o commit. Numa transação crua não há gancho, e uma queda entre o commit e o envio
  perde o aviso. Foi a escolha descartada na entrevista.
- **Entregar local na hora e ignorar o próprio eco por um id de instância,** como o Phoenix. O Phoenix não tem
  transação. Aqui, a página leria antes do commit, e o rollback também avisaria.
- **Tabela de mensagens com polling,** como o Solid Cable, ou tabela com cursor, como o pg-bus. Dariam replay
  ao `Last-Event-ID` do SSE, mas custam uma escrita por aviso e um laço de leitura. Quem precisa de histórico
  já tem a tabela dele. O stream que reconecta manda um refresh, e a página relê tudo por morph.
- **O driver em memória com Postgres,** para um app de uma instância só. Foi recusado na entrevista: o aviso
  sairia antes do commit numa transação crua.
- **Um fake que grava cada publish na hora nos testes.** Gravaria os rollbacks e não exercitaria o
  LISTEN/NOTIFY.
- **A lacuna no momento da queda.** Quem relesse nessa hora releria com o ouvinte fora, e o que fizesse commit
  até o LISTEN voltar se perderia sem segunda lacuna.
- **O heartbeat na conexão do ouvinte.** Exigiria interromper o `try_recv`, o que não é seguro no meio de uma
  reconexão. E só provaria que a conexão ouve a si mesma, não que o publish do app chega a ela.
- **Conferir o `listen_url` pelo nome do banco.** Uma réplica e outro servidor com o mesmo nome passariam.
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
- O worker, os papéis `web`/`worker`/`all`, o jeito de uma tarefa de fundo pegar o barramento, o intervalo de
  reserva da fila e o desligamento gracioso (R19). O lease (R20). A invalidação do cache, um
  `publish_all_in` para muitas chaves e o rate limit (R21).
- Tenant e principal nos canais (R33). Métricas e OpenTelemetry (R32). O painel da fila (R30).
- Replay, presença e Redis.

## Release

0.1.0-alpha.19. Nada quebra:

- a seção `bus` é opcional;
- o ouvinte só abre conexão quando alguém assina, fora a prova do `listen_url` no boot;
- quem usa o `broadcaster` ganha um aviso de depreciação, e ele sai na alpha.20;
- o `TurboStream::render` passa a escapar os atributos, o que só muda o HTML de quem punha `"` ou `<` neles.

**No UPGRADING:**

1. trocar o `broadcaster` pelo barramento, com o padrão do SSE da seção 8: publicar canal e id, e renderizar na
   conexão de quem vê;
2. atrás de um PgBouncer em modo transação, pôr `bus.listen_url` com o primário direto antes de assinar
   qualquer canal. Sem ele, o LISTEN atrapalha as conexões de outros clientes;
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
  - dois achados no hub de hoje (`clia-wks/portal/crates/modules/app/src/wired.rs`): os senders do navegador
    não saem quando o socket fecha (só no `retain` do próximo envio), e a desconexão do device remove a entrada
    pelo `device_id`, o que derruba uma conexão mais nova do mesmo device.

## Testes

**Core, sem banco:**

- `Message`: os limites do canal, do id e da origem, os caracteres, o prefixo reservado e o erro de cada um;
- o payload:
  - ida e volta, e o pior caso abaixo de 700 bytes;
  - as chaves desconhecidas e o JSON do `json_build_object` (com espaços);
  - o `i` longo aceito, o `o` inválido tirado e o lixo descartado;
- `BusConfig`: o padrão, a seção que não se lê, os zeros, os drivers e o canal inválido;
- a assinatura: entrega, vários canais, canal repetido, lista vazia, saída do mapa ao largar, a lacuna quando
  enche e o `None` depois do `close`;
- `From<BusError> for AppError`; o `refresh()` e o escape do `TurboStream::render`.

**Core, no SQLite (memória):**

- `publish` e `publish_in` pelo `ScopedDb` chegam à assinatura;
- numa transação crua que volta atrás, o aviso chega mesmo assim (o comportamento documentado);
- o `postgres` com SQLite e o `listen_url` são recusados no boot.

**Core, no Postgres:**

- **o primeiro, antes do ouvinte:** o `SELECT pg_notify($1, $2)` pelo `ScopedDb` roda, e o aviso só sai no
  commit;
- **entrega:**
  - o `publish` chega à própria instância pelo eco;
  - pelo `another_instance`, as duas instâncias recebem o que cada uma publica;
  - com `bus.channel` diferentes, não se veem;
- **transação:**
  - o `publish_in` no `ScopedDb` só chega depois do commit;
  - nada chega no `Err`, no 5xx e no rollback de um savepoint; chega no `RELEASE`;
  - o mesmo no `Scope::begin`;
- **ordem e junção:** avisos iguais na mesma transação chegam uma vez; a ordem dentro da transação e entre
  transações;
- **limites:** um canal inválido no `publish_in` é recusado antes do SQL, e a transação ainda faz commit;
- **papel:** o app de teste já roda como o papel de execução e publica e assina sem grant;
- **queda e volta:**
  1. impede novas conexões (`ALTER DATABASE .. WITH ALLOW_CONNECTIONS false`) e só então derruba o ouvinte
     (`pg_terminate_backend`), para a reconexão do sqlx falhar na hora e o barramento ir para "fora";
  2. publica pelo pool do app, que já está aberto, e assina de novo nesse meio-tempo;
  3. libera a conexão.

  A lacuna chega depois da volta, e não antes, às assinaturas antigas e à nova; as mensagens seguintes
  chegam;
- **`Ok(None)`:** com a reconexão do próprio sqlx, a lacuna chega depois do ping;
- **heartbeat:**
  - com um prazo curto, o ping vai e volta e não chega a nenhuma assinatura;
  - com o `idle_session_timeout` curto no banco, o ouvinte fica de pé sem lacuna;
  - com um gancho de teste que descarta o próprio ping, o ouvinte é refeito uma vez, e a lacuna chega depois
    do LISTEN novo, não antes;
  - um ouvinte novo cujo primeiro ping não volta para de tentar: fica fora e não abre conexão nos segundos
    seguintes (o `error` do log não é conferido no teste);
- **fila cheia de uma assinatura:** com `buffer: 2`, a lacuna;
- **SQL de fora:** o trigger da seção 4 chega à assinatura;
- **boot:** a memória com Postgres é recusada; o `listen_url` igual ao banco do teste passa na prova, e o de
  outro banco não passa;
- **ciclo de vida:** depois do `close()`, a conexão `rwfw_bus` some do `pg_stat_activity`, e o banco apagado
  no fim do teste não deixa a tarefa em laço;
- **`pg_notify` sem permissão:** a mensagem com o `GRANT`;
- **fila cheia no commit:** a explicação no log, quando o commit do request falha com o 54000. Esse caso se
  testa com o erro simulado, porque encher 8 GB não cabe no gate.

**Testes do `TestApp`:**

- o `wait_for`, o `assert_delivered`, o `settle` com o `assert_not_delivered` e o `gap`, nos dois bancos;
- a falha do `wait_for` mostra o que chegou;
- o `settle` de duas instâncias não se confunde;
- o `another_instance` só apaga o banco no fim da última e divide as sequências das factories.

**Blog**, pelo `app.serve()`:

- o primeiro evento é o `rwfw-open`, com id e dados;
- o stream recebe o card de um post novo publicado por outra instância (só no Postgres);
- com `Last-Event-ID`, recebe o refresh depois de assinar;
- com um `total` diferente do atual, recebe o refresh;
- a lacuna manda o refresh;
- um id que não é post é pulado.

**O que já existe continua passando:** a suíte inteira nos dois bancos, mais o e2e e o smoke.

## Pronto quando

- O `state.bus` existe com o `publish`, o `publish_in`, o `subscribe` e o `close`, nos dois drivers, com a
  lacuna e as recusas do boot.
- O ouvinte do Postgres tem os estados e as duas tarefas, faz o heartbeat pelo pool do app, reconecta sem
  perder aviso sem lacuna, para quando o primeiro ping não volta, avisa da fila, termina com o `close` e prova
  o `listen_url` no boot.
- O `app.bus()` e o `another_instance` existem nos testes.
- O `broadcaster` está depreciado, e o blog usa o barramento com o padrão do SSE.
- O guia `rwfw docs bus`, o `FRONTEND.md`, o `TESTING.md`, as skills, o CHANGELOG, o UPGRADING e o ROADMAP
  estão atualizados.
- O gate passa.
