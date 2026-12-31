// Modified by the Ferron IDE project on 2026-12-31. See vendor/DEPENDENCIES.md.

// SPDX-FileCopyrightText: 2020 Robin Krahl <robin.krahl@ireas.org>
// SPDX-License-Identifier: Apache-2.0 or MIT

//! A derive macro for the [`merge::Merge`][] trait.
//!
//! See the documentation for the [`merge`][] crate for more information.
//!
//! [`merge`]: https://lib.rs/crates/merge
//! [`merge::Merge`]: https://docs.rs/merge/latest/merge/trait.Merge.html

extern crate proc_macro;

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::Token;

struct Field {
    name: syn::Member,
    span: proc_macro2::Span,
    attrs: FieldAttrs,
}

#[derive(Default)]
struct FieldAttrs {
    skip: bool,
    strategy: Option<syn::Path>,
}

enum FieldAttr {
    Skip,
    Strategy(syn::Path),
}

#[proc_macro_derive(Merge, attributes(merge))]
pub fn merge_derive(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let ast = syn::parse_macro_input!(input as syn::DeriveInput);
    impl_merge(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn impl_merge(ast: &syn::DeriveInput) -> syn::Result<TokenStream> {
    let name = &ast.ident;
    let default_strategy = FieldAttrs::parse(ast.attrs.iter())?;

    if let syn::Data::Struct(syn::DataStruct { ref fields, .. }) = ast.data {
        impl_merge_for_struct(name, fields, default_strategy)
    } else {
        Err(syn::Error::new_spanned(
            name,
            "merge::Merge can only be derived for structs",
        ))
    }
}

fn impl_merge_for_struct(
    name: &syn::Ident,
    fields: &syn::Fields,
    default_strategy: FieldAttrs,
) -> syn::Result<TokenStream> {
    let assignments = gen_assignments(fields, default_strategy)?;

    Ok(quote! {
        impl ::merge::Merge for #name {
            fn merge(&mut self, other: Self) {
                #assignments
            }
        }
    })
}

fn gen_assignments(fields: &syn::Fields, default_strategy: FieldAttrs) -> syn::Result<TokenStream> {
    let fields = fields
        .iter()
        .enumerate()
        .map(Field::try_from)
        .collect::<syn::Result<Vec<_>>>()?;
    let assignments = fields
        .into_iter()
        .filter(|f| !f.attrs.skip)
        .map(|f| gen_assignment(&f, &default_strategy));
    Ok(quote! {
        #( #assignments )*
    })
}

fn gen_assignment(field: &Field, default_strategy: &FieldAttrs) -> TokenStream {
    use syn::spanned::Spanned;

    let name = &field.name;
    if let Some(strategy) = &field.attrs.strategy {
        quote_spanned!(strategy.span()=> #strategy(&mut self.#name, other.#name);)
    } else if let Some(default) = &default_strategy.strategy {
        quote_spanned!(default.span()=> #default(&mut self.#name, other.#name);)
    } else {
        quote_spanned!(field.span=> ::merge::Merge::merge(&mut self.#name, other.#name);)
    }
}

impl TryFrom<(usize, &syn::Field)> for Field {
    type Error = syn::Error;
    fn try_from(data: (usize, &syn::Field)) -> syn::Result<Self> {
        use syn::spanned::Spanned;

        let (index, field) = data;
        Ok(Field {
            name: if let Some(ident) = &field.ident {
                syn::Member::Named(ident.clone())
            } else {
                syn::Member::Unnamed(index.into())
            },
            span: field.span(),
            attrs: FieldAttrs::parse(field.attrs.iter())?,
        })
    }
}

impl FieldAttrs {
    fn apply(&mut self, attr: FieldAttr) {
        match attr {
            FieldAttr::Skip => self.skip = true,
            FieldAttr::Strategy(path) => self.strategy = Some(path),
        }
    }
}

impl FieldAttrs {
    fn parse<'a>(iter: impl Iterator<Item = &'a syn::Attribute>) -> syn::Result<Self> {
        let mut field_attrs = Self::default();

        for attr in iter {
            if !attr.path().is_ident("merge") {
                continue;
            }

            let parser = syn::punctuated::Punctuated::<FieldAttr, Token![,]>::parse_terminated;
            for attr in attr.parse_args_with(parser)? {
                field_attrs.apply(attr);
            }
        }

        Ok(field_attrs)
    }
}

impl syn::parse::Parse for FieldAttr {
    fn parse(input: syn::parse::ParseStream) -> syn::parse::Result<Self> {
        let name: syn::Ident = input.parse()?;
        if name == "skip" {
            // TODO check remaining stream
            Ok(FieldAttr::Skip)
        } else if name == "strategy" {
            let _: Token![=] = input.parse()?;
            let path: syn::Path = input.parse()?;
            Ok(FieldAttr::Strategy(path))
        } else {
            Err(syn::Error::new(
                name.span(),
                format!("Unexpected attribute: {}", name),
            ))
        }
    }
}
