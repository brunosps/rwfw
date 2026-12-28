# R30: painel das filas

Uma tela para o administrador do app ver o que falhou ou morreu nas filas, ler o erro e mandar repetir. Hoje isso só existe por
comando (`rwfw jobs list`, `show` e `retry`), e quem opera precisa entrar no servidor. É a versão pequena, da fila reaberta
em 27/12/2026. Sai na alpha.38, junto com o [R40](r40-bloquear-conta.md).

**Estado:** aprovada pelo Bruno em 27/12/2026, com as escolhas abaixo.

## O que muda para quem usa

1. O administrador abre `/admin/queues`. No alto, uma linha por fila: quantas tarefas esperam, rodam e morreram, há quanto tempo
   a primeira espera, se está pausada e quando um worker deu sinal.
2. Embaixo, duas listas: **mortas** (desistiu, ninguém vai tentar de novo) e **falhando** (deu erro e ainda tem tentativa
   marcada). Cada linha mostra o nome, a fila, a tentativa, a hora e o começo do erro. Dá para filtrar por fila e por nome.
3. Abre uma tarefa e vê o erro inteiro, o motivo da morte, as horas e os dados com que ela foi criada.
4. Clica em "Repetir". A tarefa volta para a fila, e a tela diz que voltou, ou por que não pôde.

## O que muda para quem programa

```yaml
jobs:
  panel: true        # desligado por padrão
```

- Duas permissões novas, `jobs.view` (ver) e `jobs.retry` (repetir). O papel `admin` tem as duas; outro papel recebe como
  qualquer permissão. Sem `jobs.view`, a tela responde 403. Sem `jobs.retry`, ela não mostra o botão, e o envio é recusado.
- O app troca a aparência com um arquivo de mesmo nome, como nas telas de entrada. Os textos saem em inglês e português.
- Quem quer a própria tela usa as funções, que hoje só o comando tem:

```rust
let dead = state.jobs.failures(Failures::dead().queue("mail").limit(50)).await?;
let one = state.jobs.details(id).await?;          // Option<JobDetails>
state.jobs.retry(id).await?;                      // Result<(), RetryRefused>
let total = state.jobs.stats().await?.iter().map(|queue| queue.dead).sum::<u64>();   // já existe
```

O `rwfw jobs retry` passa a usar a mesma função, para tela e comando nunca discordarem.

## Regras

- **Repetir recusa nos mesmos casos do comando:** a tarefa não está morta nem cancelada; os dados dela já foram apagados; o
  `on_dead` dela ainda não rodou; outra tarefa com a mesma chave espera ou roda. A tela explica cada um em uma frase.
- **Repetir duas vezes** (clique duplo, duas pessoas) põe a tarefa na fila uma vez só: a segunda ouve que ela já mudou.
- **Uma tarefa que falha ainda** não tem o botão: ela já vai tentar sozinha, e a tela diz quando.
- **O painel vê todas as organizações.** É a tela de quem opera o app, e a coluna diz de qual é cada tarefa. Quem tem
  `jobs.view` vê isso, então o papel não vai para o administrador de uma organização.
- **O que a tela mostra de uma tarefa** `sensitive`: os dados não aparecem nunca. O texto do erro aparece, como no comando.
- **Quem repetiu** fica numa linha do log, com o id da pessoa e o da tarefa.
- As respostas não ficam guardadas no navegador (`no-store`), porque o erro pode trazer dado de alguém.
- As listas vão até 50 linhas, com página seguinte. Os números das filas param num teto, como no `rwfw jobs status`.
- Ligar o painel num app sem o mod-auth para o boot: não haveria quem conferir.

## Escolhas do Bruno (27/12/2026)

1. Repete uma tarefa por vez. Em lote, continua o comando, que mostra a contagem antes.
2. Os dados com que a tarefa foi criada aparecem na página dela, nunca na lista, e nunca numa tarefa `sensitive`.
3. A lista muda ao recarregar. A tela mostra a hora da consulta e tem um botão de atualizar.

## Fora do R30

- cancelar, pausar e apagar: ficam no comando;
- histórico com todos os erros de cada tentativa: fica o último, como hoje. Guardar todos dobra as escritas da fila;
- lotes, agendamentos, limites e e-mails: já têm comando;
- aviso quando algo morre: o app usa o `on_dead`. Métricas são do R32;
- fila no `/health`.

## Banco

Nada muda. As consultas usam os índices que a tabela já tem; a de "falhando" é conferida no Postgres com 1 milhão de linhas
antes de fechar, e ganha um índice se precisar.

## Release (UPGRADING)

Nada é obrigatório. Para ligar: `jobs.panel: true`, um link para `/admin/queues` no menu, e a permissão para quem não é
`admin`. Um app que já tem uma rota `/admin/queues` deixa desligado.

## Testes

- **Quem entra:** sem login, sem permissão, só com `jobs.view`, com as duas, conta bloqueada, com o painel desligado (404).
- **O que aparece:** morta, falhando, `sensitive`, erro com HTML dentro, nome que nenhum binário conhece, 51 linhas, filtro.
- **Repetir:** cada recusa; dois cliques ao mesmo tempo; tarefa de e-mail, que volta com o registro do e-mail; membro de lote.
- **Tela e comando** dão o mesmo resultado nas mesmas linhas, nos dois bancos.
- **Navegador:** abrir a morta, ler o erro, repetir e ver sair da lista.

## Pronto quando

- No demo, uma tarefa que morre aparece no painel com o erro, e o botão a faz rodar de novo.
- O gate passa nos dois bancos, e a revisão de segurança independente não deixa nada em aberto.
