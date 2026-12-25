use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use syn::{Expr, ExprCall, ExprLit, ExprPath, ItemStruct, Lit, parse_macro_input};

const CHECK: &str = "an `async fn(&Input, &mut Authorize<'_>) -> Result<(), AppError>`";

const FORMS: &str = "`anyone`, `authenticated`, `can(\"permission\")`, \
                     `can_on(Action::X, Type, \"param\")` or the path of an \
                     `async fn(&mut Authorize<'_>) -> Result<bool, AppError>`";

const CAN_ON: &str = "`can_on` takes the action, the type and the route's parameter: \
                      `authorize = can_on(ProjectAction::Comment, Project, \"project\")`";

pub fn input_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemStruct);
    let expanded = match expand(attr.into(), &item) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    };
    quote! {
        #item
        #expanded
    }
    .into()
}

fn expand(
    attr: proc_macro2::TokenStream,
    item: &ItemStruct,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut rule = None;
    let mut check = None;
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("authorize") {
            rule = Some(meta.value()?.parse::<Expr>()?);
            Ok(())
        } else if meta.path.is_ident("check") {
            let value = meta.value().map_err(|_| {
                meta.error(format!(
                    "`check` needs the rule: `check = path::to::fn`, {CHECK}"
                ))
            })?;
            check = Some(value.parse::<syn::Path>().map_err(|error| {
                syn::Error::new(error.span(), format!("`check` takes the path of {CHECK}"))
            })?);
            Ok(())
        } else {
            Err(meta.error("#[input] takes `authorize = ...` and, optionally, `check = ...`"))
        }
    });
    syn::parse::Parser::parse2(parser, attr)?;

    let ident = &item.ident;
    let Some(rule) = rule else {
        return Err(syn::Error::new_spanned(
            ident,
            format!("#[input] needs `authorize = ...`, the rule for who may send it: {FORMS}"),
        ));
    };
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[input] takes a struct without generics",
        ));
    }
    let call = rule_call(&rule)?;
    let check = check.map(|path| {
        quote! {
            fn check(
                &self,
                auth: &mut ::rwfw_core::input::Authorize<'_>,
            ) -> impl ::core::future::Future<
                Output = ::core::result::Result<(), ::rwfw_core::error::AppError>,
            > + ::core::marker::Send {
                #path(self, auth)
            }
        }
    });

    Ok(quote! {
        impl ::rwfw_core::input::Input for #ident {
            fn authorize(
                auth: &mut ::rwfw_core::input::Authorize<'_>,
            ) -> impl ::core::future::Future<
                Output = ::core::result::Result<bool, ::rwfw_core::error::AppError>,
            > + ::core::marker::Send {
                #call
            }

            #check
        }

        impl ::rwfw_core::__private::axum::extract::FromRequest<::rwfw_core::app::AppState> for #ident {
            type Rejection = ::rwfw_core::__private::axum::response::Response;

            async fn from_request(
                request: ::rwfw_core::__private::axum::extract::Request,
                state: &::rwfw_core::app::AppState,
            ) -> ::core::result::Result<Self, Self::Rejection> {
                ::rwfw_core::input::extract::<Self>(request, state).await
            }
        }
    })
}

/// `anyone`, `authenticated`, `can("perm")`, `can_on(Action::X, Type, "param")` (a role on a
/// resource, R33), or a path to the app's own rule.
fn rule_call(rule: &Expr) -> syn::Result<proc_macro2::TokenStream> {
    let rules = quote!(::rwfw_core::input::rules);
    match rule {
        Expr::Path(ExprPath {
            path, qself: None, ..
        }) => {
            if path.is_ident("anyone") {
                Ok(quote!(#rules::anyone(auth)))
            } else if path.is_ident("authenticated") {
                Ok(quote!(#rules::authenticated(auth)))
            } else if path.is_ident("can") {
                Err(syn::Error::new_spanned(
                    rule,
                    "`can` needs the permission: `authorize = can(\"blog.posts.create\")`",
                ))
            } else if path.is_ident("can_on") {
                Err(syn::Error::new_spanned(rule, CAN_ON))
            } else {
                Ok(quote!(#path(auth)))
            }
        }
        Expr::Call(ExprCall { func, args, .. }) if matches!(&**func, Expr::Path(ExprPath { path, .. }) if path.is_ident("can")) => {
            match args.iter().collect::<Vec<_>>().as_slice() {
                [
                    Expr::Lit(ExprLit {
                        lit: Lit::Str(permission),
                        ..
                    }),
                ] if !permission.value().trim().is_empty() => {
                    Ok(quote!(#rules::can(auth, #permission)))
                }
                _ => Err(syn::Error::new_spanned(
                    rule,
                    "`can` takes one permission name: `authorize = can(\"blog.posts.create\")`",
                )),
            }
        }
        Expr::Call(ExprCall { func, args, .. }) if matches!(&**func, Expr::Path(ExprPath { path, .. }) if path.is_ident("can_on")) => {
            match args.iter().collect::<Vec<_>>().as_slice() {
                [
                    action,
                    Expr::Path(ExprPath {
                        path: resource,
                        qself: None,
                        ..
                    }),
                    Expr::Lit(ExprLit {
                        lit: Lit::Str(param),
                        ..
                    }),
                ] if !param.value().trim().is_empty() => {
                    Ok(quote!(#rules::can_on::<#resource>(auth, #action, #param)))
                }
                _ => Err(syn::Error::new_spanned(rule, CAN_ON)),
            }
        }
        _ => Err(syn::Error::new(
            span_of(rule),
            format!("unknown `authorize` rule; use {FORMS}"),
        )),
    }
}

fn span_of(expr: &Expr) -> Span {
    syn::spanned::Spanned::span(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(rule: &str) -> syn::Result<String> {
        let rule: Expr = syn::parse_str(rule).unwrap();
        rule_call(&rule).map(|tokens| tokens.to_string().replace(' ', ""))
    }

    #[test]
    fn can_on_reads_the_action_the_type_and_the_param() {
        let call = call(r#"can_on(ProjectAction::Comment, Project, "project")"#).unwrap();
        assert_eq!(
            call,
            r#"::rwfw_core::input::rules::can_on::<Project>(auth,ProjectAction::Comment,"project")"#
        );
    }

    #[test]
    fn can_on_takes_a_path_to_the_type() {
        let call = call(r#"can_on(Action::View, crate::vault::Vault, "id")"#).unwrap();
        assert!(call.contains("can_on::<crate::vault::Vault>(auth,Action::View,\"id\")"));
    }

    #[test]
    fn can_on_needs_the_three_arguments() {
        for bad in [
            "can_on",
            "can_on()",
            r#"can_on(Action::View, Project)"#,
            r#"can_on(Project, "id")"#,
            r#"can_on(Action::View, Project, "id", 1)"#,
            r#"can_on(Action::View, Project, id)"#,
            r#"can_on(Action::View, Project, "")"#,
            r#"can_on(Action::View, "Project", "id")"#,
        ] {
            let error = call(bad).unwrap_err().to_string();
            assert!(
                error.contains("`can_on` takes the action"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn the_forms_of_before_stay_as_they_were() {
        assert_eq!(
            call("anyone").unwrap(),
            "::rwfw_core::input::rules::anyone(auth)"
        );
        assert_eq!(
            call("authenticated").unwrap(),
            "::rwfw_core::input::rules::authenticated(auth)"
        );
        assert_eq!(
            call(r#"can("blog.posts.create")"#).unwrap(),
            r#"::rwfw_core::input::rules::can(auth,"blog.posts.create")"#
        );
        assert_eq!(call("owns_post").unwrap(), "owns_post(auth)");
        assert!(
            call("1 + 1")
                .unwrap_err()
                .to_string()
                .contains("unknown `authorize` rule")
        );
    }
}
