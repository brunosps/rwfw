# S01 — Segurança do auth: hash do token de sessão e rotas desligáveis

Status: ✅ pronto em 05/12/2026 na branch `feat/r01-remover-inertia` (ainda sem tag), para sair junto com
o R01 na 0.1.0-alpha.8.

## Por quê

Achado do Coffrebox, enviado em 19/11/2026 e ainda aberto na alpha.7:

1. **O token de sessão fica em claro no banco.** `create_session` grava o valor do cookie em
   `auth_sessions.token` e `find_current_user` compara o cookie com essa coluna. Quem lê o banco (dump,
   backup vazado, injeção de SQL só de leitura) copia um token e entra como outra pessoa.
2. **As rotas de formulário do `mod-auth` não podem ser desligadas.** `POST /auth/login`,
   `POST /auth/register` e `/auth/sso/*` ficam montadas mesmo quando o app tem login próprio. No Coffrebox,
   `POST /auth/login` abria sessão sem o segundo fator, e `POST /auth/register` criava conta incompleta.

O Coffrebox contornou com uma camada própria (`crates/modules/api/src/web_session.rs`), que grava
`sha256_hex(cookie)` em `auth_sessions.token`, tira da requisição o cookie que não bate, responde 404 às rotas
de formulário e apaga a sessão no logout. O S01 resolve no rwfw para que essa camada encolha.

## Quem usa

| Onde | Como usa | Efeito do S01 |
|---|---|---|
| core: `find_current_user`, `session_oidc`, `delete_session`, `create_session` | lê e grava `auth_sessions.token` | passam a aplicar o hash; assinatura igual |
| `mod-auth`: login, register, logout, SSO | chama as funções do core | nada muda no código; ganham as chaves de config |
| app gerado (`rwfw new app`) | `config/*.yaml` com `auth:` | ganha as três chaves, ligadas |
| Coffrebox | grava `sha256_hex(cookie)` na mesma coluna e bloqueia as rotas por fora | formato já compatível; pode tirar o hash próprio, o corte do cookie, o bloqueio de rotas e o delete do logout |
| Vizzita `api-broker` (cópia do `mod-auth`, rwfw fixado por `rev`) | `resolve_or_create_session` grava o token **em claro** com INSERT próprio e lê com `find_current_user` do core | **quebra ao subir**: tem que gravar `session_token_hash(&token)`; as migrations da cópia não recebem a nova sozinhas |

## O que muda

### 1. Só o hash vai para o banco

- Nova função pública `rwfw_core::auth::session_token_hash(token: &str) -> String`: SHA-256 dos bytes do
  valor do cookie, em hex minúsculo. É o mesmo `sha256_hex(token.as_bytes())` do Coffrebox.
- `create_session` grava o hash e devolve o token, que só vai para o cookie.
- `find_current_user`, `session_oidc` e `delete_session` recebem o token do cookie, como hoje, e buscam
  pelo hash. Nenhuma assinatura muda.
- A coluna continua `auth_sessions.token`. Renomear quebraria o Coffrebox, que já grava o hash nela, e não
  acrescenta segurança.
- Não precisa de comparação em tempo constante. A busca é por igualdade no índice único do hash. O tempo
  dela pode revelar alguma coisa sobre o hash guardado, e ir do hash ao token exige inverter o SHA-256.
- O token continua com dois UUIDv4 (244 bits aleatórios do sistema operacional). Trocar o formato não
  muda a segurança.

### 2. Migration `202612050001_hash_session_tokens`

- **Postgres:** aplica `encode(sha256(convert_to(token, 'UTF8')), 'hex')` só nas linhas no formato do
  token do rwfw até a alpha.7 (dois UUIDv4 sem hífen). Assim ninguém é deslogado. Linhas que já guardam
  um hash, como as do Coffrebox, ficam como estão. Um hash casa com o padrão por acaso em 1 de cada 4096
  linhas; essa sessão recebe hash duplo e a pessoa entra de novo. Aproveita para apagar as sessões
  vencidas.
- **SQLite:** não há SHA-256 no SQLite, então apaga todas as sessões e todo mundo entra de novo uma vez.
- Uma linha que sobre em claro, com outro formato, deixa de servir como cookie, porque o cookie passa pelo
  hash antes da busca. A garantia não depende da migration ter pego tudo.
- Deploy com instância velha e nova ao mesmo tempo: depois da migration, a instância velha não acha as
  sessões já convertidas, e a sessão que ela criar fica em claro e não abre na nova. Nos dois casos a
  pessoa entra de novo. O guia recomenda trocar todas as instâncias de uma vez.

### 3. Chaves para desligar as rotas

Em `auth:` no YAML, todas ligadas por padrão:

```yaml
auth:
  session_ttl: 86400
  password_login: true   # POST /auth/login com e-mail e senha
  registration: true     # POST /auth/register
  sso: true              # /auth/sso/*
```

- Desligada, a rota responde 404 sem corpo, igual a uma rota que não existe.
- `GET /auth/login` e `GET /auth/register` continuam respondendo, porque o app pode sobrescrever os
  templates (o Coffrebox faz isso). Os templates padrão escondem o que está desligado: o formulário de
  senha, os botões de SSO, o link de cadastro e o formulário de cadastro.
- `sso: false` desliga as rotas mesmo com provedores configurados. Sem a feature `oidc` nada muda.
- Uma seção `auth:` que existe mas não lê (por exemplo `session_ttl: "um dia"`) gera log de erro e
  desliga as três rotas até ser corrigida. Antes caía no padrão em silêncio, e um erro de digitação
  religaria uma rota que o app quis desligar. Sem seção `auth:`, vale o padrão, tudo ligado.
- `rwfw auth sso add` avisa quando `auth.sso` está `false`.

### 4. Docs e app gerado

- `docs/AUTH.md` (novo, em inglês): sessões, o que fica no banco e as três chaves.
- `docs/SSO.md`: aponta para as chaves.
- `rwfw new app`: os YAMLs gerados trazem as três chaves.
- `UPGRADING.md` e `CHANGELOG.md`: seção da alpha.8.

## Fora do S01

- O `id_token` do OIDC continua em claro em `auth_sessions.id_token`. Ele serve de dica no logout do IdP
  e não abre sessão no app.
- O redirect para `/auth/login` continua fixo em `require_auth` e no extractor `CurrentUser`. Um
  `login_path` configurável fica para quando um app precisar; o Coffrebox já reescreve esse redirect.
- Sair de todos os dispositivos, rotação de sessão e lembrar de mim ficam para depois.

## Testes

- Unitário: `session_token_hash` bate com um vetor conhecido e com o `encode(sha256(..))` do Postgres.
- Integração (`crates/rwfw-app/tests/auth.rs`), em SQLite e Postgres:
  - depois do login, `auth_sessions.token` é `session_token_hash(cookie)` e é diferente do cookie;
  - o valor copiado do banco, usado como cookie, não autentica;
  - o logout apaga a linha do hash;
  - com `password_login`, `registration` e `sso` desligados, as rotas respondem 404 e as páginas GET
    escondem o que está desligado.
- Unitário da config: sem seção tudo ligado, cada chave desliga sozinha, seção inválida desliga as
  três, `sso: false` esconde os provedores.
- Migration, no banco do teste, numa tabela temporária dentro de uma transação desfeita no fim: no
  Postgres, a linha no formato antigo vira o mesmo hash que o Rust calcula, a linha que já é hash fica
  igual e a vencida some; no SQLite, as sessões somem.

## Pronto quando

- Testes verdes em SQLite, Postgres, e2e e smoke do template.
- `UPGRADING.md`, `CHANGELOG.md`, `docs/AUTH.md` e roadmap atualizados.
- Coffrebox e Vizzita avisados pelo ai-memory, com o que cada um tem que mudar.
