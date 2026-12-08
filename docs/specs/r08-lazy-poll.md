# R08 — Partes lentas e polling: `<x-lazy>` e `<x-poll>`

Status: ✅ pronto em 07/12/2026 na branch `feat/r08-lazy-poll`; saiu na 0.1.0-alpha.10 (08/12/2026). Spec
aprovada no mesmo dia. A implementação corrigiu duas leituras do Turbo que estavam erradas, e achou dois
defeitos; está tudo em "Achados na implementação".

Item R08 do [ROADMAP](../ROADMAP.md), onda 1. Decidido na rodada 2:

- `<x-lazy src="..">skeleton</x-lazy>` gera `<turbo-frame loading="lazy">`; a parte lenta vira rota própria que
  responde o fragmento; streaming na mesma resposta ficou de fora;
- polling: `<x-poll every="10s" src="..">`, pausando com a aba oculta.

Depende do R03 (a rota do frame devolve só o bloco) e do R07 (`:src="route(..)"` é checado no boot).

## O que acontece hoje

Lido no Turbo 8.0.13 vendorizado (`crates/rwfw-app/web/vendor/turbo.min.js`) e no código do rwfw em
07/12/2026.

1. **Dá para escrever o frame lazy à mão, mas ele falha mal.** `<turbo-frame id="stats" src=".."
   loading="lazy">` já funciona: o Turbo pede a URL quando o frame aparece na tela e o R03 responde só o bloco.
   Três coisas dão errado:
   - **Erro deixa o skeleton para sempre.** O `AppError` do rwfw responde JSON. O Turbo só usa resposta HTML,
     então um 500 ou 403 não troca nada e o skeleton fica pulsando sem fim. Uma resposta HTML sem o frame (uma
     página de erro, uma rota errada) vira o texto fixo "Content missing" do Turbo, em inglês, e uma exceção no
     console.
   - **Link dentro do frame navega o frame.** É o padrão do Turbo: num card de painel, o link "ver detalhes"
     carrega a página de detalhes dentro do card. Para navegar a página é preciso `target="_top"`.
   - **O morph da página (R04) devolve o skeleton.** Quando um formulário volta para a mesma página, o Turbo
     faz morph do `<body>` com o HTML novo, que traz o skeleton. O frame já carregado volta a ele até a parte
     lenta responder de novo. O Turbo só poupa e recarrega frames com `src` e `refresh="morph"`
     (`canRefreshFrame` no `MorphingPageRenderer`). Medido no e2e; ver "Achados na implementação".
2. **Polling não existe no Turbo.** Existe `frame.reload()`, que com `refresh="morph"` faz morph do conteúdo
   em vez de trocar. Falta quem chame no intervalo, pare com a aba oculta, não empilhe pedidos e pare quando o
   servidor disser que acabou. O morph do frame não liga o `ignoreActiveValue` do idiomorph, então um campo
   sendo digitado dentro do frame perde o valor no reload.
3. **O frame com conteúdo já pronto pede de novo ao abrir.** Um `<turbo-frame src="..">` sem `loading="lazy"`
   faz o pedido assim que entra na página, mesmo com o conteúdo já renderizado pelo servidor. A spec contava
   com o atributo `complete` para pular esse pedido; não funciona (ver "Achados na implementação"). O Turbo
   não carrega frame `disabled`.
4. **Os componentes e o JS do front são do app.** `rwfw new app` copia `components/field`,
   `components/flash`, `boot.js` e `reactive.js` para o app (a partir de `crates/rwfw-app/web/` via
   `crates/rwfw-cli/template-assets/`). O `boot.js` registra os controllers Stimulus. Os módulos usam os
   componentes do app: o `mod-blog` usa `<x-field>`.

## Quem usa

Nenhum app usa `<turbo-frame>`, frame lazy ou polling hoje (levantamento de 07/12/2026 em Coffrebox,
lettrebox, neodrive `server/`, Vizzita api-broker e clia portal: só o `dev-livereload.js` do rwfw usa
`setInterval`). Nada quebra.

A memória do Vizzita guarda uma lição de um poller do lado do servidor que disparou sem controle: todo poller
precisa de teto, de espera crescente quando falha e de um estado final. O `<x-poll>` segue isso com o backoff
e o `until`.

## O que muda

### 1. `<x-lazy>`

```jinja
<x-lazy id="stats" :src="route('/dashboard/stats')">
  <div class="h-24 rounded bg-gray-100"></div>
  <x-slot name="error"><p>Não deu para carregar as estatísticas.</p></x-slot>
</x-lazy>
```

Props:

- `id` e `src`, obrigatórios;
- `loading="lazy"`: com `eager` carrega assim que a página abre;
- `target="_top"`: links e formulários de dentro navegam a página.

Os outros atributos vão para o frame pelo `attrs`, com `class` somando.

O corpo é o skeleton. O slot `error` é o que aparece se a carga falhar; sem ele, um texto curto em inglês
("Could not load this section.") com classes que o `app.css` já tem.

Gera:

```html
<turbo-frame id="stats" src="/dashboard/stats" loading="lazy" target="_top" refresh="morph"
             data-controller="lazy">
  <template data-lazy-target="error"><p>Não deu para carregar as estatísticas.</p></template>
  <div class="h-24 rounded bg-gray-100"></div>
</turbo-frame>
```

O `refresh="morph"` resolve o terceiro problema do item 1 de "O que acontece hoje": no morph da página o Turbo
deixa o frame em paz e o recarrega do `src`, com morph, sem voltar ao skeleton. Um frame que ainda não apareceu na tela continua esperando.

O controller `lazy` (`web/assets/lazy.js`) cuida da falha enquanto o skeleton está na tela:

- resposta com status de erro (`turbo:before-fetch-response`, que ele cancela);
- falha de rede (`turbo:fetch-request-error`);
- HTML sem o frame (`turbo:frame-missing`, que ele cancela, com `console.error` dizendo o id).

Nos três casos ele troca o conteúdo pelo `<template>` de erro. Uma falha depois da primeira carga, num reload
do morph, mantém o conteúdo que já está lá.

Sessão expirada: o guard do `mod-auth` redireciona para o login. O login tem
`turbo-visit-control=reload` (R04), e o Turbo faz uma visita inteira até ele. O controller não interfere.

A rota da parte lenta é uma rota comum. O jeito recomendado é um template que estende o layout e tem o bloco
com o frame: o R03 manda só o bloco para o frame, e quem abrir a URL direto vê uma página.

```rust
async fn stats(v: View) -> Result<Response, AppError> {
    let stats = Stats::slow_query(&db).await?;
    Ok(v.render("dashboard/stats", json!({ "stats": stats })))
}
```

```jinja
{# dashboard/stats.html.j2 #}
{% extends "layouts/app.html.j2" %}
{% block content %}
  {% block stats %}<turbo-frame id="stats">…</turbo-frame>{% endblock %}
{% endblock %}
```

O guia avisa duas coisas:

- a rota precisa do mesmo guard da página;
- o id do frame é um nome de bloco válido (`stats`, `order_totals`), senão o R03 manda a página inteira.

### 2. `<x-poll>`

```jinja
{% block job %}
<x-poll id="job" every="5s" :src="route('/exports/{id}', id=export.id)" :until="export.done">
  {{ export.progress }}%
</x-poll>
{% endblock %}
```

Props:

- `id` e `src`, obrigatórios;
- `every="10s"`;
- `until=false`;
- `target="_top"`.

Os outros atributos vão para o frame pelo `attrs`. O corpo é o estado atual, renderizado com a página.

Gera:

```html
<turbo-frame id="job" src="/exports/7" target="_top" refresh="morph" disabled>
  <span hidden data-controller="poll" data-poll-every-value="5000"></span>
  40%
</turbo-frame>
```

- **Sem pedido extra ao abrir.** Com corpo, o frame sai `disabled` e o Turbo não o carrega. O controller
  marca o frame `complete` e tira o `disabled`; o primeiro reload vem do timer. Com corpo vazio, o frame sai
  sem `disabled` e carrega na hora.
- **A resposta do próprio frame sai sem `src`.** O template recebe o header `Turbo-Frame` como `turbo_frame`.
  Quando ele é o id do componente, o frame da resposta sai sem `src`, que o Turbo recusaria. O frame da página
  fica com o dele, porque a resposta só troca o conteúdo. O `<x-lazy>` faz o mesmo.
- **O servidor decide quando parar.** O controller mora num `<span>` dentro do frame, não no frame. A resposta
  troca o conteúdo do frame mas não os atributos dele; o `<span>` vem na resposta enquanto o polling deve
  seguir. Com `until` verdadeiro, o componente não gera o `<span>`, o morph o remove e o polling para.
- **A própria página pode ser o `src`.** Com o `<x-poll>` dentro de um bloco com o mesmo nome do id, o R03
  responde só o bloco. Uma rota separada também serve, e é melhor quando a página faz trabalho que o polling
  não precisa refazer.

O controller `poll` (`web/assets/poll.js`):

- espera `every` e chama `frame.reload()`; o próximo prazo só começa quando a resposta chega, então nunca há
  dois pedidos ao mesmo tempo;
- com a aba oculta (`document.hidden`) não pede nada; ao voltar, pede na hora se o prazo já passou, ou espera o
  que falta;
- na falha (status de erro, rede, HTML sem o frame) mantém o conteúdo, avisa no console e dobra a espera a cada
  falha seguida, até 5 minutos (nunca menos que `every`); um sucesso volta ao `every`;
- um reload que não veio dele, como o do morph da página, conta como atualização e reinicia o prazo;
- grava a hora da última atualização no `<span>` (`data-poll-at`), que vai junto no snapshot do cache do
  Turbo: voltando pelo histórico, atualiza na hora se o prazo passou;
- para tudo no `disconnect`.

Sessão expirada: igual ao `<x-lazy>`, o Turbo vai ao login com uma visita inteira.

O guia avisa que formulário dentro de `<x-poll>` perde o que foi digitado a cada reload; o campo que precisa
ficar leva `id` e `data-turbo-permanent`, ou o formulário fica fora do frame.

### 3. Filtro `duration_ms`

O `every` vira milissegundos no servidor, para que um valor errado quebre a página no render e não vire
silêncio no navegador:

- `"10s" | duration_ms` dá `10000`;
- aceita `ms`, `s` e `m`, com número inteiro;
- `"10"`, `"fast"` ou `"1.5s"` dão erro de template com o formato esperado;
- `duration_ms(min="1s")` também dá erro abaixo do mínimo. O `<x-poll>` usa `min="1s"`.

Fica no `rwfw-core`, junto de `striptags` e `truncate`, e o guia o descreve junto deles.

### 4. Arquivos no app gerado

Moram em `crates/rwfw-app/web/`, com symlink em `crates/rwfw-cli/template-assets/` e cópia no
`rwfw new app`, como `field` e `reactive.js`:

- `templates/components/lazy/index.html.j2`;
- `templates/components/poll/index.html.j2`;
- `assets/lazy.js`;
- `assets/poll.js`.

O `boot.js` registra os dois controllers:

```js
import LazyController from "/assets/lazy.js"
import PollController from "/assets/poll.js"
window.Stimulus.register("lazy", LazyController)
window.Stimulus.register("poll", PollController)
```

O catálogo `/components` lista os dois sem mudança. Os exemplos `blog` e `shop` do `rwfw new app` não mudam.

### 5. Páginas de demonstração

No módulo `demo`:

- `/demo/lazy`:
  - um painel lento (a rota espera uns 400 ms);
  - um segundo painel bem abaixo da dobra, que só carrega ao rolar;
  - um painel cuja rota dá 500 e mostra o slot de erro;
  - um botão que posta e volta para a mesma página, para ver o morph do R04 sem voltar ao skeleton.
- `/demo/poll`:
  - um job simulado que termina em alguns segundos;
  - polling a cada 1 s na própria página;
  - para com `until`;
  - mostra quantos pedidos o servidor recebeu.

### 6. Guia e skill

- **`docs/FRONTEND.md`**, seção nova "Slow parts and polling", depois de "Turbo Frames and fragments":
  - os dois componentes e a rota da parte lenta;
  - o `src` na própria página;
  - o `until`;
  - o que pausa e o que acontece na falha;
  - os avisos de guard, id e formulário.
- **`docs/FRONTEND.md`, parágrafo dos filtros:** o `duration_ms`. O `TEMPLATE_CONTRACT.md` trata só dos
  templates do gerador e fica como está.
- **Skill `rwfw-frontend`:** quando usar cada um.

## Achados na implementação

1. **O `complete` vindo do servidor não segura a primeira carga.** O e2e viu o pedido do `<x-poll>` sair antes
   do `DOMContentLoaded`. Quando o Turbo registra o `<turbo-frame>`, o navegador chama o
   `attributeChangedCallback` para o `src` que já está no HTML. O `sourceURLChanged` do Turbo apaga o
   `complete` e carrega. A troca: o frame com corpo sai `disabled`, que o Turbo respeita. O controller
   `poll` marca `complete` e tira o `disabled`, depois de `customElements.whenDefined("turbo-frame")`.
2. **A resposta com o próprio `<x-poll>` esvaziava o frame.** O primeiro poll trazia
   `<turbo-frame id="job" src="/demo/poll?job=1">`, com o `src` igual à URL pedida. O Turbo recusa isso
   ("element has a source URL which references itself") e põe um frame vazio no lugar. Acontece com
   qualquer `src`, porque a rota do polling responde com o mesmo componente. A troca: o `View` põe o header
   `Turbo-Frame` no contexto como `turbo_frame`, igual ao `sensitive`, e os dois componentes tiram o `src`
   quando `turbo_frame` é o id deles. A regra do R03 (o bloco aparece igual na página) continua valendo,
   porque a página de comparação é renderizada com o mesmo contexto.
3. **Erro dentro de componente chegava sem motivo.** Com `every="10"`, o log e a página de erro de template
   diziam só "could not render include". O motivo fica na cadeia de `source()` do erro do MiniJinja, que o
   `Display` não mostra. Isso valia para qualquer `<x-…>` e qualquer `include`. O `View` agora lista cada
   causa, no log e na página.
4. **O morph sem `refresh="morph"` pisca o skeleton, mas não fica nele.** Lendo o código, eu esperava que o
   frame comum voltasse ao skeleton e não pedisse de novo. Num teste descartável com um `<turbo-frame
   loading="lazy">` comum no lugar do painel de baixo, o skeleton voltou e o frame foi pedido outra vez,
   visível ou não na tela. O Turbo grava no `src` a URL absoluta da resposta, o morph devolve o caminho
   relativo do HTML, e a troca dispara a carga. Com `refresh="morph"`, o conteúdo fica até a resposta nova; o
   e2e observa o DOM e confirma que o skeleton não volta.
5. **O redirect do "Start an export" recarrega os frames.** A volta de `POST /demo/poll` para
   `/demo/poll?job=N` vira refresh com morph para o Turbo, e os frames com `refresh="morph"` são pedidos uma
   vez. Não atrapalha. O e2e confere a regra da entrada abrindo a URL do job direto.

## Alternativas descartadas

- **Controller no próprio `<turbo-frame>`.** É mais simples, mas o servidor não consegue parar o polling: a
  resposta troca só o conteúdo do frame, nunca os atributos dele. Com o `<span>` dentro, o `until` é um `if`
  no template.
- **Status 286 para parar, como no htmx.** Funcionaria lendo o status no `turbo:before-fetch-response`, mas
  esconde a regra no handler. O `until` fica no template, ao lado do que ele controla.
- **`fetch` e `innerHTML` próprios no lugar do `frame.reload()`.** Perderia o que o Turbo já faz no frame:
  `turbo-visit-control` para o login, morph, `aria-busy`, eventos.
- **Ler `every` no JS.** Um valor errado viraria um `console.error` que ninguém vê, ou um intervalo padrão
  silencioso. O filtro quebra no render, em dev e nos testes.
- **JS servido pelo rwfw (`/__rwfw/poll.js`) em vez de cópia no app.** Correção chegaria sem copiar arquivo,
  mas o `boot.js` é do app de qualquer jeito, e o `reactive.js` firmou o padrão de cópia. Volta a ser pensado
  com o fingerprint de assets (R09) e a import map (R11).
- **SSE para atualizar.** É o R23/R24. O polling é para quando não há quem empurre a mudança.

## Fora do R08

- Streaming da parte lenta na mesma resposta (decidido na rodada 2).
- Pausar o polling quando o frame sai da tela (`IntersectionObserver`).
- Botão "tentar de novo" no erro do `<x-lazy>`; hoje recarregar a página tenta de novo.
- Prop obrigatória no `{#def}` que quebra o render quando falta: hoje `id` ou `src` ausente sai vazio. Vale
  para todos os componentes, é outro item.

## Release

Não quebra API.

`CHANGELOG.md`:

- **Added:**
  - componentes `<x-lazy>` e `<x-poll>` no app gerado;
  - controllers Stimulus `lazy` e `poll`;
  - filtro `duration_ms`;
  - `turbo_frame` no contexto do template;
  - páginas `/demo/lazy` e `/demo/poll`.
- **Fixed:** o erro dentro de componente mostra a causa.

`UPGRADING.md`, sem ação obrigatória. Para adotar num app que já existe:

- copiar os quatro arquivos da tag (`crates/rwfw-app/web/…`);
- pôr as quatro linhas no `boot.js`.

O aviso aos apps sai junto com o da release.

## Testes

- **Unidade (`rwfw-core`):**
  - o template vê `turbo_frame`, e um erro dentro de `include` mostra a causa;
  - `duration_ms` com `ms`, `s`, `m`;
  - erro sem unidade, com decimal, com texto, abaixo do `min`;
  - a mensagem com o formato esperado.
- **Integração (`rwfw-app`):**
  - o `<x-lazy>` gera o frame com `loading`, `target`, `refresh="morph"`, o controller, o `<template>` de erro
    (do slot e o padrão) e o skeleton;
  - `loading="eager"` e um `class` passam;
  - o `<x-poll>` sai `disabled` quando tem corpo e sem quando não tem;
  - com `turbo_frame` igual ao id, os dois saem sem `src`;
  - `every` vira milissegundos;
  - `until` verdadeiro tira o `<span>`;
  - `every="10"` quebra o render;
  - `GET /demo/poll` com `Turbo-Frame: job` devolve só o bloco, sem `src` e com o `<span>`, e conta os polls;
  - o boot falha com `<x-lazy :src="route('/nao-existe')">` (o R07 lê o `:src`).
- **e2e (chromiumoxide, CSP estrita):**
  - o skeleton aparece e depois o conteúdo;
  - o painel abaixo da dobra só é pedido depois de rolar;
  - a rota com 500 mostra o slot de erro e some o skeleton;
  - o botão que volta para a mesma página mantém o conteúdo carregado (morph do R04);
  - o polling atualiza o contador;
  - com a aba oculta (simulada com `visibilityState` e o evento `visibilitychange`) o servidor não recebe
    pedidos, e ao voltar recebe um só, na hora;
  - com o job no fim, os pedidos param;
  - uma rota de polling que falha mantém o conteúdo, e os pedidos se espaçam.
- **Geradores:**
  - o app novo tem os quatro arquivos e o `boot.js` com os dois `register`;
  - o teste do `new_app` confere isso como confere o `reactive`;
  - o `scripts/smoke-template.sh` compila e sobe o app gerado.

## Pronto quando

- As partes 1 a 6 estão no código e na doc, com os testes passando em SQLite e Postgres.
- O R08 está ✅ no roadmap.
