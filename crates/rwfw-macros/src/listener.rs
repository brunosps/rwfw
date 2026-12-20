//! `#[listener(name = "shop.record_shipment")]` on an `async fn(&Event, &EventContext<'_>)`: a
//! listener of the transaction. The function stays as it is; the expansion adds the registration
//! `rwfw_core::events` runs it by. With `queued`, the function is `async fn(Event, JobContext)`:
//! the expansion makes it a job, `listener:<name>`, that the dispatch enqueues in its transaction.

use crate::job::{self, Attributes};
use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{ToTokens, quote};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, LitStr, ReturnType, Type, parse_macro_input};

/// The rule of `rwfw_core::events`' own check, applied to the literal.
const NAME_RULE: &str = "a listener's name is lower-case letters, digits, `_`, `.`, `:` and `-`, \
                         1 to 91 bytes";

pub fn listener_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemFn);
    match expand(attr.into(), item) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 91
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        })
}

fn expand(attr: TokenStream2, item: ItemFn) -> syn::Result<TokenStream2> {
    let mut name: Option<LitStr> = None;
    let mut queued = false;
    let mut options = Attributes::default();
    let mut when: Option<syn::Path> = None;
    // The first key that only a queued listener takes.
    let mut queued_only: Option<Span> = None;
    let parser = syn::meta::parser(|meta| {
        let key = meta
            .path
            .get_ident()
            .map(|ident| ident.to_string())
            .unwrap_or_default();
        let span = meta.path.span();
        match key.as_str() {
            "name" => name = Some(meta.value()?.parse()?),
            "queued" => queued = job::flag(&meta)?,
            "queue" => {
                let queue: LitStr = meta.value()?.parse()?;
                job::check_queue(&queue)?;
                options.queue = Some(queue);
                queued_only.get_or_insert(span);
            }
            "attempts" => {
                options.attempts = Some(job::attempts(&meta)?);
                queued_only.get_or_insert(span);
            }
            "backoff" => {
                options.backoff = Some(job::duration(&meta.value()?.parse()?)?);
                queued_only.get_or_insert(span);
            }
            "timeout" => {
                options.timeout = Some(job::timeout(&meta)?);
                queued_only.get_or_insert(span);
            }
            "unique" => {
                options.unique = Some(job::unique(&meta)?);
                queued_only.get_or_insert(span);
            }
            "sensitive" => {
                options.sensitive = job::flag(&meta)?;
                queued_only.get_or_insert(span);
            }
            "when" => {
                when = Some(job::when_path(&meta)?);
                queued_only.get_or_insert(span);
            }
            _ => {
                return Err(meta.error(
                    "unknown key; a listener takes name, queued, queue, attempts, backoff, \
                     timeout, unique, sensitive and when",
                ));
            }
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;
    if let Some(span) = queued_only
        && !queued
    {
        return Err(syn::Error::new(
            span,
            "queue, attempts, backoff, timeout, unique, sensitive and when go with `queued`: a \
             listener of the transaction runs inside the dispatch",
        ));
    }
    let Some(name) = name else {
        return Err(syn::Error::new(
            Span::call_site(),
            "#[listener] needs name = \"module.listener\": the stable name in logs, in tests and, \
             when queued, in each job row",
        ));
    };
    if !valid_name(&name.value()) {
        return Err(syn::Error::new(name.span(), NAME_RULE));
    }

    let sig = &item.sig;
    if let Some(unsafety) = &sig.unsafety {
        return Err(syn::Error::new(
            unsafety.span(),
            "a listener is not `unsafe`",
        ));
    }
    if sig.asyncness.is_none() {
        return Err(syn::Error::new(
            sig.fn_token.span(),
            "a listener is an `async fn`",
        ));
    }
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            sig.generics.span(),
            "a listener has no generics: it is registered for one event type",
        ));
    }
    if sig.inputs.len() != 2 {
        return Err(syn::Error::new(
            sig.paren_token.span.join(),
            "a listener takes two arguments: the event and the context, \
             `(event: &OrderShipped, ctx: &EventContext<'_>)`",
        ));
    }
    let mut inputs = sig.inputs.iter();
    let (Some(first), Some(second)) = (inputs.next(), inputs.next()) else {
        unreachable!("two arguments, counted above");
    };
    for arg in [first, second] {
        if let FnArg::Receiver(receiver) = arg {
            return Err(syn::Error::new(
                receiver.span(),
                "a listener is a free function: it has no `self`",
            ));
        }
    }
    let FnArg::Typed(first) = first else {
        unreachable!("receivers refused above");
    };
    let event = if queued {
        match &*first.ty {
            Type::Reference(reference) => {
                let by_value = reference
                    .elem
                    .to_token_stream()
                    .to_string()
                    .replace(' ', "");
                return Err(syn::Error::new(
                    first.span(),
                    format!(
                        "a queued listener takes the event by value: {}: {by_value}, decoded \
                         from its job's args",
                        first.pat.to_token_stream()
                    ),
                ));
            }
            ty => ty,
        }
    } else {
        match &*first.ty {
            Type::Reference(reference) if reference.mutability.is_none() => &*reference.elem,
            _ => {
                return Err(syn::Error::new(
                    first.span(),
                    "the first argument is the event, by reference: event: &OrderShipped",
                ));
            }
        }
    };
    if matches!(sig.output, ReturnType::Default) {
        return Err(syn::Error::new(
            sig.ident.span(),
            "a listener returns `Result<(), E>` with `E: Into<AppError>`",
        ));
    }

    let function = &sig.ident;
    let function_name = function.to_string();
    if queued {
        return Ok(queued_expansion(
            &item,
            &name,
            event,
            &options,
            when.as_ref(),
        ));
    }
    Ok(quote! {
        #item

        const _: () = {
            fn __rwfw_listener<'a>(
                event: &'a dyn ::core::any::Any,
                ctx: &'a ::rwfw_core::events::EventContext<'a>,
            ) -> ::rwfw_core::events::ListenerFuture<'a> {
                // Downcast before the async block: a `&dyn Any` is not `Send`, a `&Event` is.
                let event = event
                    .downcast_ref::<#event>()
                    .expect("rwfw: a listener got an event of another type");
                ::std::boxed::Box::pin(async move {
                    #function(event, ctx).await.map_err(::core::convert::Into::into)
                })
            }
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::events::ListenerRegistration::in_transaction(
                    #name,
                    ::core::any::TypeId::of::<#event> as fn() -> ::core::any::TypeId,
                    <#event as ::rwfw_core::events::Event>::NAME,
                    __rwfw_listener,
                    ::core::concat!(::core::module_path!(), "::", #function_name),
                )
            }
        };
    })
}

/// The function, and the `QueuedListener` and the two registrations it stands on.
fn queued_expansion(
    item: &ItemFn,
    name: &LitStr,
    event: &Type,
    attributes: &Attributes,
    when: Option<&syn::Path>,
) -> TokenStream2 {
    let function = &item.sig.ident;
    let function_name = function.to_string();
    let job_name = format!("listener:{}", name.value());
    let when = job::when_const(when);
    let options = job::options(attributes);
    quote! {
        #item

        const _: () = {
            struct __RwfwQueuedListener;
            impl ::rwfw_core::events::QueuedListener for __RwfwQueuedListener {
                type Event = #event;
                const NAME: &'static str = #name;
                const JOB_NAME: &'static str = #job_name;
                #when

                fn options() -> ::rwfw_core::jobs::JobOptions {
                    #options
                }

                fn run(
                    event: #event,
                    ctx: ::rwfw_core::jobs::JobContext,
                ) -> impl ::core::future::Future<
                    Output = ::core::result::Result<(), ::rwfw_core::jobs::JobError>,
                > + ::core::marker::Send {
                    async move {
                        #function(event, ctx).await.map_err(::core::convert::Into::into)
                    }
                }
            }
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::jobs::JobRegistration::listener::<
                    ::rwfw_core::events::ListenerJob<__RwfwQueuedListener>,
                >(#function_name, ::core::module_path!())
            }
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::events::ListenerRegistration::queued::<__RwfwQueuedListener>(
                    ::core::concat!(::core::module_path!(), "::", #function_name),
                )
            }
        };
    }
}
