# Roadmap — o que o rwfw traz do Laravel Rust

> Origem: o Laravel Rust saiu em beta em 01/12/2026 (crate `laravel-rust` 0.1.x, Axum + Tokio + MiniJinja,
> [anúncio](https://laravel.com/blog/introducing-laravel-for-rust), [docs](https://laravel.com/rust/docs)).
> Comparamos os dois e fizemos 7 rodadas de decisão em 03–04/12/2026. Este arquivo registra **o que foi
> decidido e em que ordem vamos fazer**. Cada item ganha uma spec antes de ir para o código.

Status: ⬜ a fazer · 🟨 em andamento · ✅ pronto · ⏸️ adiado

## Princípios

1. **Front sem npm é inegociável.** Hotwire + MiniJinja, JS vendorizado com SRI, CSP sem `'unsafe-inline'`.
   Nada do que vier do Laravel (Inertia, React, Vite, Echo) entra pelo caminho dele; entra a ideia, traduzida.
2. **Postgres no lugar do Redis.** Fila, agendador, cache, rate limit e fan-out de tempo real ficam no Postgres
   que todo app já tem (a linha do Solid Queue/Cache/Cable do Rails 8). Barramento com driver em memória
   para dev, SQLite e desktop; a fila usa a mesma tabela no SQLite (R19). Redis fica como driver opcional
   para depois.
3. **Ideia nova: o padrão é o app fazer o seu (regra de 26/12/2026, combinada com os apps; desde 27/12/2026 não vale
   para os itens que já estão neste roadmap).** Fora do roadmap, entra no framework só o que dois apps precisam, com
   nome e data, ou o que não dá para fazer de fora. Login, sessão e cifra podem entrar com um app só, no tamanho
   mínimo: a tela, o texto, o papel e o fluxo ficam no app. Conserto de defeito ou de segurança no que já existe entra
   sempre. Nenhum app é obrigado a trocar o que tem, nem a subir de versão por uma peça nova. Um pedido diz o caso
   mínimo, quem usa, para quando, e o que impede de fazer no app. A spec oferece primeiro a versão pequena.
4. **Quebra com guia.** Pode quebrar entre alphas; toda quebra entra no `UPGRADING.md` com o que trocar, e
   cada app sobe de tag quando quiser. Quando for barato, a API velha fica uma alpha como `#[deprecated]`.
5. **Um item por vez, sem pressa.** Spec → código → testes → doc → tag.

## Definição de pronto (vale para todo item)

- Spec escrita antes do código e atualizada se o plano mudar.
- Testes: integração (reqwest) e, quando o item mexe no navegador, e2e chromiumoxide sob a CSP estrita.
- Guia de uso em inglês (`docs/FRONTEND.md` ou `docs/<TEMA>.md`), com exemplo que compila.
- Skill do app gerado atualizada (a partir do R02): guia novo ganha link em `crates/rwfw-core/docs/`, e a
  skill `rwfw-*` correspondente é criada ou ajustada em `crates/rwfw-cli/agent-files/`.
- `UPGRADING.md` e `CHANGELOG.md` quando houver quebra ou API nova.
- `scripts/smoke-template.sh` passando.
- Apps afetados avisados (ver abaixo).
- Status marcado nesta tabela.

## Avisar os apps que usam o rwfw

Quando um item quebra API ou corrige algo que os apps contornaram, quem fez o item avisa cada app afetado. O aviso
deve se bastar: o que mudou, a partir de qual alpha, o que trocar (com o trecho do `UPGRADING.md`) e até quando a API
velha vale. Ele só sai depois do item pronto na branch, não na fase de spec.

A lista dos apps e os avisos enviados ficam fora deste repositório, que é público. Aqui nenhum app é citado pelo nome.

## Ordem

O front vem primeiro porque é o foco. Dentro dele, os fragmentos abrem caminho para lazy, polling e
validação ao vivo. Os testes vêm antes da infraestrutura em Postgres porque fila, agendador e cache precisam
de relógio controlável desde o primeiro dia (a fila testa na tabela real, pelo `app.jobs()`, sem fake). O barramento LISTEN/NOTIFY vem antes da fila porque
acorda o worker e depois serve ao tempo real. E-mail e notificações dependem da fila.

### Onda 0 — preparar o terreno

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R01 | Tirar o nome Inertia do core: props compartilhadas e redirects com flash vão para `view`; alias `#[deprecated]` por uma alpha; criar `UPGRADING.md` e `CHANGELOG.md` | — | ✅ | r01 |
| S01 | Segurança do auth (achado de um app, 19/11): gravar e comparar só o hash do token de sessão; permitir desligar por config as rotas de formulário do auth (login, cadastro, SSO) | R01 | ✅ | s01 |
| R02 | Base para agentes: `AGENTS.md` + `CLAUDE.md` + `.agents/skills/` no app gerado; `rwfw docs <tópico>` serve a doc da versão pinada no `Cargo.lock` | R01 | ✅ | r02 |

O S01 não veio do Laravel Rust: é um achado de segurança que estava na caixa do rwfw desde 19/11 e continua
aberto na alpha.7. O token de sessão é gravado em claro em `auth_sessions.token` e comparado em claro em
`find_current_user`, e só o SSO pode ser desligado (feature `oidc`). Entra logo depois do R01 porque o R01 move o
middleware que chama `find_current_user`. Um app contornou com uma camada própria que grava o SHA-256 do
token em hex (dos bytes do cookie);
o S01 usa a mesma forma para que esse contorno possa sair. Pronto em 05/12/2026: no Postgres a migration
converte as sessões antigas no lugar e ninguém é deslogado; no SQLite as sessões são apagadas.

R01 e S01 saíram juntos na 0.1.0-alpha.8 (05/12/2026), a primeira versão também publicada no crates.io
(`rwfw-core`, `rwfw-shared`, `rwfw-macros`, `mod-auth`, `rwfw-tauri`, `rwfw-cli`). A tag git continua valendo;
o passo a passo da release está em [DISTRIBUTION.md](DISTRIBUTION.md#releasing).

O R02 saiu na 0.1.0-alpha.9 (06/12/2026), junto com a remoção da casca `rwfw_core::inertia` prometida pelo R01.
É a primeira versão em que o `rwfw-core` leva os guias e `rwfw docs` os serve no app.

### Onda 1 — front sem npm

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R03 | Fragmentos: `v.fragment("bloco").render(..)` e resposta automática quando o header `Turbo-Frame` bate com um bloco | — | ✅ | r03 |
| R04 | Política de navegação no layout: morph como padrão, prefetch controlado, páginas sensíveis | — | ✅ | r04 |
| R05 | Metadados de head: blocos no layout (título, description, Open Graph) com padrão por app | — | ✅ | r05 |
| R06 | Method spoofing (`_method`) para PUT/PATCH/DELETE de verdade em formulários | — | ✅ | r06 |
| R07 | Rotas verificadas: `route!` no Rust, `route()` no template, checagem no boot | R06 | ✅ | r07 |
| R08 | `<x-lazy>` (frame lazy + skeleton) e `<x-poll>` (polling que pausa com a aba oculta) | R03, R07 | ✅ | r08 |
| R09 | Fingerprint de assets: `asset("app.css")` com hash do conteúdo + `Cache-Control: immutable` | — | ✅ | r09 |
| R10 | `rwfw vendor add` / `rwfw vendor verify` (jsdelivr, versão fixa, SRI no `vendor.lock`) | — | ✅ | r10 |
| R11 | Import map gerada do `vendor.lock`, inline com hash sha256 na CSP | R10 | ✅ | r11 |
| R11a | Uma cópia só de cada dependência vendorizada: o `rwfw vendor add` lê a faixa de versão no `package.json` de quem importa (jsdelivr) e, quando todas aceitam a mais nova, aponta todos para ela | R10, R11 | ✅ | r11a |
| R12 | `#[rwfw::input]`: validação + autorização obrigatória; erro em HTML faz redirect back com errors e old na sessão, em API devolve 422 JSON | R06 | ✅ | r12 |
| R13 | Validação ao vivo (Precognition) com a mesma struct de input | R03, R12 | ✅ | r13 |

O R11a entrou depois do R11, em 07/12/2026. Pacotes que o jsdelivr construiu em momentos diferentes importam
versões diferentes da mesma dependência, e o R10 vendoriza as duas: o `lit` traz o `lit-html` 3.3.1 e 3.3.2. O
achado 1 do R10 dizia que a import map do R11 resolveria isso, e não resolve sozinha. Apontar uma versão para a
outra só é seguro quando a faixa de versão de quem importa aceita a escolhida, e quem sabe as faixas é o
`package.json` de cada pacote, que o CLI pode ler na hora do `add`. Pronto em 08/12/2026. O mesmo
mecanismo faz um componente Stimulus do npm usar o Stimulus do app em vez de trazer o seu, e corrige o
upgrade de uma dependência que outro pacote importa, que no R10 apagava o arquivo importado.

Do R03 ao R11a, tudo saiu na 0.1.0-alpha.10 (08/12/2026).

O R12 ficou pronto em 08/12/2026 e saiu na 0.1.0-alpha.11 (08/12/2026). O atributo é `rwfw_macros::input`, porque não há
crate `rwfw`. O `errors` e o `old` não vão na sessão: vão numa tabela do core, a `rwfw_flash`, porque o login
e o cadastro são postados por quem ainda não tem sessão. O flash foi para a mesma tabela. A URL de volta é o
campo `_back` do form ou o `Referer`, sem gravar a URL anterior a cada página vista.

O R13 ficou pronto em 08/12/2026 e saiu na 0.1.0-alpha.12 (08/12/2026). A resposta é o JSON do protocolo
Precognition do Laravel, e não turbo-stream, para servir também a quem valida pelo próprio JS. O `#[input]`
ganhou o `check`, uma regra assíncrona que consulta o banco. O corpo do pedido ao vivo só chega ao `#[input]`.

### Onda 2 — testes e dados

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R14 | `#[rwfw::test]`: app em memória, banco isolado por teste, `Clock` controlável, asserts de HTML e turbo-stream, paralelo | — | ✅ | r14 |
| R14a | `#[derive(Factory)]`: estados, sequências e relações; o scaffold gera a factory e o teste do recurso | R14 | ✅ | r14a |
| R15 | Migrations: `down` opcional, `rwfw migrate rollback` e `status`, mantendo ledger e checksum | — | ✅ | r15 |
| R16 | `sql!` com bind seguro (variáveis capturadas viram parâmetros) | — | ✅ | r16 |
| R17 | Escopo de tenant: tenant por request, `SET LOCAL app.tenant_id` + RLS no Postgres | R14, R16 | ✅ | r17 |

O R14 ficou pronto em 08/12/2026 e saiu na 0.1.0-alpha.14 (09/12/2026). A tag 0.1.0-alpha.13 não foi ao crates.io:
o template de teste passou a ser um por checkout antes da publicação. O atributo é `rwfw_macros::test`, porque
não há crate `rwfw`. Cada teste tem o próprio banco: um clone de um template migrado no Postgres
(`CREATE DATABASE … TEMPLATE`) e uma cópia de arquivo no SQLite. O relógio é um por app de teste, lido pelo
`rwfw_core::clock::now()`. As factories ficaram para o R14a.

O R14a ficou pronto em 09/12/2026 e saiu na 0.1.0-alpha.15 (09/12/2026). A factory é uma struct própria com
`#[derive(Factory)]`, que aponta uma entidade sea-orm ou uma tabela, porque os apps gravam quase tudo com SQL
cru. Os dados de exemplo vêm do crate `fake`, reexportado, com uma semente por teste que o `RWFW_TEST_SEED`
repete. O scaffold gera a factory e o teste do recurso e passou a seguir o `docs/MODULES.md`: tabela com o
prefixo do módulo, sem schema, e migration do SQLite.

O R15 ficou pronto em 09/12/2026 e saiu na 0.1.0-alpha.16 (09/12/2026). Uma migration pode ter down
(`.down(..)`, num `.down.sql`), e o `rwfw migrate rollback` desfaz o último lote, ou as N últimas com
`--step`. Ele recusa tudo quando falta um down e pede `--force` em produção. O `rwfw migrate status` e o
`migration::status` mostram cada migration como aplicada, pendente, alterada ou ausente do código. Cada
migration roda numa transação com a linha do ledger, sob um lock no Postgres, e o checksum saiu do
`DefaultHasher` sem mudar os valores. O `rwfw generate migration` escreve a migration vazia, e o model e o
scaffold escrevem o down.

O R16 ficou pronto em 09/12/2026 e saiu na 0.1.0-alpha.17 (10/12/2026). O `sql!` escreve SQL cru com cada
variável que ele nomeia mandada como parâmetro, numerado para o banco na hora de rodar. Texto só entra como
`&'static str` (`{x:raw}`) ou como outro `Sql`, com os parâmetros dele, e `{ids:list}` manda um parâmetro por
item. O SQL do próprio rwfw passou para o `sql!`, e saíram o `escape_sql` e o `rwfw_core::query`, que punha
valores no texto e que nada rodava. O `assert_sql_is_bound` acusa, com arquivo e linha, o `format!` de SQL
com valor e o `escape_sql` nos `src/`, e o `rwfw new` gera esse teste no app. O guia `rwfw docs sql` mostra
o antes e depois de cada padrão achado nos apps.

O R17 ficou pronto e saiu na 0.1.0-alpha.18 em 10/12/2026. No Postgres, o app age como
`database.runtime_role`, um papel sem superusuário que não é dono de nada, e o login das migrations o cria e
lhe dá os grants. Uma migration protege a tabela com `rwfw_protect('tabela', 'coluna')`: o RLS e uma política
que compara a coluna com o tenant do escopo, sem tirar o índice. O `RwfwApp::scope(..)` diz de onde vem o
tenant (`from_path` e `from_header` com um `.check` obrigatório, `from_user` ou um resolvedor do app), e o
extractor `ScopedDb` roda o handler numa transação com esse escopo, que faz commit no `Ok` e rollback no erro.
Fora do request, `Scope::begin` abre a transação, e `Scope::unscoped("motivo")` atravessa tenants como um papel
que só uma política enxerga. O boot recusa a configuração em que as políticas não valeriam, e o
`assert_tenant_tables_protected` acha a tabela de tenant sem política. O isolamento pelo banco é só do
Postgres; o guia é `rwfw docs tenancy`.

### Onda 3 — Postgres como infraestrutura

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R18 | Barramento: driver memória + Postgres LISTEN/NOTIFY | R14 | ✅ | r18 |
| R19 | Fila própria (`#[job]`, papéis `web`/`worker`/`all`, unicidade/throttle, enqueue na transação) | R14, R18 | ✅ | r19 |
| R20 | Agendador: cron no código + lease no Postgres | R19 | ✅ | r20 |
| R21 | Cache memória + Postgres; rate limit sobre Postgres; orçamento de chamadas de saída | R14 | ✅ | r21 |
| R22 | E-mail: Mailables (`#[mailable]`), SMTP/SES/log com failover, sempre pela fila, livro de envios, Mailpit + `/__rwfw/mail` | R19, R21 | ✅ | r22 |
| R22a | Redefinição de senha e confirmação de e-mail no mod-auth: token de uso único em hash, prazo, limites do R21 por e-mail e IP, a mesma resposta com e sem conta | R21, R22 | ✅ | r22a |

O R18 ficou pronto e saiu na 0.1.0-alpha.19 em 10/12/2026. O `state.bus` leva um canal e um id entre as
instâncias do app: no Postgres por LISTEN/NOTIFY, num canal fixo por app (`bus.channel`), e no SQLite em
memória. O `publish_in(&db, ..)` publica na transação de quem grava, então o aviso sai no commit e some no
rollback; o `publish` sai na hora. A assinatura é por nome exato e entrega no máximo uma vez, com a lacuna
quando algo pode ter se perdido: na volta do ouvinte depois de uma queda e quando a assinatura enche. O ouvinte
tem um pool próprio de uma conexão, que age como o papel de execução, e um ping pelo pool do app prova o
caminho todo; o que não se ouve para de tentar, que é o caso do PgBouncer em modo transação sem
`bus.listen_url`. O `broadcaster` ficou depreciado e sai na alpha.20, e o blog passou ao padrão do SSE: o
evento `rwfw-open`, o refresh na reconexão, no total mudado e na lacuna. Nos testes, o `app.bus()` grava o que
foi entregue e o `app.another_instance(..)` sobe a segunda instância no mesmo banco. O guia é `rwfw docs bus`.

O R19 ficou pronto e saiu na 0.1.0-alpha.20 em 11/12/2026. Um job é um tipo com `#[job(name = "..")]`, gravado
na `rwfw_jobs` do banco do app e enfileirado na transação de quem grava (`state.jobs.enqueue_in(&db, ..)`):
o rollback não deixa job, e o worker roda cada um pelo menos uma vez, com o tenant e o usuário que o
enfileiraram. Retry com backoff, timeout, snooze, cancelamento, `on_dead`, prazo e retenção vêm junto, e
`unique`, `debounce`, `throttle` e `after_dead` mantêm um job por chave. O worker reivindica com `SKIP LOCKED`
por um índice parcial, acorda pelo barramento (`rwfw.jobs`) e por poll, renova o lease num heartbeat e cerca
toda transição pela execução. O `main.rs` passa ao `rwfw_core::process::run`, com os papéis `web`, `worker` e
`all` e o desligamento gracioso no SIGTERM, que devolve os jobs em andamento sem gastar tentativa. Um vigia
freia a fila que cresce sem fim. Os comandos `rwfw jobs ..` operam a fila, e nos testes o `app.jobs()` roda os
jobs na tabela real, no relógio do teste. O `broadcaster` saiu. O guia é `rwfw docs jobs`.

O R20 ficou pronto e saiu na 0.1.0-alpha.21 em 13/12/2026. Um schedule se declara no código, no `schedule.rs` do módulo ou no
`RwfwApp::schedule`, com `every(15.minutes())` ou `cron("0 3 * * *").tz("America/Sao_Paulo")`, e o worker
enfileira o job uma vez por horário em todas as instâncias: a marca de cada schedule na `rwfw_schedules` é
travada com `SKIP LOCKED` e avançada na transação do enqueue. O `every` conta da época e vai de 1 s a menos de
um dia; o `cron` é o de cinco campos do Unix, num fuso da tzdata embutida no binário, com o horário de verão.
`Missed::Once`, `Skip` e `All` decidem os horários perdidos, e `Overlap::Skip` segura um job por schedule, com
a tentativa de um job que falhou adiantada para o horário seguinte. O boot confere tudo e, com
`runtime_role`, exige o tipo `unscoped`. O vigia dá alarme de schedule atrasado e de schedule parado, e o
`/health` diz o estado do agendador. Os comandos `rwfw schedule ..` operam as linhas, e nos testes o
`app.schedule()` roda as rodadas no relógio do teste. O app de dogfood apaga as sessões vencidas de hora em
hora. O guia é `rwfw docs schedule`.

O R21 ficou pronto e saiu na 0.1.0-alpha.22 em 14/12/2026. O `state.cache` guarda valores com prazo, numa tabela que todas as
instâncias leem (`rwfw_cache`) ou na memória: o `remember` carrega uma vez por chave em cada instância, o
`.stale` serve o valor velho enquanto um recarrega e enquanto a fonte está fora, e o `forget` deixa uma lápide
contra a carga que começou antes dele. Os limites de taxa se declaram no `limits.rs` do módulo e contam pelo
GCRA na `rwfw_rate_limits`, entre todas as instâncias, pelo `ClientIp`, que lê o `X-Forwarded-For` só dos
proxies confiáveis; o `?` num `Limited` responde 429 com `Retry-After`. O orçamento de chamadas de saída junta
taxa, concorrência com lease, pausa pelo `Retry-After`, disjuntor com sonda e teto de gasto por dia ou mês, e
um job recusado espera sem gastar tentativa. O mod-auth passa a limitar login, cadastro e SSO por padrão, com a
vaga tomada antes de conferir a senha. O banco fora nunca vira erro do cache; os limites seguem o `Fail` de cada
um e os orçamentos falham fechados, tudo num pool próprio com prazo curto. O `security.rate_limit` ficou
depreciado e sai na alpha.23. Os guias são `rwfw docs cache` e `rwfw docs limits`.

O R22 ficou pronto e saiu na 0.1.0-alpha.23 em 14/12/2026. Um e-mail é um Mailable: um tipo com `#[mailable]`, os templates
`.html.j2` e `.txt.j2` do módulo sobre o layout do rwfw, e o `state.mail.send_in(&db, ..)` na transação de quem
grava, que enfileira o job `mail:<nome>` e a linha do livro `rwfw_mails` juntos. O worker renderiza (idioma,
CSS em linha, texto gerado do HTML, links absolutos) e manda pelos transportes do `mail.send_by`: `smtp` com
prazo em cada fase, `ses` pela API v2, `log`, ou um do app. O failover passa adiante só quando o provedor
certamente não pegou; o ambíguo segue o `on_uncertain` do Mailable, e o `sending` gravado no ponto sem volta
diz o que pode ter saído. Cada transporte tem o orçamento `rwfw.mail.<nome>`, com disjuntor. O `failed` roda
quando o envio morre e sabe se o e-mail pode ter chegado. Os dados saem do log, do job e dos erros. Em dev, o
Mailpit no compose e o `/__rwfw/mail`; na homologação, o `redirect_to` e o `allow_domains`, com a rede de
proteção que para o boot; nos testes, o `app.mail()`. O `security.rate_limit` saiu. O guia é `rwfw docs mail`.

O R22a ficou pronto e saiu na 0.1.0-alpha.24 em 19/12/2026. O mod-auth manda links por e-mail, cada recurso ligado na seção
`auth:`: o "esqueci a senha", o convite (`create_without_password` e `links::send_invite`), a confirmação do
e-mail em `off`, `optional` ou `required`, e a troca de e-mail com o desfazer de 7 dias no endereço antigo. Todo
pedido de formulário só valida, conta os limites e enfileira o `auth.link_request`; o worker decide o que mandar,
e a resposta é a mesma com e sem conta. Os tokens guardam só o hash e servem a uma conta e a um endereço. Em
`required`, a conta nasce no link, e quem não confirmou é um `PendingUser`, que tudo o que lê o `CurrentUser` vê
como ninguém. O SSO deixou de ligar uma identidade pelo e-mail sozinho, e o `state` do OIDC ficou preso ao
navegador por um cookie. Vieram com ele o `when` nos Mailables e nos jobs, os ganchos `check`, `boot`, `commands`,
`templates` e `provide` do módulo, o `embed_templates!`, os comandos `rwfw auth send-reset` e `confirm-email` e o
`credentials_changed_at` para os tokens do app. O `rwfw new app` liga os quatro recursos. O guia é
`rwfw docs auth`.

### Onda 4 — tempo real

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R23 | Canais: `<x-stream>` assinado, `channels.rs` por módulo, endpoint SSE único | R18 | ✅ | r23 |
| R24 | Eventos: `#[derive(Event)]`, listeners na transação e em fila, refresh por morph ou pedaço por aba | R04, R23 | ✅ | r24 |
| R25 | Hub de devices: `streams::Socket` com chamadas do cliente e presença (WebSocket opcional) | R18, R23 | ✅ | r25 |

O R23 ficou pronto e saiu na 0.1.0-alpha.25 em 20/12/2026. Cada módulo declara no `channels.rs` os seus canais e quem ouve cada um
(`anyone`, `authenticated`, `can`, `nobody` ou uma função), e a página ouve com
`<x-stream :channel="channel('shop.orders.{id}', id=order.id)" />`. O `channel()` assina o nome para a página e a
sessão, e o boot confere o padrão como confere o `route()`. Um `stream.js` do framework junta os `<x-stream>` da aba
numa conexão só com o endpoint `/__rwfw/stream`. Ele reconecta sozinho, fecha na aba oculta e aplica a mensagem
como refresh por morph, com `fetch` e `Turbo.visit`, guardando o campo com foco e o que se digitou. A memória do
barramento diz se o canal mudou entre o render e a assinatura. O stream reconfere a sessão e as regras de tempos em
tempos e quando chega um aviso (o `auth.signed_out` do logout, o `recheck_user`), e quem perdeu o acesso recebe o
refresh e cai no login. Fora do navegador, o `streams::Data` serve o mesmo protocolo numa rota do app, com
autenticação própria. Com ele vieram o `channel!`, a seção `streams:`, os ajudantes `app.stream(..)` dos testes, o
blog e o demo ao vivo e o livereload com geração. O guia é `rwfw docs streams`.

O R24 ficou pronto e saiu na 0.1.0-alpha.26 em 20/12/2026. Um evento é uma struct com `#[derive(Event)]` no `events.rs` do módulo,
com os canais das páginas que o mostram (`broadcast`), e o handler o dispara uma vez com `state.dispatch(&db, ..)`.
Os listeners do `listeners.rs` rodam na transação do `dispatch`, num savepoint, ou viram um job `listener:<nome>`
que o worker roda depois do commit. O `broadcast` sai depois deles. No Postgres, com o `ScopedDb` da requisição,
é tudo ou nada; o listener que engole um erro SQL é pego (`Aborted`), e a cadeia de eventos para em 8. O refresh
passa a dizer quais canais mudaram, e a página que marca `<x-stream block="posts">` busca e aplica só esse bloco
do template, um elemento com o `id` do nome, deixando o resto da página como está. O `stream.js` espera o
formulário em envio e descarta a resposta de antes de uma visita. Nos testes, `app.events()` grava cada
`dispatch` e o desfecho. O blog dispara `PostCreated`, `PostUpdated` e `PostDeleted` e atualiza só a lista; a
exportação do demo termina com `ExportFinished`, um listener na transação e outro em fila. O guia é
`rwfw docs events`.

O R25 ficou pronto e saiu na 0.1.0-alpha.27 em 21/12/2026. Uma rota do app abre um WebSocket com `streams::Socket`, atrás da
autenticação dela, para um cliente fora do navegador, como um app desktop. Pela conexão passam três coisas: o
aviso de cada mensagem dos canais, como no `streams::Data`; as chamadas do cliente, registradas com `.on(nome,
handler)`, que rodam como uma requisição (com escopo, transação comitada no `Ok`, reconferência da credencial,
taxa por chave e prazo sem cancelar) e respondem pelo `ref`; e a presença. Com `.presence(canais)`, a chave fica
viva na tabela `rwfw_presence`, mantida por um ator por instância em rodadas, com a hora do banco e uma carência
que segura a reconexão sem piscar. A página ouve o canal e lê `online`, e quem manda uma tarefa grava a linha,
publica e pergunta `connected`. A chave tem vaga e taxa próprias, a mais nova vence. No desligamento, os sockets
recebem `renew` e a presença fica na carência. Nos testes, `app.socket(..)` e `app.streams().sweep()`. O demo
ganhou um device de mentira. O guia é `rwfw docs sockets`.

### Onda 5 — serviços e recursos avançados

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R26 | Notificações: e-mail e banco (sininho ao vivo), opt-out e canal do app | R19, R22, R23, R24 | ✅ | r26 |
| R27 | Storage local/S3 com URLs assinadas e upload multipart | — | ✅ | r27 |
| R28 | Chains e batches de jobs | R19 | ✅ | r28 |
| R29 | Tarefa em passos: `ctx.step` grava cada etapa e a tarefa continua de onde parou, `ctx.sleep_until` espera até uma data. Saiu na alpha.41 | R19, R20 | ✅ | r29 |
| R30 | Painel de filas em `/admin/queues`: o que falhou ou morreu, com o erro e o botão de repetir. Saiu na alpha.38 | R19, R28 | ✅ | r30 |
| R31 | Chave geral: ligar e desligar uma função do app por comando. Saiu na alpha.39 | R21 | ✅ | r31 |
| R32 | Contagem de queries por requisição, nos testes e em dev, e rastreio (requests, queries, jobs) com envio por OpenTelemetry. Saiu na alpha.39 | R19 | ✅ | r32 |
| R37 | O flash e os erros do formulário sobrevivem ao refresh de um stream: hoje somem quando o stream recarrega a página logo depois de um redirect (no boot, numa reconexão do bus, num gap) | R23 | ✅ | r28 |

O R26 ficou pronto e saiu na 0.1.0-alpha.28 em 21/12/2026. Uma notificação é uma struct com `#[notification]` no
`notifications.rs` do módulo, que diz por quais canais sai (`via`): o banco, que é o sininho, o e-mail e os canais do
app. O handler a manda com `state.notify.send_in(&db, destinatários, n)` na transação do fato. A linha do sininho e um
job `notification:<nome>` por destinatário e canal de fora entram ali, e as abas abertas do usuário recarregam o
sininho pelo canal do framework `rwfw.notifications.{user}`. O destinatário é um usuário, um e-mail avulso ou um
usuário com o endereço do momento (`mail_to`). O e-mail sai pelos Mailables do R22, o do framework ou um do app. A
notificação obrigatória ignora o opt-out, e as outras têm interruptor por tipo e canal. O `<x-bell />` no layout
mostra a contagem, a lista e o "lida". O `<x-stream frame>` passou a recarregar só o seu `turbo-frame`. Há esquecimento
por usuário, membro e assunto, limpeza por `keep_days` e a fila no `/health`. Nos testes, `app.notifications()`. A
exportação do demo avisa quem pediu, e `/demo/notifications` tem os interruptores. O guia é
`rwfw docs notifications`.

O R27 ficou pronto e saiu na 0.1.0-alpha.29 em 23/12/2026. A seção `storage` da config declara discos com nome:
`local` (uma pasta do servidor), `s3` (AWS, R2 e compatíveis, num cliente próprio sobre o `aws-sigv4` do SES) e
`memory`, que é o de todo disco nos testes. O app guarda uma string, o locator. Um arquivo novo fica pendente
(`rwfw_storage_pending`) até `pending.claim_in(&tx)` na transação da linha que o guarda. Um rollback, um upload
largado ou uma queda o deixam pendente, e o worker o apaga depois de `storage.pending_hours`. Com o
`delete_in(&tx, ..)`, o worker apaga o arquivo depois do commit. A leitura sai por URL assinada que expira
(`state.storage.url(.., Serve::attachment(..))`, pré-assinada no S3) ou pelo próprio app depois da sua checagem
(`respond`). O navegador manda o arquivo grande direto ao disco pelo `<x-upload>`, com ticket e `confirm`. O
formulário que posta ao servidor usa o `storage::Form`, que grava em stream e tem regras de tamanho e tipo, e o CSRF
passou a ler o `_csrf` do corpo multipart. O `rwfw storage check` confere cada disco. O demo grava o CSV da
exportação e tem `/demo/files`. O guia é `rwfw docs storage`.

O R28 e o R37 ficaram prontos e saíram juntos na 0.1.0-alpha.30 em 23/12/2026.

Chains e batches (R28):
- `state.jobs.chain_in(&db, Chain::new().then(a).then(b).catch(c))` roda de 1 a 100 passos, um depois do outro. O
  próximo passo nasce na transação da conclusão do anterior, por isso um retry não o duplica, e um passo morto para a
  chain e manda o `catch` uma vez.
- `state.jobs.batch_in(&db, Batch::new("import").add_many(..).then(..).catch(..).finally(..))` roda em paralelo, com
  os contadores em `rwfw_job_batches`. Cada membro conta uma vez, na transação da sua última transição, e cada
  callback sai uma vez.
- `.add_chain(chain)` conta uma chain como um membro, e o `cancel_batch_in` para o resto.
- A ordem dos locks é sempre a linha do membro e depois a do batch. A manutenção conta o que só ela vê, fecha um batch
  cujos membros sumiram e apaga os batches terminados depois de `jobs.batch_days`.
- A CLI ganhou `rwfw jobs batches`, `rwfw jobs batch <id>` e `rwfw jobs cancel --batch`. O demo tem `/demo/batch`.

O flash no refresh (R37):
- A página que mostra o flash o guarda 120 s sob uma chave, e o `<x-stream>` a manda de volta em `X-Rwfw-Flash`.
- Assim, o refresh logo depois de um redirect reapresenta a mensagem e os erros, em vez de apagá-los.

Na mesma alpha também saíram:
- `RwfwApp::host(..)` e `RwfwApp::app_host(..)`, pedidos de um app;
- os defeitos que um app achou: o CSRF do SSO, o erro de template em produção, a `security:` que não lê e o
  componente de módulo;
- o assunto de e-mail por template e as cores e o celular do sino, pedidos de outro app.

**Ordem depois da alpha.30 (decisão de 23/12/2026):**
- a onda 6 vem antes do resto da onda 5: R33, R34 e R35, e depois R29 a R32;
- o R38 corre em paralelo ao R33;
- o R39 vem depois do R35.

**Fila reaberta (decisão de 27/12/2026):** R29, R30, R31, R32 e R36 voltam para a fila, com o bloqueio de conta, que
virou o R40. O objetivo é terminar o roadmap. Pedido ou defeito que trave um app passa na frente. A ordem, dos mais
usados para os menos:

1. R40 (bloquear uma conta) e R30 (painel das filas: o que falhou ou morreu, com o erro e o botão de repetir).
2. R32 (contagem de queries e rastreio) e R31 (chave geral, mudada por comando; por usuário, papel ou percentual fica
   fora até um app pedir).
3. R36 (SSO por organização). Saiu na alpha.40.
4. R29 na versão pequena: cada passo gravado, retomada depois de uma queda e espera até uma data. Saiu na alpha.41.
   Esperar um acontecimento, passos em paralelo e desfazer sozinho ficam fora até um app pedir.

**Correção pequena, feita na alpha.37:** no Postgres, uma rodada do agendador que falha às vezes não grava `failed_at`
nem `last_error`. O `?` em `Scheduler::round` descarta a transação, o rollback termina depois, e o `fail`, que usa
`SKIP LOCKED`, encontra a linha ainda presa e a pula, sem avisar. A rodada é tentada de novo como sempre, e o aviso sai no
log. O conserto foi esperar o rollback antes de gravar a falha, e avisar quando a gravação não acha a linha. O teste
`the_brake_lets_overlap_skip_through_and_rolls_back_allow` caía por isso de vez em quando na CI.

### Onda 6 — identidade e acesso

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R33 | Autorização por recurso: papel por tenant ou por recurso (um projeto, por exemplo), além dos papéis globais, declarado sobre a tabela do app; um "principal" (o usuário agora, o token no R35) que o handler, o `#[input]`, os canais, os jobs e os templates checam | R17 | ✅ | r33 |
| R34 | Link mágico por e-mail: login sem senha, uso único, validade curta, só o hash guardado, limite por e-mail e por IP; serve ao convidado de fora. Parte 1 (login por link e convite sem senha) na alpha.34; parte 2 (convidado) na alpha.35 | R21, R22, R33 | ✅ | r34 |
| R35 | Tokens de API com escopo: Bearer por tenant e recurso, com papel ou permissões, nome, validade e último uso; mostrado uma vez, guardado como hash, revogável e rotacionável, limite por token, nunca no log. Saiu na alpha.36 | R17, R21, R33 | ✅ | r35 |
| R36 | Login por organização: cada uma liga o próprio provedor OIDC, guardado no banco com o segredo cifrado, e ele só fala pelos domínios de e-mail que quem opera o app confirmou. Saiu na alpha.40 | R17 | ✅ | r36 |
| R38 | Catálogo de mensagens por locale: os textos do framework e dos módulos em inglês por padrão, com override do app por locale; o idioma escolhido por requisição, usuário, e-mail e notificação; as páginas de erro em HTML com código estável | — | ✅ | r38 |
| R39 | Login em duas etapas no mod-auth: código do autenticador, códigos de recuperação, obrigatório por papel, confirmação antes de ação sensível e liberação pelo suporte. Saiu na alpha.37 | R17, R21, R34 | ✅ | r39 |
| R40 | Bloquear uma conta em toda porta (login, sessão aberta, chave de API), por função e por comando. Saiu do R39, na alpha.38 | R39 | ✅ | r40 |

## Decisões por tema

### Front: navegação e páginas parciais (rodada 2)

- **Fragmentos (R03):** API explícita `.fragment("results")`, como no Laravel, **e** resposta automática: se o
  header `Turbo-Frame` bate com um bloco do template, renderiza só o bloco (o MiniJinja tem `render_block`).
  Até a alpha.9 o rwfw mandava a página inteira e o Turbo recortava no navegador. Na spec (06/12/2026) a API
  virou `v.fragment("results").render(..)`, porque `render` devolve `Response` e cerca de 170 handlers
  retornam isso direto; e o bloco só sai sozinho se aparecer igual na página, porque um bloco pedido sozinho
  ignora o `if` em volta e o header vem do cliente.
- **Partes lentas (R08):** `<x-lazy src="..">skeleton</x-lazy>` gera `<turbo-frame loading="lazy">`. A parte
  lenta vira rota própria que responde o fragmento. Streaming na mesma resposta ficou de fora.
- **Atualizar sem perder estado (R04):** o layout gerado vem com `turbo-refresh-method=morph` e
  `turbo-refresh-scroll=preserve` (Turbo 8.0.13, já vendorizado). Redirect para a mesma URL vira refresh por
  morph. Uma página pode desligar.
- **Recursos de página (R04, R05, R08):**
  - metadados de head: título, description e Open Graph por página, com merge sobre o layout;
  - páginas sensíveis: `Cache-Control: no-store` + `turbo-cache-control: no-cache`, e cache do Turbo limpo no
    logout (o papel do history encryption do Inertia);
  - polling: `<x-poll every="10s" src="..">`, pausando com a aba oculta;
  - prefetch controlado: o prefetch por hover do Turbo 8 hoje está ligado sem critério; o padrão passa a
    desligar em links caros ou com efeito, configurável no layout.

### Front: formulários, assets e JS (rodada 3)

- **Input (R12):** `#[rwfw::input(authorize = ...)]` na struct. Valida e **exige autorização declarada**
  (`anyone`, `authenticated`, permissão RBAC ou fn); sem ela não compila. O handler só recebe input válido e
  autorizado.
- **Erro de formulário (R12):** como no Laravel, redirect back com `errors` e `old` guardados na **sessão** e
  URL anterior também na sessão. API recebe 422 JSON. (Na spec do R12, a sessão virou a tabela `rwfw_flash`, e
  a URL anterior virou o `_back` ou o `Referer`.) Hoje flash e errors vão num cookie sem assinatura (hex,
  60 s), que não serve para `old`: limite de 4 KB e não pode carregar senha.
- **Validação ao vivo (R13):** controller Stimulus pronto envia o form com `Precognition: true` ao sair do
  campo; o rwfw roda só a validação da struct e devolve o erro do campo como turbo-stream, sem executar o
  handler. (Na spec do R13, a resposta virou o JSON do protocolo do Laravel, que serve também a quem usa JS
  próprio, e entrou o `check`, a regra assíncrona do `#[input]` que consulta o banco.)
- **Assets (R09):** `asset("app.css")` gera URL com hash do conteúdo, e o servidor manda cache longo e
  imutável. É o que o Vite dá ao Laravel.
- **JS de terceiros (R10, R11):** `rwfw vendor add <pacote>@<versão>` baixa o ESM do jsdelivr e grava o SRI no
  `vendor.lock`; `rwfw vendor verify` roda no CI. O `vendor.lock` já cita esses comandos, mas eles não
  existem. Depois, uma import map gerada do `vendor.lock`, inline e liberada por hash sha256 na CSP, para
  escrever `import "chart.js"` em vez de caminho. A import map também leva o `?v=` do R09 ao `/vendor` e aos
  módulos importados por outros, que hoje ficam só com `ETag`.
- **Method spoofing (R06):** `<input name="_method" value="put">`. Hoje o edit faz POST na rota de edição.

### Tempo real (rodada 4)

- **Transporte (R23, R25):** SSE é o padrão, numa conexão por aba que o `stream.js` do framework abre e
  reconecta; WebSocket entra como opcional para quem precisar de bidirecional.
- **Sockets (R25):** o `streams::Socket` é para devices fora do navegador, numa rota do app com a autenticação
  dela; as páginas continuam no SSE. As chamadas do cliente rodam como requisições, a entrega é a linha do banco
  (a mensagem é dica, e o device pede o pendente ao abrir), e a presença é de chaves (`device:7`), mantida por um
  ator por instância, não de pessoas nas páginas.
- **Canais (R23):** `<x-stream :channel="channel('orders.{id}', id=order.id)" />` gera nome assinado (HMAC);
  `channels.rs` por módulo declara quem ouve (authenticated, permissão RBAC, fn). A regra roda ao conectar e de
  novo enquanto o stream vive: a cada `streams.recheck_secs`, no aviso do logout ou do `recheck_user` e no fim da
  vida máxima (escolha 3 da spec). Um endpoint SSE único no lugar do endpoint por módulo. Presença fica para
  depois.
- **Eventos (R24):** `#[derive(Event)] #[event(broadcast = "orders.{order_id}")]`, disparado com
  `state.dispatch(&db, ..)`. Os listeners rodam na transação ou em fila (escolha 2 da spec). O `broadcast` manda
  o refresh, e a página o aplica por morph, inteira ou só nos blocos que marca (escolha 1): o HTML sai do GET de
  cada aba, com a sessão dela, nunca do evento. O turbo-stream montado no servidor e mandado a todos ficou fora
  (ver "Ainda não discutido"), e a trilha de eventos também (escolha 3).
- **Várias instâncias (R18):** driver em memória + Postgres LISTEN/NOTIFY. O payload leva só canal e id
  (limite de 8 KB do NOTIFY). Sem Redis. O pg-boss não serve aqui: é fila (com NOTIFY opcional desde a 12.21)
  e entrega cada job a um consumidor só, e o tempo real precisa entregar cada mensagem a todas as instâncias.

### Filas e agendador (rodadas 5 e 6)

- **Fila (R19):** própria, em Postgres, com as ideias do pg-boss: `SKIP LOCKED`, retry com backoff, timeout,
  dead letter, expiração e retenção. NOTIFY acorda o worker. Enfileira **na mesma transação do dado**: o job
  só existe se o commit acontecer. Fica atrás de um trait de driver, para um adaptador pg-boss caber se um dia
  um app Rust precisar dividir fila com serviço Node.
  - Por que não os outros: o `pgboss` em Rust é 0.1.0-rc5 e amarraria o rwfw ao schema do pg-boss; o apalis
    1.3 é maduro, mas unicidade, chains, workflows e painel teriam de ser feitos por cima das abstrações dele;
    o graphile_worker tem o mesmo problema de schema e API alheios.
  - Lição de uma fila que cresceu sem controle: unicidade, throttle e
    debounce entram já no R19, não depois.
- **Worker (R19):** mesmo binário, papel por flag ou env (`web`, `worker`, `all`). Dev e apps pequenos rodam
  tudo num processo; produção escala o worker à parte com a mesma imagem.
- **Agendador (R20):** `schedule.rs` por módulo (`every(5.minutes())`, `cron("0 3 * * *")`), no papel worker,
  com uma marca por schedule no banco para cada horário disparar uma vez. O horário perdido roda uma vez na
  volta (`Missed::Once`), ou nenhuma (`Skip`), ou todos até um teto (`All`).
- **Recursos de jobs:** unicidade/throttle (R19), chains e batches (R28), tarefa em passos (R29) e painel em
  `/admin/queues` protegido por RBAC (R30).

### Serviços (rodada 6)

- **E-mail (R22, pronto):** `#[mailable]` com template MiniJinja (HTML + texto gerado), envio sempre pela fila (um job
  por Mailable), drivers SMTP (lettre async, prazo por fase), Amazon SES e `log`, com failover só quando o
  provedor certamente não pegou, e um livro de envios. Em dev, Mailpit no compose e preview em `/__rwfw/mail`.
- **Cache e rate limit (R21, pronto):** API única de cache com driver memória e Postgres (tabela LOGGED com
  prazo; a UNLOGGED zerava no failover e não ia para a réplica). Limites de taxa e orçamentos de saída no
  Postgres, entre instâncias.
- **Storage (R27):** discos `local` e `s3` (AWS, R2 e compatíveis), com cliente próprio sobre o `aws-sigv4` do SES.
  Cada objeto novo nasce pendente numa tabela do framework e é reclamado na transação que guarda a referência; o
  não reclamado é apagado pela manutenção, e apagar também é uma linha da tabela, gravada na transação e processada
  pela manutenção. Uma chave nunca muda de conteúdo. Só liga com a seção `storage:`, e aí pede o worker. URLs
  assinadas nos dois discos, arquivo servido como `attachment` por padrão. O upload chega pelo formulário multipart do servidor, em stream (o
  multipart do S3 por baixo), ou direto do navegador com um `PUT` assinado e o `<x-upload>`; o CSRF passa a ler o
  `_csrf` da primeira parte do multipart. Partes assinadas para o navegador ficaram para depois (escolhas de
  22/12/2026).
- **Notificações (R26):** uma struct entrega por e-mail e banco (sininho ao vivo via SSE), e o app escreve os
  seus canais (push, Slack do time). A linha do banco é gravada na transação de quem notifica; os canais que
  falam com fora vão pela fila, enfileirados na mesma transação (escolha 4 da spec, que mudou o "sempre pela
  fila"). O usuário desliga por notificação e canal; a obrigatória ignora. Webhook de saída e Slack prontos ficaram
  para depois (escolha 1).
- **Feature flags (R31):** no Postgres, `feature("x")` no template. Em 27/12/2026 ficou só a chave geral, ligada ou
  desligada para todos; o rollout por usuário, papel RBAC ou percentual volta quando um app pedir.
- **OpenTelemetry (R32):** traces OTLP de requests, queries e jobs com o mesmo correlation id, ligado por
  config.
- **Contagem de queries (R32, 20/12/2026):** da leitura do artigo da Shopify sobre a reescrita do Storefront
  Renderer em Rust. O mesmo gancho que mede as queries para o R32 (o `set_metric_callback` do SeaORM, com a
  requisição num task-local) conta as idas ao banco por requisição. Daí saem um assert no `TestApp` ("esta
  requisição faz no máximo N queries") e, em dev, um aviso quando o mesmo comando roda várias vezes numa
  requisição. Não virou item próprio porque nenhum app teve N+1: os cinco escrevem SQL à mão com `JOIN`, e as
  leituras em laço que existem são curtas e deliberadas (travas consultivas, escopos de orçamento, slug). Se um
  app mostrar N+1 antes do R32, a contagem sai antes, como item pequeno.

### Identidade e acesso (rodada 8, 08/12/2026)

Pedido de um app em que agentes publicam por MCP e o cliente aprova versões. A espera pelo roadmap inteiro caiu em
11/12/2026.

- **Autorização por recurso (R33):** nesse app, os papéis são por projeto. O RBAC de hoje só tem papéis globais. O R33 vem antes dos tokens, porque o
  token tem papel num recurso.
- **Link mágico (R34):** também é o login do convidado de fora, o cliente que aprova, sem criar senha. O token é
  guardado só como hash, como a sessão no S01.
- **Tokens de API (R35):** para agentes chamarem o app por Bearer, como um servidor MCP. O extractor
  devolve o principal do R33.
- **SSO por tenant (R36):** hoje o OIDC é um só para o app, no arquivo de config. Num app com várias organizações, cada uma
  liga o próprio IdP (Google Workspace, Microsoft Entra, Keycloak, OIDC genérico). O login obrigatório, em que a
  organização proíbe a senha do app, ficou fora até um app pedir (decisão de 29/12/2026): mexe em toda porta de entrada.

### Testes, dados e agentes (rodada 7)

- **Testes (R14):** `#[rwfw::test]` sobe o app em memória com banco isolado por teste, relógio controlável e
  asserts de HTML e turbo-stream, em paralelo; `#[derive(Factory)]` monta dados. Os fakes (e-mail,
  storage, eventos, HTTP) entram junto com cada serviço; a fila testa na tabela real (R19). O e2e chromiumoxide continua.
- **Rotas verificadas (R07):** `route!("/blog/posts/{id}", id = ..)` no Rust e
  `route('/blog/posts/{id}', id=..)` no template, pelo caminho da rota. Renomear rota quebra o boot, não o
  usuário.
- **Migrations (R15):** `down` opcional, `rwfw migrate rollback` e `status`. Hoje são só para frente.
- **SQL (R16):** `sql!` captura variáveis e manda como parâmetro, para o SQL cru dos apps parar de montar string.
- **Tenant (R17):** tenant atual por request com `SET LOCAL app.tenant_id` + RLS, para não depender de lembrar
  o `WHERE account_id` em toda query. O Laravel Rust só tem banco por tenant.
- **Agentes (R02):** o app gerado traz `AGENTS.md`, `CLAUDE.md` e skills (módulos, input, filas, tempo real,
  testes), e o CLI serve a doc da versão pinada no `Cargo.lock`, para o agente não ler doc de outra versão.

### Rumo (rodada 1)

- O módulo Inertia sai do core (R01). Ele não renderiza mais React; sobraram as props compartilhadas e os
  redirects com flash, que vão para `view`.
- Documentação: este roadmap + uma spec por item, guardada fora deste repositório. Specs e decisões em português; guias de uso
  em inglês, como hoje.

## Fora desta leva

- Redis como driver de fila, cache ou barramento.
- Presença de pessoas nas páginas (quem está vendo este documento). A presença do R25 é de devices.
- Adaptador pg-boss para a fila.
- Streaming de partes adiadas na mesma resposta.
- Qualquer caminho React, Inertia, Vite ou Echo.

## Ainda não discutido

- **A aba autora poupada do refresh** (R24, escolha 4). Hoje a aba que fez a mudança recarrega pelo redirect do
  formulário e depois recebe o refresh, que não acha nada para mudar. O desenho seguro está na spec do R24
  ("Fora do R24"): o request-id selado por HMAC, guardado em cada `<rwfw-stream>`, e o pulo só quando o lote veio
  todo daquele pedido. Volta quando um app medir o refresh duplo como problema.
- **O turbo-stream renderizado no servidor e mandado pelo barramento** (R24). O HTML sairia com o contexto de quem
  dispara, não de quem vê, e não cabe nos 8 KB do NOTIFY. Volta quando um app precisar mandar a mesma mudança a
  milhares de abas e o GET por aba pesar.
- **A trilha de eventos (`rwfw_events`)** (R24, escolha 3). O evento não é gravado; quem quer auditoria escreve um
  listener na transação. Volta quando dois apps quiserem a mesma auditoria pronta.
- **Webhook de saída e Slack prontos** (R26, escolha 1). Nenhum dos cinco apps manda webhook de saída nem Slack
  hoje. O desenho: o formato Standard Webhooks, as
  retentativas em dias, a desativação do endpoint e a defesa contra SSRF na URL do cliente. Volta quando um app
  pedir; até lá, o app escreve um `Channel`.
- **O handler saber quais blocos o refresh pediu (`v.blocks()`)** (R25, escolha 4). Hoje o refresh de um bloco roda o
  handler inteiro, com as mesmas queries, e renderiza a página toda para conferir o bloco. O pedaço poupa a rede e o
  navegador, não o servidor. Com `v.blocks()` o handler pularia as queries que o bloco não usa, como o
  `turbo_frame_request?` do Rails. Volta quando um canal movimentado pesar no servidor ou quando a medição do R32
  mostrar o custo.
- **O timer de leitura do cabeçalho no `axum::serve`** (R25). O servidor HTTP do rwfw não tem prazo para o cliente
  mandar o cabeçalho (o `header_read_timeout` do hyper), e uma conexão que abre e não fala fica até o proxy a
  cortar. Atrás de nginx não pesa; volta quando um app servir direto na internet.
- **O canal quente que adia os timers do stream** (R25). A máquina do stream usa `select!` com `biased`: um canal
  que publica sem parar adia o `tick`, a reconferência e o fim de vida do SSE (o Ping do socket tem timer próprio).
  Volta quando um app tiver um canal com mensagens contínuas.
- **O aviso perdido logo depois do primeiro stream da instância** (R25). A tarefa que ouve os avisos
  (`recheck_key`, `recheck_user`, o logout) se inscreve no barramento um instante depois do primeiro stream abrir;
  um aviso publicado nesse intervalo só chega na reconferência periódica. Volta se um app precisar revogar no
  primeiro segundo de uma instância.

- **i18n.** Um app tem um módulo i18n próprio que injeta locale nas props compartilhadas; é candidato a subir para o
  rwfw.
- Painel administrativo genérico (CRUD), além do `rwfw generate scaffold`.
- **`rwfw check` com regras fixas** (do mesmo artigo da Shopify, 20/12/2026). Fica de fora por ora. No rwfw o
  verificador é o compilador e o boot: `route!`, `channel!`, `sql!`, o checksum das migrations e as recusas do
  R17, que o `cargo test` exercita e o `block.md` manda rodar antes de terminar. As regras sugeridas pegam pouco
  além disso: "query em laço" por análise estática erra mais do que acerta (as leituras em laço dos apps são
  deliberadas). Volta quando os apps mostrarem um erro de agente que se repete e que o compilador e o boot não
  pegam. "Tabela com a coluna do tenant e sem a política do R17" é a candidata a virar recusa do boot nessa hora.
- **Limite de admissão no app** (vagas fixas, fila curta, limite por tenant e 503 para o excedente; do mesmo
  artigo, 20/12/2026). Fica de fora: nenhum app teve sobrecarga, e o pool do banco já limita a concorrência no
  ponto que satura primeiro. Um app que precise põe no router `tower::limit::ConcurrencyLimitLayer` com
  `tower::load_shed::LoadShedLayer` e um `HandleErrorLayer` que responde 503. Volta com o primeiro app que tiver sobrecarga, e então com limite por tenant.
