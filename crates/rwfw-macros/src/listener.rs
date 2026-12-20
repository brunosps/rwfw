//! `#[listener(name = "shop.record_shipment")]` on an `async fn(&Event, &EventContext<'_>)`: a
//! listener of the transaction. The function stays as it is; the expansion adds the registration
//! `rwfw_core::events` runs it by.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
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
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("name") {
            name = Some(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("unknown key; a listener takes only `name = \"module.listener\"`"))
        }
    });
    syn::parse::Parser::parse2(parser, attr)?;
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
    let event = match &*first.ty {
        Type::Reference(reference) if reference.mutability.is_none() => &*reference.elem,
        _ => {
            return Err(syn::Error::new(
                first.span(),
                "the first argument is the event, by reference: event: &OrderShipped",
            ));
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
