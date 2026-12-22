---
name: rwfw-notifications
description: "Tell a user that something happened in an RWFW app: the bell in the layout and the mail, from one `#[notification]` type. Covers `Notification` (`via`, `to_database`, `to_mail`, `should_send`), `Recipient`, `Via`, `DatabaseMessage`, `MailOut`/`MailMessage`, `state.notify.send_in`, `<x-bell />` and its routes, the preferences (`preferences`, `set_preference`, `mandatory`), the read API (`list`, `mark_read`), forgetting, a channel of the app (`Channel`, `To<C>`) and `app.notifications()` in tests. Use before adding a notifications table, a bell or badge of the app's own, a mail sent by hand to tell a user, or a push/Slack client called from a handler."
---
<!-- rwfw:generated -->

1. Run `rwfw docs notifications` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - every notice to a user is a notification: a `Serialize + Deserialize` type with
     `#[notification(name = "<module>.<notice>")]` on its `impl Notification`, in the module's
     `src/notifications.rs`. Never a notifications table, a badge or a bell of the app's own, and never a
     Mailable sent by hand next to a row of the app's: the bell, the switches and the tests come with it;
   - send with `state.notify.send_in(&db, to, notification)` in the transaction of the fact (the request's or the
     job's), so a rollback takes it; on SQLite through a `ScopedDb`, call it last;
   - `via` decides the channels from the value and the recipient alone, no database, no clock; what may change
     before the worker runs (the order was cancelled) goes in `should_send`;
   - the data carry ids, with `#[serde(default)]` on a new field; the bell's text is ready, in the recipient's
     language (`Recipient::user(id).locale(..)`); `DatabaseMessage::url` is a path of the app (`route!(..)`);
   - `Recipient::user(id)` takes `CurrentUser.id`; `Recipient::email(addr)` is someone without an account (mail
     only); `.mail_to(addr)` fixes the address of a notice about the account itself (password or e-mail changed);
   - the mail is `MailOut::message(MailMessage::new(..).line(..).action(label, path))`, or
     `MailOut::mailable(m)` with a Mailable of the app built with `to.address()` alone, `sensitive` when the
     notification is;
   - the layout has `<x-bell />` once; a bell of the app overrides `rwfw/notifications/bell.html.j2` and keeps the
     `frame` id; without Turbo, use the API (`unseen`, `list`, `mark_read`);
   - the user of the API and of `set_preference` comes from the session (`CurrentUser.id`), never from the URL
     or a form; the screen of preferences is the app's, built from `state.notify.preferences(..)`;
   - `mandatory` only for what the user must get (security, money);
   - deleting a user calls `state.notify.forget_user(..)`, removing a member `forget_member(..)`, and a row that
     speaks of someone sets `.about("auth.user:<id>")` for `forget_about(..)`;
   - a push or chat channel is an `impl Channel` registered with `RwfwApp::notification_channel(..)`, plus
     `impl To<C>` on the notification; outside production it needs `notifications.deliver: true`;
   - a test creates the user with `UserFactory` (a `Recipient::user` without a row in `auth_users` fails the
     test), then `app.notifications().assert_notified::<N>(to).await`, `assert_stored(..)`, `app.jobs().drain()`
     and `app.mail().last_to(..)`; `app.notifications().render(value, to).await` renders every path.
3. Verify: `cargo test --workspace`; in development, sign in and watch the bell, and `/__rwfw/mail` previews
   `rwfw.notification`.
