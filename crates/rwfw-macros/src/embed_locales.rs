//! `embed_locales!("web/locales")`: the message catalogs of a module, compiled into the binary,
//! for [`Module::locales`](../rwfw_core/module/trait.Module.html#method.locales). The same as
//! `embed_templates!`, for the `.yaml` and `.yml` files. The guide is `docs/I18N.md`.

use std::path::{Path, PathBuf};

use proc_macro::TokenStream;
use quote::quote;
use syn::{LitStr, parse_macro_input};

pub fn embed_locales_impl(input: TokenStream) -> TokenStream {
    let dir = parse_macro_input!(input as LitStr);
    match expand(&dir) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand(dir: &LitStr) -> syn::Result<proc_macro2::TokenStream> {
    let relative = dir.value();
    if relative.is_empty() || Path::new(&relative).is_absolute() || relative.contains("..") {
        return Err(syn::Error::new(
            dir.span(),
            "embed_locales! takes a folder under the crate, such as \"web/templates\"",
        ));
    }
    let manifest = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| {
        syn::Error::new(
            dir.span(),
            "embed_locales! runs under cargo (CARGO_MANIFEST_DIR)",
        )
    })?;
    let root = PathBuf::from(manifest).join(&relative);
    let mut files: Vec<(String, String)> = Vec::new();
    if root.is_dir() {
        for entry in walkdir::WalkDir::new(&root).follow_links(true) {
            let entry = entry.map_err(|error| {
                syn::Error::new(dir.span(), format!("embed_locales!: {error}"))
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Ok(inside) = path.strip_prefix(&root) else {
                continue;
            };
            let Some(inside) = inside.to_str() else {
                return Err(syn::Error::new(
                    dir.span(),
                    format!("embed_locales!: {} is not UTF-8", path.display()),
                ));
            };
            let inside = inside.replace('\\', "/");
            let hidden = inside.split('/').any(|segment| segment.starts_with('.'));
            if hidden || !(inside.ends_with(".yaml") || inside.ends_with(".yml")) {
                continue;
            }
            let Some(absolute) = path.to_str() else {
                continue;
            };
            files.push((inside, absolute.to_string()));
        }
    }
    files.sort();
    let entries = files.iter().map(|(name, absolute)| {
        quote! { (#name, ::core::include_str!(#absolute)) }
    });
    Ok(quote! {
        {
            const LOCALES: &[(&str, &str)] = &[#(#entries),*];
            LOCALES
        }
    })
}
