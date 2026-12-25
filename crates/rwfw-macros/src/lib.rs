use proc_macro::TokenStream;

mod authz;
mod channel;
mod embed_locales;
mod embed_templates;
mod event;
mod factory;
mod input;
mod job;
mod listener;
mod mailable;
mod notification;
mod reactive;
mod route;
mod routes;
mod sql;
mod test;

/// Proc macro that generates an Axum Router from the file structure in `src/routes/`.
///
/// Convention:
/// - `index.rs` maps to the directory's root path
/// - `[param].rs` maps to `/{param}` dynamic segments
/// - Function names map to HTTP methods: `get`, `post`, `put`, `delete`, `patch`
///
/// Example:
/// ```ignore
/// #[rwfw_routes("src/routes")]
/// pub struct MyModule;
/// ```
#[proc_macro_attribute]
pub fn rwfw_routes(attr: TokenStream, item: TokenStream) -> TokenStream {
    routes::rwfw_routes_impl(attr, item)
}

/// The URL of a route: `route!("/blog/posts/{id}", id = post.id)`.
///
/// - The path is the route's full pattern, as `RwfwApp` mounts it (`/blog/posts/{id}`).
/// - Every parameter must be given, as `name = expr` or just `name`; this is checked at compile
///   time. The values are `impl Display`, percent-encoded.
/// - Any other name goes to the query string, sorted by name:
///   `route!("/auth/login", return_to = target)`.
/// - `RwfwApp::build` checks every `route!` in the binary against the route table, and stops the
///   boot when one names no route.
///
/// ```ignore
/// Redirect::to(&route!("/blog/posts/{id}", id = post.id))
/// ```
#[proc_macro]
pub fn route(input: TokenStream) -> TokenStream {
    route::route_impl(input)
}

/// The name of a declared channel: `channel!("shop.orders.{id}", id = order.id)?`.
///
/// - The pattern is one of a `channels.rs` (`docs/STREAMS.md`). Its parameters must be given,
///   as `name = expr` or just `name`, and nothing else; this is checked at compile time.
/// - The values are `impl Display`, encoded so that any text makes a valid segment
///   (`acme.com` becomes `acme:2Ecom`).
/// - It returns `Result<ChannelName, ChannelError>`: only an empty value, or a name over 200
///   bytes, is an error.
/// - `RwfwApp::build` checks every `channel!` in the binary against the declared channels, and
///   stops the boot when one names none.
///
/// ```ignore
/// state.bus.publish_in(&txn, Message::new(channel!("shop.orders.{id}", id = order.id)?, order.id)).await?;
/// ```
#[proc_macro]
pub fn channel(input: TokenStream) -> TokenStream {
    channel::channel_impl(input)
}

/// A job type: `#[job(name = "billing.send_receipt", queue = "mail")]` on an `impl Job for T`
/// block. It writes the trait's `NAME`, `HAS_ON_DEAD`, `options()` and, with `key = ".."`,
/// `key()`, checks every key at compile time, and registers the type, so the worker of the
/// binary runs it.
///
/// ```ignore
/// #[job(name = "billing.send_receipt", queue = "mail", unique = "active", key = "{invoice_id}")]
/// impl Job for SendReceipt {
///     async fn run(self, ctx: JobContext) -> Result<(), JobError> { Ok(()) }
/// }
/// ```
///
/// The keys: `name` (required), `queue`, `priority`, `attempts`, `backoff`, `backoff_max`,
/// `timeout`, `unique` (`"pending"` or `"active"`), `debounce` with `max_wait`, `throttle` with
/// `throttle_drop`, `after_dead`, `key`, `expire_after`, `sensitive`, `unscoped = "reason"` and
/// `max_snoozes`. Durations are `"500ms"`, `"15s"`, `"5m"`, `"1h"` or `"7d"`. The guide is
/// `docs/JOBS.md` (`rwfw docs jobs`).
#[proc_macro_attribute]
pub fn job(attr: TokenStream, item: TokenStream) -> TokenStream {
    job::job_impl(attr, item)
}

/// `#[mailable(name = "billing.receipt", ..)]` on an `impl Mailable for T` block: the
/// constants and `options` of a mail, checked at compile time, and the registration of the job
/// `mail:billing.receipt` that sends it.
///
/// ```ignore
/// #[mailable(name = "billing.receipt")]
/// impl Mailable for Receipt {
///     fn envelope(&self) -> Envelope { Envelope::to(self.to.clone()).subject("Your receipt") }
///     async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> { .. }
///     fn preview() -> Self { .. }
/// }
/// ```
///
/// The keys: `name` (required), `template`, `queue` (`"mail"`), `sensitive` (on),
/// `ledger_subject`, `attempts` (10), `timeout` (`"5m"`), `expire` (`"24h"`), `on_uncertain`
/// (`"resend"` or `"skip"`) and `unscoped = "reason"`. The guide is `docs/MAIL.md`
/// (`rwfw docs mail`).
#[proc_macro_attribute]
pub fn mailable(attr: TokenStream, item: TokenStream) -> TokenStream {
    mailable::mailable_impl(attr, item)
}

/// A notification: `#[notification(name = "shop.order_shipped")]` on an
/// `impl Notification for T` block. It writes `NAME`, `JOB_NAME`, `MANDATORY`, `WHEN` and
/// `options`, the markers that let `Via` ask for the channel methods the block has, and
/// registers the type and its job `notification:<name>`. Keys: `name` (segments of `[a-z0-9_]`
/// joined by `.`, up to 87 bytes), `mandatory`, `queue` (default `notifications`), `attempts`
/// (5), `backoff`, `timeout`, `sensitive` (on by default), `unscoped = "reason"`,
/// `when = path::to::fn` and `renamed_from = "old.name"`. The guide is
/// `docs/NOTIFICATIONS.md` (`rwfw docs notifications`).
#[proc_macro_attribute]
pub fn notification(attr: TokenStream, item: TokenStream) -> TokenStream {
    notification::notification_impl(attr, item)
}

/// Raw SQL whose captured variables go as bind parameters: `sql!("SELECT .. WHERE id = {id}")`.
///
/// Use it as `rwfw_core::sql!`, which returns a `rwfw_core::sql::Sql`. In the string:
///
/// - `{name}` or `{name.field}` is a bind parameter, `$1` on Postgres and `?` on SQLite. A nested
///   `Sql` in `{}` goes in with its own parameters.
/// - `{name:raw}` goes into the text as it is, and takes only a `&'static str`: a table chosen by
///   a `match`, SQL that differs by backend.
/// - `{name:list}` is one parameter per item: `id IN ({ids:list})`.
/// - `{{` and `}}` are literal braces; `$1` written by hand is refused.
///
/// The guide is `docs/SQL.md` (`rwfw docs sql`).
#[proc_macro]
pub fn sql(input: TokenStream) -> TokenStream {
    sql::sql_impl(input)
}

/// The templates under a folder of the crate, compiled into the binary: the value of a module's
/// `fn templates()`. Each file ending in `.j2` or `.html` becomes `("<path under the folder>",
/// include_str!(..))`, sorted. A folder that is empty or missing gives an empty list.
///
/// ```ignore
/// fn templates(&self) -> &'static [(&'static str, &'static str)] {
///     rwfw_macros::embed_templates!("web/templates")
/// }
/// ```
///
/// `include_str!` tracks only the files it already holds: a new file needs a `build.rs` with
/// `println!("cargo:rerun-if-changed=web/templates");`. The guide is `docs/MODULES.md`.
#[proc_macro]
pub fn embed_templates(input: TokenStream) -> TokenStream {
    embed_templates::embed_templates_impl(input)
}

/// The message catalogs under a folder of the crate, compiled into the binary: the value of a
/// module's `fn locales()`. Each file ending in `.yaml` or `.yml` becomes `("<path under the
/// folder>", include_str!(..))`, sorted, and its name is the locale (`pt-BR.yaml`). A folder
/// that is empty or missing gives an empty list. The keys of the files start with the module's
/// name.
///
/// ```ignore
/// fn locales(&self) -> &'static [(&'static str, &'static str)] {
///     rwfw_macros::embed_locales!("web/locales")
/// }
/// ```
///
/// As with `embed_templates!`, a new file needs a `build.rs` with
/// `println!("cargo:rerun-if-changed=web/locales");`. The guide is `docs/I18N.md`.
#[proc_macro]
pub fn embed_locales(input: TokenStream) -> TokenStream {
    embed_locales::embed_locales_impl(input)
}

/// A form or JSON body the handler gets only authorized and valid.
///
/// ```ignore
/// #[input(authorize = can("blog.posts.create"))]
/// #[derive(Debug, serde::Deserialize, Validate)]
/// pub struct CreatePostInput {
///     #[validate(length(min = 1, max = 200, message = "Title is required"))]
///     pub title: String,
/// }
///
/// async fn post(user: CurrentUser, input: CreatePostInput) -> Result<Response, AppError> { .. }
/// ```
///
/// - `authorize` is required, so every form says who may send it:
///   - `anyone`: signed in or not (login, sign-up, contact);
///   - `authenticated`: anyone signed in;
///   - `can("perm")`: a signed-in user with the RBAC permission (an admin has all);
///   - `can_on(Action::X, Type, "param")`: a role on a resource (R33). It reads the route's
///     parameter `param` as the `Id` of `Type: Load` and checks `Action::X` on it, with the
///     `refine`: not found or not visible is 404, visible without the action is 403;
///   - a path to `async fn(auth: &mut Authorize<'_>) -> Result<bool, AppError>`, for a rule about
///     the record (`auth.user()`, `auth.state()`, `auth.path().await?`).
/// - `check` is optional: a path to
///   `async fn(input: &CreatePostInput, auth: &mut Authorize<'_>) -> Result<(), AppError>` for
///   the rules `validator` cannot see, such as a value already in the database. Return
///   `Err(AppError::Validation(..))` for errors of fields.
/// - It writes `FromRequest` for the struct: the handler takes `input: CreatePostInput`, as its
///   last argument. The struct still derives `Deserialize` and `Validate` itself.
/// - The extractor authorizes, then reads the body (form or JSON), then validates and checks. A
///   form posted from a page that fails goes back to it with `errors` and `old`; an API gets 422
///   JSON. A request with `Precognition: true` (live validation) gets the validation alone, and
///   the handler does not run. See `rwfw_core::input` and `rwfw_core::precognition`.
#[proc_macro_attribute]
pub fn input(attr: TokenStream, item: TokenStream) -> TokenStream {
    input::input_impl(attr, item)
}

/// A test with the app in memory, on a database and a clock of its own.
///
/// ```ignore
/// use rwfw_core::testing::TestApp;
///
/// #[rwfw_macros::test]
/// async fn the_home_page_opens(app: TestApp) {
///     app.get("/").await.assert_ok();
/// }
/// ```
///
/// - It becomes a `#[test]` that runs the body on a tokio runtime, `current_thread` unless
///   `flavor = "multi_thread"`.
/// - With `app: TestApp`, the app comes from the package's `build_router` and `run_migrations`
///   (the two fns a generated `lib.rs` exports), read with the package's `config/test.yaml`.
///   `app = path::to::fn` names another factory, an `async fn() -> TestApp` that usually calls
///   `TestApp::builder()`. The body runs inside the app's clock.
/// - Without a parameter, it only runs the body, like `#[tokio::test]`.
/// - The fn returns `()` or a `Result<(), E>` with `E: Debug`.
///
/// The app needs `rwfw-core` with the `testing` feature in its dev-dependencies. See
/// `rwfw_core::testing` and the guide `docs/TESTING.md`.
#[proc_macro_attribute]
pub fn test(attr: TokenStream, item: TokenStream) -> TokenStream {
    test::test_impl(attr, item)
}

/// `#[derive(authz::Role)]`: the roles of a resource type (`rwfw_core::authz`).
#[proc_macro_derive(AuthzRole, attributes(authz))]
pub fn derive_authz_role(item: TokenStream) -> TokenStream {
    authz::derive(item, "Role")
}

/// `#[derive(authz::Action)]`: the actions of a resource type (`rwfw_core::authz`).
#[proc_macro_derive(AuthzAction, attributes(authz))]
pub fn derive_authz_action(item: TokenStream) -> TokenStream {
    authz::derive(item, "Action")
}

/// A test factory: the builder of rows with sample data. See `rwfw_core::testing::Factory`,
/// which re-exports it next to the trait.
#[proc_macro_derive(Factory, attributes(factory))]
pub fn derive_factory(item: TokenStream) -> TokenStream {
    factory::derive_factory(item)
}

#[proc_macro_derive(ReactiveComponent, attributes(reactive))]
pub fn derive_reactive_component(item: TokenStream) -> TokenStream {
    reactive::derive_reactive_component(item)
}

#[proc_macro_attribute]
pub fn reactive_actions(attr: TokenStream, item: TokenStream) -> TokenStream {
    reactive::reactive_actions(attr, item)
}

#[proc_macro_attribute]
pub fn action(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let item: proc_macro2::TokenStream = item.into();
    quote::quote! {
        compile_error!("#[action] can only be used inside an impl block annotated with #[reactive_actions]");
        #item
    }
    .into()
}

/// An event: `#[derive(Event)]` with `#[event(broadcast = "shop.orders.{order_id}", id = order_id)]`.
///
/// - `broadcast = "pattern"` (up to 8, repeatable): one bus message each time the event is
///   dispatched. Each `{param}` must be a field of the struct (checked at compile time, with the
///   rules of `channel!`), and the field must be `Display`.
/// - `id = field` (optional): the message's `id`. Without it the `id` is empty.
/// - `name = "shop.order_shipped"` (optional): the name in logs and test failures. Without it, the
///   path of the type.
/// - It applies to a struct with named fields, or a unit struct, with no generics.
/// - `RwfwApp::build` checks each `broadcast` against the declared channels.
///
/// ```ignore
/// #[derive(Event)]
/// #[event(broadcast = "shop.orders.{order_id}", broadcast = "shop.board", id = order_id)]
/// pub struct OrderShipped {
///     pub order_id: i64,
///     pub carrier: String,
/// }
/// ```
///
/// The guide is `docs/EVENTS.md`.
#[proc_macro_derive(Event, attributes(event))]
pub fn derive_event(item: TokenStream) -> TokenStream {
    event::derive_event(item)
}

/// A listener of the transaction: `#[listener(name = "shop.record_shipment")]` on an
/// `async fn(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), E>` with
/// `E: Into<AppError>`.
///
/// - `name` is required: `[a-z0-9_.:-]`, 1 to 91 bytes, unique in the program. It is the name in
///   logs and in tests.
/// - The listener runs inside `state.dispatch(..)`, in the transaction of the dispatch, in the
///   order of the names; an error rolls back what the listeners did.
/// - The function stays as written; the macro registers it for the event type.
///
/// With `queued`, the listener runs in the worker, after the commit, with retries:
/// `#[listener(queued, name = "shop.email_customer", queue = "mail", attempts = 5)]` on an
/// `async fn(event: OrderShipped, ctx: JobContext) -> Result<(), E>` with `E: Into<JobError>`.
///
/// - The event goes by value, and must be `Serialize + DeserializeOwned`: it is the job's args
///   (`jobs.max_args_bytes` applies; an event over it makes the dispatch fail, and nothing runs).
/// - The dispatch enqueues the job, named `listener:<name>`, in its own transaction, with the
///   scope of the connection, and the depth the event was dispatched at.
/// - The keys `queue`, `attempts`, `backoff`, `timeout`, `unique` (`"pending"` or `"active"`),
///   `sensitive` and `when` are those of `#[job]`; they are errors without `queued`.
///
/// The guide is `docs/EVENTS.md`.
#[proc_macro_attribute]
pub fn listener(attr: TokenStream, item: TokenStream) -> TokenStream {
    listener::listener_impl(attr, item)
}
