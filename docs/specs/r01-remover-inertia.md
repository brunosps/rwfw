# Spec — R01: tirar o nome Inertia do core

> ✅ Pronto em 04/12/2026; publicado na 0.1.0-alpha.8 (tag `v0.1.0-alpha.8` e crates.io) em 05/12/2026. A
> casca `rwfw_core::inertia` saiu na 0.1.0-alpha.9 (06/12/2026).
>
> Item R01 do [ROADMAP](../ROADMAP.md), onda 0. Quebra com guia: entra no `UPGRADING.md` e a API velha fica
> uma alpha (0.1.0-alpha.8) como alias, saindo na alpha.9.

## Por que

O React/Inertia saiu do rwfw no PR #1 (Hotwire + MiniJinja), mas o módulo `rwfw_core::inertia` ficou. Ele não
renderiza mais nada do Inertia; sobraram duas coisas que o front Hotwire usa todo dia, com nome errado:

1. **Props compartilhadas** (`inertia/shared.rs`): o middleware `inertia_shared_middleware` carrega o usuário,
   lê os cookies de flash e de errors, monta `{auth, flash, errors, csrf_token, modules, app_title,
   is_development}` e põe na extensão `InertiaSharedProps`, que o `View` lê.
2. **Redirects com flash** (`inertia/extractor.rs`): `Inertia::redirect`, `redirect_with_success`,
   `redirect_with_error`, `redirect_with_info` e `redirect_back_with_errors` (este último volta pelo `Referer`).

O nome confunde quem lê (e agentes) e trava o R12, que vai mexer exatamente em flash, errors e redirect back.

## Quem usa hoje

| Onde | Uso |
|---|---|
| `rwfw-core`: `lib.rs` (mod + prelude), `app.rs` (`SharedData`, middleware), `view/extractor.rs` (`InertiaSharedProps`) | interno |
| `modules/auth`: `logout.rs`, `sso/[provider]/start.rs`, `sso/[provider]/callback.rs` | `Inertia::redirect*` |
| `rwfw-cli`: `new_app/shop.rs` (código gerado do exemplo shop) | `Inertia::redirect_with_*` |
| Coffrebox: `modules/i18n/src/lib.rs` e dois testes | lê e altera a extensão `InertiaSharedProps` num middleware próprio (injeta locale) |
| Vizzita `api-broker`: cópia antiga do módulo auth | `Inertia::redirect*` (12 chamadas) |

`redirect_back_with_errors` não tem uso conhecido fora do core.

## O que muda

### 1. Props compartilhadas vão para `rwfw_core::view::shared`

Mover `inertia/shared.rs` para `view/shared.rs`, renomeando:

| Antes | Depois |
|---|---|
| `rwfw_core::inertia::shared::InertiaSharedProps` | `rwfw_core::view::shared::SharedProps` |
| `rwfw_core::inertia::shared::inertia_shared_middleware` | `rwfw_core::view::shared::shared_props_middleware` |
| `rwfw_core::inertia::SharedData`, `AuthData`, `SharedAuthUser`, `FlashData`, `ModuleNavData` | mesmos nomes em `rwfw_core::view::shared` |

O log "Failed to load current user for Inertia props" vira "... for shared props". O formato dos cookies
(`rwfw_flash`, `rwfw_errors`) **não muda** nesta etapa; o R12 decide o destino deles.

### 2. Redirects com flash viram extensão do `Redirect` do axum

```rust
use rwfw_core::prelude::*; // traz Redirect (axum) e RedirectExt

Redirect::to("/auth/login").with_error("Unknown SSO provider")
Redirect::to(target).with_success("Signed in with SSO")
Redirect::to("/x").with_info("...")
Redirect::to("/x").with_flash(FlashData { .. })
```

`RedirectExt` fica em `rwfw_core::view::redirect` e no prelude. Cada método devolve `Response` com `Location`
e o `Set-Cookie` de flash, igual ao de hoje. `Inertia::redirect(url)` vira o próprio
`Redirect::to(url).into_response()`.

`redirect_back_with_errors` **não ganha substituto aqui**. O redirect back com errors e old é o R12, e vai usar a
sessão em vez do `Referer` e do cookie.

### 3. Compatibilidade por uma alpha (0.1.0-alpha.8)

`rwfw_core::inertia` continua existindo só como casca:

- `inertia::shared::InertiaSharedProps` é um **re-export** de `view::shared::SharedProps`. Precisa ser o mesmo
  tipo: o middleware do Coffrebox procura a extensão pelo tipo, e um tipo novo faria a busca falhar sem erro.
- `inertia::Inertia` fica como struct `#[deprecated]`, com os métodos delegando para `RedirectExt`.
- O prelude mantém `Inertia` nesta alpha e ganha `RedirectExt`.

Limite conhecido, testado com rustc 1.98: `#[deprecated]` em módulo ou em `pub use` **não emite aviso**. Só o
`Inertia` (struct própria) avisa. O re-export de `InertiaSharedProps` funciona calado, e o aviso fica a cargo
do `UPGRADING.md`. Na alpha.9 o módulo `inertia` some inteiro.

### 4. Limpeza de texto

- `view/mod.rs`: o comentário "React/Inertia render path. Coexists with `inertia::Inertia` during migration"
  sai.
- `rwfw-cli/src/commands/new_app/scaffold.rs`: comentário que cita os handlers Inertia.
- `docs/ARCHITECTURE.md` e `docs/FRONTEND.md`: citar `view::shared` e `RedirectExt`. O
  `docs/FRONTEND_NPM_FREE.md` é registro histórico e fica como está.
- O teste `rwfw-app/tests/home.rs`, que garante que não há payload `data-page=`, continua valendo.

### 5. `UPGRADING.md` e `CHANGELOG.md`

Os dois são criados neste item, na raiz do repo.

- `UPGRADING.md`: seção "0.1.0-alpha.7 → 0.1.0-alpha.8" com a tabela de renomeação acima, os comandos `sed`
  para os casos mecânicos e o aviso de que a casca sai na alpha.9.
- `CHANGELOG.md`: começa em "Unreleased"; o histórico anterior fica no `git log`.

## Fora do escopo

- Mudar o transporte de flash/errors (cookie → sessão): R12.
- Assinar os cookies de flash/errors: R12, junto com a troca para sessão.
- Atualizar os apps consumidores. Cada um sobe de tag quando quiser; o `UPGRADING.md` diz o que trocar.

## Testes

- `RedirectExt`: cada método devolve 303 (ou o status atual do `Redirect::to`) com `Location` certo e
  `Set-Cookie: rwfw_flash=...` decodificável para o `FlashData` esperado.
- Compatibilidade: um teste com `#[allow(deprecated)]` que monta
  `rwfw_core::inertia::shared::InertiaSharedProps(json!({..}))`, insere como extensão e lê como `SharedProps`.
  Isso protege o caso do Coffrebox.
- Os testes de integração existentes (login, logout, SSO com erro, CSRF, home) passam sem mudança de
  comportamento.
- `scripts/smoke-template.sh` com os exemplos blog e shop.
- Busca de controle: `grep -rn "inertia\|Inertia" crates --include=*.rs` só pode achar a casca
  `rwfw-core/src/inertia/` e o teste de compatibilidade.

## Pronto quando

- Core, auth e gerador do shop usam `view::shared` e `RedirectExt`; nenhum uso interno da casca.
- `UPGRADING.md` e `CHANGELOG.md` existem, com a entrada da alpha.8.
- Docs atualizadas; status do R01 no roadmap marcado como ✅.
- Versão do workspace em `0.1.0-alpha.8` quando for publicar. A tag só sai com o seu ok.
