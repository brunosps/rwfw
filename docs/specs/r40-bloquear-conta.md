# R40: bloquear uma conta em toda porta de entrada

Status: **aprovada pelo Bruno em 27/12/2026**. Depende do R35 (chaves de API) e do R39 (a sessão que ainda não é de ninguém), os dois
prontos. Sai na alpha.38, junto com o R30.

## O pedido

Um operador precisa tirar uma pessoa do sistema na hora, sem apagar a conta, e poder trazê-la de volta. Hoje o app apaga
as sessões, mas a pessoa entra de novo com a senha, com um link ou pelo SSO.

## O que se vê

1. **Bloquear.** O operador bloqueia a conta da Ana, com o motivo. As telas abertas dela param e o próximo clique leva ao
   login.
2. **Tentar entrar.** Ana digita a senha certa ou usa o SSO. Em vez do site, vê uma página que diz que a conta está
   bloqueada e manda falar com o suporte. Com a senha errada, a resposta é a de sempre, sem dizer do bloqueio. Um link que
   ela recebeu antes não vale mais.
3. **Desbloquear.** O operador libera. Ana entra de novo como antes, com a mesma senha e as mesmas duas etapas.

## Em uma página

```rust
// Na tela do operador, na transação dela. `false` quando a conta já estava assim.
accounts::block(&state, &tx, pessoa, Block::by(&operador.email, "cobrança contestada")).await?;
accounts::unblock(&tx, pessoa, &operador.email).await?;
```

```bash
rwfw auth block ana@example.com --by suporte --reason "cobrança contestada"
rwfw auth unblock ana@example.com --by suporte
```

Na imagem de produção, `<app> __rwfw auth:block ...`. Não há configuração para ligar: sem ninguém bloqueado, nada muda.

## A regra central

**Quem está bloqueado não é ninguém.** As três consultas do core que transformam uma credencial em pessoa passam a conhecer
o bloqueio:

| Credencial | Onde | O que acontece |
|---|---|---|
| sessão (página, tela ao vivo, socket) | `load_session` | não devolve a pessoa; no navegador, vai para `/auth/blocked`; em JSON, 403 `account_blocked` |
| id da pessoa (aparelho do app, job, `Authz`) | `find_user_by_id` | `None`, como se a conta não existisse |
| chave de API da pessoa | `api_tokens::store::find` | 401, como uma chave cancelada |

- Vale para toda porta, também as que o app escreveu, porque nenhuma delas muda: `enter` e `create_session` continuam
  criando a sessão, e ela só abre `/auth/blocked` e o sair. É o mesmo desvio que o R39 usa para quem deve o código.
- O bloqueio vem antes do código das duas etapas e da confirmação do e-mail.
- A página não mostra o motivo nem quem bloqueou.
- Uma tarefa já na fila roda. As checagens de permissão dentro dela, em nome da pessoa, veem ninguém.

## Bloquear

Numa transação, com a conta travada:

- grava `blocked_at`, `blocked_by` e `blocked_reason`;
- apaga as sessões e escreve `credentials_changed_at`. Com isso, param as chaves de API pessoais e o que o app emite e
  compara com essa data;
- apaga os links pendentes (senha nova, entrar, convite, confirmar e-mail). O link que desfaz uma troca de e-mail fica:
  ele protege o dono da conta;
- encerra os acessos de convidado que têm esta conta por trás e os dados ao e-mail dela, se ele estiver confirmado. Um
  convite novo para esse e-mail é recusado enquanto durar o bloqueio, sem dizer o motivo (decisão de 27/12/2026);
- avisa as telas abertas, que param em até 2 segundos. O comando não tem o barramento para avisar: com ele, uma tela já
  aberta ainda recebe atualizações por até 5 minutos e meio (`streams.recheck_secs`), mas o clique já não passa.

**O último administrador não é bloqueado.** Se não sobrar outra conta com o papel `admin` fora do bloqueio, a função
recusa. As contas `admin` são travadas em ordem de id, para dois administradores não se bloquearem ao mesmo tempo.

## Desbloquear

Limpa as três colunas, apaga as sessões abertas durante o bloqueio e escreve `credentials_changed_at` outra vez, para quem
soube a senha nesse meio tempo não ficar dentro, nem com uma chave criada no instante do bloqueio. Apaga também os links
e os acessos de convidado que tenham nascido no bloqueio. A senha, o SSO, as duas etapas e os papéis voltam a valer. As
chaves de API e os acessos de convidado não voltam: a pessoa cria outros.

## Enquanto está bloqueada

- Pedir link de senha ou de entrada responde o texto neutro de sempre, e nenhum e-mail sai.
- As notificações do framework não vão por e-mail (`Skip::Blocked`), e o sininho guarda. O aviso com endereço fixado no envio
  (`mail_to`, como "sua senha mudou") continua saindo.
- O e-mail continua ocupado: ninguém faz outro cadastro com ele.
- As chaves de API de uma organização, criadas pela pessoa, continuam. Elas são da organização.

## Escolhas do Bruno (27/12/2026)

1. A página diz que a conta está bloqueada, sem o motivo, e só para quem acertou a senha, o SSO ou o link.
2. As chaves de API e os acessos de convidado não voltam no desbloqueio.
3. Os e-mails de notificação param durante o bloqueio.

## Fora do R40

- bloqueio com data para acabar, e bloqueio automático por tentativas (os limites do R21 já seguram);
- histórico de bloqueios: ficam o estado atual e uma linha no log. A auditoria é do app;
- e-mail avisando a pessoa: o app manda o seu, com o texto dele;
- suspender só uma área ou um papel: é regra do app;
- tela de administração pronta.

## Banco

Colunas novas em `auth_users`: `blocked_at`, `blocked_by`, `blocked_reason`, todas nulas. O boot confere que existem, como faz
com as do R39.

## Release (UPGRADING)

- `migrate` cria as colunas, e o boot para sem elas. App que cria `auth_users` à mão acrescenta as três.
- Bloqueie só depois de todas as instâncias estarem na alpha.38: uma instância antiga não conhece o bloqueio.
- App que lê `auth_sessions` com SQL próprio troca por `find_current_user`, ou confere `blocked_at`: a regra não alcança
  esse SQL.
- `find_user_by_id` passa a devolver `None` para quem está bloqueado. Quem o usa para mostrar um nome lê a tabela.

## Testes

- **Portas:** a tabela do R39 (senha, cadastro, link, convite, SSO, confirmação de e-mail, `create_session`, `INSERT` direto),
  com a conta bloqueada antes e durante. Nenhuma abre uma página, e todas chegam a `/auth/blocked`.
- **Credencial em uso:** sessão, tela ao vivo, socket, chave de API, aparelho por id, acesso de convidado e tarefa com pessoa.
- **Bloquear:** duas vezes seguidas; junto com um login; junto com a criação de uma chave; o último `admin`; dois `admin` se
  bloqueando ao mesmo tempo; o comando.
- **Desbloquear:** a senha e as duas etapas de antes valem; a sessão aberta no bloqueio, a chave e o link velhos não.
- **O que não vaza:** senha errada, e-mail inexistente e pedido de link respondem igual com e sem bloqueio.
- **Navegador:** com uma tela aberta, bloquear, ver a página, desbloquear e entrar.

## Pronto quando

- No demo, um operador bloqueia uma pessoa que está com a tela aberta, ela cai no login e não entra por nenhuma porta.
- O comando faz o mesmo na imagem de produção.
- O gate passa nos dois bancos, e a revisão de segurança independente não deixa nada em aberto.
