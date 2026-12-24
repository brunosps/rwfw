# R38 — Catálogo de mensagens por locale (com as páginas de erro)

Status: rascunho de 24/12/2026, antes da revisão adversarial. Corre em paralelo ao R33 e vai na mesma alpha ou na
anterior. A spec é curta, por escolha do Bruno.

Os levantamentos estão em `~/trabalho/rwfw/r38/`: `pesquisa-codigo.md`, `levantamento-apps.md`,
`pesquisa-referencias.md` e `escolhas.md`.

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
async fn resend(locale: Locale, flash: Flash, ..) -> .. {
    flash.success(locale.t_with("auth.flash.sent", [("email", &email)]));
}

// Para escolher o locale por request (o Coffrebox, pelo cookie dele):
RwfwApp::new(config).locale(|parts, state| cookie_locale(parts).or_else(|| user_locale(parts, state)))
```

- **O que o framework traz.** O rwfw traz os próprios textos (core e mod-auth) em `en` e em `pt-BR`, embutidos no
  binário. Com `app.locale: pt-BR`, o app recebe o framework em português e sobrescreve só o que quiser.
- **Ordem de busca.** O catálogo do app ganha do catálogo do módulo, que ganha do catálogo do framework. Em cada
  camada a busca é `pt-BR`, depois `pt`, depois `en`, a mesma cadeia que os e-mails já usam. O template do app que
  sobrescreve uma página continua ganhando de tudo.
- **O inglês de hoje fica igual, byte a byte.** Um app sem `app.locale` não vê diferença.
- **As páginas de erro passam a ser HTML** quando quem pede é o navegador. Cada erro tem um código estável (`csrf`,
  `not_found`, …), também no JSON.

## Escolhas do Bruno (24/12/2026)

1. O formato é YAML, em `web/locales/<locale>.yaml`. As chaves são aninhadas e o plural segue as categorias do CLDR.
2. O rwfw traz `pt-BR` e `en` para os próprios textos.
3. As páginas de erro em HTML e os códigos estáveis entram no R38.
4. O locale é fixo (`app.locale`), com um gancho que o app troca para escolher por request. O framework não traz
   tela nem cookie de troca.

## O que acontece hoje

- Não há catálogo, `t()` nem `Accept-Language`. O único mecanismo é o do e-mail:
  - `Mailable::locale()` escolhe `<base>.<pt-BR|pt>.<ext>.j2` (`mail/render.rs:87-110`);
  - nenhuma das 9 Mailables do mod-auth devolve um locale.
- Os textos estão espalhados:
  - literais Rust: validação, 29 flashes, 11 assuntos de e-mail e os erros;
  - `.j2`: 11 páginas de auth, 18 e-mails, o sino e o upload;
  - plural à mão, com `if n == 1`, em `works_for` e em `limits::too_many`.
- Os erros:
  - O `AppError` responde JSON. O 404 e o 405 saem com o corpo vazio, e o CSRF e o 421 são texto puro.
  - O 500 de template é um `<h1>` fixo.
  - O TripHost (`casca.rs`) e o clia studio (`erros.rs`) escreveram a mesma tabela de status em pt-BR. Os dois
    reconhecem o CSRF por `starts_with(b"CSRF")`.
- O TripHost traduz o framework com um dicionário Jinja de 84 linhas que casa a frase inglesa, e volta ao inglês em
  silêncio quando a redação muda. O Coffrebox tem uma crate `mod_i18n` com 890 chaves em JSON e locale por request.
- A mensagem de validação do mod-auth não tem como ser trocada sem reescrever a rota.

## Catálogo

- **Arquivo.** Um YAML por locale e por camada.
  - As chaves aninhadas e as chaves com ponto (`auth.flash.sent: ..`) são a mesma coisa. O YAML também lê JSON, então
    os arquivos do Coffrebox entram como estão.
  - Um valor é texto ou um mapa de plural com `zero`, `one`, `two`, `few`, `many` e `other`. O `other` é
    obrigatório.
  - A interpolação é `{nome}`. `{{` escreve uma chave literal.
- **Camadas:**
  - **Framework:** chaves `rwfw.*`, em `crates/rwfw-core/locales/{en,pt-BR}.yaml`, embutidas.
  - **Módulo:** o módulo `<nome>` usa chaves `<nome>.*`, por exemplo `auth.*`. O `Module::locales()` tem padrão
    vazio, como o `templates()`, e o `embed_locales!("web/locales")` é irmão do `embed_templates!`. O mod-auth traz
    `en` e `pt-BR`.
  - **App:** `web/locales/<locale>.yaml`, lido do disco, do overlay ao lado do executável e do embed, na mesma ordem
    dos templates. O app pode sobrescrever qualquer chave, de qualquer camada. As chaves próprias do app ficam em
    `app.*` por convenção, sem obrigação.
- **Busca de `chave` no locale `pt-BR`:**
  1. O app em `pt-BR`, `pt` e `en`.
  2. O módulo ou o framework dono da chave em `pt-BR`, `pt` e `en`.
  3. Se nada achar, é chave que falta.
- **Plural.** A forma vem de `count`, pelas regras do CLDR, escritas à mão para `en`, `pt`, `pt-PT`, `es`, `fr`, `de` e
  `it`.
  - Em `pt`, o `one` vale para 0 e 1. Em `en`, só para 1.
  - Outro idioma usa `one` para 1 e `other` para o resto, com um `warn!` no boot.
  - Nenhuma dependência nova.
- **Escape.** No template, `t()` devolve texto comum, que o autoescape escapa como qualquer valor. Uma chave que
  termina em `_html` devolve texto seguro, com os argumentos escapados antes de entrar. Em Rust, `t()` devolve
  `String`.
- **Recarga.** Em `rwfw dev`, o catálogo recarrega com os templates, pelo mesmo `watch_path`.

## Chave que falta

- **Em teste** (`TestApp`) é panic, com a chave, o locale e quem pediu.
- **Em dev**, o texto sai como `⟦chave⟧`, com um `warn!` por chave.
- **Em produção**, o texto cai para o `en` do dono. Sem `en`, sai a própria chave. Há um `error!` por chave e por
  processo, com target `rwfw::i18n`.
- **No boot**, como o `routes::check`: o boot lê os templates de todas as camadas e confere cada `t("literal")`
  contra o catálogo `en` do dono, com a mesma reação do `routes::check`.
- **Nos testes do framework:**
  - toda chave `en` existe em `pt-BR`, e o contrário;
  - os `{nomes}` e as formas de plural batem;
  - o texto `en` de cada chave é o literal de hoje, a ser comparado pela tabela de migração do C.

## Locale

- `app.locale` é uma tag BCP 47, normalizada pelo `render::locale_tag` que já existe. O padrão é `en`. Uma tag
  inválida recusa o boot.
- `RwfwApp::locale(f)`, com `f: Fn(&Parts, &AppState) -> Option<String>`, escolhe por request. O resultado `None` vale
  `app.locale`.
- A resolução roda numa camada de fora, antes do CSRF, para que até as páginas de erro do CSRF e do 421 tenham
  locale.
  - O resultado fica na extensão `Locale`, que é também o extractor.
  - Vai para a prop `locale` e para o `<html lang>` do layout gerado.
  - O middleware do app que já mexe na prop `locale`, como o do Coffrebox, continua ganhando.
- **Fora do request:**
  - Os jobs, o e-mail e a notificação usam o `Mailable::locale()` ou o `Recipient::locale()`, como hoje, e
    `app.locale` quando eles não dizem.
  - As Mailables do mod-auth passam a devolver o locale do request que as enfileirou.
- O framework não lê `Accept-Language` nem traz cookie de idioma. O gancho cobre os dois casos.

## O que passa pelo catálogo

- **Validação.**
  - O `#[validate(.., message = "x")]` é tratado como chave quando `x` existe no catálogo, e como texto quando não
    existe. Assim o app que escreve texto hoje não muda.
  - Sem `message`, a chave é `rwfw.validation.<code>` (`length`, `email`, `range`, `required` e outras), com
    `{field}` e os parâmetros do validator.
  - Com `rwfw.fields.<campo>` no catálogo, o `{field}` usa o rótulo.
  - A tradução roda no `input::extract`, que tem o `Locale`, e vale também para a precognition.
  - O `validate()` chamado à mão ganha um `into_app_error_in(errors, &locale)`.
- **Flash.** A tradução roda ao gravar, porque o flash guarda o texto pronto (`flash.rs:47-56`). As 29 chamadas do
  mod-auth passam a usar chaves.
- **Mod-auth:**
  - as 11 páginas e os 18 e-mails usam `t()`;
  - os assuntos vão para os `.subject.txt.j2` com `t()`;
  - o `works_for` devolve o número e a unidade, e o plural sai do catálogo;
  - o `limits::too_many` também.
- **Core:** o sino, o upload (pelos `data-*`) e o 500 de template.
- **Fica em inglês, sem catálogo:**
  - a CLI;
  - o `#[error]` do thiserror, que é para o log;
  - as mensagens internas do socket;
  - o `/__rwfw/mail` de dev;
  - o texto do campo `error` do JSON da API. Esse texto é contrato com quem já o lê, e o `code` novo é o campo para
    reconhecer o erro.

## Páginas de erro

- **Código estável.** `AppError::code() -> &'static str`:
  - `validation`, `unauthorized`, `forbidden`, `not_found` e `conflict`;
  - `too_large` e `rate_limited`;
  - `unavailable` e `internal`;
  - mais `csrf`, `method_not_allowed` e `misdirected`, para as respostas que não são `AppError`.
- **No JSON.** O código vai em `"code"`, ao lado do `"error"` de hoje.
  - As respostas de texto puro (CSRF, 421) passam a JSON com `code` quando quem pede não é o navegador.
  - O texto de `error` não muda.
- **Quem recebe HTML.** Recebe HTML o request de navegação: `Accept` com `text/html`, sem `text/vnd.turbo-stream.html`
  e sem pedir JSON.
  - Os outros requests continuam com o corpo de hoje e o `code`.
  - A precognition e o `fetch` não mudam.
- **Template.**
  - Uma camada de fora vê a extensão `ErrorInfo { status, code, message, retry_after }`, que o `AppError`, o CSRF, o
    405, o 413 e o 421 marcam, e renderiza `errors/<status>.html.j2`, ou `errors/default.html.j2`.
  - O framework traz `rwfw/errors/default.html.j2`, simples e sem layout do app. O app sobrescreve com
    `web/templates/errors/*.html.j2`, que pode estender o layout dele.
  - O contexto da página tem:
    - `status`;
    - `code`;
    - `title` e `text`, do catálogo (`rwfw.errors.<code>.title|text`);
    - `message`, que é a frase do app quando ele deu uma, como em `AppError::forbidden("Projeto arquivado.")`, e
      `None` quando a frase é padrão do framework. É isso que o `do_dominio` do TripHost adivinha pelo ponto final;
    - `retry_after`.
- **O que continua como está.**
  - O `RwfwApp::fallback(handler)` do app continua ganhando no 404.
  - Uma página de erro que falha ao renderizar cai num HTML fixo mínimo e grava um `error!`. Ela nunca vira um loop.
- O 500 de template (`view/extractor.rs:136`) passa pelo mesmo caminho.

## Harness

- `TestApp::builder().locale("pt-BR")` e `.header("accept", "text/html")` bastam para testar uma página de erro.
- `i18n::testing::assert_catalog_complete(&["en", "pt-BR"])` é para o app que traz mais de um locale. Confere que as
  chaves, os nomes e as formas de plural batem.

## Fora do R38

- A formatação de data, número e moeda por locale, inclusive a data com fuso que o TripHost pediu. É um item
  próprio.
- O gênero e a seleção por variável além do plural.
- A troca de idioma pelo usuário, o cookie e o `Accept-Language`, que entram pelo gancho quando o app quiser.
- O RTL.
- Os catálogos de outros idiomas além de `en` e `pt-BR`.
- A tradução da CLI e do JSON da API.

## Release (UPGRADING)

Sem `app.locale`, nada muda nos textos.

Muda:
- **Página de erro.** O navegador passa a receber uma página HTML no lugar do JSON ou do texto puro. Quem tem página
  própria (TripHost, studio) sobrescreve `errors/*.html.j2` e apaga `casca.rs` e `erros.rs`, ou mantém a camada
  dele, que continua funcionando por fora.
- **`code` no JSON.** É aditivo. Quem reconhecia o CSRF pelo texto troca para `code == "csrf"`.
- **Cópias antigas.** As cópias de `auth/login.html.j2` e de `auth/register.html.j2` de antes da alpha.24 continuam
  em inglês até serem apagadas. O UPGRADING repete isso.
- **TripHost.** Com `app.locale: pt-BR`, apaga `textos/rwfw.html.j2`. As frases que ele quer diferentes do pt-BR do
  framework vão para o `web/locales/pt-BR.yaml` dele.

## Testes

- **Busca:** a ordem das camadas e a cadeia `pt-BR` → `pt` → `en`, nas chaves aninhadas e nas chaves com ponto.
- **Plural:** em `en` e em `pt`, com 0, 1, 2 e 1000. Um mapa sem `other` é recusado no boot.
- **Escape:** um argumento com `<script>` sai escapado com e sem `_html`.
- **Chave que falta:** nos três ambientes, e no boot para um `t("literal")` sem `en`.
- **Validação:**
  - `message` como chave e como texto;
  - o padrão por `code`;
  - o rótulo de campo;
  - a precognition em `pt-BR`.
- **Flash e mod-auth:**
  - o flash em `pt-BR`;
  - cada página e cada e-mail do mod-auth renderiza em `en`, idêntico ao de hoje, e em `pt-BR`.
- **Páginas de erro:**
  - status por status, em HTML e em JSON com `code`;
  - o template do app ganha;
  - a página que falha cai no HTML fixo;
  - o CSRF e o 421 em HTML com locale.
- **O gancho:** a função do app escolhe o locale, e o middleware do app que mexe na prop continua ganhando.
- **Completude:** as chaves do framework batem entre `en` e `pt-BR`.

## Etapas

0. **Esqueleto (eu).** O `Catalog`, o `Locale`, a assinatura do `t()`, o `Module::locales()`, o `ErrorInfo` e o
   `AppError::code()`, com `todo!()`.
1. **A, o motor.** A carga das camadas, a busca, o plural, o escape, a chave que falta, a checagem de boot, o
   gancho de locale, a prop e o `t()` do minijinja.
2. **B, os erros.** O `code`, o `ErrorInfo`, a camada das páginas, o template padrão e as respostas do CSRF e do 421.
3. **C, os textos.** A tabela de migração (literal de hoje → chave), os catálogos `en` e `pt-BR` do core e do
   mod-auth, a validação, o flash, as páginas e os e-mails do mod-auth, `works_for` e `too_many`.
4. **D, o resto.** O demo em `pt-BR`, o `docs/I18N.md` novo, as notas no MAIL.md e no AUTH.md, a skill, o CHANGELOG
   e o UPGRADING.

A e B correm em paralelo sobre o esqueleto. C começa quando a API do A estiver no esqueleto e usa o `t()` de verdade
quando o A entrar. Eu reviso a tradução `pt-BR` inteira.

## Pronto quando

- Um app com `app.locale: pt-BR` e sem nenhum catálogo próprio mostra o login, os e-mails, a validação, o flash e as
  páginas de erro do framework em português.
- O mesmo app sem `app.locale` mostra exatamente o inglês de hoje.
- O gate passa.
