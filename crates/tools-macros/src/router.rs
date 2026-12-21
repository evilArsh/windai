use super::tool::Options;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::collections::HashSet;
use syn::parse::Parser;
use syn::{
    Error, Expr, Ident, ImplItem, ItemImpl, LitStr, Meta, Result, meta, parse_quote, parse2,
};

pub fn expand(attr: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let item: ItemImpl = parse2(input)?;
    let mut source: Option<LitStr> = None;
    let mut server: Option<Expr> = None;
    let mut router: Ident = parse_quote!(tool_router);
    let mut defaults: Expr = parse_quote!(::tools::ToolCapabilities::STANDARD);
    let mut host = false;
    meta::parser(|arg| {
        if arg.path.is_ident("source") {
            source = Some(arg.value()?.parse()?);
        } else if arg.path.is_ident("server") {
            server = Some(arg.value()?.parse()?);
        } else if arg.path.is_ident("router") {
            router = arg.value()?.parse()?;
        } else if arg.path.is_ident("host") {
            host = true;
        } else if arg.path.is_ident("capabilities") {
            defaults = arg.value()?.parse()?;
        } else {
            return Err(arg.error("unknown tool router option"));
        }
        Ok(())
    })
    .parse2(attr)?;

    let ty = &item.self_ty;
    if item.trait_.is_some() {
        return Err(Error::new_spanned(
            ty,
            "expected an inherent impl for #[tool_router]",
        ));
    }
    let mut names = HashSet::new();
    let mut factories = Vec::new();
    for member in &item.items {
        let ImplItem::Fn(method) = member else {
            continue;
        };
        let Some(attr) = method.attrs.iter().find(|attr| {
            attr.path()
                .segments
                .last()
                .is_some_and(|s| s.ident == "tool")
        }) else {
            continue;
        };
        let ident = &method.sig.ident;
        let name = match &attr.meta {
            Meta::List(list) => Options::parse(list.tokens.clone())?.name,
            _ => None,
        };
        let name = name.map(|n| n.value()).unwrap_or_else(|| ident.to_string());
        if !names.insert(name.clone()) {
            return Err(Error::new_spanned(
                attr,
                format!("duplicate tool name: {name}"),
            ));
        }
        let factory = format_ident!("{ident}_tool");
        let cfg = method.attrs.iter().filter(|a| a.path().is_ident("cfg"));
        factories.push(quote!(#(#cfg)* Self::#factory(__server, __defaults)));
    }
    if factories.is_empty() {
        return Err(Error::new_spanned(
            ty,
            "expected at least one #[tool] method",
        ));
    }
    let server = server
        .map(|s| quote!(#s))
        .or_else(|| source.as_ref().map(|s| quote!(#s)))
        .unwrap_or(quote!(stringify!(#ty)));
    let (generics, _, where_clause) = item.generics.split_for_impl();
    let handler = if host {
        let source = source.ok_or_else(|| Error::new_spanned(ty, "missing tool host source"))?;
        quote! {
            #[::tools::tool_handler(source = #source, factory = #router)]
            impl #generics ::tools::ToolHost for #ty #where_clause {}
        }
    } else {
        TokenStream::new()
    };
    Ok(quote! {
        #item

        impl #generics #ty #where_clause {
            pub fn #router() -> ::tools::ToolRouter<Self> {
                let __server = #server;
                let __defaults = #defaults;
                ::tools::ToolRouter::try_from_routes([#(#factories),*])
                    .expect("tool names checked by #[tool_router]")
            }
        }
        #handler
    })
}
