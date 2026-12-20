//! `channel!("shop.orders.{id}", id = order.id)`.
//!
//! At compile time the macro checks the pattern and that the arguments are exactly its
//! parameters. The expansion registers the call (pattern, file, line) with `inventory`, so
//! `RwfwApp::build` can check that the channel is declared, and builds the name with
//! `rwfw_core::streams::__channel`, which encodes each value.

use proc_macro::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, LitStr, Token, parse_macro_input};

struct Arg {
    name: Ident,
    value: Expr,
}

impl Parse for Arg {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name = Ident::parse_any(input)?;
        let value = if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            input.parse()?
        } else {
            // `channel!("shop.orders.{id}", id)` is `id = id`.
            syn::parse_quote!(#name)
        };
        Ok(Self { name, value })
    }
}

struct ChannelInput {
    pattern: LitStr,
    args: Vec<Arg>,
}

impl Parse for ChannelInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let pattern: LitStr = input.parse()?;
        let mut args = Vec::new();
        if input.parse::<Option<Token![,]>>()?.is_some() {
            args = Punctuated::<Arg, Token![,]>::parse_terminated(input)?
                .into_iter()
                .collect();
        }
        Ok(Self { pattern, args })
    }
}

/// The parameter names of a channel pattern, with the rules of
/// `rwfw_core::streams::channels::ChannelPattern::parse`.
pub(crate) fn pattern_params(pattern: &str) -> Result<Vec<String>, String> {
    if pattern.is_empty() {
        return Err("a channel pattern is not empty".to_string());
    }
    if pattern.len() > 200 {
        return Err("a channel pattern is at most 200 bytes".to_string());
    }
    let mut params: Vec<String> = Vec::new();
    for (index, part) in pattern.split('.').enumerate() {
        if part.is_empty() {
            return Err("a channel pattern has no empty segment".to_string());
        }
        if !part.contains(['{', '}']) {
            if !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
            {
                return Err(format!(
                    "`{part}`: a segment is ASCII letters, digits, `_`, `:` and `-`"
                ));
            }
            if index == 0 && part == "rwfw" {
                return Err("the prefix rwfw. belongs to the framework".to_string());
            }
            continue;
        }
        let name = part
            .strip_prefix('{')
            .and_then(|part| part.strip_suffix('}'))
            .ok_or_else(|| format!("a parameter is a whole segment: {part}"))?;
        let mut chars = name.chars();
        let valid = chars
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Err(format!(
                "`{part}`: a parameter's name is lower-case letters, digits and `_`"
            ));
        }
        if params.iter().any(|known| known == name) {
            return Err(format!("the parameter {{{name}}} appears twice"));
        }
        params.push(name.to_string());
    }
    Ok(params)
}

pub fn channel_impl(input: TokenStream) -> TokenStream {
    let ChannelInput { pattern, args } = parse_macro_input!(input as ChannelInput);
    let params = match pattern_params(&pattern.value()) {
        Ok(params) => params,
        Err(problem) => {
            return syn::Error::new(pattern.span(), problem)
                .to_compile_error()
                .into();
        }
    };
    let shown = params
        .iter()
        .map(|param| format!("{{{param}}}"))
        .collect::<Vec<_>>()
        .join(", ");

    let mut errors: Option<syn::Error> = None;
    let mut push = |error: syn::Error| match errors.as_mut() {
        Some(all) => all.combine(error),
        None => errors = Some(error),
    };
    let mut seen: Vec<String> = Vec::new();
    for arg in &args {
        let name = arg.name.unraw().to_string();
        if seen.contains(&name) {
            push(syn::Error::new(
                arg.name.span(),
                format!("`{name}` is given twice"),
            ));
        } else if !params.contains(&name) {
            let has = if params.is_empty() {
                "the pattern has no parameter".to_string()
            } else {
                format!("the pattern has {shown}")
            };
            push(syn::Error::new(
                arg.name.span(),
                format!("unknown parameter \"{name}\"; {has}"),
            ));
        }
        seen.push(name);
    }
    let missing: Vec<String> = params
        .iter()
        .filter(|param| !seen.contains(param))
        .map(|param| format!("`{param} = …`"))
        .collect();
    if !missing.is_empty() {
        push(syn::Error::new(
            pattern.span(),
            format!("this channel needs {}", missing.join(", ")),
        ));
    }
    if let Some(errors) = errors {
        return errors.to_compile_error().into();
    }

    let pairs = args.iter().map(|arg| {
        let name = arg.name.unraw().to_string();
        let value = &arg.value;
        quote! { (#name, &(#value) as &dyn ::core::fmt::Display) }
    });

    quote! {
        {
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::streams::ChannelUse::new(#pattern, ::core::file!(), ::core::line!())
            }
            ::rwfw_core::streams::__channel(#pattern, &[#(#pairs),*])
        }
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::pattern_params;

    #[test]
    fn it_reads_the_parameters() {
        assert_eq!(pattern_params("blog.posts").unwrap(), Vec::<String>::new());
        assert_eq!(pattern_params("shop.orders.{id}").unwrap(), ["id"]);
        assert_eq!(
            pattern_params("accounts.{account}.mailboxes.{box_id}").unwrap(),
            ["account", "box_id"]
        );
    }

    #[test]
    fn it_refuses_a_malformed_pattern() {
        for bad in [
            "",
            "shop..orders",
            "shop.orders-{id}",
            "shop.{Id}",
            "shop.{id}.{id}",
            "shop.ord ers",
            "rwfw.x",
        ] {
            assert!(pattern_params(bad).is_err(), "{bad} should be refused");
        }
    }
}
