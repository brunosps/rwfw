Status: ✅ pronto em 08/12/2026, na branch `feat/r13-precognition`; saiu na 0.1.0-alpha.12 (08/12/2026). A spec foi
aprovada no mesmo dia. Antes de escrevê-la, três escolhas foram feitas:

- a resposta é o JSON do protocolo do Laravel, e não turbo-stream;
- entra uma regra assíncrona, `check`, para o que consulta o banco;
- o corpo do pedido precognitivo fica escondido de quem não é `#[input]`.

O que mudou no caminho está em "Achados", no fim.

Item R13 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 3: um controller Stimulus pronto envia o form com
`Precognition: true` ao sair do campo; o rwfw roda só a validação da struct, devolve o erro do campo e não executa
o handler. O roadmap dizia "como turbo-stream"; a seção "Alternativas descartadas" explica a troca pelo JSON.

## O que acontece hoje

Lido no código do rwfw e dos apps em 08/12/2026.

1. **O erro só aparece depois do envio.** Desde o R12, um form com erro volta para a página com `errors` e `old`.
   O usuário só descobre o erro de um campo depois de enviar o form inteiro.
2. **O navegador cobre só o básico.** `required`, `type="email"` e `minlength` dão aviso na hora, mas não sabem
   das regras do servidor: "as senhas não conferem", "e-mail já cadastrado", "slug em uso", regra de negócio.
3. **O que consulta o banco vive no caso de uso.**
   - O `RegisterUserUseCase` do mod-auth confere "e-mail já cadastrado" e "as senhas não conferem" à mão.
   - Ele também chama `input.validate()` de novo, o que sobrou de antes do R12.
   - O `#[input]` só roda as regras do `validator`, que são síncronas e não veem o banco.
4. **Nenhum app tem validação ao vivo.** Não há `focusout`, `aria-invalid` nem chamada de validação por campo em
   JS no Coffrebox, no api-broker, no lettrebox, no neodrive nem no portal do clia. O Coffrebox valida o form
   inteiro no envio, por JS (`novalidate` e `data-action="submit->..."`).
5. **O componente `field` só mostra o erro do servidor.**
   - O `<p>` do erro existe só quando `errors[name]` veio na página.
   - A cor da borda é escolhida no template, também por `errors[name]`.
   - O lettrebox e o portal do clia têm cópias desse componente.
6. **O `app.css` é compilado e versionado.** O rwfw-app e os apps gerados recebem o `app.css` pronto, e o
   `rwfw dev` só recompila se o app tiver `.rwfw/bin/tailwindcss`. Uma classe nova no componente não tem CSS até
   alguém recompilar.

## O protocolo do Laravel

Conferido no código do `laravel/framework` 12.x e do cliente `laravel/precognition`:

- **Pedido:** header `Precognition: true`. O header opcional `Precognition-Validate-Only: nome,email` lista os campos
  a validar, separados por vírgula sem espaço; o cliente manda os campos já tocados.
- **Servidor:** roda o middleware da rota, resolve os parâmetros do controller (a autorização e a validação do
  `FormRequest` acontecem aí) e não executa o método do controller.
- **Válido:** `204 No Content` com `Precognition-Success: true`.
- **Inválido:** `422` com o JSON de erro de sempre, `{"errors": {"campo": ["mensagem"]}}`.
- **Toda resposta precognitiva:** `Precognition: true` e `Precognition` no `Vary`.
- **Rota sem o middleware:** o handler roda de verdade. O cliente JS só percebe depois, pela falta do header
  `Precognition: true`, e lança "Did not receive a Precognition response".
- **Quando o cliente valida:** no `change` ou no `blur`, com debounce de 1500 ms, e só os campos tocados.

O rwfw segue esse protocolo. Assim, um app com JS próprio, como o Coffrebox ou o neodrive, pode usá-lo sem o
controller do rwfw, e um cliente escrito para o Laravel funciona.

## Quem usa

- **lettrebox (16 forms HTML), portal do clia (18) e api-broker (11 no dashboard):** usam cópias do componente
  `field`. Ligam a validação ao vivo form por form, depois de passar o form para o `#[input]`.
- **Coffrebox e neodrive:** os forms são JSON por JS. Podem mandar `Precognition: true` do próprio JS e ler o
  204/422; não precisam do controller.
- **O próprio rwfw:**
  - o create e o edit de post do mod-blog;
  - o cadastro do mod-auth, que ganha "e-mail já cadastrado" e "as senhas não conferem" ao vivo;
  - o form do `rwfw generate scaffold`.

## O que muda

### 1. No template: `data-controller="precognition"` no form

```jinja
<form method="post" action="{{ route('/blog/posts') }}" data-controller="precognition">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-field name="title" label="Title" :value="old.title | default('')" />
  <x-field name="body" label="Content" type="textarea" :value="old.body | default('')" />
  <button type="submit">Create Post</button>
</form>
```

- **Opt-in por form.** O atributo liga a validação ao vivo. O handler do form precisa receber um `#[input]`; nada
  muda no Rust para isso.
- **Quando valida:**
  - ao sair (`focusout`) de um campo cujo valor mudou desde que a página abriu;
  - no `change` de `select`, `checkbox` e `radio`;
  - enquanto um campo mostra erro, também ao digitar nele, com espera de 400 ms, para o erro sumir assim que o
    usuário corrige.
- **O que valida:** os campos tocados, em `Precognition-Validate-Only`. Um campo que veio com erro do servidor
  (envio anterior, R12) conta como tocado. Os campos não tocados nunca mostram erro.
- **O que manda:** o form inteiro como `application/x-www-form-urlencoded`, igual ao envio, sem os campos de
  arquivo. Vai no método e na `action` do form, com `_method` no corpo (R06). Os headers são `Precognition: true`,
  `Precognition-Validate-Only`, `Accept: application/json` e `X-CSRF-Token`, este último tirado do
  `<meta name="csrf-token">`.
- **Um pedido por vez.** Um pedido novo cancela o anterior (`AbortController`).
- **Respostas:**
  - 204 com `Precognition-Success: true`: limpa o erro dos campos validados;
  - 422: mostra o erro de cada campo validado e limpa os validados que vieram sem erro;
  - outro status, ou erro de rede: não mexe em nada;
  - resposta sem `Precognition: true`: loga no console que a rota não respondeu como precognitiva e desliga
    o controller naquele form.
- **O envio não muda.** O submit segue o caminho do R12. O controller não bloqueia o envio.

### 2. O componente `field` sempre tem o lugar do erro

- O elemento do erro existe sempre e fica com `hidden` quando não há mensagem.
  - Ele leva `data-precognition-error-for="<nome do campo>"` e a mensagem num filho marcado.
  - O ícone fica fora da mensagem.
- O input ganha `aria-describedby` apontando para o erro e `aria-invalid="true"` quando há erro.
- **A borda muda sem CSS novo.** O input leva as classes do estado de erro e do estado normal em atributos
  (`data-invalid-class`, `data-valid-class`), as mesmas que o template já usa. O controller troca uma pela outra.
  As classes já estão no `app.css`, então nada precisa ser recompilado.
- **Form sem o componente.** Ele marca o próprio elemento do erro com `data-precognition-error-for` e põe a
  mensagem nele. Sem elemento marcado, o controller só alterna o `aria-invalid` do campo.

### 3. No servidor: o `#[input]` responde o pedido precognitivo

O extractor do `#[input]` (`rwfw_core::input::extract`) reconhece o pedido precognitivo e responde ele mesmo:

1. **Autoriza** como no envio. Negado: 401 ou 403 JSON, porque o pedido aceita JSON.
2. **Lê** o corpo como no envio. Um campo que não cabe no tipo vira erro daquele campo.
3. **Valida** com o `validator`.
4. **Roda o `check`** (item 4), se houver.
5. **Filtra** os erros pelos nomes de `Precognition-Validate-Only`, quando o header vem. Vale o nome exato ou o
   começo dele seguido de `.` ou `[`. Sem o header, valida tudo, como no Laravel.
6. **Responde sem chamar o handler.** O extractor devolve a resposta como rejeição, então o corpo do handler
   nunca roda:
   - sem erro: `204` com `Precognition: true`, `Precognition-Success: true`, `Vary: Precognition` e
     `Cache-Control: no-store`;
   - com erro: `422` `{"errors": {"campo": ["mensagem"]}}`, o mesmo corpo do R12, com `Precognition: true`,
     `Vary: Precognition` e `Cache-Control: no-store`. Essa resposta não leva a marca do R12, então nunca vira
     redirect de volta.

Os extractors que vêm antes do `#[input]` no handler rodam como sempre: `State`, `CurrentUser`, `Path` e as guardas
como a `RegistrationOpen`. Um `CurrentUser` sem login redireciona para o login; o controller recebe uma resposta
sem `Precognition: true` e não mexe em nada.

**Limite.** O serde para no primeiro valor que não cabe no tipo. Um campo fora da lista com valor inválido impede de
validar os outros: a resposta traz só o erro dele, e o controller limpa os campos tocados sem erro. O envio pega o
que faltou.

### 4. `check`: uma regra assíncrona no `#[input]`

```rust
#[rwfw_macros::input(authorize = anyone, check = email_is_free)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct RegisterUserInput {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(must_match(other = "password", message = "Passwords do not match"))]
    pub password_confirmation: String,
    // ..
}

async fn email_is_free(input: &RegisterUserInput, auth: &mut Authorize<'_>) -> Result<(), AppError> {
    let repo = UserRepository::new(auth.state().db.clone());
    if repo.find_by_email(&input.email).await.map_err(AppError::Internal)?.is_some() {
        return Err(AppError::Validation(HashMap::from([(
            "email".into(),
            vec!["Email already taken".into()],
        )])));
    }
    Ok(())
}
```

- **Assinatura.** `async fn(&Input, &mut Authorize<'_>) -> Result<(), AppError>`. O `Authorize` é o mesmo da regra
  de autorização: `user()`, `state()`, `path()`.
- **Erros.** `Err(AppError::Validation(..))` dá erros de campo; outro `AppError` responde como sempre, por exemplo
  500.
- **Quando roda.** Depois do `validate`, sempre que o corpo foi lido, no envio e ao vivo. Os erros dele se somam aos
  do `validate`, e um campo que já tem erro do `validate` mostra aquele primeiro. A fn recebe valores que podem
  ter falhado no `validate`, e não deve consultar o banco com um valor vazio.
- **No envio, o handler só roda com o `check` passando.** O caso de uso continua tratando a corrida: dois cadastros
  com o mesmo e-mail ao mesmo tempo passam os dois pelo `check`, e o banco (índice único) decide.
- **Custo.** Ao vivo, cada saída de campo roda o `check` inteiro, consulta incluída. Uma fn cara olha
  `auth.precognitive_fields()` para pular o que não foi pedido.
- **No trait.** O `Input` ganha um método `check`, que por padrão devolve `Ok(())`. O atributo escreve a chamada
  quando há `check = ...`.
- **Formas aceitas.** `check = caminho::da::fn`. Sem `check`, nada muda.

### 5. O corpo do pedido precognitivo só o `#[input]` lê

Um pedido precognitivo para uma rota sem `#[input]` executaria o handler de verdade. No Laravel é assim: o cliente
JS só acusa depois que o registro já foi criado. No rwfw, a cada saída de campo, um form ligado por engano a uma
rota com `Form<T>` criaria um registro.

- **A camada.** Uma camada do core, `precognition`, roda depois do `method_override` e antes do roteamento. Num
  pedido com `Precognition: true` e método POST, PUT, PATCH ou DELETE, ela:
  - lê o corpo, com o limite de 2 MB do CSRF e do `_method`;
  - guarda o corpo e o `Content-Type` numa extensão do pedido (`Precognitive`), com a lista de
    `Precognition-Validate-Only`;
  - deixa o pedido com corpo vazio e `Content-Type: application/x-rwfw-precognition`.
- **O efeito:**
  - o `#[input]` lê o corpo da extensão;
  - o `Form<T>` e o `Json<T>` do axum recusam o pedido com 415 antes do handler, então nada é gravado.
- **O aviso.** Na volta, a camada confere a resposta. Sem `Precognition: true` nela, a rota não respondeu como
  precognitiva, e a camada loga um erro com o método e o caminho: "a rota não usa `#[input]`; o form não deveria
  ter `data-controller="precognition"`".
- **O que ainda passa.** Um handler sem nenhum extractor de corpo roda. Um form que vale a pena validar tem campos,
  e um handler que não lê os campos dele é um erro à parte.
- **CSRF.** O controller manda o `X-CSRF-Token`. Sem ele, o CSRF não acha o `_csrf` no corpo escondido e responde
  403, que é a resposta certa para um pedido sem token.

### 6. Camada das props compartilhadas e flash

- O pedido precognitivo não consome a linha da `rwfw_flash`, como o prefetch no R12. A linha fica para a próxima
  página.
- Não guarda `old` e não grava flash.
- Não vira redirect de volta: a resposta precognitiva não leva a marca do R12.

### 7. Páginas e geradores do rwfw

- **mod-blog:** o create e o edit de post ligam `data-controller="precognition"`.
- **mod-auth, cadastro:**
  - o form liga a validação ao vivo;
  - o `RegisterUserInput` ganha `must_match` na confirmação da senha e `check = email_is_free`;
  - o caso de uso perde o `validate()` repetido e a conferência da senha, e mantém a do e-mail para a corrida.
  - O login não liga: só validaria o formato do e-mail, que o `type="email"` já cobre.
- **Componente `field`:** o do rwfw-app, que o `rwfw new` copia, passa a ter o lugar do erro e os atributos do
  item 2.
- **`rwfw generate scaffold`:** o form gerado liga a validação ao vivo, porque o input gerado já é `#[input]` com
  `not_blank`.
- **Exemplos blog e shop do `rwfw new`:** não ligam. As regras deles moram no caso de uso, e a validação ao vivo
  não mostraria nada. Passam a mostrar quando as regras forem para o input.
- **Controller:** `web/assets/precognition.js` no rwfw-app, registrado no `boot.js` como `precognition`. O
  `rwfw new` o copia como copia o `poll.js`.

### 8. Guia, skill e agentes

- **`docs/FRONTEND.md`:** subseção "Live validation" em "Forms & validation": o atributo, quando valida, o
  protocolo para quem usa JS próprio, o `check`, a camada e o limite do serde.
- **`docs/AUTH.md`:** o `check` ao lado do `authorize`.
- **Skill `rwfw-frontend`:** "um form com `#[input]` pode ligar a validação ao vivo; nunca num handler sem
  `#[input]`".
- **CHANGELOG e UPGRADING.**

## Onde o código mora

- `crates/rwfw-core/src/precognition.rs` (novo): a camada, a extensão `Precognitive`, a leitura do
  `Precognition-Validate-Only`, a resposta 204 ou 422 e o log.
- `crates/rwfw-core/src/input.rs`: o caminho precognitivo do `extract`, o `check` no trait `Input` e
  `Authorize::precognitive_fields`.
- `crates/rwfw-macros/src/input.rs`: a chave `check = ...`.
- `crates/rwfw-core/src/app.rs`: a camada no lugar certo, dentro do `method_override`.
- `crates/rwfw-core/src/view/shared.rs`: pular flash, `old` e corpo no pedido precognitivo.
- `crates/rwfw-app/web/assets/precognition.js` (novo), `boot.js` e `components/field/index.html.j2`.
- Módulos blog e auth.
- `rwfw-cli`: o template do form do scaffold e o link de `precognition.js` em `template-assets`.

## Alternativas descartadas

- **Turbo-stream com o bloco do campo (R03).** Seria o servidor desenhando o campo com o erro. Mas o pedido vai para
  a rota do POST, que não sabe qual template e qual bloco a página usa. É a mesma razão pela qual o R12 não
  re-renderiza no erro.
- **Turbo-stream só com o texto.** O controller ainda teria de mostrar e esconder o erro, trocar a borda e marcar o
  `aria-invalid`. Daria o mesmo trabalho que o JSON, sem servir a quem usa JS próprio, e a API ainda precisaria do
  422 JSON.
- **Middleware por rota, como o `HandlePrecognitiveRequests`.** Seria uma segunda marca, além do `#[input]`, para
  esquecer. O `#[input]` já diz que a rota sabe responder.
- **Só avisar, como o Laravel.** O handler roda e grava antes do aviso. Esconder o corpo custa uma camada e impede o
  caso comum.
- **Validar a cada tecla.** Seriam muitos pedidos e mostraria erro antes de o usuário terminar de digitar. O
  Laravel valida no `change` e no `blur`. Aqui, digitar só valida enquanto o campo já mostra erro.
- **Validar os campos não tocados.** Mostraria erro em campo que o usuário nem viu.
- **Regra de banco no `validator` (`custom` com contexto).** As funções do `validator` são síncronas e não recebem o
  estado do app.
- **`check` só ao vivo.** Seriam duas regras para manter: uma no `check`, outra no caso de uso. No envio, o `check`
  também roda, e o caso de uso só trata a corrida.

## Fora do R13

- **Arquivos.** O controller não manda campo de arquivo; upload é o R27.
- **Validar campos não tocados de propósito**, como um passo de um wizard: o `only` do Laravel fica para quando
  um app pedir.
- **Coringas** como `users.*.email`: o `serde_html_form` não lê campo aninhado.
- **Tradução das mensagens:** a mesma situação do R12.
- **Limite de pedidos por usuário** para o `check` caro: o rate limit de `/auth/*` já cobre o cadastro.
- **Converter os forms dos apps:** entra nos avisos da release.

## Release

Nada quebra:

- sem `data-controller="precognition"`, nenhum pedido precognitivo sai;
- a camada só age com o header;
- o `check` é opcional.

O pedido com `Precognition: true` que hoje rodaria o handler passa a ser recusado (415) nas rotas com `Form<T>` ou
`Json<T>`. Nenhum cliente manda esse header hoje.

**Para um app existente ligar:**

1. copiar o `web/assets/precognition.js` e registrar no `boot.js`;
2. atualizar a cópia do componente `field`;
3. pôr o atributo no form.

O UPGRADING traz os trechos.

**Avisos aos apps, pela inbox do ai-memory:**

- lettrebox, portal do clia e api-broker: como ligar num form já passado para o `#[input]`, e o `check` para "já
  cadastrado";
- Coffrebox e neodrive: o protocolo, para quem quiser usar do próprio JS.

## Testes

**Core, unitários:**

- leitura do `Precognition-Validate-Only`: vazio, espaços, nome repetido;
- filtro pelo nome exato e pelo começo com `.` ou `[`;
- respostas: 204 com os quatro headers e 422 com o corpo do R12 e os headers;
- a camada:
  - esconde o corpo e troca o `Content-Type`;
  - só age com o header e nos métodos com corpo;
  - respeita o limite de 2 MB.

**Integração** (`rwfw-core/tests/input.rs` e `rwfw-app`):

- POST precognitivo válido em `/blog/posts`: 204 e nenhum post criado;
- inválido: 422 só com os campos pedidos, sem post e sem redirect;
- sem permissão: 403 antes de ler o corpo;
- rota com `Form<T>` recebendo pedido precognitivo: 415, handler não roda e o log aparece;
- `check`:
  - "e-mail já cadastrado" ao vivo e no envio;
  - os erros se somam aos do `validate`;
  - outro `AppError` passa adiante;
- o pedido precognitivo não consome a linha da `rwfw_flash` nem grava `old`;
- o envio normal de um form com o atributo continua igual (R12).

**Macro (trybuild):**

- `check = fn` compila com e sem `authorize` de fn própria;
- `check` sem valor não compila;
- uma chave desconhecida continua não compilando.

**e2e (chromiumoxide, CSP estrita):**

- criar post, apagar o título e sair do campo: o erro aparece sem reload e o input fica `aria-invalid`;
- digitar o título: o erro some sem sair do campo;
- campo não tocado nunca mostra erro;
- nenhum post é criado pelas saídas de campo; o envio cria um;
- cadastro com e-mail já usado: "Email already taken" aparece ao sair do campo.

**Geradores:** o scaffold gerado compila com o form ligado, e o smoke passa.

**Gate:** SQLite, Postgres, e2e, smoke, clippy sem aviso novo nos arquivos mexidos, `cargo fmt --check`.

## Pronto quando

- Um form com `data-controller="precognition"` mostra e limpa o erro de cada campo tocado sem recarregar e sem
  executar o handler.
- O servidor responde no protocolo do Laravel (204 e `Precognition-Success`, 422 JSON, `Precognition` e `Vary`).
- O `check` assíncrono roda no envio e ao vivo.
- Um pedido precognitivo nunca chega a um `Form<T>` ou `Json<T>`, e a rota sem `#[input]` aparece no log.
- O blog, o cadastro, o componente `field` e o scaffold usam a validação ao vivo.
- O guia, a skill, o CHANGELOG, o UPGRADING e o ROADMAP estão atualizados.
- O gate passa.

## Achados

1. **A camada ficou dentro do CSRF.**
   - O que muda em relação ao item 5: o CSRF lê o `_csrf` do corpo verdadeiro antes de a camada escondê-lo, e
     um pedido JSON continua isento.
   - O `X-CSRF-Token` deixou de ser obrigatório no pedido precognitivo. O controller manda o header assim mesmo.
   - Fora do CSRF, um app com JS próprio que manda JSON passaria a levar 403.
   - A camada continua antes das props compartilhadas e das rotas.
2. **O "ao sair do campo" é o evento `change`, não o `focusout`.**
   - Num campo de texto, o `change` dispara na saída só quando o valor mudou desde o foco. É o "tocado" do
     cliente do Laravel.
   - Passar pelo campo com Tab sem digitar não valida nada.
   - Select, checkbox e radio disparam o `change` na hora.
3. **`Authorize::precognitive_fields()` virou `Authorize::validates(campo)`.** O `check` só precisa saber se
   deve olhar um campo. `validates` responde isso direto e é verdadeiro fora da validação ao vivo.
4. **O lugar do erro é um `div` sem classe de `display`.**
   - O `[hidden]` do preflight do Tailwind tem a mesma especificidade de `.flex` e vem antes, então perde.
   - No `<x-field>`, o `div` marcado leva o `hidden`, e o `<p class="flex ...">` fica dentro dele.
   - O guia avisa quem marca o próprio elemento.
5. **Redirects não desligam o controller.**
   - O controller pede com `redirect: "manual"`, então uma sessão vencida (redirect para o login) chega como
     resposta opaca e é ignorada.
   - O controller só se desliga quando a resposta é 2xx ou 415 sem `Precognition: true`.
   - Na mesma linha, o log do servidor ignora o redirect para `/auth/login`, 401, 403 e erros 5xx.
6. **O cadastro só consulta o banco com e-mail bem formado.** O `email_is_free` pula o e-mail que o
   `validator` recusaria (`ValidateEmail`) e o e-mail fora de `Precognition-Validate-Only`. Assim, digitar o
   nome não consulta a tabela de usuários.
7. **No scaffold, a borda de erro é `border-rose-300`.** O `app.css` compilado não tem `border-red-*`.
   - O scaffold troca entre `border-gray-300` e `border-rose-300`, que estão no `app.css`.
   - Fora do R13: o `focus:border-blue-500` que o scaffold já usava também não está no `app.css`, então o
     foco do form gerado não muda a borda.
8. **O rate limit de `/auth/*` conta a validação ao vivo do cadastro.**
   - O limite é opcional, e o padrão é 10 pedidos por minuto por cliente.
   - Ele conta todo pedido a `/auth/*`, inclusive o GET da página.
   - Um cadastro de quatro campos gasta uns seis pedidos, e mais quando o usuário corrige campos. Com o limite
     ligado, o envio pode levar 429.
   - O AUTH.md avisa e dá as duas saídas: aumentar `max_requests` ou tirar o atributo do template de cadastro
     do app.

