# R38 — Catálogo de mensagens por locale (com as páginas de erro)

Status: reescrita em 24/12/2026 depois da revisão adversarial, e aprovada pelo Bruno no mesmo dia, com as páginas de erro ligadas por padrão. Corre em paralelo ao
R33, que usa o `AppError` público daqui para o `Denied`. A spec é curta, por escolha do Bruno.

Os levantamentos estão em `~/trabalho/rwfw/r38/`: `pesquisa-codigo.md`, `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`. As revisões estão em `revisao-fatos.md`, `revisao-codigo.md`,
`revisao-falhas.md` e `revisao-triphost.md`, mais os itens 6 a 9 de `../r33/revisao-studio.md`. As 33 resoluções
estão em `resolucoes.md`.

## Em uma página

```yaml
# crates/app/web/locales/pt-BR.yaml: só o que o app quer dizer diferente.
auth:
  flash:
    confirmed: "Pronto, seu e-mail está confirmado."
app:
  invites:
    sent:
      one: "{count} convite enviado"
      other: "{count} convites enviados"
errors:
  projeto_arquivado:
    title: "Projeto arquivado"
    text: "Desarquive o projeto para mudar alguma coisa."
```

```yaml
# config/default.yaml
app:
  locale: pt-BR # o padrão é en
```

```jinja
<h1>{{ t("auth.login.title") }}</h1>
<p>{{ t("app.invites.sent", count=n) }}</p>
```

```rust
// Em Rust: o extractor `Locale` traduz no idioma do request.
async fn resend(locale: Locale, ..) -> Result<Redirect, AppError> {
    Ok(Redirect::to("/").with_success(locale.t_with(i18n::key!("auth.flash.sent"), [("email", &email)])))
}

// Um erro com o código e a frase do app, que vão ao JSON e à página:
return Err(AppError::public(StatusCode::CONFLICT, "projeto_arquivado").message("O projeto está arquivado."));

// Escolher o locale por request (o Coffrebox, pelo cookie e por `users.locale`):
RwfwApp::new(config).locale(
    LocaleResolver::new()
        .from_request(|parts| cookie_locale(parts))
        .for_user(async |_parts, user, state| user_locale(state, user.id).await),
)
```

- **O framework traduzido.** O rwfw traz os próprios textos (core e mod-auth) em `en` e em `pt-BR`, embutidos. Com
  `app.locale: pt-BR`, o app recebe o framework em português e sobrescreve só o que quiser.
- **A busca vai idioma por idioma.** Primeiro `pt-BR`, no app, no módulo e no framework. Depois `pt`, depois `en`.
  Dentro de um idioma, o app ganha. O template do app que sobrescreve uma página continua ganhando de tudo.
- **Sem `app.locale`, os textos são os de hoje, byte a byte.** O que muda para o navegador é a página de erro em HTML,
  que `app.error_pages: false` desliga.
- **Cada erro tem um `code` estável,** inclusive no JSON, e o app pode dar o seu.

## Escolhas do Bruno (24/12/2026)

1. O formato é YAML, em `web/locales/<locale>.yaml`. As chaves são aninhadas e o plural segue as categorias do CLDR.
2. O rwfw traz `pt-BR` e `en` para os próprios textos.
3. As páginas de erro em HTML e os códigos estáveis entram no R38.
4. O locale é fixo (`app.locale`), com um gancho que o app troca para escolher por request. O framework não traz
   tela nem cookie de troca.

## O que acontece hoje

- Não há catálogo, `t()` nem `Accept-Language`. O único mecanismo é o do e-mail:
  - `Mailable::locale()` escolhe `<base>.<pt-BR>.<ext>.j2`, depois `<base>.<pt>.<ext>.j2` e por fim `<base>.<ext>.j2`
    (`mail/render.rs:87-110`);
  - nenhuma das 9 Mailables do mod-auth devolve um locale.
- Os textos estão espalhados:
  - em literais Rust ficam a validação, os erros do serde do `input.rs`, as 29 chamadas de flash, os 11 assuntos, os
    `AppError::Validation` montados à mão nos casos de uso, o `limits.rs` e o storage;
  - em `.j2` ficam as 11 páginas de auth, os 18 e-mails, o sino e o upload;
  - o plural é feito à mão, com `if n == 1`.
- Os erros:
  - O `AppError` responde JSON. O 404 e o 405 do axum saem com o corpo vazio, e o CSRF é texto puro.
  - O 500 de template é um `<h1>` fixo.
  - O TripHost (`casca.rs`) e o clia studio (`erros.rs`) escreveram a mesma tabela de status em pt-BR, no `map_router`,
    e reconhecem o CSRF por `starts_with(b"CSRF")`.
- O TripHost traduz o framework com um dicionário Jinja de 84 linhas, que casa a frase inglesa e volta ao inglês em
  silêncio quando a redação muda.
- O Coffrebox tem uma crate `mod_i18n`, com 890 chaves em JSON aninhado e `{nome}`, e o locale por request (cookie e
  `users.locale`).
- A mensagem de validação do mod-auth não tem como ser trocada sem reescrever a rota.

## Catálogo

- **Arquivo.** Um YAML por locale e por camada, lido pelo `yaml-rust2` 0.8. A dependência é direta no core, já está
  no lock, e a crate `config` não é usada para os catálogos.
  - As chaves aninhadas e as chaves com ponto são a mesma coisa.
  - Recusam o boot, com o arquivo e a linha:
    - uma colisão entre as duas formas, ou entre uma folha e um pai;
    - uma chave duplicada;
    - um valor que não é texto.
  - Uma chave numérica ou booleana vira texto.
  - Um mapa é plural quando todos os filhos são categorias do CLDR (`zero`, `one`, `two`, `few`, `many` e `other`) e
    existe `other`.
  - A interpolação é `{nome}`, e `{{` e `}}` escrevem uma chave literal, como no `sql!`. Um valor que começa com `{` vai entre aspas.
- **Camadas e dono:**
  - **Framework:** chaves `rwfw.*`, em `crates/rwfw-core/locales/{en,pt-BR}.yaml`, por `include_str!`, como os
    templates do framework.
  - **Módulo:** o módulo `<nome>` usa só chaves `<nome>.*`, e uma chave fora disso recusa o boot.
    - O `Module::locales()` tem padrão vazio.
    - O `embed_locales!("web/locales")` é irmão do `embed_templates!`, com a linha do `build.rs` que o
      `rwfw new module` passa a gerar.
    - O mod-auth traz `en` e `pt-BR`.
  - **App:** `web/locales/<locale>.yaml`, lido do disco, do overlay e do embed (`locale_embed`, um irmão novo do
    `template_embed`), na ordem dos templates. O app sobrescreve qualquer chave.
- **A busca de `chave` no locale `pt-BR`:**
  1. Em `pt-BR`: app, módulo dono, framework.
  2. Em `pt`: app, módulo dono, framework.
  3. Em `en`: app, módulo dono, framework.

  O resultado do passo 3 é um **recuo**. Se nada achar, é **falta**.
- **Plural.** A forma vem de `count`, um inteiro, e um `count` negativo usa o valor absoluto. As regras do CLDR estão
  escritas à mão para `en`, `pt`, `pt-PT`, `es`, `fr`, `de` e `it`.
  - Em `pt`, o `one` vale para 0 e 1. Em `en`, só para 1.
  - Outro idioma usa `one` para 1 e `other` para o resto, com um `warn!` no boot.
  - Não há dependência nova.
- **Escape.**
  - O texto do catálogo é marcação do autor e vai como texto seguro. Só os argumentos são escapados nas `.html.j2`.
    Isso mantém o `'` de hoje byte a byte.
  - Um `<` ou `&` literal se escreve como entidade no YAML.
  - Em `.txt.j2` e em `.subject.txt.j2`, nada é escapado.
- **Onde o `t()` acha o locale:** primeiro o `locale` do contexto, normalizado; depois um `task_local` do request, como
  o do relógio; por fim o `app.locale`. O sino, o reativo, as macros importadas e o `AppError` montado num caso de uso
  ficam cobertos sem mudar assinatura.
- **Em Rust:**
  - `Locale::t(key)`, `t_with(key, args)` e `t_n(key, count, args)`;
  - `i18n::key!("..")` registra pelo `inventory` a chave usada no Rust, para o boot conferir.
- **Recarga.** Em `rwfw dev`, o catálogo recarrega com os templates. O Rust vê o catálogo novo no render seguinte.

## Chave que falta

- **Falta** é quando a chave não existe no locale pedido nem no idioma base dele, nem em `en`.
- **Recuo** é quando ela só existe em `en`. Também é um incidente, salvo com `app.locale: en` ou num locale que não
  tem nenhum catálogo, que é tratado como `app.locale`.
- **A reação:**

  | Ambiente | Falta | Recuo |
  |---|---|---|
  | Teste (`TestApp`) | erro de template (500 visível) ou panic no `Locale::t` | o mesmo, salvo com `i18n.strict: false` |
  | Dev | `⟦chave⟧` e `warn!` | o inglês e `warn!` |
  | Produção | a chave e `error!` | o inglês e `warn!` |

  Em dev e em produção, o log sai uma vez por (chave, locale).
- **No boot:**
  - o `scan_template(src, "t")` do `routes::scan` confere cada `t("literal")` dos templates vencedores;
  - também confere as chaves do `i18n::key!`;
  - a chave precisa existir em algum catálogo da cadeia do `app.locale`, em qualquer camada, com os kwargs que o
    catálogo pede, e a reação é a do `routes::check`.
- **Nos testes do framework:**
  - toda chave `en` existe em `pt-BR`, e o contrário;
  - os `{nomes}` e as formas de plural batem;
  - os golden files de hoje continuam iguais (ver Testes).

## Locale

- **`app.locale`** é uma tag BCP 47, normalizada pelo `locale_tag`, que sai de `mail/render.rs` e vai para `i18n`. O
  padrão é `en`. Uma tag inválida recusa o boot.
- **`RwfwApp::locale(LocaleResolver)`** tem duas fases:
  - **`.from_request(fn(&Parts) -> Option<String>)`:** síncrona, fora do CSRF, para o cookie e o cabeçalho. Não roda em
    `/assets`, `/vendor` e `/health`. Em `/__rwfw`, roda só nas rotas que mostram texto ao usuário: o sino, as ações
    reativas e o storage (mudança de 24/12/2026; antes pulava `/__rwfw` inteiro, e o sino sairia sempre em
    `app.locale`).
  - **`.for_user(async fn(&Parts, &CurrentUser, &AppState) -> Option<String>)`:** roda depois das props compartilhadas
    e refina o resultado da primeira.
- **O resultado.** O valor passa pelo `locale_tag`. Uma tag inválida, ou um locale sem nenhum catálogo, vale como
  `app.locale`, e um panic no gancho vale como `None` com um `error!`.
- **A fonte da verdade** é a extensão `Locale`, que também é o extractor. A prop `locale`, o `<html lang>` e o
  `Content-Language` das respostas HTML saem dela.
  - Um middleware do app que mexe só na prop recebe um `warn!` por processo.
  - O `Vary` fica com o app que escolhe por cookie ou cabeçalho, e o guia diz isso.
- **Fora do request,** o locale do e-mail vem, nesta ordem, de:
  1. `Mailable::locale()`;
  2. o locale carimbado no job ao enfileirar, que sai do `task_local` (o campo tem `#[serde(default)]`, então um job
     da alpha.31 continua sendo lido);
  3. `app.locale`.

  O job `auth.link_request` também carimba o locale de quem pediu, porque é ele que envia o e-mail do link.
- **A notificação** (acréscimo de 24/12/2026) fala o idioma do `Recipient::locale(..)`, depois o de quem enviou e por
  fim o `app.locale`. O `to_database`, o `to_mail` e os canais do app rodam nele. Sem isso, o e-mail que passa pelo job
  da notificação sairia sempre em `app.locale`, ao contrário do enviado direto.

  O `account_exists` e o `sso_only` vão ao dono do e-mail e usam `app.locale`, nunca o locale de quem disparou.

## O que passa pelo catálogo

- **Validação.**
  - A tradução roda sobre o mapa inteiro, depois do `check()`. Ela vale para o `#[input]`, para a precognition e para o
    `AppError::Validation` montado em qualquer lugar, pelo `task_local`.
  - Um `message` que casa com `^[a-z0-9_]+(\.[a-z0-9_]+)+$` é chave e nunca vira texto. Qualquer outro `message` é
    texto e não é interpolado.
  - Sem `message`, a chave é `rwfw.validation.<code>`, e um `code` sem chave cai em `rwfw.validation.invalid`. Em `en`
    todas valem "Invalid value for {field}", como hoje.
  - Os erros do serde viram `rwfw.validation.missing_field` e `rwfw.validation.invalid_value`.
  - O `{field}` usa `fields.<campo>` do app quando existe.
- **Flash.** A tradução roda ao gravar, porque o flash guarda o texto pronto. As 29 chamadas do mod-auth usam chaves.
- **Mod-auth:**
  - as 11 páginas e os 18 e-mails usam `t()`;
  - os 9 assuntos vão para os `.subject.txt.j2` com `t()`, e o layout recebe como `subject` o assunto final;
  - os `AppError::Validation` dos casos de uso viram chaves, nas rotas de login, cadastro, reenvio, confirmar e trocar
    e-mail;
  - o "You are signed in as {email}…" e o "{título} is temporarily unavailable…" viram chaves;
  - o `limits::too_many` vira uma frase inteira por tipo de limite, com `{wait}` (8 chaves);
  - o `works_for` continua texto, já traduzido, e ganha `works_for_count` e `works_for_unit`.
- **Core:**
  - o sino;
  - o upload, pelos `data-*`;
  - as 8 mensagens de campo do storage (`rwfw.storage.*`);
  - a página de erro.
- **O `Envelope::subject`** passa a tirar `\r`, `\n` e NUL, como o `.subject.txt.j2` já faz.
- **Fica em inglês:**
  - a CLI;
  - o `#[error]` do thiserror;
  - o socket;
  - o `/__rwfw/mail`;
  - o 421;
  - o texto do campo `error` do JSON da API, que é contrato com quem o lê, enquanto o `code` serve para reconhecer o
    erro;
  - os layouts que o `rwfw new` já gerou em apps que existem (o gerador novo usa `t()`).

## Páginas de erro

- **Códigos.** `AppError::code()` cobre:
  - `validation`, `bad_request`, `unauthorized`, `forbidden`, `not_found` e `conflict`;
  - `too_large` e `rate_limited`;
  - `unavailable`, `bad_gateway` e `internal`;
  - para o que não é `AppError`: `csrf` e `method_not_allowed`.
- **O erro do app.** `AppError::public(status, code)` é uma variante nova que leva o `code` do app, com `.message(..)`
  e `.details(json)` opcionais. O `Denied` do R33 vira essa variante.
- **O JSON.** O `code` vai ao lado do `error` de hoje, que não muda.
- **O CSRF.** Continua `text/plain` para o navegador e vira JSON com `code` para quem pede JSON.
- **Quem recebe HTML.** Uma resposta só vira página quando todas estas condições valem:
  - `!flash::wants_json(path, headers)`;
  - o `Accept` tem `text/html`;
  - não há nenhum dos cabeçalhos `turbo-frame`, `x-rwfw-refresh` e `x-rwfw-block`;
  - não é precognition;
  - o caminho não é `/assets`, `/vendor`, `/__rwfw` nem `/health`.

  O formulário do Turbo recebe a página. O HEAD recebe o status sem corpo, e o 405 mantém o `Allow`.
- **Onde fica a camada.** Fica em `App::assembled()`, em volta do router do app e por dentro do `by_host`.
  - O `map_router` dos apps fica por dentro dela, então o `casca.rs` e o `erros.rs` continuam recebendo o JSON e o
    texto de hoje.
  - A camada nunca troca uma resposta que já é `text/html`, e consome o `ErrorInfo`.
  - Os outros hosts e o 421 não passam por ela.
- **O que vira página:**
  - uma resposta com `ErrorInfo`, que o `AppError`, o CSRF e os 413 (do `method_override`, da precognition e do
    extractor, que passa a ser `AppError`) marcam;
  - um 404 ou um 405 de corpo vazio e sem `Content-Type`.

  O 500 de template em dev com `show_errors` não é marcado, para não esconder o diagnóstico.
- **Template.** É `errors/<status>.html.j2` ou `errors/default.html.j2` do app. O framework traz
  `rwfw/errors/default.html.j2`, simples e sem layout. A página passa pelo mesmo cálculo de CSP das páginas, com o
  hash do `importmap()`.
- **Contexto da página:**
  - **sempre:**
    - `status`, `code`, `locale`, `app_title` e `retry_after` (segundos);
    - `title` e `text`, de `errors.<code>` do app e depois de `rwfw.errors.<code>`;
    - `back`, que é o `Referer` só quando é do mesmo site e, num GET ou HEAD, não é a própria URL que falhou (caminho e
      query iguais);
  - **quando o erro é do app:** a `message` e os `details` do `AppError::public`. As variantes `AppError::X(String)` de
    hoje não mostram a string delas, para esconder `invalid_password` e `Missing permission:`;
  - **quando o erro passou pelas props compartilhadas:** `auth`, que elas anexam à resposta de erro;
  - **nunca:** `csrf_token`. A página do CSRF tem só um link para voltar e recarregar.
- **A falha da página.** Se o template falhar, cai num HTML fixo mínimo, com um `error!`. Um loop é impossível, porque
  a camada não volta ao router.
- **O que fica como está.** O `RwfwApp::fallback` do app continua ganhando no 404, porque devolve corpo. Com
  `app.error_pages: false`, tudo é como hoje.

## Harness

- O locale de um teste se escolhe com `TestApp::builder().config("app.locale", "pt-BR")`, e o `Accept` com
  `.header("accept", "text/html")` no `TestRequest`.
- `i18n::testing::assert_catalog_complete(&["en", "pt-BR"])` confere as chaves, os nomes e as formas de plural.

## Fora do R38

- A data, o número e a moeda por locale, inclusive a data com fuso que o TripHost pediu. É um item próprio.
- O gênero.
- A troca de idioma pelo usuário, o cookie e o `Accept-Language`, que entram pelo gancho quando o app quiser.
- O RTL.
- Os catálogos de outros idiomas além de `en` e `pt-BR`.
- A tradução da CLI, do `error` do JSON e do 421.

## Release (UPGRADING)

- **Sem `app.locale`, os textos são os de hoje.**
- **Página de erro.** O navegador passa a receber uma página HTML no lugar do JSON ou do texto puro, e
  `app.error_pages: false` volta ao de hoje. As camadas próprias no `map_router` continuam recebendo o de hoje.
- **`code` no JSON.** É aditivo, mas um teste que compara o corpo inteiro precisa do campo novo.
- **A prop `t`.** Uma prop chamada `t` sombreia a função.
- **Cópias antigas.** As cópias de `auth/*.html.j2` de antes da alpha.24 continuam em inglês até serem apagadas.
- **TripHost.** Com `app.locale: pt-BR`, apaga `textos/rwfw.html.j2`, os `pt()` e os `prazo()`, e a parte de erros do
  `casca.rs`. O resto do `casca.rs` fica (`robots.txt`, `sitemap.xml`, `/` → `/inicio`), e o botão Voltar passa a vir
  em `back`.
- **Coffrebox.** Troca a camada de idioma pelo `LocaleResolver`, com o cookie no `from_request` e o `users.locale` no
  `for_user`, e renomeia a prop `t`.

## Testes

- **Golden files**, gravados na etapa C0 com o código de hoje, antes de migrar:
  - os 18 e-mails, pelo `mail::preview`, com o relógio congelado;
  - as 11 páginas;
  - o JSON `errors` e os flashes de cada rota;
  - o `error` do JSON.

  Depois da migração, sem `app.locale`, o resultado é igual byte a byte, menos o `<html lang>` do layout base do demo,
  que era `pt-br` fixo sobre textos em inglês e passa a dizer o locale.
- **Busca:**
  - a ordem idioma → camada;
  - o `en` do app contra o `pt-BR` do framework;
  - as chaves aninhadas e com ponto;
  - cada recusa do YAML;
  - o carregamento dos JSON do Coffrebox, de forma local e sem copiá-los.
- **Plural:** em `en` e em `pt`, com 0, 1, 2, 1000 e negativo; o mapa sem `other`.
- **Escape:** um argumento com `<script>`, e o assunto com `\r\nBcc:`.
- **Falta e recuo:** nos três ambientes, e no boot (`t("literal")` e `key!`), com um app só em `pt-BR`.
- **Validação:**
  - `message` como chave e como texto;
  - o padrão por `code`, os erros do serde e o rótulo;
  - o `AppError::Validation` de um caso de uso;
  - a precognition em `pt-BR`.
- **Mod-auth:** cada página e cada e-mail em `pt-BR`; o locale do e-mail pelas três fontes; o job da alpha.31.
- **Páginas de erro:**
  - status por status, em HTML e em JSON com `code`;
  - o formulário do Turbo e o turbo-frame;
  - o HEAD e o 405 com `Allow`;
  - o template do app ganha;
  - um app com `map_router` que reconstrói a resposta continua com a página dele;
  - o `AppError::public` com `message` e `details`, e o `invalid_password` que não aparece;
  - a página que falha e cai no HTML fixo;
  - a CSP;
  - `app.error_pages: false`.
- **Gancho:** as duas fases, a tag inválida, o panic e o `warn!` da prop.
- **Completude:** as chaves do framework entre `en` e `pt-BR`.

## Etapas

0. **Esqueleto (eu).** O `Catalog`, o `Locale`, o `LocaleResolver`, o `t()`, o `i18n::key!`, o `Module::locales()`, o
   `ErrorInfo`, o `AppError::code()` e o `AppError::public`, com `todo!()`.
1. **C0, os golden files**, com o código de hoje, antes de tudo.
2. **A, o motor.** O YAML e as camadas, a busca, o plural, o escape, a falta e o recuo, o boot, o gancho em duas fases, o
   `task_local`, a prop, o `Content-Language` e o `t()`.
3. **B, os erros.** O `code`, o `AppError::public`, o `ErrorInfo`, a camada em `assembled()`, o template padrão, o
   contexto, a CSP, o CSRF e o 413.
4. **C, os textos.** Os catálogos `en` e `pt-BR` do core e do mod-auth, a validação, o flash, as páginas, os e-mails e
   os assuntos do mod-auth, `works_for`, `too_many`, o storage e o locale do e-mail.
5. **D, o resto.** O demo em `pt-BR`, o gerador com `t()`, o `docs/I18N.md` novo, as notas no MAIL.md e no AUTH.md, a
   skill, o CHANGELOG e o UPGRADING.

A e B correm em paralelo sobre o esqueleto, depois do C0. C começa quando o `t()` do A entrar. Eu reviso a tradução
`pt-BR` inteira.

## Pronto quando

- Um app com `app.locale: pt-BR` e sem nenhum catálogo próprio mostra em português:
  - as páginas e os e-mails do mod-auth;
  - a validação e o flash;
  - as páginas de erro do framework.
- O mesmo app sem `app.locale` tem os textos idênticos aos golden files.
- O demo e o gerador usam `t()`.
- O gate passa.
