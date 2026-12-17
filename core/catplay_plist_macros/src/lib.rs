//! Implementation details of the plist declaration macros.
use proc_macro::TokenStream;
use quote::quote;
use syn::{Attribute, Data, DeriveInput, parse_macro_input};

fn translate(attributes: &mut [Attribute]) {
    for attr in attributes {
        if let syn::Meta::List(list) = &mut attr.meta {
            if list.path.is_ident("plist") {
                list.path = syn::parse_quote!(serde);
            }
        }
    }
}

#[proc_macro_attribute]
pub fn declaration(_: TokenStream, input: TokenStream) -> TokenStream {
    let mut item = parse_macro_input!(input as DeriveInput);
    match &mut item.data {
        Data::Struct(data) => {
            for field in &mut data.fields {
                translate(&mut field.attrs);
            }
        }
        Data::Enum(data) => {
            for variant in &mut data.variants {
                translate(&mut variant.attrs);
            }
        }
        Data::Union(_) => unreachable!(),
    }
    quote!(#item).into()
}

mod codec;

#[proc_macro_derive(Plist, attributes(plist))]
pub fn derive_plist(input: TokenStream) -> TokenStream {
    codec::expand(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
