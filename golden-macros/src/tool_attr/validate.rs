use syn::{Error, ItemFn};

/// Reject signatures that cannot be registered as asynchronous tools.
pub(super) fn function(function: &ItemFn) -> syn::Result<()> {
    if function.sig.asyncness.is_none() {
        return Err(Error::new_spanned(
            function.sig.fn_token,
            "`#[tool]` can only be applied to async functions",
        ));
    }

    if !function.sig.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &function.sig.generics,
            "`#[tool]` functions cannot have generic parameters",
        ));
    }

    if function.sig.constness.is_some() {
        return Err(Error::new_spanned(
            function.sig.constness,
            "`#[tool]` functions cannot be const",
        ));
    }

    if function.sig.unsafety.is_some() {
        return Err(Error::new_spanned(
            function.sig.unsafety,
            "`#[tool]` functions cannot be unsafe",
        ));
    }

    Ok(())
}
