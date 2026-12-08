use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::{format_ident, quote};
use syn::{FnArg, ItemFn, LitStr, parse_macro_input};

const USAGE: &str = "#[rwfw_macros::test] takes `app = path::to::factory` and \
                     `flavor = \"current_thread\"` or `\"multi_thread\"`";

pub fn test_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let function = parse_macro_input!(item as ItemFn);
    match expand(attr.into(), function) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand(
    attr: proc_macro2::TokenStream,
    function: ItemFn,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut factory: Option<syn::Path> = None;
    let mut multi_thread = false;
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("app") {
            let value = meta.value().map_err(|_| {
                meta.error(
                    "`app` needs the factory: `app = path::to::fn`, an `async fn() -> TestApp`",
                )
            })?;
            factory = Some(value.parse::<syn::Path>().map_err(|error| {
                syn::Error::new(
                    error.span(),
                    "`app` takes the path of an `async fn() -> TestApp`",
                )
            })?);
            Ok(())
        } else if meta.path.is_ident("flavor") {
            let flavor = meta.value()?.parse::<LitStr>()?;
            multi_thread = match flavor.value().as_str() {
                "current_thread" => false,
                "multi_thread" => true,
                _ => {
                    return Err(syn::Error::new(
                        flavor.span(),
                        "`flavor` is \"current_thread\" or \"multi_thread\"",
                    ));
                }
            };
            Ok(())
        } else {
            Err(meta.error(USAGE))
        }
    });
    syn::parse::Parser::parse2(parser, attr)?;

    let signature = &function.sig;
    if signature.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            signature.fn_token,
            "#[rwfw_macros::test] takes an `async fn`",
        ));
    }
    if !signature.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &signature.generics,
            "#[rwfw_macros::test] takes a fn without generics",
        ));
    }
    let parameter = match signature.inputs.len() {
        0 => None,
        1 => match &signature.inputs[0] {
            FnArg::Typed(parameter) => Some(parameter.clone()),
            FnArg::Receiver(receiver) => {
                return Err(syn::Error::new_spanned(
                    receiver,
                    "#[rwfw_macros::test] takes a free fn",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                &signature.inputs,
                "#[rwfw_macros::test] takes no parameter, or one: `app: TestApp`",
            ));
        }
    };

    let attrs = &function.attrs;
    let vis = &function.vis;
    let ident = &signature.ident;
    let output = &signature.output;
    let block = &function.block;

    let Some(parameter) = parameter else {
        if let Some(factory) = factory {
            return Err(syn::Error::new_spanned(
                factory,
                "`app = ...` builds the app for a test that takes it: add `app: TestApp`",
            ));
        }
        return Ok(quote! {
            #(#attrs)*
            #[::core::prelude::v1::test]
            #vis fn #ident() #output {
                ::rwfw_core::testing::__private::run_plain(#multi_thread, async move #block)
            }
        });
    };

    let factory = match factory {
        Some(path) => quote! { #path().await },
        None => {
            let krate = package_crate(ident.span())?;
            quote! {
                ::rwfw_core::testing::__private::boot(
                    ::core::env!("CARGO_MANIFEST_DIR"),
                    #krate::build_router,
                    #krate::run_migrations,
                )
                .await
            }
        }
    };
    let body = format_ident!("__rwfw_test_{}", ident);
    Ok(quote! {
        #(#attrs)*
        #[::core::prelude::v1::test]
        #vis fn #ident() #output {
            async fn #body(#parameter) #output #block
            ::rwfw_core::testing::__private::run(#multi_thread, async || #factory, #body)
        }
    })
}

/// The package's lib: `crate` inside it, `::name` from its tests.
fn package_crate(span: Span) -> syn::Result<proc_macro2::TokenStream> {
    let package = std::env::var("CARGO_PKG_NAME")
        .unwrap_or_default()
        .replace('-', "_");
    if package.is_empty() {
        return Err(syn::Error::new(
            span,
            "#[rwfw_macros::test] finds the app through the package name, which Cargo sets; \
             name the factory with `app = path::to::fn`",
        ));
    }
    let current = std::env::var("CARGO_CRATE_NAME").unwrap_or_default();
    if current == package {
        return Ok(quote! { crate });
    }
    let ident = syn::Ident::new(&package, span);
    Ok(quote! { ::#ident })
}
