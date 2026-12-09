//! `#[derive(Factory)]`: the builder of a test factory. The runtime is
//! `rwfw_core::testing::factory`; the guide is the "Factories" section of `docs/TESTING.md`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, Ident, LitStr, Path, Type, parse_macro_input};

const STRUCT_USAGE: &str = "#[factory(..)] on the struct takes `model = Type` (a SeaORM \
                            entity), `table = \"schema.table\"`, `returns = Type` and \
                            `timestamps`";
const FIELD_USAGE: &str = "#[factory(..)] on a field takes `default = expr`, `fake`, \
                           `fake = expr`, `belongs_to = Factory`, `key = field` and \
                           `setter = name`";
/// The builder's own methods: a field with one of these names needs `setter = other`.
const BUILDER_METHODS: &[&str] = &["state", "sequence", "make", "create", "create_many"];

pub fn derive_factory(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    match expand(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

enum Target {
    Model(Path),
    Table {
        table: LitStr,
        returns: Option<Type>,
    },
}

enum Source {
    Plain,
    Default(Expr),
    Fake(Option<Expr>),
    BelongsTo { parent: Path, key: Ident },
}

struct Field {
    ident: Ident,
    ty: Type,
    source: Source,
    setter: Ident,
    span: Span,
}

fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "#[derive(Factory)] goes on a struct without generics",
        ));
    }
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => {
                return Err(syn::Error::new_spanned(
                    name,
                    "#[derive(Factory)] goes on a struct with named fields: each one is a column",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                name,
                "#[derive(Factory)] goes on a struct with named fields: each one is a column",
            ));
        }
    };

    let (target, timestamps) = struct_attributes(&input)?;
    let fields = fields
        .iter()
        .map(field_attributes)
        .collect::<syn::Result<Vec<_>>>()?;

    let core = quote!(::rwfw_core::testing);
    let private = quote!(::rwfw_core::testing::__private::factory);
    let vis = &input.vis;
    let builder = format_ident!("{}Builder", name);
    let name_text = name.to_string();
    let output = match &target {
        Target::Model(model) => quote!(#model),
        Target::Table {
            returns: Some(returns),
            ..
        } => quote!(#returns),
        Target::Table { returns: None, .. } => quote!(#core::Row),
    };

    // The defaults, in the order of the fields: the generator draws in that order.
    let defaults = fields.iter().map(|field| {
        let Field {
            ident, ty, span, ..
        } = field;
        match &field.source {
            Source::Default(expr) => quote_spanned! {*span=> #ident: #expr },
            Source::Fake(None) => quote_spanned! {*span=>
                #ident: #core::fake::Fake::fake_with_rng::<#ty, _>(&#core::fake::Faker, __rng)
            },
            Source::Fake(Some(expr)) => quote_spanned! {*span=>
                #ident: #core::fake::Fake::fake_with_rng::<#ty, _>(&(#expr), __rng)
            },
            Source::Plain | Source::BelongsTo { .. } => {
                quote_spanned! {*span=> #ident: ::core::default::Default::default() }
            }
        }
    });

    let parents: Vec<_> = fields
        .iter()
        .filter_map(|field| match &field.source {
            Source::BelongsTo { parent, key } => Some((field, parent, key)),
            _ => None,
        })
        .collect();
    let given = |field: &Field| format_ident!("__given_{}", field.ident.unraw());
    let parent_of = |field: &Field| format_ident!("__parent_{}", field.ident.unraw());
    let shared_of = |field: &Field| format_ident!("__shared_{}", field.ident.unraw());

    let builder_fields = parents.iter().map(|&(field, parent, _)| {
        let given = given(field);
        let parent_field = parent_of(field);
        quote! {
            #given: bool,
            #parent_field: ::core::option::Option<<#parent as #core::Factory>::Builder>,
        }
    });
    let builder_init = parents.iter().map(|&(field, _, _)| {
        let given = given(field);
        let parent_field = parent_of(field);
        quote!(#given: false, #parent_field: ::core::option::Option::None,)
    });

    let setters = fields.iter().map(|field| {
        let Field {
            ident,
            ty,
            setter,
            span,
            ..
        } = field;
        let mark = match field.source {
            Source::BelongsTo { .. } => {
                let given = given(field);
                quote!(self.#given = true;)
            }
            _ => quote!(),
        };
        let doc = format!("Set `{}` on every row of the call.", ident.unraw());
        quote_spanned! {*span=>
            #[doc = #doc]
            #vis fn #setter(mut self, value: impl ::core::convert::Into<#ty>) -> Self {
                let value: #ty = ::core::convert::Into::into(value);
                #mark
                self.__steps.push(#private::Step::new(move |row: &mut #name, _| {
                    row.#ident = ::core::clone::Clone::clone(&value);
                }));
                self
            }
        }
    });

    let for_parents = parents.iter().map(|&(field, parent, _)| {
        let base = field.ident.unraw().to_string();
        let base = base.strip_suffix("_id").unwrap_or(&base);
        let method = format_ident!("for_{}", base);
        let parent_field = parent_of(field);
        let doc = format!(
            "One parent for every row of the call, made by this builder of `{}`.",
            quote!(#parent).to_string().replace(' ', "")
        );
        quote_spanned! {field.span=>
            #[doc = #doc]
            #vis fn #method(mut self, parent: <#parent as #core::Factory>::Builder) -> Self {
                self.#parent_field = ::core::option::Option::Some(parent);
                self
            }
        }
    });

    let shared_parents = parents.iter().map(|&(field, _, key)| {
        let parent_field = parent_of(field);
        let shared = shared_of(field);
        quote! {
            let #shared = match self.#parent_field {
                ::core::option::Option::Some(parent) => ::core::option::Option::Some(
                    #core::FactoryBuilder::create(parent, app).await.#key,
                ),
                ::core::option::Option::None => ::core::option::Option::None,
            };
        }
    });
    let row_parents = parents.iter().map(|&(field, parent, key)| {
        let ident = &field.ident;
        let given = given(field);
        let shared = shared_of(field);
        quote_spanned! {field.span=>
            if !self.#given {
                __row.#ident = match &#shared {
                    ::core::option::Option::Some(key) => {
                        ::core::convert::Into::into(::core::clone::Clone::clone(key))
                    }
                    ::core::option::Option::None => ::core::convert::Into::into(
                        #core::FactoryBuilder::create(<#parent as #core::Factory>::new(), app)
                            .await
                            .#key,
                    ),
                };
            }
        }
    });

    let write = match &target {
        Target::Model(model) => {
            let sea_orm = quote!(#private::sea_orm);
            let sets = fields.iter().map(|field| {
                let ident = &field.ident;
                quote_spanned! {field.span=>
                    __active.#ident = #sea_orm::ActiveValue::Set(__row.#ident);
                }
            });
            let stamps = timestamps.map(|span| {
                quote_spanned! {span=>
                    let __now = ::rwfw_core::clock::now();
                    __active.created_at = #sea_orm::ActiveValue::Set(::core::convert::Into::into(__now));
                    __active.updated_at = #sea_orm::ActiveValue::Set(::core::convert::Into::into(__now));
                }
            });
            quote! {
                let mut __active = <<<#model as #sea_orm::ModelTrait>::Entity
                    as #sea_orm::EntityTrait>::ActiveModel
                    as ::core::default::Default>::default();
                #(#sets)*
                #stamps
                __rows.push(#private::insert_model(app, __active, caller, #name_text).await);
            }
        }
        Target::Table { table, returns } => {
            let sea_orm = quote!(#private::sea_orm);
            let columns = fields.iter().map(|field| {
                let ident = &field.ident;
                let column = ident.unraw().to_string();
                quote_spanned! {field.span=>
                    __columns.push((#column, ::core::convert::Into::<#sea_orm::Value>::into(__row.#ident)));
                }
            });
            let stamps = timestamps.map(|_| {
                quote! {
                    let __now = ::rwfw_core::clock::now().fixed_offset();
                    __columns.push(("created_at", ::core::convert::Into::<#sea_orm::Value>::into(__now)));
                    __columns.push(("updated_at", ::core::convert::Into::<#sea_orm::Value>::into(__now)));
                }
            });
            let push = match returns {
                Some(returns) => {
                    quote!(__rows.push(#private::decode::<#returns>(__written, caller, #name_text));)
                }
                None => quote!(__rows.push(__written);),
            };
            quote! {
                let mut __columns: ::std::vec::Vec<(&'static str, #sea_orm::Value)> =
                    ::std::vec::Vec::new();
                #(#columns)*
                #stamps
                let __written =
                    #private::insert_row(app, #table, __columns, caller, #name_text).await;
                #push
            }
        }
    };

    let builder_doc = format!(
        "The builder of [`{name}`]: a setter per field, states, and `create`. \
         `{name}::new()` makes one."
    );

    Ok(quote! {
        #[automatically_derived]
        impl #private::Definition for #name {
            #[allow(unused_variables)]
            fn definition(n: u64, __rng: &mut #private::StdRng) -> Self {
                Self { #(#defaults,)* }
            }
        }

        #[doc = #builder_doc]
        #[must_use]
        #[allow(dead_code)]
        #vis struct #builder {
            __steps: ::std::vec::Vec<#private::Step<#name>>,
            #(#builder_fields)*
        }

        #[automatically_derived]
        #[allow(dead_code)]
        impl #name {
            /// A builder with the defaults of each field.
            #[allow(clippy::new_ret_no_self)]
            #vis fn new() -> #builder {
                #builder {
                    __steps: ::std::vec::Vec::new(),
                    #(#builder_init)*
                }
            }
        }

        // A test file uses some setters and states, not all of them.
        #[automatically_derived]
        #[allow(dead_code)]
        impl #builder {
            #(#setters)*

            #(#for_parents)*

            /// Change each row after the defaults, in the order of the calls.
            #vis fn state(
                mut self,
                state: impl ::core::ops::Fn(&mut #name) + ::core::marker::Send + ::core::marker::Sync + 'static,
            ) -> Self {
                self.__steps.push(#private::Step::new(move |row: &mut #name, _| state(row)));
                self
            }

            /// A `state` that takes the index of the row in this call (0, 1, 2…).
            #vis fn sequence(
                mut self,
                state: impl ::core::ops::Fn(&mut #name, usize) + ::core::marker::Send + ::core::marker::Sync + 'static,
            ) -> Self {
                self.__steps.push(#private::Step::new(state));
                self
            }

            /// The row, without writing anything. A `belongs_to` field without a value keeps
            /// the default of its type.
            #vis fn make(self, app: &#core::TestApp) -> #name {
                app.clock().sync_scope(|| {
                    let mut __row = #private::definition::<#name>(app);
                    for __step in &self.__steps {
                        __step.apply(&mut __row, 0);
                    }
                    __row
                })
            }

            /// Write one row and return it.
            #[track_caller]
            #vis fn create<'a>(
                self,
                app: &'a #core::TestApp,
            ) -> impl ::core::future::Future<Output = #output> + 'a {
                let caller = ::core::panic::Location::caller();
                async move {
                    let mut rows = app.clock().scope(self.__write(app, 1, caller)).await;
                    rows.pop().expect("one row")
                }
            }

            /// Write `count` rows and return them.
            #[track_caller]
            #vis fn create_many<'a>(
                self,
                app: &'a #core::TestApp,
                count: usize,
            ) -> impl ::core::future::Future<Output = ::std::vec::Vec<#output>> + 'a {
                let caller = ::core::panic::Location::caller();
                async move { app.clock().scope(self.__write(app, count, caller)).await }
            }

            async fn __write(
                self,
                app: &#core::TestApp,
                count: usize,
                caller: &'static ::core::panic::Location<'static>,
            ) -> ::std::vec::Vec<#output> {
                #(#shared_parents)*
                let mut __rows = ::std::vec::Vec::with_capacity(count);
                for __index in 0..count {
                    let mut __row = #private::definition::<#name>(app);
                    #(#row_parents)*
                    for __step in &self.__steps {
                        __step.apply(&mut __row, __index);
                    }
                    #write
                }
                __rows
            }
        }

        #[automatically_derived]
        impl #core::Factory for #name {
            type Builder = #builder;
            type Output = #output;

            fn new() -> #builder {
                <#name>::new()
            }
        }

        #[automatically_derived]
        impl #core::FactoryBuilder for #builder {
            type Output = #output;

            fn create(
                self,
                app: &#core::TestApp,
            ) -> impl ::core::future::Future<Output = #output> {
                #builder::create(self, app)
            }
        }
    })
}

/// `model`, `table`, `returns` and `timestamps` (with its span).
fn struct_attributes(input: &DeriveInput) -> syn::Result<(Target, Option<Span>)> {
    let mut model: Option<Path> = None;
    let mut table: Option<LitStr> = None;
    let mut returns: Option<Type> = None;
    let mut timestamps = None;
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("factory"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("model") {
                model = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("table") {
                table = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("returns") {
                returns = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("timestamps") {
                timestamps = Some(meta.path.span());
            } else {
                return Err(meta.error(STRUCT_USAGE));
            }
            Ok(())
        })?;
    }
    let target = match (model, table) {
        (Some(_), Some(table)) => {
            return Err(syn::Error::new_spanned(
                table,
                "a factory writes to `model = Type` or to `table = \"name\"`, not both",
            ));
        }
        (Some(model), None) => {
            if let Some(returns) = returns {
                return Err(syn::Error::new_spanned(
                    returns,
                    "`returns` goes with `table`: a `model` factory returns the model",
                ));
            }
            Target::Model(model)
        }
        (None, Some(table)) => {
            if table.value().trim().is_empty() {
                return Err(syn::Error::new_spanned(table, "`table` needs a name"));
            }
            Target::Table { table, returns }
        }
        (None, None) => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "#[derive(Factory)] needs `#[factory(model = Type)]`, a SeaORM entity, or \
                 `#[factory(table = \"schema.table\")]`",
            ));
        }
    };
    Ok((target, timestamps))
}

fn field_attributes(field: &syn::Field) -> syn::Result<Field> {
    let ident = field.ident.clone().expect("named field");
    let mut source = Source::Plain;
    let mut parent: Option<Path> = None;
    let mut key: Option<Ident> = None;
    let mut setter: Option<Ident> = None;
    let mut sources = 0;
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("factory"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("default") {
                sources += 1;
                source = Source::Default(meta.value()?.parse()?);
            } else if meta.path.is_ident("fake") {
                sources += 1;
                source = if meta.input.peek(syn::Token![=]) {
                    Source::Fake(Some(meta.value()?.parse()?))
                } else {
                    Source::Fake(None)
                };
            } else if meta.path.is_ident("belongs_to") {
                sources += 1;
                parent = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("key") {
                key = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("setter") {
                setter = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error(FIELD_USAGE));
            }
            Ok(())
        })?;
    }
    if sources > 1 {
        return Err(syn::Error::new_spanned(
            &ident,
            "a field takes one of `default`, `fake` and `belongs_to`",
        ));
    }
    match (parent, key) {
        (Some(parent), key) => {
            // The error of a parent without the key points at the parent.
            let key = key.unwrap_or_else(|| Ident::new("id", parent.span()));
            source = Source::BelongsTo { parent, key };
        }
        (None, Some(key)) => {
            return Err(syn::Error::new_spanned(
                key,
                "`key` names the field of the parent a `belongs_to` reads",
            ));
        }
        (None, None) => {}
    }
    let setter = match setter {
        Some(setter) => setter,
        None => {
            let plain = ident.unraw().to_string();
            if BUILDER_METHODS.contains(&plain.as_str()) {
                return Err(syn::Error::new_spanned(
                    &ident,
                    format!(
                        "the builder has a `{plain}()` of its own: name this field's setter \
                         with `#[factory(setter = with_{plain})]`"
                    ),
                ));
            }
            ident.clone()
        }
    };
    Ok(Field {
        span: ident.span(),
        ident,
        ty: field.ty.clone(),
        source,
        setter,
    })
}
