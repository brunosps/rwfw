# Features

A function of the app turned on or off by command, without releasing a version, for everyone at once. The app
declares each feature in the code, and whoever runs it changes it in the terminal. The values live in
`state.features`; the table `rwfw_features` has a row only for what a command changed.

```rust
rwfw_core::feature! {
    /// The new checkout, with the address on the same page.
    pub NEW_CHECKOUT = "new-checkout", default: false;
}

if state.features.on(NEW_CHECKOUT) { /* .. */ }
```

```html
{% if feature("new-checkout") %} … {% endif %}
```

A name is lower-case ASCII letters, digits and `-`, 1 to 64 characters. The `///` lines are the description
`features list` shows.

## Commands

```text
rwfw features list
rwfw features on new-checkout --reason "approved in staging"
rwfw features off new-checkout
rwfw features reset new-checkout      # the value of the code again
```

`on` and `off` take one or more names. A reason has up to 500 characters on one line. In production they run as
`<app> __rwfw features:<what>`. Each change is logged with the value before and after and the reason; the command
does not know who ran it.

## Rules

- Reading a feature asks the database nothing.
- A request sees the same value from start to end, in the handler and in the templates, even when it changes in
  the middle. So does an attempt of a job.
- On Postgres a change reaches every server and worker at once, over the bus, and each process also reads the
  table every 30 s. On SQLite a command is another process, so the app takes up to 30 s to see it. The command
  works with `bus.listen_url` down too, and says that the change takes up to 30 s.
- A name the code does not declare is refused by the command, and fails the page in a template. Two features of
  the same name stop the boot.
- A row left by a feature that left the code shows in `list` as `not declared`; `reset` deletes it.
- With the database down, the app keeps the last values and logs a warning. When the reading fails at the boot,
  the app does not start: with the code's values, a feature turned off in a hurry would come back on. A table
  that does not exist yet is the exception: the code's values count, and the log says to run `migrate`.
- A fragment kept in the cache stays as it was until it expires. When it depends on a feature, put the value in
  the cache key.
- A feature is not a permission or a secret: who may see a function is for the authorization.
- A template with a variable or a macro of its own named `feature` keeps it, and does not reach this one.

An app that declares no feature neither reads the table nor listens to the bus.

## In tests

`app.set_feature(NEW_CHECKOUT, true).await` changes the value for that test app alone.
