//! `route!("/blog/posts/{id}", id = post.id)`.
//!
//! At compile time the macro checks the path and that every parameter is given. The expansion
//! registers the call (path, file, line) with `inventory`, so `RwfwApp::build` can check that the
//! route exists, and builds the URL with `rwfw_core::routes::__url`.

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
            // `route!("/p/{id}", id)` is `id = id`.
            syn::parse_quote!(#name)
        };
        Ok(Self { name, value })
    }
}

struct RouteInput {
    pattern: LitStr,
    args: Vec<Arg>,
}

impl Parse for RouteInput {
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

/// The parameter names of a route path, with the rules of `rwfw_core::routes::Pattern::parse`:
/// it starts with `/`, a parameter takes a whole segment, a catch-all comes last, and no name
/// repeats.
pub(crate) fn pattern_params(pattern: &str) -> Result<Vec<String>, String> {
    let Some(rest) = pattern.strip_prefix('/') else {
        return Err("a route path starts with `/`".to_string());
    };
    let mut params: Vec<String> = Vec::new();
    if rest.is_empty() {
        return Ok(params);
    }
    let parts: Vec<&str> = rest.split('/').collect();
    let last = parts.len() - 1;
    for (index, part) in parts.into_iter().enumerate() {
        if !part.contains(['{', '}']) {
            if part.is_empty() && index != last {
                return Err("a route path has no empty segment (`//`)".to_string());
            }
            continue;
        }
        let inner = part
            .strip_prefix('{')
            .and_then(|part| part.strip_suffix('}'))
            .ok_or_else(|| format!("`{part}`: a parameter takes a whole segment, like `{{id}}`"))?;
        let (catch_all, name) = match inner.strip_prefix('*') {
            Some(name) => (true, name),
            None => (false, inner),
        };
        let mut chars = name.chars();
        let valid = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(format!("`{part}`: a parameter name is a plain identifier"));
        }
        if catch_all && index != last {
            return Err(format!("`{part}`: a catch-all is the last segment"));
        }
        if params.iter().any(|known| known == name) {
            return Err(format!("`{name}` appears twice"));
        }
        params.push(name.to_string());
    }
    Ok(params)
}

pub fn route_impl(input: TokenStream) -> TokenStream {
    let RouteInput { pattern, args } = parse_macro_input!(input as RouteInput);
    let params = match pattern_params(&pattern.value()) {
        Ok(params) => params,
        Err(problem) => {
            return syn::Error::new(pattern.span(), problem)
                .to_compile_error()
                .into();
        }
    };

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
            format!("this route needs {}", missing.join(", ")),
        ));
    }
    if let Some(errors) = errors {
        return errors.to_compile_error().into();
    }

    let pair = |arg: &Arg| {
        let name = arg.name.unraw().to_string();
        let value = &arg.value;
        quote! { (#name, &(#value) as &dyn ::core::fmt::Display) }
    };
    let (path_args, query_args): (Vec<&Arg>, Vec<&Arg>) = args
        .iter()
        .partition(|arg| params.contains(&arg.name.unraw().to_string()));
    let path_pairs = path_args.into_iter().map(pair);
    let query_pairs = query_args.into_iter().map(pair);

    quote! {
        {
            ::rwfw_core::__private::inventory::submit! {
                ::rwfw_core::routes::RouteUse::new(#pattern, ::core::file!(), ::core::line!())
            }
            ::rwfw_core::routes::__url(#pattern, &[#(#path_pairs),*], &[#(#query_pairs),*])
        }
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::pattern_params;

    #[test]
    fn it_reads_the_parameters() {
        assert_eq!(pattern_params("/").unwrap(), Vec::<String>::new());
        assert_eq!(pattern_params("/blog/posts/{id}/edit").unwrap(), ["id"]);
        assert_eq!(
            pattern_params("/teams/{team_id}/members/{member_id}").unwrap(),
            ["team_id", "member_id"]
        );
        assert_eq!(pattern_params("/assets/{*path}").unwrap(), ["path"]);
        assert_eq!(pattern_params("/blog/").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn it_refuses_a_malformed_path() {
        for bad in [
            "blog",
            "/blog//posts",
            "/posts/{id",
            "/posts/x{id}",
            "/posts/{}",
            "/posts/{1d}",
            "/posts/{*rest}/edit",
            "/posts/{id}/{id}",
        ] {
            assert!(pattern_params(bad).is_err(), "{bad} should be refused");
        }
    }
}
