//! `#[notification(name = "..", ..)]` on an `impl Notification for T` block: the name and the
//! options of a notification, checked at compile time, the markers of the channel methods the
//! block has, and the registration of the type and of its job `notification:<name>`. The guide
//! is `docs/NOTIFICATIONS.md`.

use proc_macro::TokenStream;
use quote::quote;
use syn::{ImplItem, ItemImpl, LitInt, LitStr, parse_macro_input};

use crate::job::{FRAMEWORK_CRATES, duration, flag, when_const, when_path};

const KEYS: &str = "name, mandatory, queue, attempts, backoff, timeout, sensitive, unscoped, \
                    when, renamed_from";

/// The longest name: `notification:` and the name fit a job's 100 bytes.
const MAX_NAME: usize = 87;

pub fn notification_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemImpl);
    match expand(attr.into(), item) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[derive(Default)]
struct Attributes {
    name: Option<LitStr>,
    mandatory: bool,
    queue: Option<LitStr>,
    attempts: Option<u32>,
    backoff: Option<u64>,
    timeout: Option<u64>,
    sensitive: Option<bool>,
    unscoped: Option<LitStr>,
    when: Option<syn::Path>,
    renamed_from: Option<LitStr>,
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
            "mandatory" => attributes.mandatory = flag(&meta)?,
            "queue" => {
                let queue: LitStr = meta.value()?.parse()?;
                check_queue(&queue)?;
                attributes.queue = Some(queue);
            }
            "attempts" => {
                let value: LitInt = meta.value()?.parse()?;
                let attempts: u32 = value.base10_parse()?;
                if attempts < 1 {
                    return Err(syn::Error::new(
                        value.span(),
                        "attempts is the number of runs in all, at least 1",
                    ));
                }
                attributes.attempts = Some(attempts);
            }
            "backoff" => attributes.backoff = Some(duration(&meta.value()?.parse()?)?),
            "timeout" => attributes.timeout = Some(duration(&meta.value()?.parse()?)?),
            "sensitive" => attributes.sensitive = Some(flag(&meta)?),
            "unscoped" => {
                let reason: LitStr = meta.value()?.parse()?;
                if reason.value().trim().is_empty() {
                    return Err(syn::Error::new(
                        reason.span(),
                        "unscoped needs a reason: why this notification is sent without a scope",
                    ));
                }
                attributes.unscoped = Some(reason);
            }
            "when" => attributes.when = Some(when_path(&meta)?),
            "renamed_from" => {
                let old: LitStr = meta.value()?.parse()?;
                check_name(&old)?;
                attributes.renamed_from = Some(old);
            }
            _ => {
                return Err(meta.error(format!(
                    "#[notification] does not know `{key}`; its keys are {KEYS}"
                )));
            }
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;

    let Some((_, trait_path, _)) = &item.trait_ else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[notification] goes on an `impl Notification for T` block",
        ));
    };
    if trait_path
        .segments
        .last()
        .is_none_or(|last| last.ident != "Notification")
    {
        return Err(syn::Error::new_spanned(
            trait_path,
            "#[notification] goes on an `impl Notification for T` block",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[notification] takes a type without generics: each notification has one stable \
             name",
        ));
    }
    let Some(name) = &attributes.name else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[notification] needs `name = \"module.notification\"`: the stable name of its \
             rows, preferences and job",
        ));
    };
    check_name(name)?;
    let crate_name = std::env::var("CARGO_CRATE_NAME").unwrap_or_default();
    let framework = FRAMEWORK_CRATES.contains(&crate_name.as_str());
    for named in std::iter::once(name).chain(attributes.renamed_from.as_ref()) {
        if named.value().starts_with("rwfw.") && !framework {
            return Err(syn::Error::new(
                named.span(),
                "the `rwfw.` prefix belongs to the framework's notifications: name yours \
                 `<module>.<notification>`",
            ));
        }
    }
    if let Some(old) = &attributes.renamed_from
        && old.value() == name.value()
    {
        return Err(syn::Error::new(
            old.span(),
            "renamed_from is the name the notification had, not the one it has",
        ));
    }
    for reserved in ["NAME", "JOB_NAME", "MANDATORY", "WHEN", "options"] {
        let clash = item.items.iter().any(|item| match item {
            ImplItem::Const(constant) => constant.ident == reserved,
            ImplItem::Fn(function) => function.sig.ident == reserved,
            _ => false,
        });
        if clash {
            return Err(syn::Error::new_spanned(
                &item.self_ty,
                format!("#[notification] writes `{reserved}` itself: set it in the attribute"),
            ));
        }
    }
    let has_fn = |wanted: &str| {
        item.items.iter().any(|item| match item {
            ImplItem::Fn(function) => function.sig.ident == wanted,
            _ => false,
        })
    };
    if !has_fn("via") {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[notification] needs `fn via(&self, to: &Recipient) -> Via<Self>`: the channels \
             of each recipient",
        ));
    }

    let job_name = LitStr::new(&format!("notification:{}", name.value()), name.span());
    let options = options(&attributes);
    let mandatory = attributes.mandatory;
    let has_database = has_fn("to_database");
    let has_mail = has_fn("to_mail");
    let when = when_const(attributes.when.as_ref());
    let self_ty = &item.self_ty;
    let attrs = &item.attrs;
    let items = &item.items;
    let unsafety = &item.unsafety;
    let database_marker = has_database.then(|| {
        quote! {
            #[doc(hidden)]
            impl ::rwfw_core::notifications::HasToDatabase for #self_ty {}
        }
    });
    let mail_marker = has_mail.then(|| {
        quote! {
            #[doc(hidden)]
            impl ::rwfw_core::notifications::HasToMail for #self_ty {}
        }
    });
    let renamed_job = attributes.renamed_from.as_ref().map(|old| {
        let old_job = LitStr::new(&format!("notification:{}", old.value()), old.span());
        quote! {
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::jobs::JobRegistration::notification_renamed::<
                    ::rwfw_core::notifications::NotificationJob<#self_ty>,
                >(
                    #old_job,
                    ::core::stringify!(#self_ty),
                    ::core::module_path!(),
                )
            }
        }
    });
    Ok(quote! {
        #(#attrs)*
        #unsafety impl #trait_path for #self_ty {
            const NAME: &'static str = #name;
            const JOB_NAME: &'static str = #job_name;
            const MANDATORY: bool = #mandatory;
            #when

            fn options() -> ::rwfw_core::notifications::NotifyOptions {
                ::rwfw_core::notifications::NotifyOptions::new() #options
            }

            #(#items)*
        }

        #database_marker
        #mail_marker

        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::jobs::JobRegistration::notification::<
                ::rwfw_core::notifications::NotificationJob<#self_ty>,
            >(
                ::core::stringify!(#self_ty),
                ::core::module_path!(),
            )
        }

        #renamed_job

        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::notifications::NotificationRegistration::new::<#self_ty>(
                #has_database,
                #has_mail,
                ::core::stringify!(#self_ty),
                ::core::module_path!(),
            )
        }
    })
}

/// The calls on `NotifyOptions::new()` the attribute sets.
fn options(attributes: &Attributes) -> proc_macro2::TokenStream {
    let mut calls = Vec::new();
    let millis = |ms: u64| quote! { ::core::time::Duration::from_millis(#ms) };
    if let Some(queue) = &attributes.queue {
        calls.push(quote! { .queue(#queue) });
    }
    if let Some(attempts) = attributes.attempts {
        calls.push(quote! { .attempts(#attempts) });
    }
    if let Some(ms) = attributes.backoff {
        let value = millis(ms);
        calls.push(quote! { .backoff(#value) });
    }
    if let Some(ms) = attributes.timeout {
        let value = millis(ms);
        calls.push(quote! { .timeout(#value) });
    }
    if let Some(sensitive) = attributes.sensitive {
        calls.push(quote! { .sensitive(#sensitive) });
    }
    if let Some(reason) = &attributes.unscoped {
        calls.push(quote! { .unscoped(#reason) });
    }
    if let Some(old) = &attributes.renamed_from {
        calls.push(quote! { .renamed_from(#old) });
    }
    quote! { #(#calls)* }
}

fn check_name(name: &LitStr) -> syn::Result<()> {
    let text = name.value();
    let valid = !text.is_empty()
        && text.len() <= MAX_NAME
        && text.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        });
    if !valid {
        return Err(syn::Error::new(
            name.span(),
            "a notification's name is segments of lower-case letters, digits and `_` joined by \
             `.`, 1 to 87 bytes; by convention `<module>.<notification>`",
        ));
    }
    Ok(())
}

fn check_queue(queue: &LitStr) -> syn::Result<()> {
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
