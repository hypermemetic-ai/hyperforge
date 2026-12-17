//! Keep each operation's Rust signature, help and direct Layers binding together.
//! Only explicitly marked methods are exposed. No dynamic service lookup.
use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Expr, FnArg, ImplItem, ItemImpl, LitStr, Meta, Pat};

#[proc_macro_attribute]
pub fn namespace(attr: TokenStream, input: TokenStream) -> TokenStream {
    let mut block = parse_macro_input!(input as ItemImpl);
    let event = parse_macro_input!(attr as syn::Ident);
    let mut registrations = Vec::new();
    for item in &mut block.items {
        let ImplItem::Fn(method) = item else { continue };
        let Some(pos) = method
            .attrs
            .iter()
            .position(|a| a.path().is_ident("operation"))
        else {
            continue;
        };
        let attr = method.attrs.remove(pos);
        let mut doc = String::new();
        for a in &method.attrs {
            if a.path().is_ident("doc") {
                if let Meta::NameValue(pair) = &a.meta {
                    if let Expr::Lit(lit) = &pair.value {
                        if let syn::Lit::Str(s) = &lit.lit {
                            doc.push_str(s.value().trim());
                            doc.push('\n');
                        }
                    }
                }
            }
        }
        let mut help = std::collections::BTreeMap::new();
        if matches!(attr.meta, Meta::List(_)) {
            let parsed = attr.parse_nested_meta(|m| {
                if m.path.is_ident("description") {
                    doc = m.value()?.parse::<LitStr>()?.value();
                    return Ok(());
                }
                if !m.path.is_ident("params") {
                    return Err(m.error("expected params"));
                }
                m.parse_nested_meta(|field| {
                    let key = field.path.require_ident()?.to_string();
                    help.insert(key, field.value()?.parse::<LitStr>()?);
                    Ok(())
                })
            });
            if let Err(e) = parsed {
                return e.into_compile_error().into();
            }
        }
        let name = &method.sig.ident;
        let mut fields = vec![];
        let mut args = vec![];
        for arg in &method.sig.inputs {
            let FnArg::Typed(param) = arg else { continue };
            let Pat::Ident(pattern) = &*param.pat else {
                return syn::Error::new_spanned(param, "expected a named parameter")
                    .into_compile_error()
                    .into();
            };
            let id = &pattern.ident;
            let ty = &param.ty;
            let description = help.remove(&id.to_string()).map(|s| quote!(#[doc = #s]));
            fields.push(quote!(#description #id: #ty));
            args.push(quote!(args.#id));
        }
        registrations.push(quote! {{
            #[derive(serde::Deserialize,schemars::JsonSchema)]
            #[serde(deny_unknown_fields)]
            struct Params { #(#fields,)* }
            let service = Clone::clone(self);
            place.bind::<Params, #event, _, _, _>(stringify!(#name), #doc, move |args| {
                let service = Clone::clone(&service);
                async move { let _ = &args; service.#name(#(#args),*).await }
            })?;
        }});
    }
    let ty = &block.self_ty;
    quote! {
        #block
        impl #ty {
            pub(crate) fn register_layers(&self, place: &mut crate::layers::Place) -> anyhow::Result<()> {
                place.events::<#event>()?;
                #(#registrations)*
                Ok(())
            }
        }
    }
    .into()
}
