//! `#[derive(Event)]` with `#[event(broadcast = "..", id = field, name = "..")]`.
//!
//! At compile time the derive checks every `broadcast` pattern (the rules of `channel!`) and that
//! each `{param}` is a field of the struct. The expansion implements `rwfw_core::events::Event`
//! and registers one `ChannelUse` a `broadcast`, so `RwfwApp::build` can check that each channel
//! is declared.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Ident, LitStr, Type, parse_macro_input};

/// The most `broadcast`s one event has.
const MAX_BROADCASTS: usize = 8;

pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[derive(Default)]
struct Attributes {
    broadcasts: Vec<LitStr>,
    id: Option<Ident>,
    name: Option<LitStr>,
}

fn attributes(input: &DeriveInput) -> syn::Result<Attributes> {
    let mut found = Attributes::default();
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("event"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("broadcast") {
                let pattern: LitStr = meta.value()?.parse()?;
                if found.broadcasts.len() == MAX_BROADCASTS {
                    return Err(syn::Error::new(
                        pattern.span(),
                        format!("an event has at most {MAX_BROADCASTS} broadcasts"),
                    ));
                }
                found.broadcasts.push(pattern);
            } else if meta.path.is_ident("id") {
                let field: Ident = meta.value()?.parse()?;
                if found.id.is_some() {
                    return Err(syn::Error::new(field.span(), "`id` is given twice"));
                }
                found.id = Some(field);
            } else if meta.path.is_ident("name") {
                let name: LitStr = meta.value()?.parse()?;
                if found.name.is_some() {
                    return Err(syn::Error::new(name.span(), "`name` is given twice"));
                }
                found.name = Some(name);
            } else {
                return Err(meta.error("unknown key; the keys are broadcast, id and name"));
            }
            Ok(())
        })?;
    }
    Ok(found)
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let ty = &input.ident;
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            input.generics.span(),
            "an event has no generics or lifetimes: it is stored and serialized as it is",
        ));
    }
    let fields: Vec<(Ident, Type)> = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => named
                .named
                .iter()
                .filter_map(|field| Some((field.ident.clone()?, field.ty.clone())))
                .collect(),
            Fields::Unit => Vec::new(),
            Fields::Unnamed(_) => {
                return Err(syn::Error::new(
                    ty.span(),
                    "#[derive(Event)] needs a struct with named fields, or a unit struct, not a \
                     tuple struct",
                ));
            }
        },
        Data::Enum(_) => {
            return Err(syn::Error::new(
                ty.span(),
                "#[derive(Event)] needs a struct with named fields, or a unit struct, not an enum",
            ));
        }
        Data::Union(_) => {
            return Err(syn::Error::new(
                ty.span(),
                "#[derive(Event)] needs a struct with named fields, or a unit struct, not a union",
            ));
        }
    };
    let attrs = attributes(input)?;

    let field_names: Vec<String> = fields
        .iter()
        .map(|(ident, _)| ident.unraw().to_string())
        .collect();
    let find = |name: &str| fields.iter().find(|(ident, _)| ident.unraw() == name);

    let mut messages = Vec::new();
    let mut uses = Vec::new();
    let ty_name = ty.unraw().to_string();
    let owner = quote! { ::core::concat!(::core::module_path!(), "::", #ty_name) };
    let name_expr = match &attrs.name {
        Some(name) => quote! { #name },
        None => owner.clone(),
    };

    let id_expr = match &attrs.id {
        Some(id) => {
            let Some((field, field_ty)) = find(&id.unraw().to_string()) else {
                return Err(syn::Error::new(
                    id.span(),
                    format!(
                        "`{}` is not a field of {ty}; {}",
                        id.unraw(),
                        fields_hint(&field_names)
                    ),
                ));
            };
            quote_spanned! { field_ty.span() => &self.#field }
        }
        None => quote! { "" },
    };

    for pattern in &attrs.broadcasts {
        let params = crate::channel::pattern_params(&pattern.value())
            .map_err(|problem| syn::Error::new(pattern.span(), problem))?;
        let mut pairs = Vec::new();
        for param in &params {
            let Some((field, field_ty)) = find(param) else {
                return Err(syn::Error::new(
                    pattern.span(),
                    format!(
                        "\"{{{param}}}\" is not a field of {ty}; {}",
                        fields_hint(&field_names)
                    ),
                ));
            };
            let value = quote_spanned! { field_ty.span() =>
                &self.#field as &dyn ::core::fmt::Display
            };
            pairs.push(quote! { (#param, #value) });
        }
        messages.push(quote! {
            ::rwfw_core::bus::Message::new(
                ::rwfw_core::streams::__channel(#pattern, &[#(#pairs),*])?,
                #id_expr,
            )
        });
        uses.push(quote! {
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::streams::ChannelUse::event(
                    #pattern,
                    #owner,
                    ::core::file!(),
                    ::core::line!(),
                )
            }
        });
    }

    let body = if messages.is_empty() {
        quote! { ::core::result::Result::Ok(::std::vec::Vec::new()) }
    } else {
        quote! { ::core::result::Result::Ok(::std::vec![#(#messages),*]) }
    };

    Ok(quote! {
        impl ::rwfw_core::events::Event for #ty {
            const NAME: &'static str = #name_expr;

            fn broadcasts(
                &self,
            ) -> ::core::result::Result<
                ::std::vec::Vec<::rwfw_core::bus::Message>,
                ::rwfw_core::streams::ChannelError,
            > {
                #body
            }
        }

        const _: () = {
            #(#uses)*
        };
    })
}

fn fields_hint(names: &[String]) -> String {
    if names.is_empty() {
        "it has no fields".to_string()
    } else {
        format!("the fields are {}", names.join(", "))
    }
}
