mod expand;
mod model;
mod params;
mod parse;
mod validate;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;

/// Expands the `#[tool]` attribute macro.
pub(super) fn expand(arguments: TokenStream, item: TokenStream) -> syn::Result<TokenStream2> {
    let mut function = syn::parse::<syn::ItemFn>(item)?;
    validate::function(&function)?;
    let attributes = syn::parse::<model::ToolAttributes>(arguments)?;
    let tool_root = crate::crate_path::tool_root()?;
    let params = params::collect(&mut function)?;
    Ok(expand::tool(function, attributes, params, tool_root))
}

#[cfg(test)]
mod tests {
    use super::{model::ToolAttributes, params};
    use syn::{FnArg, ItemFn, parse_quote};

    #[test]
    fn bare_and_explicit_flags_preserve_unspecified_defaults() {
        let attrs: ToolAttributes =
            parse_quote!(read_only, return_direct = true, open_world = false,);
        assert!(attrs.return_direct);
        assert!(attrs.annotations.read_only);
        assert!(!attrs.annotations.open_world);
        assert!(attrs.annotations.destructive);
        assert!(!attrs.annotations.idempotent);
    }

    #[test]
    fn invalid_options_report_the_offending_key() {
        for (input, expected) in [
            ("name = 1", "`name` must be a string literal"),
            ("read_only = 1", "`read_only` must be `true` or `false`"),
            (
                "return_direct()",
                "`return_direct` takes no list; write it bare or as `return_direct = true`",
            ),
        ] {
            let error = syn::parse_str::<ToolAttributes>(input)
                .err()
                .expect("invalid option");
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn collecting_parameters_removes_only_macro_metadata() {
        let mut function: ItemFn = parse_quote! {
            async fn lookup(#[allow(unused)] #[param(description = "Order ID", required = true)] id: Option<u64>) {}
        };
        let fields = params::collect(&mut function).unwrap();
        assert_eq!(fields[0].description.as_deref(), Some("Order ID"));
        assert_eq!(fields[0].required, Some(true));
        let FnArg::Typed(arg) = &function.sig.inputs[0] else {
            panic!("expected argument")
        };
        assert_eq!(arg.attrs.len(), 1);
        assert!(arg.attrs[0].path().is_ident("allow"));
    }
}
