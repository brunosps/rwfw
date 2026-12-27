# R35: tokens de API com escopo

Status: **aprovada pelo Bruno em 25/12/2026**. Sai na alpha.36, numa versão só. Depende do R17 (tenant), do R21 (limites),
do R24 (eventos) e do R33 (autorização por recurso), todos prontos. A spec é curta, por escolha do Bruno: o detalhe fica
no código e nos testes.

Aqui o token de API se chama **chave**, para não confundir com os tokens de e-mail do R22a e do R34. No código é
`ApiToken`. Os levantamentos, as três revisões e as resoluções estão em `~/trabalho/rwfw/r35/`.

## Em uma página

```yaml
api_tokens:
  enabled: true       # desligado por padrão
  prefix: cs          # obrigatório: 2 a 12 letras minúsculas ou números; é do app
  ttl_days: 90        # validade padrão
  max_ttl_days: 365
  per_token: 120      # chamadas por minuto de uma chave; 0 deixa o app contar
```

```rust
// 1. O tipo diz o que uma chave pode fazer. O padrão é nada.
impl Policy for Project {
    // ...
    fn token_passes(action: ProjectAction) -> bool {
        matches!(action, View | Comment | Publish)
    }
    // Quem cria chave com um papel mais forte que o seu. O padrão é ninguém.
    fn token_roles(creator: ProjectRole) -> &'static [ProjectRole] {
        match creator { ProjectRole::Manager => &[ProjectRole::Author], _ => &[] }
    }
}

// 2. As chaves de um recurso. Quem cria precisa poder a ação dada.
let keys = authz.tokens(&db, &project, ProjectAction::ManageKeys).await?;
keys.roles();                              // os papéis que esta pessoa pode pôr numa chave
let new = keys.create(NewToken::new("Agente do site", ProjectRole::Author).days(90)).await?;
new.secret.reveal();                       // "cs_k3f7…", só agora
keys.list().await?;                        // as do projeto e as pessoais de todos, com o estado
keys.rotate(id, Rotate::seen("cs_k3f7")).await?;   // .overlap(horas), até 24; .leaked() corta tudo
keys.revoke(id).await?;

// A chave da pessoa, com um papel que ela tem ali.
let mine = authz.my_tokens(&db, &project).await?;
mine.create(NewToken::new("Meu notebook", ProjectRole::Author)).await?;

// 3. A chave só vale nas rotas marcadas. O handler é o de sempre.
Router::new().route("/api/projects/{id}/versions", post(publish)).tokens()

async fn publish(authz: Authz, db: ScopedDb, Path(id): Path<Uuid>) -> Result<Json<Version>, AppError> {
    let project = authz.find::<Project>(&db, id, ProjectAction::Publish).await?;
    let actor = authz.actor(&db, &project, ProjectAction::Publish).await?; // Actor::Token(..)
    // ...
}

// 4. Num servidor MCP, a organização e o projeto saem da chave, nunca de um argumento.
async fn mcp(token: ApiToken, body: Bytes) -> Result<Response, AppError> {
    token.skip("cada ferramenta checa o seu"); // initialize e tools/list não tocam em recurso
    // em cada ferramenta, também numa tarefa à parte: relê a chave, e grava só se der Ok
    token.run(async |call| {
        let project = call.authz().find::<Project>(call.db(), token.resource()?, Publish).await?;
        // ...
    }).await
}
```

- **Um programa chama o app com `Authorization: Bearer cs_…`.** Serve ao agente de IA (MCP), ao SDK e à integração.
- **Uma chave tem um recurso e um papel.** Se vazar, o estrago fica ali.
- **Dois tipos.** A **pessoal** é de quem a criou e para quando a pessoa perde aquele papel. A **do recurso** (do
  projeto, por exemplo) não depende de ninguém e guarda quem a criou.
- **A chave nunca é uma pessoa.** Não vira `CurrentUser`, não herda o `admin`, não abre sessão e não administra nada.

## Escolhas do Bruno (25/12/2026)

1. Os dois tipos entram: a chave da pessoa, que cai com ela, e a do projeto, que continua.
2. Cada chave vale em um recurso, com um papel.
3. A chave só faz o que o app liberar, ação por ação. O resto é negado.
4. Só a chave fixa agora. O OAuth, que o ChatGPT na web exige, vira item próprio. O desenho deixa o lugar pronto.
5. Quem troca a senha pelo link do e-mail perde as chaves pessoais. As de projeto que ela criou continuam, ficam marcadas
   "revise", e o app avisa quem administra.
6. Para criar uma chave basta estar logado. Não pede novo login e não manda e-mail.
7. Na rotação, o valor antigo morre na hora. Quem rotaciona pode pedir até 24 horas de sobra. "Vazou" sempre corta.
8. Ninguém cria chave mais forte que si mesmo, salvo exceção declarada no código.
9. A chave pessoal que parou porque a pessoa perdeu o papel volta a valer se ela o recupera, se não venceu.

O rwfw garante a 3 e a 8 num app que usa a autorização por recurso (R33). Num app que não usa, quem
garante é a regra do próprio app: ver "Num app sem o R33".

### Para o Bruno rever

Escolhas do agente, com o motivo. Cada uma pode mudar antes da publicação.

- **Validade sempre obrigatória:** 90 dias por padrão, até 365. Não há chave sem prazo.
- **A chave pessoal pede o mesmo papel.** Quem foi promovido a outro papel cria outra chave.
- **Chave vencida ou revogada não volta.** Cria-se outra. Rotacionar é só para a que está valendo, ou para a pessoal que
  parou por troca de senha.
- **A chave pessoal cai também na troca de e-mail e na primeira confirmação dele**, porque usa a marca que o framework já
  grava (`credentials_changed_at`). A do recurso só ganha o "revise".
- **Quem manda o aviso do "revise" é o app**, em poucas linhas, porque só ele sabe quem administra. O demo mostra com o
  sino. Se ninguém escutar, o boot avisa no log.
- **O `admin` global não empresta poder a chave nenhuma.** Quem é só `admin` dá a si mesmo um papel no recurso antes.
- **Limites:** 120 chamadas por minuto por chave, 20 chaves vivas por pessoa num recurso, 50 por recurso e 20 criações por
  hora por pessoa.
- **Socket, stream e tela ao vivo recusam a chave na primeira versão**, como foi com o convidado.
- **Sem tela pronta.** O demo traz a página completa para copiar: a escolha de recurso e papel muda em cada app.

## O que acontece hoje

- **O framework não tem chave de API.** O app lê o `Authorization` na própria rota. O `Authz`, o `#[input]` e o
  `ScopedDb` não sabem quem chama.
- **O app que precisa de uma faz a sua**, com tabela e regras próprias. Guardar o SHA-256 do valor inteiro é o formato
  comum, e é o que o rwfw adota.
- **O CSRF e o 401 não olham o `Authorization`.** Fora de `/api`, um `DELETE` com Bearer leva 403, e um pedido sem login
  recebe a página de login no lugar de um 401.
- **MCP não exige OAuth.** Na versão 2026-07-28 da especificação, a autorização é opcional. Claude, Cursor, Codex, VS Code
  e Gemini aceitam cabeçalho fixo. O ChatGPT na web não aceita.

## Regras fixas

Não são opção do app.

- **O valor aparece uma vez.** O banco guarda só o SHA-256 e o começo que a tela mostra (`cs_k3f7`). O tipo com o valor
  não vira JSON nem texto, e o `Debug` o esconde. O log leva o id.
- **Só no cabeçalho.** A chave na URL ou no corpo não é lida.
- **Só uma pessoa com sessão viva cria ou rotaciona.** `CurrentUser` leva escondido o hash da sessão que o abriu. Um
  montado à mão não tem sessão e é recusado. Chave, convidado, job e socket, nunca.
- **Criar e rotacionar releem tudo na mesma transação**, com a conta travada: a sessão, a ação e o papel de quem pede, sem
  o cache do pedido. Não é um novo login. É a garantia de que um pedido parado no meio não cria chave depois da troca de
  senha ou da saída da pessoa.
- **Uma chave não dá nem tira acesso.** `authz.grant`, `revoke`, `forget` e `changed` a recusam. O guia diz que convite,
  papel, senha e e-mail ficam fora de `token_passes`.
- **O 401 é igual** para chave errada, vencida, revogada ou de dono sem o papel. Só o log e a tela dizem o motivo.
- **A linha da chave nunca se apaga.** Apps apontam para ela. Só o hash some.

## A chave

### A tabela

`rwfw_api_tokens`, no core, com uma linha por chave:

- `id`, `name`, `tenant_id`, `resource_kind`, `resource_id`, `role`, `user_id` (o dono, só na pessoal), `created_by`,
  `created_at`, `expires_at`, `last_used_at`, `revoked_at`, `revoked_by` e `revoked_reason`;
- o valor atual: `token_hash`, `hint`, `secret_at`, `secret_by` (quem o viu) e `secret_mark`;
- o antigo, durante a sobra: `previous_hash`, `previous_by`, `previous_mark` e `previous_expires_at`.

`secret_mark` é uma cópia de `credentials_changed_at` de quem viu o valor, tirada com a conta travada. Enquanto as duas são
iguais, está tudo certo. Assim a conta não depende do relógio de dois servidores.

- **O nome** é único entre as não revogadas do mesmo dono naquele recurso, sem olhar maiúscula. As do recurso contam como
  de um dono só. Um nome repetido de outra pessoa não dá erro, para não contar que a chave dela existe.
- **O app pode ler a tabela** por SQL, com `JOIN` pelo id. As colunas são contrato, menos os hashes. Só o rwfw escreve.
- Não tem RLS, como as outras `rwfw_*`, porque a chave é lida antes de haver tenant. Entra nas exceções do `tenant_guard`.

### O valor

`cs_` e 52 letras minúsculas e números, de 32 bytes aleatórios. Sem hífen, para dois cliques selecionarem tudo. O
prefixo é do app, e o guia dá o padrão para o GitHub achar uma chave vazada num repositório.

### Criar

- **Do recurso:** quem cria precisa poder a ação dada ali. E tudo que a chave poderia fazer, em todos os tipos daquela
  raiz, quem cria também pode, sem contar o `admin`. Fora disso, só o que `token_roles` declara.
- **Pessoal:** um papel que a pessoa tem naquele recurso agora, direto, por grupo ou herdado.
- O recurso é de um tipo sem `PARENT`, como na concessão do R34. A chave vale nele e nos filhos. Não sobe e não passa pelo
  `.inherit`.
- Num app com tenant, um recurso sem tenant é recusado. Um app com resolver próprio, que não diz se tem tenant, escreve
  `.no_tenant()` para criar sem ele.
- **Os erros têm nome.** No campo: `name_taken`, `role_not_allowed`, `days_out_of_range`. Conflito: `already_rotated`,
  `ended` e `too_many_tokens`. Sem sessão viva: 401.

### Rotacionar

- Troca o valor e mantém id, nome, papel e recurso. A validade recomeça com a mesma duração, até o máximo de agora.
- Pede o começo do valor que a pessoa viu. Sem isso, um clique duplo mataria a chave que ela acabou de copiar.
- **A sobra só existe para um valor que estava valendo.** Depois de uma troca de senha, rotacionar sempre corta. Rotacionar
  de novo dentro da sobra mata o valor mais velho na hora.
- Quem administra não rotaciona a pessoal de outra pessoa, porque veria o valor. Pode revogar.

### Quando para

| O que acontece | Pessoal | Do recurso |
|---|---|---|
| Venceu ou foi revogada | acabou | acabou |
| O recurso foi apagado | acabou | acabou |
| A pessoa perde aquele papel | para | continua |
| Troca de senha pelo link, troca de e-mail, conta apagada | para | continua, "revise" |

- **"Revise"** quer dizer: um valor que ainda vale foi visto por alguém que trocou a senha depois, ou cuja conta foi
  apagada. Sai quando quem administra rotaciona e o valor antigo morre, ou confere e mantém com `keys.keep(id)`.
- **Quem saiu do projeto não marca nada.** A lista mostra quem criou a chave e quem viu o valor atual. O Bruno não decidiu
  se isso deve virar "revise". Se decidir que sim, a marca entra só na lista, sem mudar a tabela.
- **Parada não é revogada.** Se a pessoa recupera o papel, a chave volta a valer. O app que quer o corte de vez revoga ao
  tirar o papel, com `api_tokens::revoke_for(&tx, &alvo, pessoa, "motivo")`, que não pede sessão.
- Quem apaga o recurso chama `authz.forget`, que também revoga as chaves. Assim um id reusado não abre o recurso novo.
- Quem tira uma pessoa do app com `revoke_sessions` grava também a marca, e as chaves dela seguem a tabela. O guia mostra.

`keys.list()` traz nome, tipo, papel, dono, quem criou, quem viu o valor, começo do valor, prazo, último uso e o estado: viva, vence em breve,
"revise", parada, vencida ou revogada, com o motivo. `api_tokens::mine(&state, &db, &user)` lista as que a pessoa criou, em todos os
recursos, e deixa revogar as pessoais. O demo a põe na página da conta.

## O pedido com chave

### A porta

É a camada mais de fora do app, por fora das páginas de erro e do que o `map_router` acrescenta. Se o `Authorization` é um
Bearer com a forma exata da chave do app:

- guarda o hash e **tira do pedido o `Cookie` e o `Authorization`**. Daí para dentro não há sessão, convidado nem conta
  para confundir, e nenhuma biblioteca imprime a chave no log;
- o CSRF dispensa o pedido por isso, e não pelo cabeçalho. A resposta sai sem cookie;
- fora de uma rota marcada, é um anônimo, e o log avisa uma vez por rota que falta `.tokens()`.

Um Bearer de outra forma passa intacto, com o cookie e o CSRF de hoje. É o caso dos aparelhos que o app confere sozinho. Com
qualquer Bearer, a recusa é um 401 em JSON, e nunca a página de login. Dois `Authorization` dão 400.

### `.tokens()`

Marca um `Router`, como o `.guests()`, e soma com ele em qualquer ordem. Uma pessoa logada continua entrando pela mesma
rota. Quando há uma chave, a camada:

1. acha a chave pelo hash e confere prazo, revogação, a conta do dono e a marca, numa leitura só;
2. conta o limite, também para uma chave que já parou;
3. na pessoal, confere que o dono ainda tem o papel, num escopo curto com o tenant e o dono;
4. grava o último uso, no máximo uma vez a cada 5 minutos, fora da transação do pedido, sem esperar por trava. Se falhar,
   só registra.

Uma resposta de sucesso sem checagem de um recurso vira 500, como no convidado. Quem responde sem checar diz por quê, com
`token.skip("motivo")`. A resposta sai com `private, no-store`.

O extractor `ApiToken` dá o 401 a quem não mandou chave, mesmo logado. `Option<ApiToken>` também existe.

### O que a chave pode

- Passa a ação que o papel da chave permite **e** `token_passes` libera. Depois roda o `refine`, com a chave em `who`. O
  boot recusa um `token_passes` que libera uma ação sem liberar a de ver, e um `token_roles` num tipo filho.
- **Respostas:** 404 quando o papel não vê o recurso; 403 `insufficient_scope` quando vê e não pode; 401 com
  `WWW-Authenticate: Bearer`; 429 com `Retry-After`.
- **Ao escrever, a chave é relida com trava logo antes de cada commit.** Reler é repetir a porta inteira, pelo valor usado:
  prazo, revogação, rotação, marca e papel do dono. Se ela parou, tudo volta atrás e a resposta é 401. A trava nunca espera
  o corpo do pedido, para um pedido lento não segurar a revogação.
- **No SQLite** não há transação por pedido: a chave é relida depois do corpo, no `#[input]`. Quem lê o corpo de outro jeito
  chama `token.fresh(&db)` antes de gravar.
- `Principal::Token` e `Actor::Token` levam o id, o nome, o dono e quem criou. `actor.user_id()` é `None`, para o registro
  do app não dizer que a pessoa fez na tela.
- `who.user_id()` é o dono, na pessoal: "quem escreveu não aprova" continua valendo. Na do recurso é `None`. Para comparar com
  uma coluna, `who.is(coluna)`, que nunca diz sim para dois vazios.

| Ponto | Chave, numa rota marcada |
|---|---|
| Handler com `Authz` (`find`, `require`, `can`, `filter`, `access`) | sim |
| `#[input]` com `can_on` ou `anyone` | sim |
| `#[input]` com `authenticated` ou `can("x")` | não: querem uma pessoa |
| Envio direto de arquivo | sim: o bilhete guarda a chave, com o teto de um usuário |
| Canal, stream e socket do framework | 403 |
| Job | roda sem pessoa; o app passa o id da chave nos argumentos |

Um WebSocket cru do app numa rota marcada vira 500. Um SSE próprio não é barrado, e o guia avisa que ele não cai com a
revogação. Um link de arquivo já assinado também não: para uma chave, sirva pelo `respond`.

### Tenant

- Com `from_path`, `from_header` e `member::<R>()`, o framework compara o tenant pedido com o da chave e não chama a função do
  app. Diferente é 404.
- Um resolver próprio roda, e pode ler `auth.token()`. Depois o framework impõe o tenant da chave e tira o usuário.
- A rota sem tenant no caminho, como `/mcp`, recebe o da chave. Um escopo sem tenant de propósito (`unscoped`) dá 500.
- Rotacionar e revogar sempre levam o recurso na consulta. Não existe revogar só pelo id.

### Num servidor MCP

- `token.run` relê a chave, abre o banco com o tenant dela e o `Authz` dela. `Ok` grava e `Err` desfaz. Não roda o resolver do
  app e não conta no limite.
- Quem quer contar só as ferramentas, e responder "espere 12 s" dentro do MCP, põe `per_token: 0` e conta com o `limits` de
  sempre, pelo id da chave. A receita está no guia.

## Num app sem o R33

O app declara o tipo, os papéis e uma pergunta. Sem a pergunta, o tipo não aceita chave pessoal.

```rust
RwfwApp::new(config).api_tokens(
    Kind::new("project", &["autor", "desenvolvedor", "revisor"])
        .owner_holds(acesso::dono_tem_papel), // o dono ainda tem este papel neste projeto?
)
// O app confere antes, na mesma transação, quem pode criar e com que papel:
let alvo = Target::new("project", projeto).tenant(org);
api_tokens::of_resource(&state, &db, &user, &alvo)?.create(..).await?;
api_tokens::of_person(&state, &db, &user, &alvo)?.create(..).await?;  // o rwfw chama owner_holds aqui também
```

- `owner_holds` recebe o banco já no tenant, a pessoa, o recurso e o papel, e devolve `Result<bool, AppError>`. "Não" é 401.
  Um erro do banco sai como erro, para o cliente não jogar fora uma chave boa.
- O handler pede `ApiToken` e recebe id, recurso, papel, dono e tenant. A porta, o limite, a rotação, a releitura antes do
  commit e a troca de senha valem igual.
- `token_passes`, `token_roles` e a exigência de checagem não existem aqui. A regra é a do app.
- As duas funções recusam um tipo que tem `Policy`: para ele, o caminho é o `Authz`.

## Comandos

`api-tokens:list` e `api-tokens:revoke`, para suporte. Pela linha de comando ninguém é avisado, e a saída diz isso.

## Harness

- `app.token(&recurso, papel)`, `app.my_token(&pessoa, &recurso, papel)` e `app.token_on(alvo, "papel")`, para o app sem o
  R33.
- `app.get("/api/x").bearer(&chave)` não manda cookie nem CSRF: senão o teste passaria onde o programa de verdade falha.
- `assert_filter_matches_token` compara o filtro e a checagem.

## Fora do R35

- OAuth para MCP e para o ChatGPT na web: item próprio. Uma chave de lá vira o mesmo `Principal::Token`.
- Canal, stream, socket e job em nome da chave. Vários recursos ou a organização inteira numa chave.
- A chave que um aparelho busca depois de a pessoa aprovar, e a credencial assinada. Ficam com o app, e os tokens deles
  passam pela porta sem mudança. A tabela já serve para quando isso entrar.
- Chave sem prazo, limite diferente por chave ou somado por pessoa, e o id da chave na RLS.
- Registro de cada chamada, e-mail de "vence em breve" e restrição por IP. O app tem o id, o último uso e o prazo.
- O bloqueio de uma conta (linha própria no ROADMAP, em espera). O lugar fica marcado na porta da chave, ao lado do `enter`.

## Release (UPGRADING)

- Desligado por padrão. `migrate` cria a tabela. Ligado, o boot recusa sem `prefix`, sem a tabela, sem `auth_users` e sem
  nenhum tipo que aceite chave.
- `Principal` e `Actor` ganham o caso da chave. Um `match` com `_` continua compilando: confira se o braço recusa. Procure
  também toda comparação com `who.user_id()`.
- **App que já tem uma tabela de chaves:** uma migration dele copia as de hoje, com o mesmo id e o mesmo hash. Ninguém
  troca o valor. O UPGRADING traz o `INSERT .. SELECT` pronto, testado aqui.
  - A ordem é: `migrate`, a cópia, e só então `enabled` junto com `.tokens()` nas rotas. Ligar antes corta os agentes.
  - A tabela do app guarda só o que não muda. Prazo, revogação, rotação e último uso se leem só na do rwfw. As chaves
    estrangeiras que apontam para o id não mudam.
- **Vai junto, da alpha.35:** na validação ao vivo, digitar passa a apagar o erro que veio do servidor. É uma linha no
  `precognition.js`, que cada app copia.

## Testes

- **Poder:** cada ação sem `token_passes` dá 403; criar com papel mais forte é recusado, também quando a diferença está num
  tipo filho; a exceção declarada passa; o `admin` não empresta nada; uma chave não cria, não rotaciona, não revoga e não dá
  papel; um `CurrentUser` montado à mão não cria.
- **Dono:** perde o papel, muda de papel, sai do grupo, some e volta; troca de senha e de e-mail; a do recurso segue com
  "revise", também quando a sobra foi vista por outra pessoa.
- **Corridas, nos dois bancos, com o corpo parado no meio:** criar durante a troca de senha e durante a perda do papel;
  escrever durante a revogação, o "vazou", a troca de senha e a perda do papel. A revogação nunca espera. Vinte rotações e
  vinte criações com o mesmo nome, juntas.
- **Rotação:** a sobra que não se renova, e a que não existe depois da troca de senha.
- **Conexões:** 50 chamadas da mesma chave, com uma escrita aberta, não travam uma página comum.
- **Identidade:** chave com cookie de outra pessoa, de convidado e de conta pendente; Bearer de outra forma, com cookie,
  continua sob o CSRF; uma rota `.guests().tokens()`.
- **Isolamento:** outro recurso, outro tenant e um id reusado; o filtro concorda com a checagem; revogar com o id de outro
  recurso dá 404; dois autores vazios não são a mesma pessoa.
- **Vazamento:** o valor não aparece em log, erro, job, flash, `Debug` nem com o log em `trace`; a página que o mostra não
  fica guardada no navegador.
- **HTTP:** `DELETE`, `multipart` e texto com chave, fora de `/api`; 401 e nunca 303; nenhum `Set-Cookie`.
- **MCP:** no demo, uma rota sem projeto no caminho, com ferramentas em tarefas à parte; a escrita que falha volta atrás, no
  Postgres; a revogação no meio.
- **App sem o R33**, e a cópia das chaves de uma tabela do app, com a antiga entrando sem trocar o valor.

## Etapas

0. **Esqueleto (eu).** A config, a migration, os tipos, `Principal::Token`, a porta vazia e as assinaturas.
1. **A (eu, por ser autenticação).** A porta, `.tokens()`, criar, rotacionar, revogar, as releituras, as travas, o limite, o
   tenant e o app sem o R33.
2. **B.** O motor: `token_passes`, `token_roles`, a checagem, o filtro, o `#[input]`, o envio de arquivo e as recusas.
3. **C.** O harness, o demo, o aviso, os comandos, `docs/API_TOKENS.md` com a receita do MCP, a skill, o CHANGELOG e o
   UPGRADING.

Eu reviso o diff de cada etapa. O gate é o de sempre.

## Pronto quando

- No demo, uma pessoa cria uma chave, um `curl` publica com ela, e a ação não liberada dá 403. Revogada, a chamada seguinte
  dá 401.
- O MCP do demo responde a um cliente de verdade, com cabeçalho fixo.
- O gate passa.
