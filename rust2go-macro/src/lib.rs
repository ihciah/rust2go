// Copyright 2024 ihciah. All Rights Reserved.

use proc_macro::TokenStream;
use quote::quote;
use rust2go_common::common::{classify_ref_field, RefFieldClass};
use rust2go_common::{g2r::G2RTraitRepr, r2g::R2GTraitRepr, sbail};
use syn::{parse::Parser, parse_macro_input, DeriveInput, Ident};

/// Makes a struct usable as a parameter or return type of the FFI traits.
///
/// Add `#[repr(C)]` to a struct that only has primitive fields to have lists of
/// it passed without copying the elements.
#[proc_macro_derive(R2G)]
pub fn r2g_derive(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    // Skip derive when the type has generics.
    if !input.generics.params.is_empty() {
        return TokenStream::default();
    }
    // Skip derive when the type is not struct.
    let data = match input.data {
        syn::Data::Struct(d) => d,
        _ => return TokenStream::default(),
    };
    // The ref struct needs the plain `repr(C)` layout that Go knows, so it does
    // not get the `repr` of the user's struct.
    let (reprs, attrs): (Vec<_>, Vec<_>) = input
        .attrs
        .into_iter()
        .partition(|attr| attr.path().is_ident("repr"));
    let type_name = input.ident;
    let type_name_str = type_name.to_string();

    let ref_type_name = Ident::new(&format!("{type_name_str}Ref"), type_name.span());
    let mut ref_fields = Vec::with_capacity(data.fields.len());
    for field in data.fields.iter() {
        let name = field.ident.as_ref().unwrap();
        let ty = &field.ty;
        let syn::Type::Path(path) = ty else {
            return TokenStream::default();
        };
        let Some(first_seg) = path.path.segments.first() else {
            return TokenStream::default();
        };
        match classify_ref_field(&first_seg.ident) {
            RefFieldClass::List => {
                ref_fields.push(quote! {#name: ::rust2go::ListRef});
            }
            RefFieldClass::String => {
                ref_fields.push(quote! {#name: ::rust2go::StringRef});
            }
            RefFieldClass::Primitive => {
                ref_fields.push(quote! {#name: #ty});
            }
            RefFieldClass::Custom => {
                // Use the associated type form so type aliases also work: the
                // alias itself cannot be resolved here, but its underlying
                // type implements `ToRef`.
                ref_fields.push(quote! {#name: <#ty as ::rust2go::ToRef>::Ref});
            }
        }
    }

    let mut owned_names = Vec::with_capacity(data.fields.len());
    let mut owned_types = Vec::with_capacity(data.fields.len());
    for field in data.fields.iter() {
        owned_names.push(field.ident.clone().unwrap());
        owned_types.push(field.ty.clone());
    }

    // Only a plain `repr(C)` struct can be read in place as its ref struct.
    // Without it, rustc may even order the fields differently.
    let layout = match reprs.as_slice() {
        [repr] if repr.parse_args::<Ident>().is_ok_and(|r| r == "C") => quote! { Primitive },
        _ => quote! { SimpleWrapper },
    };

    let expanded = quote! {
        #(#attrs)*
        #[repr(C)]
        pub struct #ref_type_name {
            #(#ref_fields),*
        }

        // SAFETY: sizes and writes are the sums of the fields' ones, and the
        // largest field `MEM_TYPE` tells if there are any. `Primitive` also
        // needs `Self` to have the layout of the ref struct, see `layout`.
        unsafe impl ::rust2go::ToRef for #type_name {
            const MEM_TYPE: ::rust2go::MemType =
                ::rust2go::MemType::#layout.max(::rust2go::max_mem_type!(#(#owned_types),*));
            type Ref = #ref_type_name;

            fn to_size(&self, acc: &mut usize) {
                if matches!(Self::MEM_TYPE, ::rust2go::MemType::Complex) {
                    #(self.#owned_names.to_size(acc);)*
                }
            }

            fn to_ref(&self, buffer: &mut ::rust2go::Writer) -> Self::Ref {
                #ref_type_name {
                    #(#owned_names: ::rust2go::ToRef::to_ref(&self.#owned_names, buffer),)*
                }
            }
        }

        impl ::rust2go::FromRef for #type_name {
            type Ref = #ref_type_name;

            unsafe fn from_ref(ref_: &Self::Ref) -> Self {
                Self {
                    // SAFETY: the caller's guarantee covers the fields.
                    #(#owned_names: unsafe { ::rust2go::FromRef::from_ref(&ref_.#owned_names) },)*
                }
            }
        }
    };
    TokenStream::from(expanded)
}

fn parse_attrs(attrs: proc_macro2::TokenStream) -> syn::Result<(Option<syn::Path>, Option<usize>)> {
    let mut binding_path = None;
    let mut queue_size = None;

    type AttributeArgs = syn::punctuated::Punctuated<syn::Meta, syn::Token![,]>;
    // Report malformed attribute lists instead of silently falling back to
    // the defaults: a typo'd attribute would otherwise change codegen
    // silently and surface only as confusing downstream errors.
    let attrs = AttributeArgs::parse_terminated.parse2(attrs).map_err(|e| {
        syn::Error::new(
            e.span(),
            format!("failed to parse `#[rust2go::r2g(...)]` attributes: {e}"),
        )
    })?;
    for attr in attrs {
        match attr {
            syn::Meta::NameValue(nv) => {
                if nv.path.is_ident("binding") {
                    // `binding = path::to::binding`: the value is the path
                    // of the module that includes the generated bindings.
                    let syn::Expr::Path(expr_path) = &nv.value else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`binding` expects a path, e.g. `binding = crate::binding`",
                        ));
                    };
                    binding_path = Some(expr_path.path.clone());
                } else if nv.path.is_ident("queue_size") {
                    let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(litint),
                        ..
                    }) = &nv.value
                    else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`queue_size` expects an integer literal, e.g. `queue_size = 4096`",
                        ));
                    };
                    let size = litint.base10_parse::<usize>().map_err(|_| {
                        syn::Error::new(
                            litint.span(),
                            "queue_size must be a positive integer that fits into usize",
                        )
                    })?;
                    // A zero-sized ring is permanently full: every call would
                    // park forever, so reject it at compile time.
                    if size == 0 {
                        return Err(syn::Error::new(
                            litint.span(),
                            "queue_size must be a positive integer that fits into usize",
                        ));
                    }
                    queue_size = Some(size);
                } else {
                    let msg = format!(
                        "unknown attribute `{}`; supported attributes are `binding` and `queue_size`",
                        quote::ToTokens::to_token_stream(&nv.path)
                    );
                    return Err(syn::Error::new_spanned(nv, msg));
                }
            }
            syn::Meta::Path(p) => {
                // A bare path is shorthand for the binding module path.
                binding_path = Some(p);
            }
            syn::Meta::List(list) => {
                return Err(syn::Error::new_spanned(
                    list,
                    "unknown `#[rust2go::r2g]` attribute",
                ));
            }
        }
    }
    Ok((binding_path, queue_size))
}

#[proc_macro_attribute]
pub fn r2g(attrs: TokenStream, item: TokenStream) -> TokenStream {
    parse_attrs(attrs.into())
        .and_then(|(binding_path, queue_size)| {
            syn::parse::<syn::ItemTrait>(item)
                .and_then(|item_trait| r2g_trait(binding_path, queue_size, item_trait))
        })
        .unwrap_or_else(|e| TokenStream::from(e.to_compile_error()))
}

/// Mark only
#[proc_macro_attribute]
pub fn r2g_struct_tag(_attrs: TokenStream, item: TokenStream) -> TokenStream {
    item
}

#[proc_macro_attribute]
pub fn g2r(_attrs: TokenStream, item: TokenStream) -> TokenStream {
    syn::parse::<syn::ItemTrait>(item)
        .and_then(g2r_trait)
        .unwrap_or_else(|e| TokenStream::from(e.to_compile_error()))
}

fn g2r_trait(mut item_trait: syn::ItemTrait) -> syn::Result<TokenStream> {
    let trait_repr = G2RTraitRepr::try_from(&item_trait)?;

    for trait_fn in item_trait.items.iter_mut() {
        match trait_fn {
            syn::TraitItem::Fn(f) => {
                // remove attributes of all functions
                f.attrs.clear();
            }
            _ => sbail!("only fn is supported"),
        }
    }

    let mut out = quote! {#item_trait};
    out.extend(trait_repr.generate_rs()?);
    Ok(out.into())
}

fn r2g_trait(
    binding_path: Option<syn::Path>,
    queue_size: Option<usize>,
    mut item_trait: syn::ItemTrait,
) -> syn::Result<TokenStream> {
    let trait_repr = R2GTraitRepr::try_from(&item_trait)?;

    for (fn_repr, trait_fn) in trait_repr.fns().iter().zip(item_trait.items.iter_mut()) {
        match trait_fn {
            syn::TraitItem::Fn(f) => {
                // remove attributes of all functions
                f.attrs.clear();

                // for shm based oneway call, add unsafe
                if fn_repr.ret().is_none() && !fn_repr.is_async() && fn_repr.mem_call_id().is_some()
                {
                    f.sig.unsafety = Some(syn::token::Unsafe::default());
                }

                // convert async fn return impl future
                if fn_repr.is_async() {
                    let orig = match fn_repr.ret() {
                        None => quote! { () },
                        Some(ret) => quote! { #ret },
                    };
                    let auto_t = match (fn_repr.ret_send(), fn_repr.ret_static()) {
                        (true, true) => quote!( + Send + Sync + 'static),
                        (true, false) => quote!( + Send + Sync),
                        (false, true) => quote!( + 'static),
                        (false, false) => quote!(),
                    };
                    f.sig.asyncness = None;
                    if fn_repr.drop_safe_ret_params() {
                        // for all functions with #[drop_safe_ret], change the return type.
                        let tys = fn_repr.params().iter().map(|p| p.ty());
                        f.sig.output = syn::parse_quote! { -> impl ::std::future::Future<Output = (#orig, (#(#tys,)*))> #auto_t };
                    } else {
                        f.sig.output = syn::parse_quote! { -> impl ::std::future::Future<Output = #orig> #auto_t };
                    }

                    // for all functions with safe=false, add unsafe
                    if !fn_repr.is_safe() {
                        f.sig.unsafety = Some(syn::token::Unsafe::default());
                    }
                }
            }
            _ => sbail!("only fn is supported"),
        }
    }

    let mut out = quote! {#item_trait};
    out.extend(trait_repr.generate_rs(binding_path.as_ref(), queue_size)?);
    Ok(out.into())
}

#[cfg(test)]
mod tests {
    use quote::ToTokens as _;

    #[test]
    fn parse_binding_path_from_name_value() {
        let (binding, queue_size) =
            super::parse_attrs(quote::quote! { binding = crate::binding, queue_size = 16 })
                .expect("attrs should parse");
        let path = binding.expect("binding path should be parsed from the value");
        assert_eq!(path.to_token_stream().to_string(), "crate :: binding");
        assert_eq!(queue_size, Some(16));
    }

    #[test]
    fn parse_bare_binding_path() {
        let (binding, queue_size) =
            super::parse_attrs(quote::quote! { my_binding }).expect("attrs should parse");
        let path = binding.expect("bare path should be used as binding path");
        assert_eq!(path.to_token_stream().to_string(), "my_binding");
        assert_eq!(queue_size, None);
    }

    #[test]
    fn parse_empty_attrs() {
        let (binding, queue_size) =
            super::parse_attrs(proc_macro2::TokenStream::new()).expect("attrs should parse");
        assert!(binding.is_none());
        assert!(queue_size.is_none());
    }

    #[test]
    fn parse_overflowing_queue_size_errors() {
        // A queue_size literal that does not fit into usize is a compile
        // error, not a panic.
        let result =
            super::parse_attrs(quote::quote! { queue_size = 999999999999999999999999999999 });
        assert!(result.is_err());
    }

    #[test]
    fn parse_zero_queue_size_errors() {
        // A zero-sized ring is permanently full; every call would hang.
        let result = super::parse_attrs(quote::quote! { queue_size = 0 });
        assert!(result.is_err());
    }

    #[test]
    fn parse_non_integer_queue_size_errors() {
        let result = super::parse_attrs(quote::quote! { queue_size = "x" });
        assert!(result.is_err());
    }

    #[test]
    fn parse_non_path_binding_errors() {
        let result = super::parse_attrs(quote::quote! { binding = 42 });
        assert!(result.is_err());
    }

    #[test]
    fn parse_unknown_name_value_attribute_errors() {
        let result = super::parse_attrs(quote::quote! { mystery = 1 });
        assert!(result.is_err());
    }

    #[test]
    fn parse_malformed_attrs_errors() {
        let result = super::parse_attrs(quote::quote! { binding = });
        assert!(result.is_err());
    }

    #[test]
    fn parse_nested_list_attribute_errors() {
        let result = super::parse_attrs(quote::quote! { binding = crate::binding, extra(1) });
        assert!(result.is_err());
    }
}
