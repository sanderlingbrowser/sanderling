use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemImpl;

use crate::method::{Bound, Receiver, Role};

struct Attr {
    name: Option<syn::LitStr>,
    enumerable: bool,
}

impl syn::parse::Parse for Attr {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let mut attr = Self { name: None, enumerable: false };
        while !input.is_empty() {
            if input.peek(syn::LitStr) {
                if attr.name.is_some() {
                    return Err(input.error("#[j8::object] takes one name"));
                }
                attr.name = Some(input.parse()?);
            } else {
                let flag: syn::Ident = input.parse()?;
                if flag != "enumerable" {
                    return Err(syn::Error::new(flag.span(), "expected a name (\"…\") or `enumerable`"));
                }
                attr.enumerable = true;
            }
            if !input.is_empty() {
                input.parse::<syn::Token![,]>()?;
            }
        }
        Ok(attr)
    }
}

pub fn expand(attr: TokenStream, mut item: ItemImpl) -> syn::Result<TokenStream> {
    let Attr { name, enumerable } = syn::parse2(attr)?;
    let b = Bound::of_impl(name.map_or_default(|n| quote!(#n)), &mut item)?;
    if let Some(m) = b.methods.iter().find(|m| m.receiver != Receiver::None || m.role == Role::Constructor) {
        return Err(syn::Error::new(m.rust.span(), "#[j8::object] takes associated functions only (no self, no constructor)"));
    }
    let owner = quote!(Self);
    let (name, members, wrappers, self_ty) = (&b.name, b.members(&owner), b.wrappers(&owner, &owner), &item.self_ty);
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    let shown: Vec<&str> = b.methods.iter().filter(|m| enumerable || m.enumerable).map(|m| m.js.as_str()).collect();
    Ok(quote! {
        #item

        impl #impl_generics #self_ty #where_clause {
            #(#wrappers)*
        }

        impl #impl_generics ::j8::Object for #self_ty #where_clause {
            const NAME: &'static str = #name;
            const MEMBERS: &'static [::j8::Member] = &[#(#members),*];
            const ENUMERABLE: &'static [&'static str] = &[#(#shown),*];
        }

        impl #impl_generics ::j8::Install for #self_ty #where_clause {
            fn install_into<'scope>(a: &mut ::j8::frame::Scope<'scope, '_>, target: ::j8::frame::JsObject<'scope>) {
                let _ = <Self as ::j8::Object>::install(a, target);
            }
        }
    })
}

pub fn expand_module(attr: TokenStream, item: ItemImpl) -> syn::Result<TokenStream> {
    let specs = syn::parse::Parser::parse2(syn::punctuated::Punctuated::<syn::LitStr, syn::Token![,]>::parse_terminated, attr)?;
    let Some(first) = specs.first() else {
        return Err(syn::Error::new(proc_macro2::Span::call_site(), "#[j8::module] needs at least one specifier, e.g. #[j8::module(\"node:fs\", \"fs\")]"));
    };
    let first = first.clone();
    let self_ty = item.self_ty.clone();
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    let (impl_generics, where_clause) = (quote!(#impl_generics), quote!(#where_clause));
    let specs = specs.iter();
    let object = expand(quote!(#first), item)?;
    Ok(quote! {
        #object

        impl #impl_generics ::j8::Module for #self_ty #where_clause {
            const SPECIFIERS: &'static [&'static str] = &[#(#specs),*];
        }
    })
}
