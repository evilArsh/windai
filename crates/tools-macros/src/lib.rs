mod host;
mod router;
mod tool;

use proc_macro::TokenStream;
use syn::Error;

#[proc_macro_attribute]
pub fn tool(attr: TokenStream, item: TokenStream) -> TokenStream {
    tool::expand(attr.into(), item.into())
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_attribute]
pub fn tool_router(attr: TokenStream, item: TokenStream) -> TokenStream {
    router::expand(attr.into(), item.into())
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_attribute]
pub fn tool_handler(attr: TokenStream, item: TokenStream) -> TokenStream {
    host::expand(attr.into(), item.into())
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[cfg(test)]
mod tests {
    use super::{host, router, tool};
    use quote::quote;

    #[test]
    fn duplicate_aliases_are_rejected_before_registration() {
        let item = quote! {
            impl Service {
                #[tool]
                fn list(&self) {}
                #[tools::tool(name = "list")]
                fn other(&self) {}
            }
        };
        let err = router::expand(quote!(), item).unwrap_err();
        assert!(err.to_string().contains("duplicate tool name: list"));
    }

    #[test]
    fn methods_must_distinguish_input_from_injected_context() {
        let item = quote!(
            fn owner(&self, input: Args, ctx: CallCtx) {}
        );
        let err = tool::expand(quote!(), item).unwrap_err();
        assert!(err.to_string().contains("#[context]"));
    }

    #[test]
    fn a_stream_has_to_be_available_at_call_time() {
        let item = quote!(
            async fn watch(&self) -> ToolStream<'_> {}
        );
        let err = tool::expand(quote!(stream), item).unwrap_err();
        assert!(err.to_string().contains("return ToolStream directly"));
    }

    #[test]
    fn router_storage_is_unambiguous() {
        let item = quote!(impl ToolHost for Service {});
        let err = host::expand(
            quote!(source = "mods", factory = modules, router = self.routes),
            item,
        )
        .unwrap_err();
        assert!(err.to_string().contains("either a router or a factory"));
    }
}
