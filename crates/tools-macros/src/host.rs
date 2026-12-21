use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::Parser;
use syn::{Error, Expr, Ident, ImplItem, ItemImpl, LitStr, Result, meta, parse_quote, parse2};

pub fn expand(attr: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let mut item: ItemImpl = parse2(input)?;
    let ty = &item.self_ty;
    if item.trait_.is_none() {
        return Err(Error::new_spanned(ty, "expected impl ToolHost for ..."));
    }

    let mut source: Option<LitStr> = None;
    let mut factory: Option<Ident> = None;
    let mut router: Option<Expr> = None;
    meta::parser(|arg| {
        if arg.path.is_ident("source") {
            source = Some(arg.value()?.parse()?);
        } else if arg.path.is_ident("factory") {
            factory = Some(arg.value()?.parse()?);
        } else if arg.path.is_ident("router") {
            router = Some(arg.value()?.parse()?);
        } else {
            return Err(arg.error("unknown tool host option"));
        }
        Ok(())
    })
    .parse2(attr)?;
    let source = source.ok_or_else(|| Error::new_spanned(ty, "missing tool host source"))?;
    let (helper, routes) = if let Some(router) = router {
        if factory.is_some() {
            return Err(Error::new_spanned(
                router,
                "choose either a router or a factory",
            ));
        }
        (TokenStream::new(), quote!((#router)))
    } else {
        if !item.generics.params.is_empty() {
            return Err(Error::new_spanned(
                ty,
                "use router = self.router for generic hosts",
            ));
        }
        let factory = factory.unwrap_or_else(|| parse_quote!(tool_router));
        (
            quote! {
                impl #ty {
                    fn __tool_routes() -> &'static ::tools::ToolRouter<Self> {
                        static ROUTES: ::std::sync::OnceLock<::tools::ToolRouter<#ty>> = ::std::sync::OnceLock::new();
                        ROUTES.get_or_init(Self::#factory)
                    }
                }
            },
            quote!(Self::__tool_routes()),
        )
    };
    let methods: [syn::ImplItemFn; 6] = [
        parse_quote! {fn source(&self) -> &str { Self::SOURCE }},
        parse_quote! {fn list_tools(&self) -> ::std::vec::Vec<::tools::Tool> { #routes.list_all() }},
        parse_quote! {
            fn get_tool(&self, request: &::tools::ToolRequest) -> ::std::option::Option<::tools::Tool> {
                #routes.get(&request.tool_name).filter(|tool| request.matches(tool)).cloned()
            }
        },
        parse_quote! {
            fn timeout(&self, request: &::tools::ToolRequest) -> ::std::time::Duration {
                #routes.timeout(request).unwrap_or(::tools::DEFAULT_TIMEOUT)
            }
        },
        parse_quote! {
            fn validate(&self, request: &::tools::ToolRequest) -> ::tools::Result<()> {
                #routes.validate(request)
            }
        },
        parse_quote! {
            fn call(&self, request: ::tools::ToolRequest, ctx: ::tools::CallCtx) -> ::tools::ToolStream<'_> {
                #routes.call(self, request, ctx)
            }
        },
    ];
    for method in methods {
        if !item
            .items
            .iter()
            .any(|i| matches!(i, ImplItem::Fn(f) if f.sig.ident == method.sig.ident))
        {
            item.items.push(ImplItem::Fn(method));
        }
    }
    let (generics, _, where_clause) = item.generics.split_for_impl();
    Ok(quote! {
        impl #generics #ty #where_clause {
            pub const SOURCE: &'static str = #source;
        }
        #helper #item
    })
}
