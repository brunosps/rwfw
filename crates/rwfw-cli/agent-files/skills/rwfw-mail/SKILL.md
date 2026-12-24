---
name: rwfw-mail
description: "Send transactional mail from an RWFW app: a receipt, an invite, a password reset, a notice to an admin. Covers the Mailable (`#[mailable]`, `envelope`, `context`, `preview`, `failed`), the templates under `web/templates/mail/`, `state.mail.send_in`, the transports and failover (`smtp`, `ses`, `log`, a transport of the app), the ledger `rwfw_mails`, staging (`redirect_to`, `allow_domains`), Mailpit and `/__rwfw/mail` in development, `rwfw mail` and `app.mail()` in tests. Use before adding lettre, an SMTP client, an e-mail provider's SDK, or a job that sends mail."
---
<!-- rwfw:generated -->

1. Run `rwfw docs mail` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - every mail is a Mailable: a `Serialize + Deserialize` type with `#[mailable(name = "<module>.<mail>")]`
     on its `impl Mailable`, in the module's `src/mail.rs`. Never lettre, an SMTP client or a provider's SDK
     of the app's own, and never a job that sends mail by hand;
   - send with `state.mail.send_in(&db, mail)` in the request's (or job's) transaction, so a rollback takes
     the mail; `state.mail.send(mail)` only where there is no transaction, and then it has no tenant;
   - the data carry ids and what the mail needs to be built again, never a PDF: `context` reads the database
     and attaches files (`ctx.attach`). A link's token is created before `send_in` and goes in the data;
     `context` runs again on each attempt;
   - `MailError::skip(..)` when the mail no longer makes sense (the order was cancelled); `MailError::fatal(..)`
     when it can never be built; any other error retries;
   - templates `web/templates/mail/<mail>.html.j2` and/or `.txt.j2` extend `rwfw/mail/layout.html.j2` /
     `.txt.j2`; links use `route()`, `asset()` or `absolute_url()`, which are absolute in a mail; the
     preheader is hidden with `display: none`; no `<link rel="stylesheet">` (styles go in `<style>`, inlined);
   - the texts go in the catalog, with `t()` in the templates and in `<mail>.subject.txt.j2`, or `Locale` in
     Rust, never a literal in one language. A mail takes `Mailable::locale()`, then the language of the request
     that sent it, then `app.locale`; one to the owner of an address that someone else triggered is sent
     inside `state.default_locale().scope(..)` (`rwfw docs i18n`, "Outside a request");
   - the data are `sensitive` by default: leave it, unless the mail carries nothing personal and must be
     retried by hand (`sensitive = false`);
   - `on_uncertain = "skip"` for a mail that must not arrive twice (a one-time code); a short `expire` for a
     code that expires, and `Delivery::new(m).expire_after(..)` shorter than the life of a link the mail
     carries; `failed` marks rather than undoes when `failure.maybe_delivered()`;
   - a module's mail that only some apps want takes `#[mailable(.., when = crate::config::<feature>_on)]`:
     with it false the app has no such mail, needs no transport for it, and `send_in` returns
     `MailSendError::Off`. Keep the code that sends it behind the same switch; never check the config by
     hand around `send_in` instead;
   - transports live in the config (`mail.transports`, `mail.send_by`); passwords only by `password_env`.
     Outside production, set `mail.redirect_to` or `mail.allow_domains`; `mail.deliver: true` only where real
     customers should get mail;
   - one recipient per mail; an audit copy is a mail of its own;
   - a test checks `app.mail().assert_queued::<T>(..)` before `app.jobs().run_due()`, then
     `app.mail().last_to(..)`; a failover test uses `app.mail().transport(name).fail_next(..)`.
3. Verify: `cargo test --workspace`; in development, `/__rwfw/mail` renders each Mailable and Mailpit
   (<http://localhost:8025>) shows what was sent; `rwfw mail send-test --to E` checks a transport.
