---
name: rwfw-frontend
description: "Build RWFW pages: MiniJinja templates, layouts, forms and validation errors, components, Turbo, Stimulus controllers and real-time updates. Use for any HTML, CSS or browser-side behavior in an RWFW app."
---
<!-- rwfw:generated -->

1. Run `rwfw docs frontend` and read the whole guide; it is the version of RWFW this app uses. For
   server-driven interactive components, also read `rwfw docs reactive`.
2. Follow an existing page and layout in this app before inventing a pattern.
3. Rules that matter here:
   - no npm, Node or bundler; a third-party library comes in with `rwfw vendor add <package>[@<version>]`
     (or `--file <path>` for one file of the package, such as a stylesheet), never with `curl` or a CDN
     URL in the HTML. Import it by the name the command prints (`import { Chart } from "chart.js"`),
     which the layout's import map resolves; `rwfw vendor add` on the same package upgrades it without
     touching that import, and `rwfw vendor remove <package>` takes it out. A Stimulus component from npm
     (`@stimulus-components/*`) comes in the same way and uses the app's Stimulus. Never edit `web/vendor`
     or `web/vendor.lock` by hand (section "Third-party JavaScript" of the guide);
   - no inline `<script>` and no `on*=` attributes, because the Content Security Policy blocks them;
     behavior goes in a Stimulus controller. The layout's `{{ importmap(..) }}` is the one inline script,
     allowed by its hash: keep it before `{% block head %}` and before any module (section "The import
     map" of the guide);
   - text the user reads goes in the catalog, `web/locales/<locale>.yaml`, and the template reads it with
     `{{ t("app.home.title") }}`, never a literal in one language. Rust uses the `Locale` extractor with
     `i18n::key!("..")`, and a plural is `t("..", count=n)`. A field's name in an error is `fields.<field>`
     (`rwfw docs i18n`);
   - every form carries `<input type="hidden" name="_csrf" value="{{ csrf_token }}">`. Its handler takes
     a struct marked `#[rwfw_macros::input(authorize = ..)]` (never a bare `Form<T>`), and returns
     `AppError::Validation` for an error found later; the form then goes back to its page, which reads
     `errors.<field>` and fills each field with `old.<field> | default(..)`. Never re-render the form
     from the POST handler (section "Forms & validation" of the guide);
   - a rule that asks the database ("email already taken") goes in the input's `check = path::to::fn`,
     not in the handler, so it runs on submit and in live validation (section "Rules that need the app"
     of the guide);
   - a form whose handler takes an `#[input]` may validate live with `data-controller="precognition"`;
     each field needs its error element marked `data-precognition-error-for="<name>"` (`<x-field>` has
     it). Never put the attribute on a form whose handler does not take an `#[input]` (section "Live
     validation" of the guide);
   - update and delete forms keep `method="post"` and carry `<input type="hidden" name="_method"
     value="put">` (or `patch`, `delete`) to the resource URL, whose route has `.put(..)` or `.delete(..)`;
     never `<form method="put">`, which becomes a GET without Turbo (section "PUT, PATCH and DELETE from a
     form" of the guide);
   - an internal link or form action is `{{ route('/blog/posts/{id}', id=post.id) }}`, and a redirect
     `Redirect::to(&route!("/blog/posts/{id}", id = post.id))` (`rwfw_macros::route`), with the route's
     full path; never a URL built by hand. The values come out URL-encoded, other keywords become the
     query, and the boot fails when a link names no route (section "Links and redirects" of the guide);
   - a file of `web/assets` (CSS, JS, image) is linked as `{{ asset('app.css') }}`, never as
     `/assets/app.css` written by hand: the URL carries the file's hash and is cached for a year, and the
     boot fails when the file is not there. A module imports another file of `web/assets` by its path
     (`import Poll from "/assets/poll.js"`), and the import map gives that path its version (section
     "Assets & the shell" of the guide);
   - a `<turbo-frame id="x">` goes inside a template block named `x`, so a request from the frame gets
     only that block; keep any `if` that guards the frame inside the block (section "Turbo Frames and
     fragments" of the guide);
   - a part of a page that is slow to compute is an `<x-lazy id=".." :src="route(..)">` with a skeleton
     as its body, loaded from a route of its own; a part that must refresh on its own is an `<x-poll
     id=".." every="10s" :src="route(..)" :until="..">`, never a `setInterval`; either route answers with
     a template whose block, named like the frame id, holds the frame (section "Slow parts and polling"
     of the guide);
   - a GET link that is expensive or changes something gets `data-turbo-prefetch="false"`, and its route
     the `rwfw_core::view::no_prefetch` middleware; a link or form whose answer redirects to another site
     (an identity provider) gets `data-turbo="false"`; a route with personal data that must not stay in
     the browser after logout gets the `rwfw_core::view::sensitive` middleware (section "Navigation
     policy" of the guide);
   - a page names itself in `{% block title %}` without the app's name, which the layout adds; a public
     page also fills `description` (`| striptags | truncate(160)`) and `image`, and `app.url` must be set
     for previews to find the image (section "Page metadata" of the guide);
   - a page that shows what others or a job change is `<x-stream :channel="channel('shop.orders.{id}',
     id=order.id)" />`, never a hand-written SSE route or `<turbo-stream-source>`, and `state.broadcaster`
     is gone. The layout needs `<meta name="turbo-refresh-method" content="morph">` and `<meta
     name="turbo-refresh-scroll" content="preserve">`, which `rwfw new app` writes; a `<turbo-frame src>` on
     the page needs `refresh="morph"`. The module declares the channel and who may listen in
     `src/channels.rs`, and the handler or job that writes publishes after the write
     (`channel!(..)`, `publish_in(&db, ..)` in the transaction of a `ScopedDb`). A GET never publishes. A
     template variable named `channel` hides the function. The messages carry no HTML: the page GETs
     itself again (use the `rwfw-streams` skill; `rwfw docs streams`).
4. Verify: `cargo check --workspace` and `rwfw vendor verify`, then load the page under `rwfw dev` with the
   browser console open: a CSP violation shows there.
