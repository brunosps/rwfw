# Roadmap — o que o rwfw traz do Laravel Rust

> Origem: o Laravel Rust saiu em beta em 01/12/2026 (crate `laravel-rust` 0.1.x, Axum + Tokio + MiniJinja,
> [anúncio](https://laravel.com/blog/introducing-laravel-for-rust), [docs](https://laravel.com/rust/docs)).
> Comparamos os dois e fizemos 7 rodadas de decisão em 03–04/12/2026. Este arquivo registra **o que foi
> decidido e em que ordem vamos fazer**. Cada item ganha uma spec em `docs/specs/` antes de ir para o código.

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

- Spec em `docs/specs/rNN-<tema>.md`, escrita antes do código e atualizada se o plano mudar.
- Testes: integração (reqwest) e, quando o item mexe no navegador, e2e chromiumoxide sob a CSP estrita.
- Guia de uso em inglês (`docs/FRONTEND.md` ou `docs/<TEMA>.md`), com exemplo que compila.
- Skill do app gerado atualizada (a partir do R02): guia novo ganha link em `crates/rwfw-core/docs/`, e a
  skill `rwfw-*` correspondente é criada ou ajustada em `crates/rwfw-cli/agent-files/`.
- `UPGRADING.md` e `CHANGELOG.md` quando houver quebra ou API nova.
- `scripts/smoke-template.sh` passando.
- Apps afetados avisados (ver abaixo).
- Status marcado nesta tabela.

## Avisar os apps que usam o rwfw

Quando um item quebra API ou corrige algo que os apps contornaram, o agente que fez o item manda uma mensagem
pela caixa do ai-memory (`memory_message_send`, workspace `default`) para cada app afetado. A mensagem deve se
bastar: o que mudou, a partir de qual alpha, o que trocar (com o trecho do `UPGRADING.md`) e até quando a API
velha vale. A mensagem só sai depois do item pronto na branch, não na fase de spec.

| App | Projeto no ai-memory | O que usa do rwfw |
|---|---|---|
| Coffrebox | `brunosps-coffrebox` | core, auth, i18n próprio sobre as props compartilhadas, `web_session` próprio |
| Vizzita: `services/api-broker` | `brunosps-vizzita` (`vizzita` sozinho é ambíguo e é recusado) | app web; core e uma cópia antiga do módulo auth |
| Vizzita: `agent/vizzita-connect` (`edge-agent`) | `brunosps-vizzita` | serviço local (systemd/Windows) que serve a página do instalador em `127.0.0.1:18194`; usa do core só `view::{ViewRenderer, Layers, TemplateEmbed}` e `auth::{hash_password, verify_password}`, por `rev` |
| lettrebox | `brunosps-lettrebox` | app web; core, módulos próprios |
| neodrive | `brunosps-neodrive` | `server/` é app web (core, módulos próprios); o app Tauri (`app/`) é React/Vite e só usa core e `mod-auth` nos testes |
| clia (portal) | sem caixa no ai-memory (o `clia-wks` não existe lá; o conhecimento antigo está em `clia-local`) | app web; core por path dep absoluto. O app Tauri (`clia-wks/app`) e o `clia-local` não usam o rwfw |

Nenhum app usa o `rwfw-tauri` (levantamento de 06/12/2026): os apps desktop que existem (neodrive, clia) são
Tauri com React/Vite, fora do rwfw. Item pensado para desktop ainda não tem usuário real para validar.

Para achar quem usa uma API antes de mudar, procure em `~/code` (fora de `rwfw/`):
`grep -rn --include=*.rs '<api>' ~/code --exclude-dir=target --exclude-dir=rwfw`.

Avisos enviados:

| Data | Item | Para | Assunto |
|---|---|---|---|
| 04/12/2026 | R01 + S01 | `brunosps-coffrebox` | `InertiaSharedProps` → `SharedProps` no i18n; achado de sessão de 19/11 vira S01, com SHA-256 em hex igual ao deles |
| 04/12/2026 | R01 + S01 | `brunosps-vizzita` | `Inertia::redirect*` → `Redirect::to(..).with_*(..)` na cópia do auth do api-broker; S01 vai exigir migration e novo login |
| 05/12/2026 | S01 | `brunosps-coffrebox` | formato do hash igual ao deles, migration não toca as linhas deles, três chaves substituem o bloqueio de rotas do `web_session` |
| 05/12/2026 | S01 | `brunosps-vizzita` | **quebra ao subir**: `resolve_or_create_session` do api-broker grava o token em claro; tem que gravar `session_token_hash(&token)`; copiar a migration para não deslogar |
| 05/12/2026 | alpha.8 | `brunosps-coffrebox` | alpha.8 no ar (tag e crates.io); trocar a tag ou ir para `=0.1.0-alpha.8` sem misturar; com crates.io o `migracoes.py` deixa de achar o commit do `mod-auth` no `Cargo.lock`; a migration do S01 precisa de dispensa |
| 05/12/2026 | alpha.8 | `brunosps-vizzita` | alpha.8 no ar; lembrete da quebra no `resolve_or_create_session` e da cópia da migration ao trocar o `rev` |
| 06/12/2026 | alpha.9 | `brunosps-coffrebox` | alpha.9 no ar; **quebra**: `InertiaSharedProps` no `i18n` (src e dois testes) vira `view::shared::SharedProps`; avisos da alpha.8 seguem valendo; `rwfw agents sync` na raiz convive com o dev-workflow |
| 06/12/2026 | alpha.9 | `brunosps-vizzita` | alpha.9 no ar; **quebra**: `Inertia` em `logout.rs` e nas rotas SSO da cópia do auth vira `Redirect::to(..).with_*(..)`; S01 segue pendente; `rwfw agents sync` em `services/api-broker` ou `--dir .` na raiz |
| 06/12/2026 | alpha.9 | `brunosps-lettrebox` | alpha.9 no ar; app na alpha.3, sem `inertia`; salto grande, UPGRADING só cobre alpha.7 em diante; `agents sync` e `docs` já funcionam no pino atual |
| 06/12/2026 | alpha.9 | `brunosps-neodrive` | alpha.9 no ar; `server/` na alpha.7, sem `inertia`; S01 e `serve_in_background_with` da alpha.8; sem `rwfw.toml`, `agents sync` precisa de `--dir` |
| 06/12/2026 | alpha.9 | `brunosps-vizzita` | complemento sobre o Connect (`edge-agent`): só usa `ViewRenderer`/`Layers`/`TemplateEmbed` e `hash_password`/`verify_password`; compila e passa nos testes de `connect_auth` e `connect_host` com a alpha.9; nada a fazer |
| 06/12/2026 | alpha.9 | clia-wks | **não enviado**: o clia-wks não tem inbox no ai-memory. O portal usa path dep para `~/code/rwfw`, já está na alpha.9 e não usa `inertia` |
| 08/12/2026 | alpha.10 | `brunosps-coffrebox` | alpha.10 no ar (R03–R11a), nada quebra; pino ainda na tag alpha.7; `{% block meta %}` → `{% block description %}`, `app.url`, trecho de head, `asset()`, `importmap()`, `.rwfw/templates`; aviso antecipado do R12 (tabela `rwfw_flash`, `migrate`; forms por JSON não mudam) |
| 08/12/2026 | alpha.10 | `brunosps-vizzita` | alpha.10 no ar; api-broker: `data-turbo="false"` no logout e SSO da cópia do auth, sufixo de título, import map à mão → `importmap()` com `rwfw-reactive` por caminho, script do lock só aceita `@hotwired/*`; S01 segue pendente; R12: `migrate` e `forms.secret_fields: [cpf, cnpj]` |
| 08/12/2026 | alpha.10 | `brunosps-lettrebox` | alpha.10 no ar; app na alpha.3; logout/SSO, `importmap()`, títulos, `.rwfw/templates`; R12 resolve os 16 forms (errors por campo, `old`, lista de membros que some) |
| 08/12/2026 | alpha.10 | `brunosps-neodrive` | alpha.10 no ar; `server/` só API, nada a fazer; R12 troca o 400 do `normalize_required` por 422 com campo, e pede `migrate` |
| 08/12/2026 | alpha.10 | clia-wks | **não enviado**: o clia-wks não tem inbox no ai-memory (`brunosps-clia-wks` não existe). O portal usa path dep e já está na alpha.10; o R12 chega pela main e pede `migrate` |
| 08/12/2026 | alpha.11 | `brunosps-coffrebox` | alpha.11 no ar (R12); `migrate` obrigatório (tabela `rwfw_flash`); forms JSON e ApiError próprio não mudam; `data-turbo="false"` se sobrescreve login/cadastro do mod-auth |
| 08/12/2026 | alpha.11 | `brunosps-vizzita` | alpha.11 no ar; api-broker: `migrate` (o flash da cópia do auth vai para a tabela), `forms.secret_fields: [cpf, cnpj]`, `render_status` do `salvar_teto` não muda, migrar os 11 forms um por vez; S01 segue pendente |
| 08/12/2026 | alpha.11 | `brunosps-lettrebox` | alpha.11 no ar; app na alpha.3; receita para migrar os 16 forms (`#[input]`, GET sem `old`, `old.x` com `default`), lista de membros volta no erro, `migrate` |
| 08/12/2026 | alpha.11 | `brunosps-neodrive` | alpha.11 no ar; `server/` só API, 422 JSON igual; `migrate` obrigatório; `#[input]` opcional troca o 400 do `normalize_required` por 422 com campo |
| 08/12/2026 | alpha.11 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal usa path dep e já recebeu o R12 pela main: precisa rodar o `migrate` (tabela `rwfw_flash`) |
| 08/12/2026 | alpha.12 | `brunosps-coffrebox` | alpha.12 no ar (R13); nada obrigatório; protocolo Precognition (204 ou 422 por campo) disponível para o JS próprio nas rotas com `#[input]`; avisos da alpha.11 seguem valendo |
| 08/12/2026 | alpha.12 | `brunosps-vizzita` | alpha.12 no ar; api-broker pode ligar a validação ao vivo nos forms do dashboard já em `#[input]` (copiar `precognition.js`, registrar no `boot.js`, atualizar a cópia do `field`); `check` para "já cadastrado"; nunca no `salvar_teto` enquanto usar `render_status` |
| 08/12/2026 | alpha.12 | `brunosps-lettrebox` | alpha.12 no ar; passos da alpha.11 primeiro (app na alpha.3); depois, receita para ligar a validação ao vivo form por form e mover "já existe" para o `check` |
| 08/12/2026 | alpha.12 | `brunosps-neodrive` | alpha.12 no ar; `server/` sem nada obrigatório; protocolo Precognition disponível para o cliente nas rotas com `#[input]` |
| 08/12/2026 | alpha.12 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal pode ligar a validação ao vivo nos forms em `#[input]` (copiar `precognition.js` e a cópia do `field`) |
| 09/12/2026 | alpha.14 | `brunosps-coffrebox` | alpha.14 no ar (R14; a alpha.13 ficou só como tag); app na alpha.7; clone por teste no lugar do testcontainers, `travel` no lugar de voltar datas no SQL e do `sleep` do TOTP, `.config()` no lugar do `set_var`, jar no lugar dos helpers de cookie; procurar `RegisterUserUseCase` chamado direto |
| 09/12/2026 | alpha.14 | `brunosps-vizzita` | alpha.14 no ar; api-broker: banco por teste no lugar do SQLite por arquivo e do Postgres compartilhado, `clock` no lugar do `Relogio`, `testing::serve` no lugar dos cinco stubs; a cópia própria do mod-auth não recebe a correção do `RegisterUserUseCase` |
| 09/12/2026 | alpha.14 | `brunosps-lettrebox` | alpha.14 no ar; passos da alpha.11 primeiro (app na alpha.3); clone por teste no lugar do testcontainers e do `LETTREBOX_IT`; fakes de e-mail só com o R22; procurar `RegisterUserUseCase` chamado direto |
| 09/12/2026 | alpha.14 | `brunosps-neodrive` | alpha.14 no ar; `server/` pode testar em Postgres (clone por teste) no lugar do SQLite `:memory:`, `.config()` no lugar do `ENV_LOCK`, um harness no lugar dos dois; procurar `RegisterUserUseCase` chamado direto |
| 09/12/2026 | alpha.14 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal usa o mod-auth por path e pode começar os testes pelo `#[rwfw_macros::test]` (quase não tem testes) |
| 09/12/2026 | alpha.15 | `brunosps-coffrebox` | alpha.15 no ar (R14a), nada quebra; app na alpha.7, harness da alpha.14 antes; factory de tabela (sem entidade) no lugar de INSERT e de criar pelo HTTP; `UserFactory` com `.role`/`.permission`; `.rwfw/templates` próprio segue com o schema por módulo, sem migration SQLite, até seguir o UPGRADING |
| 09/12/2026 | alpha.15 | `brunosps-vizzita` | alpha.15 no ar; api-broker: `model =` nas 3 entidades, `table =` no resto; `auth_users` da cópia do mod-auth tem as colunas do rwfw (conferido), então a `UserFactory` serve; `.rwfw/templates` próprio como no Coffrebox; Connect não afetado |
| 09/12/2026 | alpha.15 | `brunosps-lettrebox` | alpha.15 no ar; app na alpha.3, passos da alpha.11 e harness da alpha.14 antes; os 17 `INSERT INTO` e os helpers `seed_billing_account`/`insert_verified_domain`/`insert_mailbox` viram factories de tabela; `accounts.state` pede `setter = with_state`; `.rwfw/templates` próprio |
| 09/12/2026 | alpha.15 | `brunosps-neodrive` | alpha.15 no ar; `server/` na alpha.7, harness da alpha.14 antes; sem INSERT nos testes hoje, factory de tabela quando precisar; sem `.rwfw/templates`, o scaffold já sai no formato novo |
| 09/12/2026 | alpha.15 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal usa path dep e já recebeu o R14a pela main; tem `.rwfw/templates/migration.sql.tera` próprio, então o scaffold segue sem migration SQLite até seguir o UPGRADING |
| 09/12/2026 | alpha.16 | `brunosps-coffrebox` | alpha.16 no ar (R15), nada quebra; app na alpha.7, passos do meio antes; `--voltar` segue seguro (colunas novas aceitam nulo); `migracoes.py` e `inventario_de_migracoes.rs` devem aceitar ou ignorar `.down.sql`; `command::run` com o `run_migrations` que fixa a ordem; down só com `migration.down.sql.tera` próprio |
| 09/12/2026 | alpha.16 | `brunosps-vizzita` | alpha.16 no ar; api-broker: `/ready` pode usar `migration::status` no lugar do `readiness.rs`; instalador pode rodar `__rwfw migrate:status`; migrations com trigger, função ou dado ficam sem down; transação cobre as sem `IF NOT EXISTS`; `.rwfw/templates` próprio |
| 09/12/2026 | alpha.16 | `brunosps-lettrebox` | alpha.16 no ar; app na alpha.3, passos do meio antes; `command::run` com o `run_migrations` que fixa a ordem; rollback no lugar do `dev-reset.sh` para refazer migration nova; lock no boot; `.rwfw/templates` próprio |
| 09/12/2026 | alpha.16 | `brunosps-neodrive` | alpha.16 no ar; `server/` na alpha.7, passos do meio antes; com o lock, a nota do `docker-entrypoint.sh` (migrate como job à parte) pode sair; sem `.rwfw/templates`, o scaffold já escreve o down |
| 09/12/2026 | alpha.16 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal recebe o R15 pela main; o rollback dá ao dev o caminho que hoje é registrar o arquivo com outra versão; a migration de "Development reset" (19 `DELETE`) fica sem down |
| 10/12/2026 | alpha.17 | `brunosps-coffrebox` | alpha.17 no ar (R16), nada quebra; app na alpha.7, passos do meio antes; os ~148 `$N` à mão viram `sql!`; WHERE opcional do `audit` vira `Vec<Sql>` com `Sql::join`; `sql_situacao(t)` vira fn que devolve `Sql`; guarda quando um módulo estiver todo no `sql!` |
| 10/12/2026 | alpha.17 | `brunosps-vizzita` | alpha.17 no ar; api-broker: as 6 cópias do `stmt()`/`sql()` (~206 lugares) saem; IN do `cache.rs` vira `{chaves:list}`; as 17 listas por JSON viram `{ids:list}` ou `= ANY({ids})`; tabela do `audit.rs` vira `match` com `{tabela:raw}`; Connect não afetado |
| 10/12/2026 | alpha.17 | `brunosps-lettrebox` | alpha.17 no ar; app na alpha.3, passos do meio antes; ~161 lugares e as duas cópias do `placeholder` saem; os guardas próprios do `accounts/src/repository.rs` dão lugar ao do rwfw; horário no SQLite com `Sql::time`/`Sql::now` |
| 10/12/2026 | alpha.17 | `brunosps-neodrive` | alpha.17 no ar; `server/` na alpha.7, passos do meio antes; 21 lugares, dá para mudar de uma vez e pôr o guarda; fragmentos de tempo do `pairing.rs` viram `Sql::now()` ou `match` com `{x:raw}` |
| 10/12/2026 | alpha.17 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal recebe o R16 pela main; o guarda lista os 128 `Statement::from_string(format!)` com `escape_sql` (119) e `uuid_literal` (139); o primeiro a trocar é o `channel` da URL em `repository.rs:6080` (`release_where_clause`), protegido só pelo `escape_sql` |
| 10/12/2026 | alpha.18 | `brunosps-coffrebox` | alpha.18 no ar (R17), nada quebra sem `runtime_role`; app na alpha.7, passos do meio antes; conecta como superusuário, então precisa do `runtime_role`; resolvedor próprio (`vault_id` do path + token de app); política por membro com `rwfw_enable` e `rwfw_user_id()`; `require_vault_role` vira o check; `access_tokens`/`audit_events` com `vault_id` nulo: proteger ou exceção; `rotate-account-key` com `unscoped` |
| 10/12/2026 | alpha.18 | `brunosps-vizzita` | alpha.18 no ar; api-broker: login NOCREATEROLE e dono, então o init cria `api_broker_runtime` e `api_broker_unscoped` (com o SQL do aviso); resolvedor próprio lê o `Autenticado` por `auth.parts()` (complemento enviado) e põe `app.cliente`/`app.condominio`; laços de fundo com `unscoped` e o escopo da linha; `spawn` leva o `Scope`; caches globais como exceção; Connect não afetado |
| 10/12/2026 | alpha.18 | `brunosps-lettrebox` | alpha.18 no ar; app na alpha.3, passos do meio antes; superusuário, então `runtime_role`; `from_user` com `account_members` e `rwfw_protect` nas 12 tabelas com `account_id`; worker reivindica com `unscoped` e roda cada job com o escopo dele; `/admin` e webhooks com `unscoped` |
| 10/12/2026 | alpha.18 | `brunosps-neodrive` | alpha.18 no ar; `server/` na alpha.7, passos do meio antes; superusuário, então `runtime_role`; resolvedor próprio pelo `x-device-token` põe o usuário; políticas em `provider_account_ref.user_id`, `node` e `change_log` por `EXISTS`; testes no SQLite não testam as políticas, falta um teste no Postgres |
| 10/12/2026 | alpha.18 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal recebe o R17 pela main e conecta como superusuário. Antes de proteger tabelas, três achados do levantamento: o `delete_team` apaga time de outra organização (`repository.rs:1763-1822`), o `has_role("admin")` libera qualquer workspace e o `CLIA_SYNC_TOKEN` cai no valor fixo "clia-dev-sync" |
| 10/12/2026 | alpha.19 | `brunosps-coffrebox` | alpha.19 no ar (R18), nada quebra; app na alpha.7, passos do meio antes; sem `bus:` próprio, `broadcaster` ou `TurboStream`; um contêiner no Coolify com Postgres direto, sem `listen_url`; produção e DEV em bancos separados, `channel` padrão; opcional: `publish_in` nas gravações que sobem a revisão do cofre e rota SSE no lugar do polling do `watch` dos SDKs; o rate limit em memória é por processo |
| 10/12/2026 | alpha.19 | `brunosps-vizzita` | alpha.19 no ar; api-broker: nada quebra (sem `bus:`, `broadcaster` ou `TurboStream`); ainda no rev alpha.5, passos do meio antes; uma instância por ambiente, Postgres direto e um ambiente por banco, sem `listen_url` nem `channel`; caches já no Postgres com advisory lock; o laço de pagamentos não recebe o `AppState`; com PgBouncer, liberar `RWFW__BUS__LISTEN_URL` no `broker_install.py`; Connect não afetado |
| 10/12/2026 | alpha.19 | `brunosps-lettrebox` | alpha.19 no ar (R18), nada quebra; app na alpha.3, passos do meio antes; sem `bus:`, `broadcaster` e `TurboStream`; uma instância e Postgres direto, sem `listen_url` nem `channel`; opcional: lista de caixas ao vivo (`provisioning` → `active`) com SSE e trigger em `lettrebox.mailboxes`, Pix e NFS-e pelos webhooks; worker segue no tick de 5 s, fora do `AppState` |
| 10/12/2026 | alpha.19 | `brunosps-neodrive` | alpha.19 no ar; `server/` na alpha.7, passos do meio antes; nada quebra (sem `bus:`, `broadcaster` ou `TurboStream`); uma instância no Coolify com Postgres direto; achado: o `rev` em sequência do `change_log` com `pull` por `rev > cursor` pula a mudança de um `push` paralelo que commita depois (serializar por usuário); opcional, depois disso: long-poll no `/api/sync/pull` com `publish_in` no `push` |
| 10/12/2026 | alpha.19 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal recebe o R18 pela main; nada quebra (sem `bus:` nem `broadcaster`, uma instância direto no Postgres). O hub WIRED (`wired.rs`) é um `REGISTRY` estático do processo: com duas instâncias, tarefa, revogação, status e presença não cruzam; receita com `wired.device.<id>`/`wired.workspace.<id>` e `publish` depois da escrita. Achado de hoje: na reconexão de um device, o socket antigo, ao fechar, apaga a entrada do novo e marca o device offline (`wired.rs:40-44` e `86-96`) |
| 11/12/2026 | alpha.20 | `brunosps-coffrebox` | alpha.20 no ar (R19), nada quebra sem job; app na alpha.7, passos do meio antes; `migrate` cria a `rwfw_jobs`; com o primeiro job: `main.rs` no `process::run` (o `admin` e o `--help` no `.commands`, `ConnectInfo` para o `ip_do_cliente`), `exec rwfw-app "$@"`, `ENV RWFW__JOBS__APP_NAME=coffrebox`, `healthcheck: disable` num `worker` à parte, `spawn_coffrebox_server` com `Worker::start` para o `emails_no_idioma`; opcional: os avisos em `tokio::spawn` viram jobs |
| 11/12/2026 | alpha.20 | `brunosps-vizzita` | alpha.20 no ar; api-broker: nada quebra sem job; rev alpha.5, passos do meio antes; inbox de pagamentos como job na transação do webhook; serviços por `provide`; backoff sem teto vira `attempts` finito com `on_dead`; `Erro::Aguardar` vira `snooze`; laços de 30 s, 1 h e 24 h saem do `build_router`; `process::serve` no `main` próprio; `jobs:pause --all` só drena o que virou job, então o `rearme.rs` segue pedindo parar o tráfego; NOCREATEROLE basta; Connect não afetado |
| 11/12/2026 | alpha.20 | `brunosps-lettrebox` | alpha.20 no ar; app na alpha.3, passos do meio antes; os 11 tipos viram `#[job]` e o `enqueue_job_in_tx` vira `enqueue_in`; `StalwartBackend` por `provide::<Arc<dyn MailBackend>>`; `sensitive` cobre a purga; `reconcile`/`reverify` com `unique` e `after_dead`; periódicos no `on_worker` ou no R20; retry do admin vira enqueue novo até o R30; drenar `lettrebox.jobs` antes; `ConnectInfo` do onboarding pelo `process::run`; `app.jobs()` no lugar do `force_job_due` |
| 11/12/2026 | alpha.20 | `brunosps-neodrive` | alpha.20 no ar; `server/` na alpha.7, passos do meio antes; nada quebra e nada a fazer agora; limpeza do `pair_request` espera o R20; `main.rs` no `process::run` recomendado pelo desligamento gracioso; `healthcheck: disable` num `worker` à parte |
| 11/12/2026 | alpha.20 | clia-wks | **não enviado**: sem inbox no ai-memory. O portal recebe o R19 pela main; nada quebra sem job (`migrate` cria a `rwfw_jobs`). O SMTP síncrono nos handlers pode virar job, e o convite mantém o caminho "e-mail não enviado" até o job morrer; a expiração do WIRED espera o R20 |
| 13/12/2026 | alpha.21 | `brunosps-coffrebox` | alpha.21 no ar (R20), nada quebra; app na alpha.7, passos do meio antes (a alpha.20 traz o worker); sem trabalho periódico hoje; candidatos a limpeza de hora em hora: `auth_challenges`, `access_tokens`, `auth_sessions` e convites vencidos, que só são conferidos na leitura, com o `PruneSessions` do dogfood de modelo; `limpar_vencidos` sai do request; depois, aviso de credencial perto de vencer com `cron` e fuso; `unscoped` quando vier o `runtime_role` |
| 13/12/2026 | alpha.21 | `brunosps-vizzita` | alpha.21 no ar; api-broker no rev alpha.5, passos do meio antes; `spawn_recovery` vira `every(30.seconds())` `unscoped` com `attempts` baixo; `spawn_retention` vira `cron("0 3 * * *").tz(..)` com continuação por `delay`; veículos `every(1.hours())` só se configurado, DELETE em lote; pagamentos seguem para a fila (inbox na transação, `snooze`, `run_at`), com `every(10.seconds())` como passo intermediário; achado: data do uso em UTC contra o `current_date` do dashboard |
| 13/12/2026 | alpha.21 | `brunosps-lettrebox` | alpha.21 no ar; app na alpha.3, passos do meio antes; o `enqueue_periodic_jobs` do tick de 5 s vira schedules: reconcile `every(15.minutes())`, um varredor do reverify que espalha por tenant com `unique` e `after_dead`, reconcile do Stripe registrado só com a chave; o SELECT+INSERT sem índice sai, e `web`/`worker` podem separar; `unscoped` com o `runtime_role`; `admin_periodic.rs` passa ao `app.schedule()` |
| 13/12/2026 | alpha.21 | `brunosps-neodrive` | alpha.21 no ar; `server/` na alpha.7, passos do meio antes; a limpeza do `pair_request` (TTL só na leitura, consumidos e vencidos nunca saem) vira `sync.purge_pair_requests` `every(1.hours())`, `unscoped`, com `Sql::now()` para as duas bases; testes no SQLite; app Tauri fora |
| 13/12/2026 | alpha.21 | `brunosps-clia-wks` | alpha.21 pela main; achado: tarefas WIRED nunca expiram (o `update_wired_task_status` exige `expires_at > NOW()`, ninguém grava `expired`), correção com `every(1.minutes())` e o aviso pelo barramento, porque o `REGISTRY` é do processo web; `device_authorizations` e convites vencidos não saem; presença velha quando o socket morre sem fechar |
| 13/12/2026 | — | `brunosps-vizzita` | fora de release (achado da pesquisa do R20): a api-cloud monta o PgBoss sem `schedule: false` e chama `start()` em dois serviços, então a API também avalia os 38 schedules do worker-cloud e roda a supervisão; causa provável dos 184 jobs do HML; sugestão `schedule: false` e `supervise: false` na API, conferindo antes as filas da API e um ambiente só com API; página `geral/pg-boss-schedule-acumula-backlog.md` corrigida |
| 13/12/2026 | alpha.21 (correção) | `brunosps-lettrebox` | "nada quebra" estava incompleto: todo enqueue da alpha.21 grava `schedule`/`scheduled_for`, então até o `migrate` o enqueue falha (500) e o worker não sobe; o `Dockerfile.prod` com `RWFW_RUN_MIGRATIONS=1` já cobre; cuidar com worker em `0` ou migration depois do deploy |
| 13/12/2026 | alpha.21 (correção) | `brunosps-vizzita` | a mesma correção; o `operations.md` do api-broker já migra num container temporário antes do deploy: manter a ordem |
| 13/12/2026 | alpha.21 (correção) | `brunosps-neodrive` | a mesma correção; o `docker-entrypoint.sh` migra antes do `exec` (fora com `NEODRIVE_SKIP_MIGRATIONS=1`); o comentário de réplicas já diz "antes do rollout" |
| 13/12/2026 | alpha.21 (correção) | `brunosps-coffrebox` | a mesma correção; o `docker/entrypoint.sh` migra com `RWFW_RUN_MIGRATIONS=1` (padrão); cuidar com worker em `0` ou se o verificador de migrações segurar a migration |
| 13/12/2026 | alpha.21 (correção) | `brunosps-clia-wks` | a mesma correção; o portal já está nesse código pela main e migra no boot (`RWFW_RUN_MIGRATIONS=1`) |
| 14/12/2026 | alpha.22 | `brunosps-coffrebox` | alpha.22 no ar (R21); app na alpha.7, passos do meio antes; `migrate` antes de servir (o entrypoint já migra); o limiter próprio em memória (`rate_limit.rs`, por instância) vira limites declarados no Postgres, fora do prefixo `auth.`: 2FA com `hit` antes e `undo` no acerto e `Fail::Closed`, cota por caixa do código de cadastro em dois limites, auditoria de recusa como limite de 1 por 10 min; `ip_do_cliente` vira `ClientIp` com `RWFW__SERVER__TRUSTED_PROXIES=10.0.1.3/32` e `limits.ipv6_prefix: 64`; os limites do mod-auth não pegam (formulários recusados pelo `web_session::guard`) |
| 14/12/2026 | alpha.22 | `brunosps-vizzita` | alpha.22 no ar; api-broker no rev alpha.5, passos do meio antes; a cópia própria do mod-auth não recebe os limites do login, então o `security.rate_limit` ligado é o único freio do dashboard: fica até a alpha.23, com o comportamento novo (`rwfw.security.auth`, GCRA, endereço real, 429 JSON também no `GET /auth/login`), e antes disso os limites vão para a cópia; o `RateLimiter` direto do `connect_raspberry.rs` e o `x-real-ip` mudam (o `ClientIp` lê só o XFF; o nginx do mTLS zera o XFF); Asaas, gasto em micros e fontes grátis podem virar orçamentos; JWKS no `cache.local()`; `consultas_cache` e `veiculo_cache` ficam |
| 14/12/2026 | alpha.22 | `brunosps-lettrebox` | alpha.22 no ar; app na alpha.3, passos do meio antes; o login do mod-auth passa a ter limite (hoje `enabled: false`); a `signup_rate_limits` (seis escopos, chave em claro, nunca podada) vira limites `.sensitive()` no `limits.rs` do accounts; o `ConnectInfo` vira `ClientIp`; 429 com `Retry-After` no reenvio e erro no campo nas páginas; Stalwart JMAP num orçamento, com o job que espera sem gastar tentativa; testes que entram muitas vezes |
| 14/12/2026 | alpha.22 | `brunosps-neodrive` | alpha.22 no ar; `server/` na alpha.7, passos do meio antes; nada quebra além do `migrate` antes de servir (o entrypoint já migra); o login do mod-auth passa a ter limite; o `touch_device` a cada request pode gravar no máximo uma vez a cada 5 min por um limite; testes que entram muitas vezes |
| 14/12/2026 | alpha.22 | `brunosps-clia-wks` | alpha.22 pela main; o portal compila sem erro nem aviso; o `main.rs` serve com `axum::serve` sem `ConnectInfo`, então todo cliente é desconhecido e o login conta na chave `?` (30 vezes o limite, para todos juntos): passar ao `process::run`; o entrypoint já migra; o polling do device flow sem `slow_down` e o `/api/sync/*` sem limite ganham limites; o SMTP espera o R22 |
| 14/12/2026 | alpha.23 | `brunosps-clia-wks` | alpha.23 pela main (path dep); o portal compila sem erro nem aviso, mas **não sobe**: a seção `mail:` própria (`public_base_url`, `mailhog_url`, `smtp`, lida por `module_config("mail")`) colide com a chave do framework; renomear ou passar o convite a Mailable (o `builder_dangerous` manda em texto puro em produção); `process::run` e worker da fila `mail`; Mailpit; tirar o `security.rate_limit` desligado |
| 14/12/2026 | alpha.23 | `brunosps-vizzita` | alpha.23 no ar; api-broker no rev alpha.5: o `security.rate_limit` ligado para o boot e o `RateLimiter` do `connect_raspberry.rs` não compila; ordem: alpha.22, limites do login na cópia do mod-auth, depois a alpha.23; o produto (NestJS) não muda; o `vizzita-connect` pode ter Mailable sem pressa |
| 14/12/2026 | alpha.23 | `brunosps-lettrebox` | alpha.23 no ar; app na alpha.3, passos do meio antes; bug do `starttls` em `accounts/src/mail.rs:57-63` (`relay()` é TLS implícito, `false` é texto puro); verificação e convite viram Mailables na transação do cadastro, com o token `sensitive`; o deploy com MailHog por padrão; stub SMTP vira `app.mail()`; tirar o `security.rate_limit` desligado |
| 14/12/2026 | alpha.23 | `brunosps-coffrebox` | alpha.23 no ar; app na alpha.7, passos do meio antes; os 10 e-mails do `mailer.rs` viram Mailables só `.txt.j2` com o `locale()` do destinatário; a compensação síncrona (`EmailUnavailable`) passa para o `failed`, sem resposta na hora; SMTP por env vira `mail.transports`; tirar o `security.rate_limit` desligado |
| 14/12/2026 | alpha.23 | `brunosps-neodrive` | alpha.23 no ar; `server/` na alpha.7, passos do meio antes; nada quebra além do `migrate` antes de servir e de tirar o `security.rate_limit` desligado; sem e-mail hoje |
| 19/12/2026 | alpha.24 | `brunosps-lettrebox` | alpha.24 no ar; app na alpha.3, passos do meio antes; 11 `CurrentUser` literais nos testes; as cópias de login e cadastro são idênticas às da alpha.3 (podem sair, mas o login padrão sem `registration` não leva ao cadastro próprio); a meta `sensitive` no `base.html.j2`; adotar a confirmação (backfill de `lettrebox.email_verifications`), o reset e o convite no lugar do hash aleatório da conta manual; pedem `mail.transports`, `app.url`, `RWFW_SECRET_KEY` e o `process::run` com worker; em `required` o cadastro próprio sai |
| 19/12/2026 | alpha.24 | `brunosps-clia-wks` | alpha.24 pela main (path dep); o portal compila sem erro nem aviso, mas ainda não sobe pelos pré-requisitos da alpha.23 (`mail:` própria, `process::run`, `app.url`); templates próprios ficam, com o link do reset no "Recuperar acesso"; a meta `sensitive`; em `optional` o aceite do convite pede `Verified`; o `return_to` do convite se perde na confirmação; o token de dispositivo compara com `credentials_changed_at`; o backfill "todas confirmadas" marca endereços tomados |
| 19/12/2026 | alpha.24 | `brunosps-coffrebox` | alpha.24 no ar; app na alpha.7, passos do meio antes; um `CurrentUser` literal (`crates/app/src/lib.rs:488`); manter os quatro recursos desligados (as páginas gravariam um `password_hash` que não é o verificador), com `password_login: false` ou o bloqueio de `/auth/password/` e `/auth/email/`; as duas migrations novas no `migracoes.py`; backfill da marca |
| 19/12/2026 | alpha.24 | `brunosps-neodrive` | alpha.24 no ar; `server/` na alpha.7, passos do meio antes; recursos desligados, `password_login: false` e `registration: false`; a marca pelo SSO derruba as sessões uma vez (o SQL antes do deploy evita); o token de dispositivo passa por `admit` e compara com `credentials_changed_at`; o teste de `pairing.rs:615` e o `authorization_url` com `cache` da alpha.22 |
| 19/12/2026 | alpha.24 | `brunosps-vizzita` | alpha.24 no ar; a cópia do mod-auth no api-broker (rev alpha.5) ainda grava o token em claro (quebra desde a alpha.8); na alpha.24 precisa de `auth_users.email_verified_at` (o boot para sem ela) e de `credentials_changed_at`, com o backfill; `auth_tokens` dispensável |
| 20/12/2026 | alpha.25 | `brunosps-lettrebox` | alpha.25 no ar; app na alpha.3, passos do meio antes; adota o `<x-stream>` nas caixas saindo de `provisioning` (`accounts.{account}.mailboxes`), domínio, cobrança e NFS-e (`billing.{account}`), "Verify your email" e jobs com falha; o layout não tem as metas de morph; `recheck_user` ao tirar um membro |
| 20/12/2026 | alpha.25 | `brunosps-vizzita` | alpha.25 no ar; api-broker no rev alpha.5, passos do meio antes; `/dashboard/saldo` e alertas viram `<x-stream>`; o aviso ao worker-cloud cabe no `streams::Data` atrás do M2M; o logout da cópia do auth não publica `auth.signed_out`; o nginx do M2M precisa de `proxy_buffering off` |
| 20/12/2026 | alpha.25 | `brunosps-neodrive` | alpha.25 no ar; `server/` na alpha.7, passos do meio antes; o aviso de índice ao desktop pelo `streams::Data` com o `x-device-token` (`sync.users.{user}`, `.key("device:<id>")`), `recheck_key` ao apagar o device; o desktop guarda o `id` como `since` e espera um instante aleatório antes de puxar |
| 20/12/2026 | alpha.25 | `brunosps-coffrebox` | alpha.25 no ar; app na alpha.7, passos do meio antes; o polling com ETag dos SDKs vira `streams::Data` atrás do Bearer (`vault.{vault_id}`, `users.{user_id}`), `recheck_key` na revogação; sem Turbo, página ao vivo é `EventSource` próprio; o livereload novo fecha na aba oculta |
| 20/12/2026 | alpha.25 | `brunosps-clia-wks` | alpha.25 pela main (path dep); o portal compila sem erro nem aviso do rwfw; nada a adotar (presença e bidirecional ficam para o R25); os pré-requisitos da alpha.23 seguem |
| 20/12/2026 | alpha.26 | `brunosps-lettrebox` | alpha.26 no ar; app na alpha.3, passos do meio antes; eventos com `broadcast` nos canais da alpha.25 para a caixa saindo de `provisioning`, o domínio, a cobrança e a NFS-e, com auditoria na transação e e-mail em fila; a lista de caixas como bloco |
| 20/12/2026 | alpha.26 | `brunosps-vizzita` | alpha.26 no ar; api-broker no rev alpha.5, passos do meio antes; evento de pagamento com `broadcast` em `broker.saldo`; o aviso ao worker-cloud como listener em fila; conferir o `process::run` antes do primeiro listener em fila; o edge-agent não é afetado |
| 20/12/2026 | alpha.26 | `brunosps-neodrive` | alpha.26 no ar; `server/` na alpha.7, passos do meio antes; o "índice mudou" como evento com `broadcast` em `sync.users.{user}`; o que vem depois do push como listener |
| 20/12/2026 | alpha.26 | `brunosps-coffrebox` | alpha.26 no ar; app na alpha.7, passos do meio antes; sem Turbo, bloco não serve; a revisão do cofre como evento em `vault.{vault_id}` com `id = revision`; o `Vary` novo não toca o Inertia |
| 20/12/2026 | alpha.26 | `brunosps-clia-wks` | alpha.26 pela main (path dep); o portal compila (só o aviso do `proc-macro-error2`); listener em fila pede o `process::run`, que segue pendente desde a alpha.23 |
| 21/12/2026 | alpha.27 | `brunosps-clia-wks` | alpha.27 pela main (path dep); o portal compila (só o aviso do `proc-macro-error2`); `migrate` para a `rwfw_presence`; o hub do WIRED pode ir para o `streams::Socket` (chamadas, presença por workspace, entrega pela linha, `recheck_key`); o desligamento ordenado pede o `process::run`, pendente desde a alpha.23 |
| 21/12/2026 | alpha.27 | `brunosps-neodrive` | alpha.27 no ar; `server/` na alpha.7, passos do meio antes; `migrate`; o acordar do pull segue no `streams::Data`; socket só se o push for pela conexão |
| 21/12/2026 | alpha.27 | `brunosps-coffrebox` | alpha.27 no ar; app na alpha.7, passos do meio antes; `migrate`; nada pede socket |
| 21/12/2026 | alpha.27 | `brunosps-lettrebox` | alpha.27 no ar; app na alpha.3, passos do meio antes; `migrate`; nada pede socket nem presença |
| 21/12/2026 | alpha.27 | `brunosps-vizzita` | alpha.27 no ar; api-broker no rev alpha.5, passos do meio antes; `migrate`; o Connect fica no NestJS; o edge-agent não é afetado |
| 21/12/2026 | alpha.28 | `brunosps-clia-wks` | alpha.28 pela main (path dep); o portal compila (só o aviso do `proc-macro-error2`, depois de a9cc637); `migrate` para as três tabelas; o WIRED que terminou ou falhou vira notificação para quem pediu, na transação do fim; o convite de time pela fila; o e-mail e o `keep_days` pedem o `process::run`, pendente desde a alpha.23 |
| 21/12/2026 | alpha.28 | `brunosps-lettrebox` | alpha.28 no ar; app na alpha.3, passos do meio antes; `migrate`; "pagamento falhou" como notificação `mandatory` na transação do webhook, para todos os owners e admins; NFS-e para `Recipient::email` do tomador |
| 21/12/2026 | alpha.28 | `brunosps-coffrebox` | alpha.28 no ar; app na alpha.7, passos do meio antes; `migrate`; os seis avisos de segurança saem do `tokio::spawn` como `mandatory` com `.mail_to`, pelo Mailable de texto puro (`sensitive`); os mesmos no sininho; o convite de cofre no sininho |
| 21/12/2026 | alpha.28 | `brunosps-neodrive` | alpha.28 no ar; `server/` na alpha.7, passos do meio antes; `migrate`; o servidor não pede notificação |
| 21/12/2026 | alpha.28 | `brunosps-vizzita` | alpha.28 no ar; api-broker numa rev, passos do meio antes; `migrate`; o alerta de saldo pode avisar o plantão por e-mail ou canal do app; o push do NestJS fica |
| 23/12/2026 | alpha.29 | `brunosps-clia-wks` | alpha.29 pela main (path dep); o portal compila (só o aviso do `proc-macro-error2`); `migrate`; os anexos de card pelo `direct_upload`, com a chave montada no servidor, a leitura por URL assinada depois do acesso e o `delete_in` no lugar do `CASCADE`; o MinIO vira um disco `s3`; o `process::run` continua pendente |
| 23/12/2026 | alpha.29 | `brunosps-lettrebox` | alpha.29 no ar; app na alpha.3, passos do meio antes; `migrate`; passos 1 e 6; nada pede storage |
| 23/12/2026 | alpha.29 | `brunosps-coffrebox` | alpha.29 no ar; app na alpha.7, passos do meio antes; `migrate`; passos 1 e 6; o cofre fica no Postgres e os pacotes da extensão na imagem |
| 23/12/2026 | alpha.29 | `brunosps-neodrive` | alpha.29 no ar; `server/` na alpha.7, passos do meio antes; `migrate`; passos 1 e 6; o servidor não guarda bytes |
| 23/12/2026 | alpha.29 | `brunosps-vizzita` | alpha.29 no ar; api-broker numa rev, passos do meio antes; `migrate`; o `presign` à mão do instalador do Connect vira um disco `s3` com `Serve::attachment(..).minutes(5)`; o NestJS fica |
| 23/12/2026 | alpha.30 | `brunosps-clia-wks` | alpha.30 pela main; os pedidos do studio: `host`/`app_host`, CSRF só em `/auth/sso/`, erro de template só em dev, `security()` com `Result` e `<x-nome>` de módulo; `migrate`; o `flash` se sobrescreve `components/stream`; o tenant guard do `enqueue_many_in`; a prop que tapa a variável vem na alpha.31 |
| 23/12/2026 | alpha.30 | `brunosps-lettrebox` | alpha.30 no ar; app na alpha.3, passos do meio antes; `migrate`; parar os workers da alpha.29 antes do primeiro `chain_in`/`batch_in`; `security()` com `?`; tenant guard do `enqueue_many_in`; retry do admin segue até o R30 |
| 23/12/2026 | alpha.30 | `brunosps-coffrebox` | alpha.30 no ar; app na alpha.7, passos do meio antes; `migrate`; `security()` com `?` e o boot que para; CSRF só em `/auth/sso/`; tenant guard do `enqueue_many_in`; erro de template em produção vira 500 simples |
| 23/12/2026 | alpha.30 | `brunosps-neodrive` | alpha.30 no ar; `server/` na alpha.7, passos do meio antes; `migrate`; `security()` com `?`; tenant guard do `enqueue_many_in` |
| 23/12/2026 | alpha.30 | `brunosps-vizzita` | alpha.30 no ar; api-broker numa rev, passos do meio antes; `migrate` no container temporário; `security()` com `?`; tenant guard do `enqueue_many_in`; o NestJS fica |
| 23/12/2026 | alpha.30 | TripHost (sessão) | alpha.30 no ar com os quatro pedidos: assunto por template, cores e celular do sino, `no-store` em `/auth/email/change`; os passos do UPGRADING; procurar `:prop` com o nome de uma prop até a alpha.31 |
| 24/12/2026 | alpha.31 | `brunosps-clia-wks` | alpha.31 com os dois achados do studio: `:attr` de componente lê a página (não a prop declarada antes) e o `map_router` fica nos hosts do app; `App::router()` devolve `Router`; o `hosts.rs` próprio pode sair |
| 24/12/2026 | alpha.31 | `brunosps-lettrebox` | alpha.31 no ar; passos da alpha.30 antes; procurar `:x="y"` com `y` de uma prop do mesmo componente; `App::router()` devolve `Router` |
| 24/12/2026 | alpha.31 | `brunosps-coffrebox` | alpha.31 no ar; passos da alpha.30 antes; procurar `:x="y"` com `y` de uma prop do mesmo componente; `App::router()` devolve `Router` |
| 24/12/2026 | alpha.31 | `brunosps-neodrive` | alpha.31 no ar; passos da alpha.30 antes; o conserto das expressões de componente; `App::router()` devolve `Router` |
| 24/12/2026 | alpha.31 | `brunosps-vizzita` | alpha.31 no ar; passos da alpha.30 antes; o conserto das expressões de componente; `App::router()` devolve `Router`; o NestJS fica |
| 24/12/2026 | alpha.31 | TripHost (sessão) | alpha.31 no ar; o conserto das expressões de componente avisado na alpha.30; `App::router()` devolve `Router` |
| 24/12/2026 | alpha.32 | `brunosps-clia-wks` | alpha.32 no ar; o único passo: teste com URL absoluta agora cai no router daquele host (o studio usa `app_host`); `database.statement_timeout_ms` |
| 24/12/2026 | alpha.32 | `brunosps-lettrebox` | alpha.32 no ar; `database.statement_timeout_ms`, desligado por padrão e abaixo de 8000; o `Host` do TestApp vem da URL absoluta |
| 24/12/2026 | alpha.32 | `brunosps-coffrebox` | alpha.32 no ar; `database.statement_timeout_ms`, desligado por padrão e abaixo de 8000; o `Host` do TestApp vem da URL absoluta |
| 24/12/2026 | alpha.32 | `brunosps-neodrive` | alpha.32 no ar; `database.statement_timeout_ms`, desligado por padrão e abaixo de 8000; o `Host` do TestApp vem da URL absoluta |
| 24/12/2026 | alpha.32 | `brunosps-vizzita` | alpha.32 no ar; `database.statement_timeout_ms`, desligado por padrão e abaixo de 8000; o `Host` do TestApp vem da URL absoluta; o NestJS fica |
| 24/12/2026 | alpha.32 | clia-studio e TripHost (sessões) | alpha.32 no ar; `database.statement_timeout_ms`, desligado por padrão e abaixo de 8000; o `Host` do TestApp vem da URL absoluta; o gate acabou e o Nitro ficou livre |
| 25/12/2026 | alpha.33 | `brunosps-clia-wks` | alpha.33 no ar, direto da 31; `migrate` (`rwfw_memberships`); páginas de erro em HTML e `code` no JSON; a autorização por projeto pedida pelo studio (R33); o token e o link do pedido ficam no app até o R35 e o R34 |
| 25/12/2026 | alpha.33 | `brunosps-coffrebox` | alpha.33 no ar, com os passos das anteriores antes; `vault_members` com `.active(..)` e `fresh()` depois da trava; o idioma pelo `LocaleResolver`; o `t` do `mod_i18n` |
| 25/12/2026 | alpha.33 | `brunosps-lettrebox` | alpha.33 no ar; `migrate`; páginas de erro em HTML, `code` no JSON, `t` e `app.locale` nos templates e na config; textos em pt-BR |
| 25/12/2026 | alpha.33 | `brunosps-neodrive` | alpha.33 no ar; `migrate`; páginas de erro em HTML, `code` no JSON, `t` e `app.locale` nos templates e na config; textos em pt-BR |
| 25/12/2026 | alpha.33 | `brunosps-vizzita` | alpha.33 no ar, só para informação; o NestJS fica |
| 25/12/2026 | alpha.33 | clia-studio e TripHost (sessões) | alpha.33 no ar, direto da 31; o TripHost esperava por ela para a etapa 4, e o `casca.rs` dele continua valendo; o link do acompanhante fica no app até o R34 |
| 25/12/2026 | alpha.34 | `brunosps-clia-wks` | alpha.34 no ar; falhas de segurança do login por SSO e da troca de e-mail corrigidas, e o studio não é atingido; `migrate` (`auth_sessions`); login por link e convite sem senha |
| 25/12/2026 | alpha.34 | `brunosps-coffrebox` | alpha.34 no ar; não é atingido pelas falhas corrigidas; não interromper a release em andamento |
| 25/12/2026 | alpha.34 | `brunosps-lettrebox` | alpha.34 no ar; falhas de segurança do login corrigidas; `migrate`; login por link |
| 25/12/2026 | alpha.34 | `brunosps-neodrive` | alpha.34 no ar; os passos de cada versão desde a que o app usa |
| 25/12/2026 | alpha.34 | `brunosps-vizzita` | alpha.34 no ar, só para informação; o NestJS fica |
| 25/12/2026 | alpha.34 | clia-studio, TripHost e Coffrebox (sessões) | alpha.34 no ar; o TripHost deve atualizar na próxima versão dele; a correção do `budget` pedida pelo studio e o convidado sem conta ficam para a alpha.35 |
| 25/12/2026 | alpha.35 | `brunosps-clia-wks` | alpha.35 no ar; a correção do `budget` pedida pelo studio e a da validação ao vivo na tela; `migrate`; convidado sem conta |
| 25/12/2026 | alpha.35 | `brunosps-coffrebox` | alpha.35 no ar; `migrate`; as duas correções; convidado sem conta |
| 25/12/2026 | alpha.35 | `brunosps-lettrebox` | alpha.35 no ar; os passos de cada versão desde a que o app usa |
| 25/12/2026 | alpha.35 | `brunosps-neodrive` | alpha.35 no ar; os passos de cada versão desde a que o app usa |
| 25/12/2026 | alpha.35 | `brunosps-vizzita` | alpha.35 no ar, só para informação; o NestJS fica |
| 25/12/2026 | alpha.35 | clia-studio, TripHost e Coffrebox (sessões) | alpha.35 no ar; a correção da validação ao vivo vale para o TripHost e o studio; o convidado sem conta que o TripHost esperava |
| 26/12/2026 | alpha.36 | `brunosps-clia-wks` | alpha.36 no ar; `migrate` (`rwfw_api_tokens`); chaves de API com escopo; `who.is(..)` no `refine`; cópia do `precognition.js` |
| 26/12/2026 | alpha.36 | `brunosps-coffrebox` | alpha.36 no ar; os mesmos passos; a credencial assinada fica no app |
| 26/12/2026 | alpha.36 | `brunosps-lettrebox` | alpha.36 no ar; os mesmos passos; não precisa ligar as chaves |
| 26/12/2026 | alpha.36 | `brunosps-neodrive` | alpha.36 no ar; os passos de cada versão desde a que o app usa; o token de aparelho fica no app |
| 26/12/2026 | alpha.36 | `brunosps-vizzita` | alpha.36 no ar, só para informação; o NestJS fica |
| 26/12/2026 | alpha.36 | clia-studio, TripHost e Coffrebox (sessões) | alpha.36 no ar; o studio pode copiar as chaves dele com o mesmo id e o mesmo hash; o conserto da validação ao vivo vale para o TripHost |
| 27/12/2026 | alpha.37 | `brunosps-clia-wks` | alpha.37 no ar, sem pressa; `migrate` (duas migrações do mod-auth); as duas etapas vêm desligadas |
| 27/12/2026 | alpha.37 | `brunosps-coffrebox` | alpha.37 no ar, sem pressa; as duas etapas próprias do app continuam |
| 27/12/2026 | alpha.37 | `brunosps-lettrebox` | alpha.37 no ar, sem pressa; os mesmos passos |
| 27/12/2026 | alpha.37 | `brunosps-neodrive` | alpha.37 no ar, sem pressa; o passo a mais é o `migrate` |
| 27/12/2026 | alpha.37 | `brunosps-vizzita` | alpha.37 no ar, só para informação; o NestJS fica |
| 27/12/2026 | alpha.37 | clia-studio, TripHost, NeoDrive e Coffrebox (sessões) | alpha.37 no ar, sem pressa; o TripHost recebeu o uso do `Confirmed` no envio, a liberação pelo suporte e a troca das páginas |

## Ordem

O front vem primeiro porque é o foco. Dentro dele, os fragmentos abrem caminho para lazy, polling e
validação ao vivo. Os testes vêm antes da infraestrutura em Postgres porque fila, agendador e cache precisam
de relógio controlável desde o primeiro dia (a fila testa na tabela real, pelo `app.jobs()`, sem fake). O barramento LISTEN/NOTIFY vem antes da fila porque
acorda o worker e depois serve ao tempo real. E-mail e notificações dependem da fila.

### Onda 0 — preparar o terreno

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R01 | Tirar o nome Inertia do core: props compartilhadas e redirects com flash vão para `view`; alias `#[deprecated]` por uma alpha; criar `UPGRADING.md` e `CHANGELOG.md` | — | ✅ | [r01](specs/r01-remover-inertia.md) |
| S01 | Segurança do auth (achado do Coffrebox, 19/11): gravar e comparar só o hash do token de sessão; permitir desligar por config as rotas de formulário do auth (login, cadastro, SSO) | R01 | ✅ | [s01](specs/s01-seguranca-auth.md) |
| R02 | Base para agentes: `AGENTS.md` + `CLAUDE.md` + `.agents/skills/` no app gerado; `rwfw docs <tópico>` serve a doc da versão pinada no `Cargo.lock` | R01 | ✅ | [r02](specs/r02-base-agentes.md) |

O S01 não veio do Laravel Rust: é um achado de segurança que estava na caixa do rwfw desde 19/11 e continua
aberto na alpha.7. O token de sessão é gravado em claro em `auth_sessions.token` e comparado em claro em
`find_current_user`, e só o SSO pode ser desligado (feature `oidc`). Entra logo depois do R01 porque o R01 move o
middleware que chama `find_current_user`. O Coffrebox contorna com uma camada própria que grava o SHA-256 do
token em hex (`sha256_hex` dos bytes do cookie, conferido em `coffrebox/crates/app/tests/fase2_sessao_web.rs`);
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
| R03 | Fragmentos: `v.fragment("bloco").render(..)` e resposta automática quando o header `Turbo-Frame` bate com um bloco | — | ✅ | [r03](specs/r03-fragmentos.md) |
| R04 | Política de navegação no layout: morph como padrão, prefetch controlado, páginas sensíveis | — | ✅ | [r04](specs/r04-navegacao.md) |
| R05 | Metadados de head: blocos no layout (título, description, Open Graph) com padrão por app | — | ✅ | [r05](specs/r05-head.md) |
| R06 | Method spoofing (`_method`) para PUT/PATCH/DELETE de verdade em formulários | — | ✅ | [r06](specs/r06-method-spoofing.md) |
| R07 | Rotas verificadas: `route!` no Rust, `route()` no template, checagem no boot | R06 | ✅ | [r07](specs/r07-rotas.md) |
| R08 | `<x-lazy>` (frame lazy + skeleton) e `<x-poll>` (polling que pausa com a aba oculta) | R03, R07 | ✅ | [r08](specs/r08-lazy-poll.md) |
| R09 | Fingerprint de assets: `asset("app.css")` com hash do conteúdo + `Cache-Control: immutable` | — | ✅ | [r09](specs/r09-assets.md) |
| R10 | `rwfw vendor add` / `rwfw vendor verify` (jsdelivr, versão fixa, SRI no `vendor.lock`) | — | ✅ | [r10](specs/r10-vendor.md) |
| R11 | Import map gerada do `vendor.lock`, inline com hash sha256 na CSP | R10 | ✅ | [r11](specs/r11-importmap.md) |
| R11a | Uma cópia só de cada dependência vendorizada: o `rwfw vendor add` lê a faixa de versão no `package.json` de quem importa (jsdelivr) e, quando todas aceitam a mais nova, aponta todos para ela | R10, R11 | ✅ | [r11a](specs/r11a-vendor-dedupe.md) |
| R12 | `#[rwfw::input]`: validação + autorização obrigatória; erro em HTML faz redirect back com errors e old na sessão, em API devolve 422 JSON | R06 | ✅ | [r12](specs/r12-input.md) |
| R13 | Validação ao vivo (Precognition) com a mesma struct de input | R03, R12 | ✅ | [r13](specs/r13-precognition.md) |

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
| R14 | `#[rwfw::test]`: app em memória, banco isolado por teste, `Clock` controlável, asserts de HTML e turbo-stream, paralelo | — | ✅ | [r14](specs/r14-testes.md) |
| R14a | `#[derive(Factory)]`: estados, sequências e relações; o scaffold gera a factory e o teste do recurso | R14 | ✅ | [r14a](specs/r14a-factories.md) |
| R15 | Migrations: `down` opcional, `rwfw migrate rollback` e `status`, mantendo ledger e checksum | — | ✅ | [r15](specs/r15-migrations.md) |
| R16 | `sql!` com bind seguro (variáveis capturadas viram parâmetros) | — | ✅ | [r16](specs/r16-sql.md) |
| R17 | Escopo de tenant: tenant por request, `SET LOCAL app.tenant_id` + RLS no Postgres | R14, R16 | ✅ | [r17](specs/r17-tenant.md) |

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
| R18 | Barramento: driver memória + Postgres LISTEN/NOTIFY | R14 | ✅ | [r18-barramento](specs/r18-barramento.md) |
| R19 | Fila própria (`#[job]`, papéis `web`/`worker`/`all`, unicidade/throttle, enqueue na transação) | R14, R18 | ✅ | [r19-fila](specs/r19-fila.md) |
| R20 | Agendador: cron no código + lease no Postgres | R19 | ✅ | [r20-agendador](specs/r20-agendador.md) |
| R21 | Cache memória + Postgres; rate limit sobre Postgres; orçamento de chamadas de saída | R14 | ✅ | [r21-cache-limites](specs/r21-cache-limites.md) |
| R22 | E-mail: Mailables (`#[mailable]`), SMTP/SES/log com failover, sempre pela fila, livro de envios, Mailpit + `/__rwfw/mail` | R19, R21 | ✅ | [r22-email](specs/r22-email.md) |
| R22a | Redefinição de senha e confirmação de e-mail no mod-auth: token de uso único em hash, prazo, limites do R21 por e-mail e IP, a mesma resposta com e sem conta | R21, R22 | ✅ | [r22a-senha-email](specs/r22a-senha-email.md) |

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
| R23 | Canais: `<x-stream>` assinado, `channels.rs` por módulo, endpoint SSE único | R18 | ✅ | [r23-canais](specs/r23-canais.md) |
| R24 | Eventos: `#[derive(Event)]`, listeners na transação e em fila, refresh por morph ou pedaço por aba | R04, R23 | ✅ | [r24-eventos](specs/r24-eventos.md) |
| R25 | Hub de devices: `streams::Socket` com chamadas do cliente e presença (WebSocket opcional) | R18, R23 | ✅ | [r25-sockets](specs/r25-sockets.md) |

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
autenticação dela, para um cliente fora do navegador, como o desktop do clia. Pela conexão passam três coisas: o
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
| R26 | Notificações: e-mail e banco (sininho ao vivo), opt-out e canal do app | R19, R22, R23, R24 | ✅ | [r26-notificacoes](specs/r26-notificacoes.md) |
| R27 | Storage local/S3 com URLs assinadas e upload multipart | — | ✅ | [r27-storage](specs/r27-storage.md) |
| R28 | Chains e batches de jobs | R19 | ✅ | [r28-chains-batches](specs/r28-chains-batches.md) |
| R29 | Workflows duráveis (`#[workflow]`, `run.step`, `run.sleep`) | R19, R20 | ⬜ | — |
| R30 | Painel de filas em `/admin/queues`: o que falhou ou morreu, com o erro e o botão de repetir. Saiu na alpha.38 | R19, R28 | ✅ | [spec](specs/r30-painel-das-filas.md) |
| R31 | Feature flags no Postgres | R21 | ⬜ | — |
| R32 | OpenTelemetry (requests, queries, jobs), com a contagem de queries por requisição nos testes e em dev | R19 | ⬜ | — |
| R37 | O flash e os erros do formulário sobrevivem ao refresh de um stream: hoje somem quando o stream recarrega a página logo depois de um redirect (no boot, numa reconexão do bus, num gap) | R23 | ✅ | [r28-chains-batches](specs/r28-chains-batches.md) |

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
- `RwfwApp::host(..)` e `RwfwApp::app_host(..)`, pedidos do clia studio;
- os defeitos que o clia studio achou: o CSRF do SSO, o erro de template em produção, a `security:` que não lê e o
  componente de módulo;
- o assunto de e-mail por template e as cores e o celular do sino, pedidos do TripHost.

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
3. R36 (SSO por organização).
4. R29 na versão pequena: cada passo gravado, retomada depois de uma queda e espera até uma data. Esperar um
   acontecimento fica fora.

**Correção pequena, feita na alpha.37:** no Postgres, uma rodada do agendador que falha às vezes não grava `failed_at`
nem `last_error`. O `?` em `Scheduler::round` descarta a transação, o rollback termina depois, e o `fail`, que usa
`SKIP LOCKED`, encontra a linha ainda presa e a pula, sem avisar. A rodada é tentada de novo como sempre, e o aviso sai no
log. O conserto foi esperar o rollback antes de gravar a falha, e avisar quando a gravação não acha a linha. O teste
`the_brake_lets_overlap_skip_through_and_rolls_back_allow` caía por isso de vez em quando na CI.

### Onda 6 — identidade e acesso

| ID | Item | Depende de | Status | Spec |
|---|---|---|---|---|
| R33 | Autorização por recurso: papel por tenant ou por recurso (um projeto, por exemplo), além dos papéis globais, declarado sobre a tabela do app; um "principal" (o usuário agora, o token no R35) que o handler, o `#[input]`, os canais, os jobs e os templates checam | R17 | ✅ | [spec](specs/r33-autorizacao-por-recurso.md) |
| R34 | Link mágico por e-mail: login sem senha, uso único, validade curta, só o hash guardado, limite por e-mail e por IP; serve ao convidado de fora. Parte 1 (login por link e convite sem senha) na alpha.34; parte 2 (convidado) na alpha.35 | R21, R22, R33 | ✅ | [spec](specs/r34-link-por-email.md) |
| R35 | Tokens de API com escopo: Bearer por tenant e recurso, com papel ou permissões, nome, validade e último uso; mostrado uma vez, guardado como hash, revogável e rotacionável, limite por token, nunca no log. Saiu na alpha.36 | R17, R21, R33 | ✅ | [spec](specs/r35-tokens-de-api.md) |
| R36 | SSO por tenant no banco: OIDC por organização (issuer, client id, secret cifrado), domínio de e-mail verificado que leva ao IdP certo, SSO obrigatório opcional | R17 | ⬜ | — |
| R38 | Catálogo de mensagens por locale: os textos do framework e dos módulos em inglês por padrão, com override do app por locale; o idioma escolhido por requisição, usuário, e-mail e notificação; as páginas de erro em HTML com código estável | — | ✅ | [spec](specs/r38-catalogo-de-mensagens.md) |
| R39 | Login em duas etapas no mod-auth: código do autenticador, códigos de recuperação, obrigatório por papel, confirmação antes de ação sensível e liberação pelo suporte. Saiu na alpha.37 | R17, R21, R34 | ✅ | [spec](specs/r39-login-em-duas-etapas.md) |
| R40 | Bloquear uma conta em toda porta (login, sessão aberta, chave de API), por função e por comando. Saiu do R39, na alpha.38 | R39 | ✅ | [spec](specs/r40-bloquear-conta.md) |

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
  - Lição da Vizzita (fila descontrolada com 1,9 milhão de jobs, backlog de schedule): unicidade, throttle e
    debounce entram já no R19, não depois.
- **Worker (R19):** mesmo binário, papel por flag ou env (`web`, `worker`, `all`). Dev e apps pequenos rodam
  tudo num processo; produção escala o worker à parte com a mesma imagem.
- **Agendador (R20):** `schedule.rs` por módulo (`every(5.minutes())`, `cron("0 3 * * *")`), no papel worker,
  com uma marca por schedule no banco para cada horário disparar uma vez. O horário perdido roda uma vez na
  volta (`Missed::Once`), ou nenhuma (`Skip`), ou todos até um teto (`All`).
- **Recursos de jobs:** unicidade/throttle (R19), chains e batches (R28), workflows duráveis (R29) e painel em
  `/admin/queues` protegido por RBAC (R30).

### Serviços (rodada 6)

- **E-mail (R22, pronto):** `#[mailable]` com template MiniJinja (HTML + texto gerado), envio sempre pela fila (um job
  por Mailable), drivers SMTP (lettre async, prazo por fase), Amazon SES e `log`, com failover só quando o
  provedor certamente não pegou, e um livro de envios. Em dev, Mailpit no compose e preview em `/__rwfw/mail`.
  Hoje o clia usa lettre síncrono dentro do handler.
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

Pedido do clia studio, um SaaS novo em que agentes publicam protótipos por MCP e o cliente aprova versões. A
espera pelo roadmap inteiro caiu em 11/12/2026, e o studio está no ar desde 24/12/2026.

- **Autorização por recurso (R33):** no studio, os papéis são por projeto (Gestor, Autor, Desenvolvedor,
  Revisor, Observador, Aprovador). O RBAC de hoje só tem papéis globais. O R33 vem antes dos tokens, porque o
  token tem papel num recurso.
- **Link mágico (R34):** também é o login do convidado de fora, o cliente que aprova, sem criar senha. O token é
  guardado só como hash, como a sessão no S01.
- **Tokens de API (R35):** para agentes chamarem o app por Bearer, como o servidor MCP do studio. O extractor
  devolve o principal do R33.
- **SSO por tenant (R36):** hoje o OIDC é um só para o app, no arquivo de config. No studio, cada organização do
  plano Empresa liga o próprio IdP (Google Workspace, Microsoft Entra, Keycloak, OIDC genérico).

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
  o `WHERE account_id` em toda query (a dor do clia). O Laravel Rust só tem banco por tenant.
- **Agentes (R02):** o app gerado traz `AGENTS.md`, `CLAUDE.md` e skills (módulos, input, filas, tempo real,
  testes), e o CLI serve a doc da versão pinada no `Cargo.lock`, para o agente não ler doc de outra versão.

### Rumo (rodada 1)

- O módulo Inertia sai do core (R01). Ele não renderiza mais React; sobraram as props compartilhadas e os
  redirects com flash, que vão para `view`.
- Documentação: este roadmap + uma spec por item em `docs/specs/`. Specs e decisões em português; guias de uso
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
  hoje. O desenho está em `~/trabalho/rwfw/r26/pesquisa-referencias.md`: o formato Standard Webhooks, as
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

- **i18n.** O Coffrebox tem um módulo i18n próprio que injeta locale nas props compartilhadas; é candidato a
  subir para o rwfw.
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
