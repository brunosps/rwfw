//! `#[mailable(name = "..", ..)]` on an `impl Mailable for T` block: the name, the template
//! and the options of a mail, checked at compile time, and the registration of its job
//! `mail:<name>`. The guide is `docs/MAIL.md`.

use proc_macro::TokenStream;
use quote::quote;
use syn::{ImplItem, ItemImpl, LitInt, LitStr, parse_macro_input};

use crate::job::{FRAMEWORK_CRATES, duration, flag, when_const, when_path};

const KEYS: &str = "name, template, queue, sensitive, ledger_subject, attempts, timeout, \
                    expire, on_uncertain, unscoped, when";

/// The longest name: `mail:` and the name fit a job's 100 bytes.
const MAX_NAME: usize = 95;
const DAY_MS: u64 = 24 * 3_600_000;

pub fn mailable_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemImpl);
    match expand(attr.into(), item) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[derive(Default)]
struct Attributes {
    name: Option<LitStr>,
    template: Option<LitStr>,
    queue: Option<LitStr>,
    sensitive: Option<bool>,
    ledger_subject: Option<bool>,
    attempts: Option<u32>,
    timeout: Option<u64>,
    expire: Option<u64>,
    on_uncertain: Option<LitStr>,
    unscoped: Option<LitStr>,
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
            "template" => {
                let template: LitStr = meta.value()?.parse()?;
                check_template(&template)?;
                attributes.template = Some(template);
            }
            "queue" => {
                let queue: LitStr = meta.value()?.parse()?;
                check_queue(&queue)?;
                attributes.queue = Some(queue);
            }
            "sensitive" => attributes.sensitive = Some(flag(&meta)?),
            "ledger_subject" => attributes.ledger_subject = Some(flag(&meta)?),
            "attempts" => {
                let value: LitInt = meta.value()?.parse()?;
                let attempts: u32 = value.base10_parse()?;
                if attempts < 1 {
                    return Err(syn::Error::new(
                        value.span(),
                        "attempts is the number of sends in all, at least 1",
                    ));
                }
                attributes.attempts = Some(attempts);
            }
            "timeout" => {
                let value: LitStr = meta.value()?.parse()?;
                let ms = duration(&value)?;
                if ms > DAY_MS {
                    return Err(syn::Error::new(value.span(), "timeout is at most 24h"));
                }
                if ms < 30_000 {
                    return Err(syn::Error::new(
                        value.span(),
                        "timeout is at least 30s: it covers the context, the rendering and the \
                         transports",
                    ));
                }
                attributes.timeout = Some(ms);
            }
            "expire" => attributes.expire = Some(duration(&meta.value()?.parse()?)?),
            "on_uncertain" => {
                let value: LitStr = meta.value()?.parse()?;
                if !matches!(value.value().as_str(), "resend" | "skip") {
                    return Err(syn::Error::new(
                        value.span(),
                        "on_uncertain is \"resend\" or \"skip\"",
                    ));
                }
                attributes.on_uncertain = Some(value);
            }
            "unscoped" => {
                let reason: LitStr = meta.value()?.parse()?;
                if reason.value().trim().is_empty() {
                    return Err(syn::Error::new(
                        reason.span(),
                        "unscoped needs a reason: why this mail runs without a scope",
                    ));
                }
                attributes.unscoped = Some(reason);
            }
            "when" => attributes.when = Some(when_path(&meta)?),
            _ => {
                return Err(meta.error(format!(
                    "#[mailable] does not know `{key}`; its keys are {KEYS}"
                )));
            }
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;

    let Some((_, trait_path, _)) = &item.trait_ else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[mailable] goes on an `impl Mailable for T` block",
        ));
    };
    if trait_path
        .segments
        .last()
        .is_none_or(|last| last.ident != "Mailable")
    {
        return Err(syn::Error::new_spanned(
            trait_path,
            "#[mailable] goes on an `impl Mailable for T` block",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[mailable] takes a type without generics: each mail has one stable name",
        ));
    }
    let Some(name) = &attributes.name else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[mailable] needs `name = \"module.mail\"`: the stable name of the mail and of its \
             job",
        ));
    };
    check_name(name)?;
    let crate_name = std::env::var("CARGO_CRATE_NAME").unwrap_or_default();
    if name.value().starts_with("rwfw.") && !FRAMEWORK_CRATES.contains(&crate_name.as_str()) {
        return Err(syn::Error::new(
            name.span(),
            "the `rwfw.` prefix belongs to the framework's mails: name yours `<module>.<mail>`",
        ));
    }
    for reserved in ["NAME", "JOB_NAME", "HAS_FAILED", "WHEN", "options"] {
        let clash = item.items.iter().any(|item| match item {
            ImplItem::Const(constant) => constant.ident == reserved,
            ImplItem::Fn(function) => function.sig.ident == reserved,
            _ => false,
        });
        if clash {
            return Err(syn::Error::new_spanned(
                &item.self_ty,
                format!("#[mailable] writes `{reserved}` itself: set it in the attribute"),
            ));
        }
    }
    let has_fn = |wanted: &str| {
        item.items.iter().any(|item| match item {
            ImplItem::Fn(function) => function.sig.ident == wanted,
            _ => false,
        })
    };
    for required in ["envelope", "context", "preview"] {
        if !has_fn(required) {
            return Err(syn::Error::new_spanned(
                &item.self_ty,
                format!(
                    "#[mailable] needs `{}`",
                    match required {
                        "envelope" => "fn envelope(&self) -> Envelope",
                        "context" => {
                            "async fn context(&self, ctx: &mut MailContext) -> Result<Value, \
                             MailError>"
                        }
                        _ => "fn preview() -> Self",
                    }
                ),
            ));
        }
    }

    let job_name = LitStr::new(&format!("mail:{}", name.value()), name.span());
    let template = attributes
        .template
        .clone()
        .unwrap_or_else(|| LitStr::new(&template_of(&name.value()), name.span()));
    let options = options(&attributes);
    let has_failed = has_fn("failed");
    let when = when_const(attributes.when.as_ref());
    let self_ty = &item.self_ty;
    let attrs = &item.attrs;
    let items = &item.items;
    let unsafety = &item.unsafety;
    Ok(quote! {
        #(#attrs)*
        #unsafety impl #trait_path for #self_ty {
            const NAME: &'static str = #name;
            const JOB_NAME: &'static str = #job_name;
            const HAS_FAILED: bool = #has_failed;
            #when

            fn options() -> ::rwfw_core::mail::MailOptions {
                ::rwfw_core::mail::MailOptions::new(#template) #options
            }

            #(#items)*
        }

        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::jobs::JobRegistration::mailable::<::rwfw_core::mail::MailJob<#self_ty>>(
                ::core::stringify!(#self_ty),
                ::core::module_path!(),
            )
        }

        ::rwfw_core::__private::inventory::submit! {
            ::rwfw_core::mail::MailableRegistration::new::<#self_ty>(
                ::core::stringify!(#self_ty),
                ::core::module_path!(),
            )
        }
    })
}

/// The calls on `MailOptions::new(template)` the attribute sets.
fn options(attributes: &Attributes) -> proc_macro2::TokenStream {
    let mut calls = Vec::new();
    let millis = |ms: u64| quote! { ::core::time::Duration::from_millis(#ms) };
    if let Some(queue) = &attributes.queue {
        calls.push(quote! { .queue(#queue) });
    }
    if let Some(sensitive) = attributes.sensitive {
        calls.push(quote! { .sensitive(#sensitive) });
    }
    if let Some(ledger_subject) = attributes.ledger_subject {
        calls.push(quote! { .ledger_subject(#ledger_subject) });
    }
    if let Some(attempts) = attributes.attempts {
        calls.push(quote! { .attempts(#attempts) });
    }
    if let Some(ms) = attributes.timeout {
        let value = millis(ms);
        calls.push(quote! { .timeout(#value) });
    }
    if let Some(ms) = attributes.expire {
        let value = millis(ms);
        calls.push(quote! { .expire(#value) });
    }
    if let Some(on_uncertain) = &attributes.on_uncertain {
        let variant = match on_uncertain.value().as_str() {
            "skip" => quote! { Skip },
            _ => quote! { Resend },
        };
        calls.push(quote! { .on_uncertain(::rwfw_core::mail::OnUncertain::#variant) });
    }
    if let Some(reason) = &attributes.unscoped {
        calls.push(quote! { .unscoped(#reason) });
    }
    quote! { #(#calls)* }
}

/// As `rwfw_core::mail::template_of`.
fn template_of(name: &str) -> String {
    match name.split_once('.') {
        Some((module, rest)) => format!("{module}/mail/{}", rest.replace('.', "/")),
        None => format!("mail/{name}"),
    }
}

fn check_name(name: &LitStr) -> syn::Result<()> {
    let text = name.value();
    let valid = !text.is_empty()
        && text.len() <= MAX_NAME
        && text.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        });
    if !valid {
        return Err(syn::Error::new(
            name.span(),
            "a mail's name is segments of lower-case letters, digits, `_` and `-` joined by `.`, \
             1 to 95 bytes; by convention `<module>.<mail>`",
        ));
    }
    Ok(())
}

fn check_template(template: &LitStr) -> syn::Result<()> {
    let text = template.value();
    let valid = !text.is_empty()
        && !text.starts_with('/')
        && !text.ends_with(".j2")
        && !text.ends_with(".html")
        && !text.ends_with(".txt")
        && text
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if !valid {
        return Err(syn::Error::new(
            template.span(),
            "template is the path under web/templates without the extension: \
             \"billing/mail/receipt\" finds receipt.html.j2 and receipt.txt.j2",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_of_a_name() {
        assert_eq!(template_of("billing.receipt"), "billing/mail/receipt");
        assert_eq!(
            template_of("billing.invoice.overdue"),
            "billing/mail/invoice/overdue"
        );
    }
}
