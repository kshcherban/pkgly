// ABOUTME: Exercises field validation in the single-field derive macros.
// ABOUTME: Checks that invalid inputs produce diagnostics without panicking.
use crate::{dyn_repository_handler, nu_type};
use quote::quote;
use syn::parse_quote;

#[test]
fn nu_type_requires_one_field() {
    let message = "NuType can only be derived for structs with a single field";
    for (fields, expected) in [
        (quote!(), Some(message)),
        (quote!(String), None),
        (quote!(String, String), Some(message)),
    ] {
        let input = parse_quote!(struct Name(#fields););
        let error = nu_type::expand(input).err();
        assert_eq!(error.map(|e| e.to_string()).as_deref(), expected);
    }
}

#[test]
fn repository_variant_requires_one_field() {
    let message = "Expected tuple variant with one field";
    for (fields, expected) in [
        (quote!(), Some(message)),
        (quote!(A), None),
        (quote!(A, B), Some(message)),
    ] {
        let input = parse_quote! {
            #[repository_handler(error = Error)]
            enum Handler { Backend(#fields) }
        };
        let error = dyn_repository_handler::expand(input).err();
        assert_eq!(error.map(|e| e.to_string()).as_deref(), expected);
    }
}
