//! `#[job(name = "..", ..)]` on an `impl Job for T` block: the name, the options and the key of
//! a job type, checked at compile time, and its registration. The guide is `docs/JOBS.md`.

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::{ToTokens, quote};
use syn::spanned::Spanned;
use syn::{ImplItem, ItemImpl, LitBool, LitInt, LitStr, parse_macro_input};

/// The crates whose jobs may use the `rwfw.` prefix (as the boot's check).
pub(crate) const FRAMEWORK_CRATES: [&str; 4] =
    ["rwfw_core", "rwfw_tauri", "rwfw_cli", "rwfw_shared"];

const KEYS: &str = "name, queue, priority, attempts, backoff, backoff_max, timeout, unique, \
                    debounce, max_wait, throttle, throttle_drop, after_dead, key, expire_after, \
                    sensitive, unscoped, max_snoozes, when";

pub fn job_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemImpl);
    match expand(attr.into(), item) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[derive(Default)]
pub(crate) struct Attributes {
    name: Option<LitStr>,
    pub(crate) queue: Option<LitStr>,
    priority: Option<i16>,
    pub(crate) attempts: Option<u32>,
    pub(crate) backoff: Option<u64>,
    backoff_max: Option<u64>,
    pub(crate) timeout: Option<u64>,
    pub(crate) unique: Option<LitStr>,
    debounce: Option<u64>,
    max_wait: Option<(u64, Span)>,
    throttle: Option<u64>,
    throttle_drop: Option<Span>,
    after_dead: Option<(u64, Span)>,
    key: Option<LitStr>,
    expire_after: Option<u64>,
    pub(crate) sensitive: bool,
    unscoped: Option<LitStr>,
    max_snoozes: Option<u32>,
    when: Option<syn::Path>,
}

fn expand(attr: proc_macro2::TokenStream, item: ItemImpl) -> syn::Result<proc_macro2::TokenStream> {
    let mut attributes = Attributes::default();
    let parser = syn::meta::parser(|meta| {
        let key = meta
            .path
            .get_ident()
            .map(|ident| ident.to_string())
            .unwrap_or_default();
        match key.as_str() {
            "name" => attributes.name = Some(meta.value()?.parse()?),
            "queue" => attributes.queue = Some(meta.value()?.parse()?),
            "priority" => {
                let value: syn::Expr = meta.value()?.parse()?;
                attributes.priority = Some(integer(&value, "priority")?);
            }
            "attempts" => attributes.attempts = Some(attempts(&meta)?),
            "max_snoozes" => {
                let value: LitInt = meta.value()?.parse()?;
                attributes.max_snoozes = Some(value.base10_parse()?);
            }
            "backoff" => attributes.backoff = Some(duration(&meta.value()?.parse()?)?),
            "backoff_max" => attributes.backoff_max = Some(duration(&meta.value()?.parse()?)?),
            "timeout" => attributes.timeout = Some(timeout(&meta)?),
            "unique" => attributes.unique = Some(unique(&meta)?),
            "debounce" => attributes.debounce = Some(duration(&meta.value()?.parse()?)?),
            "max_wait" => {
                let value: LitStr = meta.value()?.parse()?;
                attributes.max_wait = Some((duration(&value)?, value.span()));
            }
            "throttle" => attributes.throttle = Some(duration(&meta.value()?.parse()?)?),
            "throttle_drop" => {
                if flag(&meta)? {
                    attributes.throttle_drop = Some(meta.path.span());
                }
            }
            "after_dead" => {
                let value: LitStr = meta.value()?.parse()?;
                attributes.after_dead = Some((duration(&value)?, value.span()));
            }
            "key" => attributes.key = Some(meta.value()?.parse()?),
            "expire_after" => attributes.expire_after = Some(duration(&meta.value()?.parse()?)?),
            "sensitive" => attributes.sensitive = flag(&meta)?,
            "unscoped" => {
                let value: LitStr = meta.value()?.parse()?;
                if value.value().trim().is_empty() {
                    return Err(syn::Error::new(
                        value.span(),
                        "unscoped needs the reason: unscoped = \"billing: accounts to charge\"",
                    ));
                }
                attributes.unscoped = Some(value);
            }
            "when" => attributes.when = Some(when_path(&meta)?),
            _ => {
                return Err(
                    meta.error(format!("#[job] does not know `{key}`; its keys are {KEYS}"))
                );
            }
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;

    let Some((_, trait_path, _)) = &item.trait_ else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[job] goes on an `impl Job for T` block",
        ));
    };
    if trait_path
        .segments
        .last()
        .is_none_or(|last| last.ident != "Job")
    {
        return Err(syn::Error::new_spanned(
            trait_path,
            "#[job] goes on an `impl Job for T` block",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[job] takes a type without generics: each job type has one stable name",
        ));
    }
    let Some(name) = &attributes.name else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[job] needs `name = \"module.job\"`: the stable name stored in each row",
        ));
    };
    check_name(name)?;
    if name.value().starts_with("mail:") {
        return Err(syn::Error::new(
            name.span(),
            "the `mail:` prefix belongs to the jobs of the mailables: declare a mail with \
             #[mailable(name = \"..\")], or name the job `<module>.<job>`",
        ));
    }
    if name.value().starts_with("notification:") {
        return Err(syn::Error::new(
            name.span(),
            "the `notification:` prefix belongs to the jobs of the notifications: declare one \
             with #[notification(name = \"..\")], or name the job `<module>.<job>`",
        ));
    }
    if name.value().starts_with("listener:") {
        return Err(syn::Error::new(
            name.span(),
            "the `listener:` prefix belongs to the jobs of the queued listeners: declare one with \
             #[listener(queued, name = \"..\")], or name the job `<module>.<job>`",
        ));
    }
    let crate_name = std::env::var("CARGO_CRATE_NAME").unwrap_or_default();
    if name.value().starts_with("rwfw.") && !FRAMEWORK_CRATES.contains(&crate_name.as_str()) {
        return Err(syn::Error::new(
            name.span(),
            "the `rwfw.` prefix belongs to the framework's jobs: name yours `<module>.<job>`",
        ));
    }
    if let Some(queue) = &attributes.queue {
        check_queue(queue)?;
    }
    let has_fn = |wanted: &str| {
        item.items.iter().any(|item| match item {
            ImplItem::Fn(function) => function.sig.ident == wanted,
            _ => false,
        })
    };
    for reserved in ["NAME", "HAS_ON_DEAD", "WHEN", "options"] {
        let clash = item.items.iter().any(|item| match item {
            ImplItem::Const(constant) => constant.ident == reserved,
            ImplItem::Fn(function) => function.sig.ident == reserved,
            _ => false,
        });
        if clash {
            return Err(syn::Error::new_spanned(
                &item.self_ty,
                format!("#[job] writes `{reserved}` itself: set it in the attribute"),
            ));
        }
    }
    if !has_fn("run") {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[job] needs `async fn run(self, ctx: JobContext) -> Result<(), JobError>`",
        ));
    }
    let has_key_fn = has_fn("key");
    let rules = [
        attributes.unique.is_some(),
        attributes.debounce.is_some(),
        attributes.throttle.is_some(),
    ];
    if rules.iter().filter(|rule| **rule).count() > 1 {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "a job has one dedupe rule: unique, debounce or throttle",
        ));
    }
    if let Some((_, span)) = attributes.max_wait
        && attributes.debounce.is_none()
    {
        return Err(syn::Error::new(span, "max_wait goes with debounce"));
    }
    if let Some(span) = attributes.throttle_drop
        && attributes.throttle.is_none()
    {
        return Err(syn::Error::new(span, "throttle_drop goes with throttle"));
    }
    if let Some((_, span)) = attributes.after_dead
        && attributes.unique.is_none()
        && attributes.debounce.is_none()
    {
        return Err(syn::Error::new(
            span,
            "after_dead goes with unique or debounce: it holds their key after a dead job",
        ));
    }
    if (attributes.debounce.is_some() || attributes.throttle.is_some())
        && attributes.key.is_none()
        && !has_key_fn
    {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "debounce and throttle need a key: without one, calls with different args never \
             merge. Add `key = \"{field}\"` or write `fn key(&self)`",
        ));
    }
    if let Some(key) = &attributes.key
        && has_key_fn
    {
        return Err(syn::Error::new(
            key.span(),
            "the key is given twice: in the attribute and in `fn key`",
        ));
    }
    if let (Some(debounce), Some((max_wait, span))) = (attributes.debounce, attributes.max_wait)
        && max_wait < debounce
    {
        return Err(syn::Error::new(span, "max_wait is at least the debounce"));
    }
    if let (Some(backoff), Some(max)) = (attributes.backoff, attributes.backoff_max)
        && max < backoff
    {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "backoff_max is at least backoff",
        ));
    }

    let options = options(&attributes);
    let key_fn = match &attributes.key {
        Some(key) => key_fn(key)?,
        None => quote! {},
    };
    let has_on_dead = has_fn("on_dead");
    let when = when_const(attributes.when.as_ref());
    let self_ty = &item.self_ty;
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    let attrs = &item.attrs;
    let items = &item.items;
    let unsafety = &item.unsafety;
    Ok(quote! {
        #(#attrs)*
        #unsafety impl #impl_generics #trait_path for #self_ty #where_clause {
            const NAME: &'static str = #name;
            const HAS_ON_DEAD: bool = #has_on_dead;
            #when

            fn options() -> ::rwfw_core::jobs::JobOptions {
                #options
            }

            #key_fn

            #(#items)*
        }

        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::jobs::JobRegistration::new::<#self_ty>(
                ::core::stringify!(#self_ty),
                ::core::module_path!(),
            )
        }
    })
}

/// `attempts = 3`: the runs in all, at least 1.
pub(crate) fn attempts(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<u32> {
    let value: LitInt = meta.value()?.parse()?;
    let attempts: u32 = value.base10_parse()?;
    if attempts < 1 {
        return Err(syn::Error::new(
            value.span(),
            "attempts is the number of runs in all, at least 1; there is no unlimited",
        ));
    }
    Ok(attempts)
}

/// `timeout = "30s"`: at most 24h.
pub(crate) fn timeout(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<u64> {
    let value: LitStr = meta.value()?.parse()?;
    let ms = duration(&value)?;
    if ms > 24 * 3_600_000 {
        return Err(syn::Error::new(value.span(), "timeout is at most 24h"));
    }
    Ok(ms)
}

/// `unique = "pending"` or `"active"`.
pub(crate) fn unique(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<LitStr> {
    let value: LitStr = meta.value()?.parse()?;
    if !matches!(value.value().as_str(), "pending" | "active") {
        return Err(syn::Error::new(
            value.span(),
            "unique is \"pending\" (at most one waiting; one may run meanwhile) or \
             \"active\" (never two at once, none waiting while one runs)",
        ));
    }
    Ok(value)
}

/// `when = path::to::fn`: a path to a `fn(&AppConfig) -> bool`, nothing else.
pub(crate) fn when_path(meta: &syn::meta::ParseNestedMeta) -> syn::Result<syn::Path> {
    let value: syn::Expr = meta.value()?.parse()?;
    match value {
        syn::Expr::Path(path) if path.qself.is_none() => Ok(path.path),
        other => Err(syn::Error::new_spanned(
            other,
            "when is the path to a `fn(&AppConfig) -> bool`: when = crate::config::feature_on",
        )),
    }
}

/// The `WHEN` constant: `None` without the key.
pub(crate) fn when_const(when: Option<&syn::Path>) -> proc_macro2::TokenStream {
    match when {
        Some(path) => quote! {
            const WHEN: ::core::option::Option<fn(&::rwfw_core::config::AppConfig) -> bool> =
                ::core::option::Option::Some(#path);
        },
        None => quote! {},
    }
}

/// The `JobOptions` the attribute sets, on top of the defaults.
pub(crate) fn options(attributes: &Attributes) -> proc_macro2::TokenStream {
    let mut calls = Vec::new();
    let millis = |ms: u64| quote! { ::core::time::Duration::from_millis(#ms) };
    if let Some(queue) = &attributes.queue {
        calls.push(quote! { .queue(#queue) });
    }
    if let Some(priority) = attributes.priority {
        calls.push(quote! { .priority(#priority) });
    }
    if let Some(attempts) = attributes.attempts {
        calls.push(quote! { .attempts(#attempts) });
    }
    if let Some(ms) = attributes.backoff {
        let value = millis(ms);
        calls.push(quote! { .backoff(#value) });
    }
    if let Some(ms) = attributes.backoff_max {
        let value = millis(ms);
        calls.push(quote! { .backoff_max(#value) });
    }
    if let Some(ms) = attributes.timeout {
        let value = millis(ms);
        calls.push(quote! { .timeout(#value) });
    }
    if let Some(unique) = &attributes.unique {
        let mode = if unique.value() == "active" {
            quote! { ::rwfw_core::jobs::UniqueMode::Active }
        } else {
            quote! { ::rwfw_core::jobs::UniqueMode::Pending }
        };
        calls.push(quote! { .unique(#mode) });
    }
    if let Some(ms) = attributes.debounce {
        let wait = millis(ms);
        let max_wait = match attributes.max_wait {
            Some((ms, _)) => {
                let value = millis(ms);
                quote! { ::core::option::Option::Some(#value) }
            }
            None => quote! { ::core::option::Option::None },
        };
        calls.push(quote! { .debounce(#wait, #max_wait) });
    }
    if let Some(ms) = attributes.throttle {
        let period = millis(ms);
        let drop = attributes.throttle_drop.is_some();
        calls.push(quote! { .throttle(#period, #drop) });
    }
    if let Some((ms, _)) = attributes.after_dead {
        let value = millis(ms);
        calls.push(quote! { .after_dead(#value) });
    }
    if let Some(ms) = attributes.expire_after {
        let value = millis(ms);
        calls.push(quote! { .expire_after(#value) });
    }
    if attributes.sensitive {
        calls.push(quote! { .sensitive() });
    }
    if let Some(reason) = &attributes.unscoped {
        calls.push(quote! { .unscoped(#reason) });
    }
    if let Some(max) = attributes.max_snoozes {
        calls.push(quote! { .max_snoozes(#max) });
    }
    quote! { ::rwfw_core::jobs::JobOptions::default() #(#calls)* }
}

/// `fn key(&self)` from a format string over the fields: `"{account_id}:{kind}"`.
fn key_fn(key: &LitStr) -> syn::Result<proc_macro2::TokenStream> {
    let names = format_names(&key.value()).map_err(|error| syn::Error::new(key.span(), error))?;
    if names.is_empty() {
        return Err(syn::Error::new(
            key.span(),
            "the key names the fields it is made of: key = \"{account_id}:{kind}\"",
        ));
    }
    let idents: Vec<syn::Ident> = names
        .iter()
        .map(|name| syn::Ident::new(name, key.span()))
        .collect();
    Ok(quote! {
        fn key(&self) -> ::core::option::Option<::std::string::String> {
            #[allow(unused_variables)]
            let Self { #(#idents,)* .. } = self;
            ::core::option::Option::Some(::std::format!(#key))
        }
    })
}

/// The names in `{name}` and `{name:spec}` of a format string, in order, without repeats.
fn format_names(text: &str) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
            }
            '{' => {
                let mut inside = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => inside.push(c),
                        None => return Err("the key has a `{` that is not closed".into()),
                    }
                }
                let name = inside.split(':').next().unwrap_or("").trim().to_string();
                let valid = name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    return Err(format!(
                        "the key's `{{{inside}}}` is not a field name: write `{{field}}`"
                    ));
                }
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
            }
            '}' => return Err("the key has a `}` without its `{`; write `}}` for one".into()),
            _ => {}
        }
    }
    Ok(names)
}

/// `"15s"`, `"500ms"`, `"5m"`, `"1h"`, `"7d"`, in milliseconds.
pub(crate) fn duration(value: &LitStr) -> syn::Result<u64> {
    parse_duration(&value.value()).map_err(|error| syn::Error::new(value.span(), error))
}

fn parse_duration(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().map_err(|_| {
        format!("`{text}` is not a duration: write a number and a unit, such as \"15s\" or \"1h\"")
    })?;
    let unit_ms: u64 = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => {
            return Err(format!(
                "`{text}` has no known unit: use ms, s, m, h or d, such as \"15s\" or \"1h\""
            ));
        }
    };
    if number == 0 {
        return Err(format!("`{text}` is zero: a duration here is above 0"));
    }
    number
        .checked_mul(unit_ms)
        .ok_or_else(|| format!("`{text}` is too long"))
}

/// `sensitive` alone, or `sensitive = true`.
pub(crate) fn flag(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool> {
    if meta.input.peek(syn::Token![=]) {
        let value: LitBool = meta.value()?.parse()?;
        Ok(value.value)
    } else {
        Ok(true)
    }
}

/// An `i16`, maybe negative.
fn integer(value: &syn::Expr, key: &str) -> syn::Result<i16> {
    let (negative, literal) = match value {
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Neg(_),
            expr,
            ..
        }) => (true, expr.as_ref()),
        other => (false, other),
    };
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Int(literal),
        ..
    }) = literal
    else {
        return Err(syn::Error::new_spanned(
            value,
            format!("{key} is an integer from -32768 to 32767"),
        ));
    };
    let number: i64 = literal.base10_parse()?;
    let number = if negative { -number } else { number };
    i16::try_from(number).map_err(|_| {
        syn::Error::new_spanned(
            value.to_token_stream(),
            format!("{key} is an integer from -32768 to 32767"),
        )
    })
}

fn check_name(name: &LitStr) -> syn::Result<()> {
    let text = name.value();
    let valid = !text.is_empty()
        && text.len() <= 100
        && text.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        });
    if !valid {
        return Err(syn::Error::new(
            name.span(),
            "a job name is lower-case letters, digits, `_`, `.`, `:` and `-`, 1 to 100 bytes; \
             by convention `<module>.<job>`",
        ));
    }
    Ok(())
}

pub(crate) fn check_queue(queue: &LitStr) -> syn::Result<()> {
    let text = queue.value();
    let valid = !text.is_empty()
        && text.len() <= 64
        && text.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if !valid {
        return Err(syn::Error::new(
            queue.span(),
            "a queue name is lower-case letters, digits, `_`, `.` and `-`, 1 to 64 bytes",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15s"), Ok(15_000));
        assert_eq!(parse_duration("500ms"), Ok(500));
        assert_eq!(parse_duration("5m"), Ok(300_000));
        assert_eq!(parse_duration("1h"), Ok(3_600_000));
        assert_eq!(parse_duration("14d"), Ok(14 * 86_400_000));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("15").is_err());
        assert!(parse_duration("1w").is_err());
        assert!(parse_duration("h").is_err());
    }

    #[test]
    fn the_names_of_a_key() {
        assert_eq!(
            format_names("{account_id}:{kind}").unwrap(),
            ["account_id", "kind"]
        );
        assert_eq!(format_names("{{x}} {id:>8} {id}").unwrap(), ["id"]);
        assert!(format_names("{a.b}").is_err());
        assert!(format_names("{").is_err());
        assert!(format_names("}").is_err());
    }
}
