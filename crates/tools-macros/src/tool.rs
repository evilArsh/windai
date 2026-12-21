use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::{
    Attribute, Error, Expr, FnArg, ImplItemFn, Lit, LitStr, Meta, Path, Result, ReturnType, Type,
    meta, parse2,
};

#[derive(Default)]
pub struct Options {
    pub name: Option<LitStr>,
    description: Option<LitStr>,
    capabilities: Option<Expr>,
    timeout: Option<Path>,
    stream: bool,
    fallible: bool,
}

impl Options {
    pub fn parse(attr: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        meta::parser(|arg| {
            if arg.path.is_ident("name") {
                options.name = Some(arg.value()?.parse()?);
            } else if arg.path.is_ident("description") {
                options.description = Some(arg.value()?.parse()?);
            } else if arg.path.is_ident("capabilities") {
                options.capabilities = Some(arg.value()?.parse()?);
            } else if arg.path.is_ident("timeout") {
                options.timeout = Some(arg.value()?.parse()?);
            } else if arg.path.is_ident("stream") {
                options.stream = true;
            } else if arg.path.is_ident("fallible") {
                options.fallible = true;
            } else {
                return Err(arg.error("unknown tool option"));
            }
            Ok(())
        })
        .parse2(attr)?;
        Ok(options)
    }
}

fn doc_comment(attrs: &[Attribute]) -> String {
    attrs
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
        .join("\n")
}

pub fn expand(attr: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let options = Options::parse(attr)?;
    let mut method: ImplItemFn = parse2(input)?;
    let sig = &mut method.sig;
    if !sig
        .receiver()
        .is_some_and(|r| r.reference.is_some() && r.mutability.is_none() && r.colon_token.is_none())
    {
        return Err(Error::new_spanned(
            sig,
            "expected a tool method with an &self receiver",
        ));
    }
    if !sig.generics.params.is_empty() || sig.unsafety.is_some() {
        return Err(Error::new_spanned(
            sig,
            "expected a safe, non-generic tool method",
        ));
    }
    let ident = &sig.ident;
    let factory = format_ident!("{ident}_tool");
    let tool_name = format_ident!("{}_TOOL_NAME", ident.to_string().to_uppercase());
    let name = options
        .name
        .map(|n| n.value())
        .unwrap_or_else(|| ident.to_string());
    let description = options
        .description
        .map(|v| v.value())
        .unwrap_or_else(|| doc_comment(&method.attrs));
    let timeout = options.timeout.map(|path| quote!(.with_timeout(#path)));
    let capabilities = options
        .capabilities
        .map(|expr| quote!(#expr))
        .unwrap_or(quote!(__defaults));

    let mut params = None;
    let mut param_description = None;
    let mut args = Vec::new();
    for arg in &mut sig.inputs {
        let FnArg::Typed(arg) = arg else { continue };
        let ty = &arg.ty;
        if let Some(index) = arg
            .attrs
            .iter()
            .position(|attr| attr.path().is_ident("context"))
        {
            let marker = arg.attrs.remove(index);
            if !matches!(marker.meta, Meta::Path(_)) {
                return Err(Error::new_spanned(marker, "expected #[context]"));
            }
            args.push(quote!(<#ty as ::tools::FromCallCtx>::from_call_ctx(&__ctx)?));
        } else {
            if params.is_some() {
                return Err(Error::new_spanned(
                    arg,
                    "expected one argument type, mark injected parameters with #[context]",
                ));
            }
            let docs = doc_comment(&arg.attrs);
            arg.attrs.retain(|attr| !attr.path().is_ident("doc"));
            if !docs.is_empty() {
                param_description = Some(quote!(.with_input_description(#docs)));
            }
            params = Some(ty);
            args.push(quote!(__args));
        }
    }
    let (ty, binding) = match params {
        Some(ty) => (quote!(#ty), quote!(__args)),
        None => (quote!(::tools::private::Empty), quote!(_)),
    };
    let invoke = quote!(__host.#ident(#(#args),*));
    let call = if options.stream {
        if sig.asyncness.is_some() || options.fallible {
            return Err(Error::new_spanned(
                sig,
                "a streaming tool must return ToolStream directly",
            ));
        }
        quote!(::std::result::Result::Ok(#invoke))
    } else {
        let await_result = sig.asyncness.map(|_| quote!(.await));
        let is_result = matches!(&sig.output, ReturnType::Type(_, ty)
            if matches!(ty.as_ref(), Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Result")));
        let propagate = (is_result || options.fallible)
            .then(|| quote!(.map_err(::tools::ToolError::from_service)?));
        quote! {
            ::std::result::Result::Ok(::tools::once(async move {
                let __output = #invoke #await_result #propagate;
                ::tools::IntoToolResult::into_tool_result(__output)
            }))
        }
    };
    Ok(quote! {
        #method

        const #tool_name: &'static str = #name;

        fn #factory(__server: &str, __defaults: ::tools::ToolCapabilities) -> ::tools::ToolRoute<Self> {
            ::tools::ToolRoute::new::<#ty>(
                __server,
                Self::#tool_name,
                #description,
                #capabilities,
                |__host: &Self, #binding, __ctx| { #call },
            ) #param_description #timeout
        }
    })
}
