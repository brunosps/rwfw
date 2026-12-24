//! `#[derive(authz::Role)]` and `#[derive(authz::Action)]`: the name the database keeps of
//! each variant of an enum of unit variants, `snake_case` or `#[authz(name = "..")]`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr};

pub fn derive(item: TokenStream, what: &str) -> TokenStream {
    let input = syn::parse_macro_input!(item as DeriveInput);
    match expand(&input, what) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand(input: &DeriveInput, what: &str) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            ident,
            format!("authz::{what} derives only on an enum of unit variants"),
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            format!("authz::{what} derives only on an enum without generics"),
        ));
    }
    if data.variants.is_empty() {
        return Err(syn::Error::new_spanned(
            ident,
            format!("authz::{what} needs at least one variant"),
        ));
    }
    let mut variants = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                format!(
                    "authz::{what} derives only on unit variants: `{}` has data",
                    variant.ident
                ),
            ));
        }
        let mut name = snake_case(&variant.ident.to_string());
        for attr in &variant.attrs {
            if !attr.path().is_ident("authz") {
                continue;
            }
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let value: LitStr = meta.value()?.parse()?;
                    name = value.value();
                    Ok(())
                } else {
                    Err(meta.error("expected `name = \"..\"`"))
                }
            })?;
        }
        if !is_name(&name) {
            return Err(syn::Error::new_spanned(
                variant,
                format!("authz::{what}: the name {name:?} is not [a-z][a-z0-9_]*"),
            ));
        }
        if names.contains(&name) {
            return Err(syn::Error::new_spanned(
                variant,
                format!("authz::{what}: two variants are named {name:?}"),
            ));
        }
        variants.push(&variant.ident);
        names.push(name);
    }
    Ok(quote! {
        impl ::rwfw_core::authz::Named for #ident {
            const ALL: &'static [Self] = &[#(Self::#variants),*];

            fn name(self) -> &'static str {
                match self {
                    #(Self::#variants => #names,)*
                }
            }

            fn from_name(name: &str) -> ::core::option::Option<Self> {
                match name {
                    #(#names => ::core::option::Option::Some(Self::#variants),)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    })
}

/// `ReadOnly` → `read_only`, `HTTPAdmin` → `http_admin`.
fn snake_case(ident: &str) -> String {
    let chars: Vec<char> = ident.chars().collect();
    let mut out = String::new();
    for (index, c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let after_lower =
                index > 0 && (chars[index - 1].is_lowercase() || chars[index - 1].is_ascii_digit());
            let before_lower = index > 0
                && chars[index - 1].is_uppercase()
                && chars.get(index + 1).is_some_and(|next| next.is_lowercase());
            if after_lower || before_lower {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(*c);
        }
    }
    out
}

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variant_is_named_in_snake_case() {
        assert_eq!(snake_case("Manager"), "manager");
        assert_eq!(snake_case("ReadOnly"), "read_only");
        assert_eq!(snake_case("HTTPAdmin"), "http_admin");
        assert_eq!(snake_case("Level2Admin"), "level2_admin");
    }
}
