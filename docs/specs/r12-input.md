# R12 — `#[input]`: validação, autorização obrigatória e erro de formulário que volta para a página

Status: ✅ pronto em 08/12/2026, na branch `feat/r12-input`; saiu na 0.1.0-alpha.11 (08/12/2026). A spec foi
aprovada no mesmo dia. Na aprovação, a URL de volta ficou com o `_back` e o `Referer`, sem gravar a URL anterior a
cada página (item 3). A 0.1.0-alpha.10 saiu antes, com o R03 ao R11a. O que mudou no caminho está em "Achados", no fim.

Item R12 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 3:

- `#[rwfw::input(authorize = ...)]` na struct. Ela valida e **exige autorização declarada** (`anyone`,
  `authenticated`, permissão RBAC ou fn). Sem autorização, não compila.
- O handler só recebe input válido e autorizado.
- Erro em HTML faz redirect back, com `errors` e `old` guardados na sessão. API recebe 422 JSON.

## O que acontece hoje

Lido no código do rwfw e de cinco apps (Coffrebox, api-broker, lettrebox, neodrive server e clia portal) em
08/12/2026.

1. **A validação é chamada à mão, no caso de uso.**
   - O input deriva `Validate` (crate `validator` 0.20).
   - O caso de uso chama `input.validate().map_err(into_app_error)?`.
   - O handler recebe `Form<T>` do axum, que não valida nada.
2. **A autorização é chamada à mão, no handler.** O handler pede `user: CurrentUser` e testa
   `user.can("blog.posts.update")`. Nada obriga a isso: um handler que esquece o teste compila e responde.
3. **O handler re-renderiza o formulário com erro.**
   - Cada handler casa `Err(AppError::Validation(errors))` e chama `v.render_status(422, template, ..)` com
     `errors` e `old`.
   - O `old` é montado campo a campo.
   - O `rwfw generate scaffold` e os exemplos do `rwfw new` geram esse padrão.

   Por isso o handler do POST precisa saber o template e os dados da página do GET. O lettrebox
   re-renderiza a página de membros com `"members": []`, e a lista some da página quando há erro.
4. **Um `AppError::Validation` que escapa do handler vira JSON.** Um handler HTML que só faz `?` mostra
   `{"errors": {...}}` cru ao usuário, com 422.
5. **O flash vai num cookie sem assinatura.**
   - `RedirectExt::with_success`, `with_error` e `with_info` gravam o cookie `rwfw_flash` (JSON em hex,
     60 s).
   - Esse cookie não serve para `old`: tem limite de 4 KB e não pode carregar senha.
6. **O cookie `rwfw_errors` só é lido.** O `shared_props_middleware` lê `rwfw_errors` e expõe o conteúdo em
   `errors`, mas nada no rwfw grava esse cookie. É resto do Inertia.
7. **Não há sessão para quem não entrou.**
   - A única sessão do rwfw é a `auth_sessions`, criada no login.
   - O login e o cadastro são postados por quem ainda não tem sessão.
8. **O `Form<T>` não aceita campo repetido nem diz qual campo falhou.**
   - O axum usa `serde_urlencoded`, então `tags=a&tags=b` não vira `Vec<String>`.
   - Um campo com tipo errado (`price=abc`) derruba o form inteiro. A resposta é um 422 em texto puro
     ("Failed to deserialize form body"), sem o nome do campo.

**Nos apps:**

- **Volume.** Há cerca de 62 handlers de formulário HTML e 39 de JSON. Nenhum usa o `validator` nem o flash
  do rwfw.
- **Como respondem ao erro:**
  - cerca de 41 re-renderizam com 422 e uma mensagem só (`error` ou `form_error`);
  - cerca de 8 devolvem só o status, e o usuário vê tela em branco;
  - só 5 preenchem o form de volta;
  - só 2 (o blog do clia) dão erro por campo.

  O componente `field` do lettrebox espera `errors[name]`, que nenhum handler preenche.
- **Autorização misturada com validação.**
  - No clia, a falta de permissão vira 422 com `form_error`, e o e-mail do convite é validado antes de
    checar a permissão.
  - No lettrebox, a troca de papel responde 403 para qualquer erro, inclusive de validação.
- **Ninguém usa flash.** Os apps põem flags na URL (`?salvo=sim`, `?language_error=1`).
- **Dados sensíveis.** O api-broker recebe CPF e CNPJ e não loga form nem query (`policy.rs`). Um `old`
  guardado no servidor precisa deixar esses campos de fora.

## Quem usa

- **lettrebox (16 forms HTML) e clia portal (18):** são os que mais ganham. Deixam de remontar a página no erro
  e passam a manter o que o usuário digitou.
- **api-broker (11 forms no dashboard):** tem o mesmo ganho. O `salvar_teto` re-renderiza de propósito para
  manter o id de intenção, e uma nova tentativa não aplica a mudança duas vezes. Ele pode continuar assim,
  porque o `render_status` não muda, ou passar a ler `old.intent`.
- **Coffrebox e neodrive:** os forms deles são JSON enviado por JavaScript. O 422 JSON é o que já fazem. Ganham
  o `authorize` obrigatório.
- **O próprio rwfw:** mod-blog, mod-auth (login e cadastro), `rwfw generate scaffold` e os exemplos blog e shop
  do `rwfw new`.

## O que muda

### 1. `#[input]` na struct

```rust
use rwfw_macros::input;

#[input(authorize = can("blog.posts.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct CreatePostInput {
    #[validate(length(min = 1, max = 200, message = "Title is required"))]
    pub title: String,
    #[validate(length(min = 10, message = "Body must be at least 10 characters"))]
    pub body: String,
}

/// POST /blog/posts
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    input: CreatePostInput,
) -> Result<Response, AppError> {
    let output = CreatePostUseCase.execute(&repo, user.id, input).await?;
    Ok(Redirect::to(&route!("/blog/posts/{id}", id = output.post.id)).into_response())
}
```

- **O handler pede a struct direto.** O atributo implementa `FromRequest` para a própria struct, então o
  handler pede `input: CreatePostInput`, sem `Form(..)` em volta. Como todo `FromRequest`, ele vai por último
  na lista de argumentos.
- **O `authorize` é obrigatório.** Sem ele, o erro de compilação lista as formas aceitas:
  - `anyone`: qualquer um, mesmo sem login (login, cadastro, contato);
  - `authenticated`: precisa de usuário logado;
  - `can("perm")`: precisa da permissão RBAC; o admin passa, como em `CurrentUser::can`;
  - `caminho::da::fn`: para regra sobre o recurso, com a assinatura
    `async fn(auth: &mut Authorize<'_>) -> Result<bool, AppError>`. O `Authorize` dá `user()`, `state()` e
    `path::<T>()` (os parâmetros da rota).

  ```rust
  async fn owns_post(auth: &mut Authorize<'_>) -> Result<bool, AppError> {
      let Some(user) = auth.user() else { return Ok(false) };
      let id: i32 = auth.path().await?;
      let repo = PostRepository::new(auth.state().db.clone());
      Ok(repo.find_by_id(id).await?.is_some_and(|post| post.author_id == user.id))
  }
  ```
- **Os derives continuam com o app.** O app escreve `derive(Deserialize, Validate)`, e o atributo não
  acrescenta derives. O derive do `validator` gera caminhos `::validator::`, que precisam existir no crate do
  app.
- **O nome é `rwfw_macros::input`.** O roadmap escreve `#[rwfw::input]`, mas não existe crate `rwfw`. O
  atributo fica em `rwfw_macros`, ao lado de `route!`.
- **O R13 aproveita as etapas.** O trait `Input`, que o atributo implementa, separa autorizar, ler e validar.
  Assim o R13 consegue rodar só a validação.

### 2. A ordem: autoriza, lê, valida

1. **Autoriza, antes de ler o corpo.**
   - Se falta usuário e a forma exige um: um pedido HTML vai para `/auth/login?return_to=<URL de volta>`, e
     uma API recebe 401 JSON.
   - Se o usuário não tem permissão, ou a fn devolve `false`: 403, a resposta de `AppError::Forbidden` de hoje.
2. **Lê o corpo** conforme o `Content-Type`:
   - form (`application/x-www-form-urlencoded`) com o `serde_html_form`, que aceita campo repetido em
     `Vec<T>`;
   - JSON com o `serde_json`;
   - outro tipo dá 415. Multipart é o R27.

   Um erro de desserialização vira erro do campo, via `serde_path_to_error`, que o axum já usa:
   - tipo errado dá "Invalid value for {campo}", a mesma mensagem de `into_app_error`;
   - campo ausente dá "The {campo} field is required.";
   - sem campo identificável, a resposta é 400.
3. **Valida** com `Validate::validate`. Uma falha vira `AppError::Validation`.

Autorizar antes de validar é a ordem do `FormRequest` do Laravel. Quem não pode fazer a ação não descobre as
regras do form.

A fn de autorização não recebe o input. Uma regra que depende do corpo, como "quem pode dar o papel owner",
fica no caso de uso, que devolve `AppError::Forbidden`.

### 3. `AppError::Validation` num formulário HTML volta para a página

Vale para o erro do `#[input]` e também para o erro que o handler ou o caso de uso devolve depois, como "e-mail
já cadastrado" ou "senha errada". É o `ValidationException` do Laravel.

- A resposta de `AppError::Validation` leva uma marca numa extensão da resposta. O corpo continua o 422 JSON
  de hoje.
- A camada das props compartilhadas vê a marca. Se o pedido é um formulário HTML, ela troca a resposta por
  `303 See Other` para a URL de volta e guarda `errors` e `old` para a próxima página.
- Um pedido é formulário HTML quando:
  - o método não é GET nem HEAD;
  - o corpo é form (urlencoded ou multipart);
  - o `Accept` não pede JSON;
  - o caminho está fora de `/api/`.

  O resto (JSON no corpo, `Accept: application/json`, `/api/*`) fica com o 422 JSON de hoje:
  `{"errors": {"campo": ["mensagem", ...]}}`.
- Um handler que re-renderiza com `render_status` continua funcionando, porque a resposta dele não leva a
  marca.

**A URL de volta**, nesta ordem:

1. o campo `_back` do form, se for um caminho local: começa com `/`, sem `//` nem `://`. É a mesma regra do
   `return_to` do login;
2. o `Referer`, se for da mesma origem, isto é, do host do pedido ou do `app_url`;
3. `/`.

O `Referer` costuma estar lá:

- o rwfw manda `Referrer-Policy: strict-origin-when-cross-origin` por padrão;
- o Turbo põe a página atual como referrer do fetch.

O `_back` serve para um form dentro de frame lazy e para um app que configurou `no-referrer`.

**Com o Turbo:**

- O 303 para a mesma URL vira uma visita `replace` (`#getDefaultAction` no Turbo 8.0.13).
- Com o layout do R04 (`turbo-refresh-method=morph`, `turbo-refresh-scroll=preserve`), essa visita é um
  refresh por morph. A página volta com os erros, no mesmo ponto da rolagem, sem pular para o topo.
- Num form dentro de `<turbo-frame>`, o GET da volta leva o header `Turbo-Frame`, e o R03 responde só o bloco.

### 4. Onde `errors`, `old` e o flash ficam: a tabela `rwfw_flash`

- **Tabela do core.** A `rwfw_flash` tem `id` (o SHA-256 do token), `data` (JSON) e `expires_at`.
  - Ela vem de uma migration do próprio core, módulo `rwfw`, que roda antes das dos módulos, em SQLite e
    Postgres.
  - O banco guarda só o hash do token, como as sessões desde o S01.
- **Cookie.** O cookie `rwfw_flash` passa a levar só um token aleatório (HttpOnly, SameSite=Lax, 5 minutos).
- **O que a tabela resolve:**
  - serve quem não entrou (login, cadastro);
  - não tem o limite de 4 KB;
  - funciona com mais de uma instância.
- **Leitura única.** A próxima página lê a linha e apaga. Não consomem a linha:
  - o prefetch do Turbo (`X-Sec-Purpose: prefetch`);
  - `/assets`, `/vendor`, `/__rwfw/` e `/health`.

  As linhas vencidas são apagadas a cada gravação.
- **Custo.** Só um pedido com o cookie consulta a tabela, e a página comum não ganha consulta.
- **Flash.** `with_success`, `with_error` e `with_info` gravam na mesma tabela, e a API deles não muda. O
  leitor morto de `rwfw_errors` sai.
- **Sem a tabela.** Um app que atualizou e não rodou o `migrate`:
  - o boot loga um erro com o comando que falta;
  - o erro de form cai no 422 JSON de hoje;
  - o flash se perde, com log.

### 5. O que vai em `old`

- **O que entra.** Os campos do corpo form como chegaram, em texto; um campo repetido vira lista.
  - A mesma camada os lê antes do handler, até 2 MB, o limite do axum e do CSRF.
  - Um handler com `Form<T>` também ganha o `old`, sem `#[input]`.
- **O que nunca entra:**
  - `_csrf`, `_method` e `_back`;
  - qualquer campo com `password` no nome;
  - os nomes listados em `forms.secret_fields` na config, como `secret_fields: [cpf, cnpj]` no api-broker.
- **Teto de 64 KB.** Acima disso, os valores mais longos ficam de fora, e o log diz quais.
- **Corpo multipart.** O `errors` volta, o `old` não. Upload é o R27.

### 6. Nos templates

- O `errors` continua `{campo: primeira mensagem}`.
- O `old` vira prop compartilhada, `{}` quando não há nada.
- São os mesmos nomes que os handlers passam hoje. Um template sobrescrito que usa `old.email` e
  `errors.email` continua funcionando.
- Num form de edição, use `{{ old.title | default(post.title) }}`. O `default` só troca o que não veio, então
  um campo que o usuário apagou volta vazio, do jeito que ele deixou.

### 7. Páginas e geradores do rwfw

- **mod-blog.** O create e o update passam a usar `#[input(authorize = can(..))]`. Os handlers perdem o `match`
  do 422 e o teste de permissão.
- **mod-auth.** O login e o cadastro usam `authorize = anyone`. "Senha errada" e "e-mail já cadastrado" voltam
  pelo mesmo caminho: o e-mail fica no form, a senha não.
- **Geradores.** `rwfw generate scaffold` e os exemplos blog e shop do `rwfw new` geram o padrão novo.

### 8. Guia, skill e agentes

- **`docs/FRONTEND.md`:** a seção "Forms & validation" é reescrita (`#[input]`, a ordem, a volta, `old`,
  `_back`, `secret_fields`, API).
- **`docs/AUTH.md`:** ganha o `authorize` ao lado de `CurrentUser` e `require_permission`.
- **Também:** SKILL.md e CHANGELOG.

## Onde o código mora

- `crates/rwfw-macros/src/input.rs` (novo): o atributo e o erro de compilação sem `authorize`.
- `crates/rwfw-core/src/input.rs` (novo): o trait `Input`, o `Authorize`, a leitura do corpo e os erros de
  campo.
- `crates/rwfw-core/src/flash.rs` (novo): a tabela, o token, a leitura e a gravação, o filtro do `old` e a URL
  de volta.
- `crates/rwfw-core/src/migrations/` (novo): a migration da `rwfw_flash`, em SQLite e Postgres. O
  `migration.rs` roda as do core primeiro.
- Arquivos alterados no core: `view/shared.rs`, `view/redirect.rs`, `error.rs` e `config.rs`.
- Módulos blog e auth.
- No `rwfw-cli`: `generate.rs`, `new_app/blog.rs` e `new_app/shop.rs`.

## Alternativas descartadas

- **Re-renderizar com 422 automaticamente.** O extractor teria de saber o template e os dados da página do
  GET, que é o problema de hoje (a lista de membros do lettrebox). O redirect reaproveita o handler do GET.
  Foi a decisão da rodada 3.
- **Cookie cifrado para `errors` e `old`.** Esbarra nos 4 KB: o texto de um `textarea` não cabe.
- **Guardar na `auth_sessions`.** Ela só existe depois do login, e o login e o cadastro são postados sem
  sessão.
- **Memória do processo.** Quebra com duas instâncias e no restart.
- **Validar antes de autorizar.** Mostra as regras do form a quem não pode usá-lo. É o caso do convite no clia.
- **`authorize` opcional, com `authenticated` como padrão.** A decisão foi "sem ela não compila". Escrever
  `anyone` deixa o form público à vista na revisão.
- **Um envelope `Valid<T>`.** Alonga a assinatura do handler, e `input: CreatePostInput` já diz tudo.
- **A fn de autorização recebendo o input.** Obrigaria a ler o corpo antes de autorizar. A regra de recurso
  precisa dos parâmetros da rota, não do corpo.
- **Gravar a URL anterior na sessão a cada página, como o Laravel.** Custaria uma escrita no banco a cada
  página vista, mesmo para quem nunca posta um form. O `Referer` e o `_back` cobrem os casos.

## Fora do R12

- Validação ao vivo (Precognition): é o R13.
- `old` de multipart e upload: é o R27.
- Validação de query string em GET: o `Query<T>` continua como está.
- Tradução das mensagens de validação: o Coffrebox traduz com o i18n dele, e o `message` do `validator` é
  fixo. Quem traduz devolve `AppError::Validation` montado no caso de uso.
- Páginas HTML de erro 403 e 404: o `AppError` continua respondendo JSON.
- Um crate guarda-chuva `rwfw`, para escrever `#[rwfw::input]`.
- Guardar o que foi digitado quando a sessão expira no meio do form e o usuário passa pelo login.
- Converter os handlers dos apps: entra nos avisos da release.

## Release

O R12 muda comportamento de três formas:

- **Num formulário HTML, `AppError::Validation` vira 303 de volta.** Antes, o usuário via 422 JSON cru. O
  levantamento não achou app que deixe esse erro escapar de um handler HTML: o blog do clia casa o erro e
  re-renderiza, e isso não muda.
- **O flash passa para a tabela `rwfw_flash`.** O app precisa rodar o `migrate` depois de atualizar.
- **O cookie `rwfw_errors` deixa de ser lido.** Nada o gravava.

Também entram:

- a prop compartilhada `old`;
- a config `forms.secret_fields`;
- o `#[input]`.

Os templates sobrescritos de login e cadastro continuam funcionando.

**Avisos aos apps, pela inbox do ai-memory:**

- lettrebox, clia portal e api-broker: como migrar um form por vez;
- api-broker: pôr os campos de documento em `forms.secret_fields`;
- Coffrebox e neodrive: nada obrigatório.

## Testes

**Core, unitários:**

- `authorize`:
  - `anyone`;
  - `authenticated` sem usuário: login com `return_to` em HTML, 401 em API;
  - `can` sem a permissão dá 403;
  - o admin passa;
  - a fn com `false` dá 403;
  - a fn lê o parâmetro da rota.
- Corpo:
  - form e JSON;
  - `Vec` por campo repetido;
  - tipo errado e campo ausente viram erro do campo;
  - 415 para outro tipo;
  - 400 sem campo identificável.
- URL de volta:
  - a ordem `_back`, `Referer`, `/`;
  - recusa `//evil.com`, `https://evil.com/x` e `Referer` de outra origem.
- Pedido HTML ou JSON: o `Accept` do Turbo conta como HTML; `Accept: application/json`, corpo JSON e `/api/`
  contam como JSON.
- `old`:
  - nunca guarda `_csrf`, `_method`, `_back`, `password`, `password_confirmation` nem `current_password`;
  - nunca guarda um nome configurado;
  - respeita o teto de 64 KB.
- Tabela:
  - ida e volta;
  - lida uma vez só;
  - o prefetch não consome;
  - uma linha vencida não aparece;
  - o cookie leva só o token, e a tabela só o hash;
  - roda em SQLite e Postgres.

**Macro (trybuild):**

- sem `authorize`, não compila, com a mensagem que lista as formas;
- uma forma desconhecida não compila;
- as quatro formas compilam.

**Integração, com mod-blog e mod-auth no `rwfw-app`:**

- POST inválido dá 303 para o `Referer`;
- o GET seguinte traz `errors` e `old.title`, e o GET depois dele não traz;
- login com senha errada: o e-mail volta, e a senha não aparece na tabela;
- corpo JSON e `/api/*` dão 422 JSON;
- um handler com `render_status` não muda;
- `with_success` vai e volta pela tabela.

**e2e (chromiumoxide):**

- criar post vazio: a URL fica a mesma, o erro aparece e o título digitado continua;
- numa página alta, a rolagem não volta ao topo;
- login com senha errada: o e-mail fica e a senha esvazia.

**Geradores:**

- o app do `rwfw generate scaffold` e os exemplos blog e shop compilam e passam nos testes deles;
- o smoke do template passa.

**Gate:** SQLite, Postgres, e2e, smoke, clippy sem aviso novo nos arquivos mexidos, `cargo fmt --check`.

## Pronto quando

- O `#[input]` exige `authorize`, autoriza, lê e valida, nessa ordem.
- O erro de formulário HTML volta para a página com `errors` e `old`, e a API recebe 422 JSON.
- O flash, os `errors` e o `old` passam pela `rwfw_flash`, sem senha nem campo configurado.
- O mod-blog, o mod-auth e os geradores usam o padrão novo.
- O guia, a skill, o CHANGELOG e o ROADMAP estão atualizados.
- O gate passa.

## Achados

1. **O `POST /blog/posts` não checava `blog.posts.create`.** Qualquer usuário logado criava post. O
   `#[input(authorize = can("blog.posts.create"))]` fecha isso, e o CHANGELOG lista como correção.
2. **Valor vazio vira `None`.** O `serde_html_form` entrega `None` para `campo=` quando o campo é `Option<T>`,
   como o `ConvertEmptyStringsToNull` do Laravel; um `String` continua `""`. A regra do `validator` num
   `Option` só roda no `Some`, então o update do blog ganhou `required(..)` para recusar o título apagado.
   No shop, `category_id=` (sem categoria) passou a funcionar: o `Form<T>` do axum recusava o form inteiro.
3. **Uma prop `old` ou `errors` do handler substitui a compartilhada.** O GET do cadastro passava `old.email`
   (o e-mail vindo do login) e apagava o `old` do erro; passou a mandar `email`. O GET do checkout do shop
   mandava `"old": null` e perdeu essa linha. O guia e o UPGRADING avisam.
4. **`Authorize::path` é `async`**, porque o `Path` do axum é um extractor async. O exemplo do item 1 ficou
   `auth.path().await?`.
5. **Login e cadastro desligados.** A primeira versão punha o teste do `auth.password_login` e do
   `auth.registration` na regra do `authorize`, que só sabe responder com `AppError`: o 404 ganhou corpo JSON
   ("Password login is off") e deixou de parecer uma rota que não existe. Os testes `PasswordLoginOn` e
   `RegistrationOpen` viraram extractors que vêm antes do input e respondem 404 vazio, e os inputs ficaram com
   `authorize = anyone`, como o item 7 pedia.
6. **Página que recarrega perde os erros.** O login e o cadastro têm `turbo-visit-control: reload` (R04). Com
   o Turbo, o fetch segue o 303, lê a linha da `rwfw_flash` e apaga, e o reload que vem depois mostra a página
   sem erro e sem o e-mail. O e2e pegou. Os dois forms postam com `data-turbo="false"`, e o guia diz que um
   form numa página assim faz o mesmo.
7. **O `Content-Length` nem sempre vem.** Um pedido montado em teste, sem o header, deixava o `old` e o `_back`
   vazios. A camada usa o `size_hint` do corpo para decidir se lê o form.
8. **O flash depende da camada e da tabela.** O `with_success` e os outros só marcam a resposta; quem grava é a
   camada das props compartilhadas. Uma rota fora dela, ou um app sem a tabela, perde a mensagem (com log).
9. **Os templates do `.rwfw/templates` eram cópias.** O `rwfw new` escrevia use cases e repository de uma cópia
   própria das constantes do `generate`, e o smoke gerou um scaffold com a rota nova e a use case antiga. Agora
   as duas saem da mesma constante.
10. **O smoke não gera o shop.** O `scripts/smoke-template.sh` cria só o exemplo blog. O shop foi gerado e
    testado à mão em Postgres: checkout com erro (volta com o nome digitado e limpa no reload), produto novo e
    edição com erro (checkbox como foi enviado), carrinho com quantidade inválida e visitante no admin (vai
    para o login com `return_to`).
11. **Checkbox desmarcado não vem no form.** Depois de um envio com erro, `old.featured | default(product.featured)`
    voltaria a marcar o que o usuário desmarcou. O scaffold e o shop leem o `old` só quando ele não está vazio
    (`if old`).
12. **Fora do R12, achado no caminho:** o `TEMPLATE_CONTRACT.md` e o `CLI_CONTRACT.md` dizem que o scaffold
    redireciona com flash depois de criar, editar e apagar, e o scaffold nunca fez isso.
