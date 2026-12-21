use super::{
    model::Param,
    parse::{bool_literal, string_literal},
};
use syn::{Error, FnArg, ItemFn, Pat, parse::Parser};

/// Parse parameter metadata and remove it from the emitted function.
pub(super) fn collect(function: &mut ItemFn) -> syn::Result<Vec<Param>> {
    let mut params = Vec::new();

    for input in &mut function.sig.inputs {
        let FnArg::Typed(pat_type) = input else {
            continue;
        };

        let Pat::Ident(pat_ident) = pat_type.pat.as_ref() else {
            return Err(Error::new_spanned(
                &pat_type.pat,
                "`#[tool]` parameters must be simple identifiers (no patterns)",
            ));
        };

        let meta = parse_param_attributes(&pat_type.attrs)?;

        // Only the macro consumes this metadata. Keep all other attributes intact.
        pat_type.attrs.retain(|attr| !attr.path().is_ident("param"));
        params.push(Param {
            name: pat_ident.ident.clone(),
            ty: (*pat_type.ty).clone(),
            description: meta.description,
            required: meta.required,
        });
    }

    Ok(params)
}

/// The `#[param(...)]` metadata read from a function parameter.
#[derive(Default)]
struct ParamAttributes {
    /// The `description = "..."` value, if present.
    description: Option<String>,
    /// The `required = ...` override, if present.
    required: Option<bool>,
}

/// Reads `#[param(...)]` metadata from a parameter's attributes.
///
/// The attributes themselves are consumed here and never reach the expanded
/// output of `#[tool]`, so `#[param]` needs no backing macro.
fn parse_param_attributes(attributes: &[syn::Attribute]) -> syn::Result<ParamAttributes> {
    let mut result = ParamAttributes::default();

    for attribute in attributes {
        if !attribute.path().is_ident("param") {
            continue;
        }

        let parser =
            syn::punctuated::Punctuated::<syn::MetaNameValue, syn::Token![,]>::parse_terminated;

        let syn::Meta::List(list) = &attribute.meta else {
            return Err(Error::new_spanned(
                attribute,
                "expected `#[param(...)]` with named arguments",
            ));
        };

        let arguments = parser.parse2(list.tokens.clone())?;

        for argument in &arguments {
            if argument.path.is_ident("description") {
                result.description = Some(string_literal(&argument.value, "description")?);
            } else if argument.path.is_ident("required") {
                result.required = Some(bool_literal(&argument.value, "required")?);
            } else {
                return Err(Error::new_spanned(
                    &argument.path,
                    "unsupported `#[param]` argument; expected `description` or `required`",
                ));
            }
        }
    }

    Ok(result)
}
