# Reactive Components

Reactive components are stateless server-rendered Rust structs. The DOM stores a
signed token with the component name and serialized state; actions post that
token to `/__rwfw/reactive/actions`, the server verifies it, dispatches a
declared action, re-renders the MiniJinja template, and returns a Turbo Stream
replacement.

```rust
#[derive(Serialize, Deserialize, ReactiveComponent)]
#[reactive(name = "counter", template = "demo/reactive/counter")]
pub struct Counter {
    pub count: i64,
}

#[reactive_actions]
impl Counter {
    #[action]
    fn increment(&mut self, _ctx: &Ctx<'_>) {
        self.count += 1;
    }

    #[action]
    fn set(&mut self, _ctx: &Ctx<'_>, value: i64) {
        self.count = value;
    }
}
```

Render from a handler with `View::reactive`:

```rust
async fn counter(v: View) -> Response {
    let counter = v.reactive(&Counter { count: 0 });
    v.render("demo/counter", serde_json::json!({ "counter": counter }))
}
```

Use `{{ counter|safe }}` in the page template. Inside the component template,
`on()` emits the generic Stimulus trigger attributes:

```jinja
<button type="button" {{ on("increment") }}>+</button>
<button type="submit" {{ on("set", event="submit") }}>Set</button>
```

Set `RWFW_SECRET_KEY` in production when any reactive component is registered.
Development and test derive a stable local key if it is absent.

The key is the config's `secret_key`. It comes from `secret_key` in the config files, from
`RWFW_SECRET_KEY` over the files, and from `RWFW__SECRET_KEY`, the form of every other key, over both.
Before 0.1.0-alpha.22 the loader read only `RWFW__SECRET_KEY`, and `RWFW_SECRET_KEY` was ignored. Both
variables set with different values stop the boot with `RWFW_SECRET_KEY and RWFW__SECRET_KEY are both
set, with different values`; the same value in both is fine. An empty `RWFW__SECRET_KEY` beside
`RWFW_SECRET_KEY` would hide it, so it stops the boot too.

An app that set `RWFW_SECRET_KEY` before 0.1.0-alpha.22 signed its tokens with `secret_key` from its
files, or in development with the derived key. It now signs them with `RWFW_SECRET_KEY`, and the pages
open during the deploy hold tokens that no longer verify until they reload.

The same secret keys the stored form of the sensitive rate limits, such as mod-auth's sign-in limits:
changing it starts those counts over (`rwfw docs limits`).
