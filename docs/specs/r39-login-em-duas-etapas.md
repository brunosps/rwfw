# R39: login em duas etapas e confirmação antes de ação sensível

Status: **aprovada na versão pequena pelo Bruno em 26/12/2026**. Saiu na alpha.37. Depende do R17, do R21 (limites) e
do R34 (a entrada única), todos prontos.

**Código** é o número de 6 dígitos que o aplicativo autenticador mostra e que muda a cada 30 segundos (TOTP). **Código
de recuperação** é o que a pessoa guarda para o dia em que perder o celular.

## O pedido

Um app pediu em 23/12/2026: código do autenticador, códigos de recuperação, obrigatório por papel, e confirmação
antes de ação sensível. A primeira versão desta spec ia muito além disso. O Bruno escolheu a pequena: o pedido, mais o
que não dá para tirar sem abrir um buraco. O resto está em "Fora do R39" e entra quando um app pedir.

## O que a pessoa vê

1. **Ligar.** Ana abre "Duas etapas", confirma que é ela, aponta o celular para o QR e digita o número que apareceu.
   Recebe 10 códigos de recuperação. Os outros aparelhos dela saem, e ela recebe um e-mail.
2. **Entrar.** Depois da senha, do link ou do SSO, o site pede o código antes de qualquer outra página.
3. **Perder o celular.** Ana entra com um código de recuperação. Se perdeu também os códigos, o suporte libera a conta.
4. **Ser obrigada.** Quem tem um papel da lista e ainda não ligou cai na tela de ligar no próximo clique. Nada mais abre
   até terminar ou sair.
5. **Confirmar.** Antes de uma ação sensível, com ou sem duas etapas, o app pergunta de novo se é ela mesma. A resposta
   vale 15 minutos.

## Em uma página

```yaml
auth:
  second_factor:
    enabled: true             # desligado por padrão
    required_roles: [admin]   # papéis globais que são obrigados; ["*"] é todo mundo
    issuer: Minha Loja        # o nome que aparece no autenticador; o padrão é o do app
  confirm_ttl: 900            # quanto vale uma confirmação, em segundos: 60 a 86400
```

```rust
// Uma ação sensível: só com uma confirmação dos últimos 15 minutos.
async fn estornar(confirmed: Confirmed, db: ScopedDb, input: Estorno) -> Result<Response, AppError> {
    confirmed.within(5.minutes())?;   // opcional: menos tempo nesta ação
    confirmed.spend(&db).await?;      // opcional: a confirmação vale para esta ação e acaba
    // ...
}

// A tela de administração do app libera quem perdeu tudo.
second_factor::reset(&state, &tx, pessoa, Reset::by(&admin.email, "perdeu o celular, conferido por telefone")).await?;
```

Uma porta de entrada que o app escreveu não muda: `enter`, `signed_in` e `create_session` continuam como são.

## Escolhas do Bruno (26/12/2026)

- Papel obrigado e a pessoa ainda não ligou: configura na hora.
- Quem entra por SSO também digita o código, sem exceção.
- Perdeu o celular e os códigos: alguém do suporte libera. Fica registrado quem e por quê, e a senha também deixa de
  valer.
- Não há "lembrar este aparelho".
- A confirmação vale 15 minutos. O app muda o tempo, ou exige toda vez numa ação.
- A primeira configuração pede só a confirmação de sempre, e a pessoa é avisada por e-mail.
- Ao ligar, os outros aparelhos saem e as chaves de API pessoais continuam.

## A regra central

| Sessão | Quando | O que abre |
|---|---|---|
| deve o código | a conta tem duas etapas e esta sessão não passou por elas | a página do código e a de sair |
| precisa ligar | a pessoa é obrigada e esta sessão não passou por nenhuma segunda etapa | ligar, confirmar e sair |
| completa | o resto | tudo |

- **Quem deve o código não é ninguém.** A consulta que carrega a sessão não devolve a pessoa. Página, tela ao vivo,
  socket, `Authz`, `#[input]` e criação de chave veem um pedido sem login. Vale para toda porta, a do app inclusive, e
  para a sessão aberta antes. Essa sessão dura 10 minutos.
- **Quem precisa ligar** é barrado em `admit`, onde hoje se confere o e-mail confirmado. Só vale para quem veio por uma
  sessão: job, chave de API e aparelho do app não mudam.
- **Na entrada do pedido**, a camada que carrega a sessão leva a pessoa à página certa antes de a rota rodar, e ela
  volta depois. Em JSON, 403 `second_factor_required` ou `second_factor_setup_required`. Um pedido com `Authorization`
  ou com acesso de convidado segue como hoje.
- **Ao acertar o código, o cookie da sessão ganha um valor novo**, e a cópia antiga para de valer.
- Um formulário barrado volta vazio. O guia manda pedir a confirmação ao abrir a página, e não no envio.

## O código

- SHA-1, 6 dígitos, 30 segundos: o formato que todo autenticador entende. Vale o intervalo atual, o anterior e o
  seguinte.
- **Um código vale uma vez**, em qualquer uso. Um comando só no banco aceita e avança o intervalo, e vinte pedidos juntos
  com o mesmo código dão um acerto.
- **5 tentativas em 15 minutos por conta e endereço, e 30 por dia por conta.** O acerto devolve a vaga. O erro fica
  contado mesmo que o resto do pedido falhe. Se o banco dos limites falha, recusa. Só gasta tentativa quem passou da
  primeira etapa.
- No 5º erro seguido, a pessoa recebe um e-mail: alguém passou da primeira etapa da conta dela.
- **Códigos de recuperação:** 10, de 16 letras e números, com 80 bits. O banco guarda só o hash. Cada um vale uma vez,
  e usar um envia e-mail. Têm só o limite por endereço, para o dono poder entrar enquanto alguém erra de fora.
- **O segredo** é cifrado com AES-256-GCM, com uma chave derivada de `RWFW_SECRET_KEY`, e preso à conta. Fora de
  desenvolvimento e teste, o boot exige a chave quando `enabled` está ligado. Trocar a chave do app faz os
  autenticadores pararem: a pessoa entra com um código de recuperação e liga de novo. O guia avisa.
- O segredo e os códigos não aparecem em log, erro nem `Debug`, e nunca voltam no formulário.

## Ligar, trocar e desligar

- **Ligar** pede `Confirmed`. O segredo proposto fica num cookie cifrado por 30 minutos, preso à conta e à sessão, e
  recarregar mostra o mesmo QR. A conta só passa a ter duas etapas quando a pessoa digita um código certo, que já nasce
  usado. Na mesma transação saem as outras sessões, entra o registro e vai o e-mail. A sessão que fica troca de valor,
  ao ligar e ao desligar: uma cópia do cookie não abre mais nada.
- Num app que confirma e-mail, quem ainda não confirmou o seu faz isso antes. Senão, um estranho faria o cadastro com o
  e-mail de outra pessoa e ligaria o autenticador dele. Num app que não confirma e-mail, isso pode acontecer, e o dono
  pede ao suporte. Provar o e-mail não desliga as duas etapas em nenhum caso: bastaria a caixa de entrada para entrar.
- **Desligar** e **gerar códigos novos** pedem um código, ou um de recuperação, no próprio envio. Desligar derruba as
  outras sessões.
- **Trocar de aparelho** é desligar e ligar. Quem é obrigado cai na tela de ligar logo depois.
- Redefinir a senha não desliga as duas etapas, senão o e-mail sozinho venceria as duas.
- O link que desfaz uma troca de e-mail tira o autenticador ligado depois dela.
- `enabled: false` não tira a proteção de quem já ligou. Impede ligar, e ninguém mais é obrigado. Os e-mails e a
  liberação pelo suporte continuam para quem tem.
- **Provedor de SSO novo** só é ligado a uma conta com duas etapas numa sessão que deu o código. Senão, ele ficaria como
  porta aberta para depois que o autenticador saísse.

## Confirmar

`/auth/confirm` pergunta o que a pessoa tem, nesta ordem: o código (ou um de recuperação), se a conta tem duas etapas; a
senha, se a conta tem senha; ou entrar de novo, para quem só usa link ou SSO.

- Toda entrada por `enter` conta como confirmação, menos a que ainda deve o código. Assim, quem acabou de entrar não
  repete.
- Quem usa SSO confirma entrando de novo, e o provedor pode não perguntar nada. Para exigir mais, o app obriga as duas
  etapas.
- Um pedido sem confirmação recente vai para `/auth/confirm` e volta à página. Nada é executado sozinho. Em JSON, 403
  `confirmation_required`.
- `spend` acaba com a confirmação, qualquer que seja. De dois pedidos juntos, um consegue.
- Confirmar também troca o valor da sessão: quem tem uma cópia do cookie antigo não ganha a confirmação.
- Chave de API, convidado e usuário montado pelo código recebem 403: não há sessão para confirmar.

## Suporte

- `rwfw auth reset-second-factor <e-mail> --by <quem> --reason <motivo>`. Na imagem de produção, que não tem o `rwfw`, é
  `<app> __rwfw auth:reset-second-factor ...`. A função `second_factor::reset` faz o mesmo na tela do app.
- Tira o autenticador e os códigos, derruba as sessões, para as chaves pessoais, registra quem e por quê, e envia o
  e-mail. Se a conta tem senha, ela deixa de valer e o e-mail traz o link para criar outra. Senão, quem descobriu a
  senha esperaria o suporte liberar para entrar. Num app sem esse link, é preciso `--keep-password`.

## Banco e páginas

- `auth_users.second_factor_at`; `auth_sessions.second_factor_at` e `confirmed_at`.
- `auth_second_factors` (segredo cifrado, último intervalo, erros seguidos), `auth_recovery_codes` (só o hash) e
  `auth_second_factor_events` (o que houve, quem fez, por quê).
- `/auth/second-factor` (estado, desligar, códigos novos), `/auth/second-factor/code`, `/auth/second-factor/setup` e
  `/auth/confirm`. Usam o layout das de login, e o app troca cada uma pelo nome do arquivo. O guia lista o que cada uma
  recebe.
- Um e-mail só, com um texto para cada caso: ligou, desligou, códigos novos, usou um de recuperação, erros seguidos,
  suporte liberou.

## Harness

- `app.sign_in(id)` dá uma sessão completa e recém-confirmada, também para quem é obrigado.
- `app.second_factor(id)` liga e devolve o autenticador, com `.code()` e `.recovery()`.
- `app.travel(16.minutes())` vence a confirmação.

## Fora do R39

Entram quando um app pedir, pela regra do que vai para o framework:

- provedor de SSO confiável, que dispensa o código, e confirmar indo ao provedor e voltando;
- guardar os campos de um formulário barrado;
- importar o autenticador de um app que já tem o seu, e as peças soltas para uma porta em JSON;
- trocar a chave de cifra sem religar;
- marcar uma conta como obrigada por uma regra do app, e listar quem falta ligar;
- confirmar por link de e-mail;
- "lembrar este aparelho", passkey, SMS e aviso de login novo;
- bloquear uma conta em toda porta: linha própria no ROADMAP.

O guia diz o que o código não cobre: um site falso que repassa senha e código na hora. Isso só passkey resolve.

## Vai junto

O conserto do agendador anotado no ROADMAP: no Postgres, a rodada que falha às vezes não gravava `failed_at`. Pronto e
provado sob carga (o código antigo falhou em 17 de 30 processos, o novo em nenhum).

## Release (UPGRADING)

- Desligado por padrão. `migrate` cria as colunas e as tabelas, e o boot para sem elas.
- App ou teste que cria `auth_sessions` ou `auth_users` à mão acrescenta as colunas novas. O UPGRADING traz o SQL.
- App que lê `auth_sessions` com SQL próprio troca por `find_current_user` com `admit`: a regra não alcança esse SQL.
- Voltar para a alpha.36 depois que alguém ligou deixa as contas só com a primeira etapa. O UPGRADING traz o SQL que apaga
  antes as sessões que devem o código.
- A receita de confirmação do guia, que chamava `enter` de novo, dá lugar a `Confirmed`.

## Testes

- **Portas:** uma tabela com todas, `create_session` e um `INSERT` direto inclusive. Nenhuma dá sessão completa a uma
  conta com duas etapas, e em cada uma a pessoa termina de entrar com o código.
- **Os lugares que carregam a sessão**, nos dois estados: página pública e fechada, JSON, stream, socket aberto antes,
  `Authz`, criação de chave de API.
- **Código:** vetores da RFC 6238; a janela dos dois lados; repetido ao entrar, confirmar e desligar; 20 pedidos juntos;
  limites; o erro contado quando o pedido falha; recuperação uma vez só.
- **Papel:** ganhar no meio do dia, desligar e cair na tela de ligar, `enabled: false`.
- **Confirmação:** a borda dos 15 minutos, outra sessão, `spend` duas vezes juntas, cada tipo de conta tem um caminho.
- **Conta:** redefinir a senha não desliga, nem numa conta que nunca confirmou o e-mail; desfazer o e-mail; depois de
  liberada pelo suporte, a senha antiga não entra.
- **Navegador:** ligar, sair, entrar com o código, entrar com recuperação e confirmar uma ação.

## Pronto quando

- No demo, uma pessoa liga as duas etapas, sai, entra com o código e confirma uma ação sensível.
- Um `admin` obrigado que nunca ligou só chega à página de ligar.
- O suporte libera uma conta pelo comando, e o e-mail chega.
- O gate passa nos dois bancos, e a revisão de segurança independente não deixa nada em aberto.
