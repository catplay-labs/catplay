//! Implementation details of the plist declaration macros.
use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};
mod codec;

#[proc_macro_derive(Plist, attributes(plist))]
pub fn derive_plist(input: TokenStream) -> TokenStream {
    codec::expand(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
