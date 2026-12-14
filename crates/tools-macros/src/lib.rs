use proc_macro::TokenStream;
use quote::quote;
use std::collections::HashSet;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::{
    Error, Expr, FnArg, ImplItem, ItemImpl, Lit, LitStr, Meta, Path, Result, Type, meta,
    parse_macro_input,
};

/// Async `#[tool]` methods return one result and synchronous ones return a `ToolStream`
#[proc_macro_attribute]
pub fn tool_host(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemImpl);
    expand(args, input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn string(item: ParseNestedMeta<'_>) -> Result<String> {
    Ok(item.value()?.parse::<LitStr>()?.value())
}

fn expand(args: TokenStream, mut input: ItemImpl) -> Result<proc_macro2::TokenStream> {
    let mut source = None;
    let mut server = None;
    let mut defaults: Expr = syn::parse_quote!(::agent::tools::ToolCapabilities::STANDARD);
    meta::parser(|item| {
        if item.path.is_ident("source") {
            source = Some(string(item)?);
        } else if item.path.is_ident("server") {
            server = Some(string(item)?);
        } else if item.path.is_ident("capabilities") {
            defaults = item.value()?.parse()?;
        } else {
            return Err(item.error("unknown host option"));
        }
        Ok(())
    })
    .parse(args)?;
    let ty = &input.self_ty;
    let source = source.ok_or_else(|| Error::new_spanned(ty, "missing host source"))?;
    let server = server.unwrap_or_else(|| source.clone());
    let mut names = HashSet::new();
    let mut descriptors = Vec::new();
    let mut calls = Vec::new();
    let mut timeouts = Vec::new();
    for item in &mut input.items {
        let ImplItem::Fn(method) = item else { continue };
        let Some(index) = method.attrs.iter().position(|a| a.path().is_ident("tool")) else {
            continue;
        };
        let attr = method.attrs.remove(index);
        let ident = &method.sig.ident;
        let mut name = ident.to_string();
        let mut description = method
            .attrs
            .iter()
            .filter_map(|attr| {
                if attr.path().is_ident("doc")
                    && let Meta::NameValue(doc) = &attr.meta
                    && let Expr::Lit(expr) = &doc.value
                    && let Lit::Str(text) = &expr.lit
                {
                    Some(text.value().trim().to_owned())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut capabilities = defaults.clone();
        let mut timeout = None;
        if !matches!(attr.meta, Meta::Path(_)) {
            attr.parse_nested_meta(|item| {
                if item.path.is_ident("name") {
                    name = string(item)?;
                } else if item.path.is_ident("description") {
                    description = string(item)?;
                } else if item.path.is_ident("timeout") {
                    timeout = Some(item.value()?.parse::<Path>()?);
                } else if item.path.is_ident("capabilities") {
                    capabilities = item.value()?.parse()?;
                } else {
                    return Err(item.error("unknown tool option"));
                }
                Ok(())
            })?;
        }
        if !names.insert(name.clone()) {
            return Err(Error::new_spanned(
                ident,
                format!("duplicate tool name: {name}"),
            ));
        }
        let mut params = None;
        let mut args = Vec::new();
        let mut has_ctx = false;
        for arg in &method.sig.inputs {
            let FnArg::Typed(arg) = arg else { continue };
            if matches!(&*arg.ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "CallCtx"))
            {
                if has_ctx {
                    return Err(Error::new_spanned(arg, "duplicate CallCtx"));
                }
                has_ctx = true;
                args.push(quote!(ctx));
            } else if params.is_none() {
                params = Some(&arg.ty);
                args.push(quote!(args));
            } else {
                return Err(Error::new_spanned(
                    arg,
                    "expected one parameter struct and optional CallCtx",
                ));
            }
        }
        let (params, binding) = match params {
            Some(ty) => (quote!(#ty), quote!(args)),
            None => (quote!(::agent::tools::private::Empty), quote!(_)),
        };
        descriptors.push(quote! {
            ::agent::tools::Tool {
                source: ::agent::tools::BUILTIN_SOURCE.into(), server_name: #server.into(),
                tool_name: #name.into(), description: #description.into(),
                input: Some(::agent::tools::private::schema::<#params>()),
                capabilities: #capabilities,
            }
        });
        let invoke = quote!(self.#ident(#(#args),*));
        let stream = if method.sig.asyncness.is_some() {
            quote!(::agent::tools::once(#invoke))
        } else {
            invoke
        };
        calls.push(quote! {
            (::agent::tools::BUILTIN_SOURCE, #server, #name) => {
                let #binding = match ::agent::tools::private::decode::<#params>(request.arguments) {
                    Ok(value) => value,
                    Err(error) => return ::agent::tools::private::rejected(error),
                };
                #stream
            }
        });
        if let Some(path) = timeout {
            timeouts.push(quote!(#name => #path(request),));
        }
    }
    if names.is_empty() {
        return Err(Error::new_spanned(
            ty,
            "expected at least one #[tool] method",
        ));
    }
    Ok(quote! {
        #input
        impl ::agent::tools::ToolHost for #ty {
            fn source(&self) -> &str { #source }

            fn list_tools(&self) -> Vec<::agent::tools::Tool> {
                static TOOLS: ::std::sync::LazyLock<Vec<::agent::tools::Tool>> =
                    ::std::sync::LazyLock::new(|| vec![#(#descriptors),*]);
                TOOLS.clone()
            }

            fn timeout(&self, request: &::agent::tools::ToolRequest) -> ::std::time::Duration {
                match request.tool_name.as_str() {
                    #(#timeouts)*
                    _ => ::agent::tools::DEFAULT_TIMEOUT,
                }
            }

            fn call(&self, request: ::agent::tools::ToolRequest, ctx: ::agent::tools::CallCtx) -> ::agent::tools::ToolStream<'_> {
                match (request.source.as_str(), request.server_name.as_str(), request.tool_name.as_str()) {
                    #(#calls)*
                    _ => ::agent::tools::private::rejected(::agent::tools::ToolError::Denied(
                        format!("unknown tool: {}", request.tool_name)
                    )),
                }
            }
        }
    })
}
