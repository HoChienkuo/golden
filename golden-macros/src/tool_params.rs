use syn::{Error, parse::Parser};

/// The `#[param(...)]` metadata read from a function parameter.
#[derive(Default)]
pub struct ParamAttributes {
    /// The `description = "..."` value, if present.
    pub description: Option<String>,
    /// The `required = ...` override, if present.
    pub required: Option<bool>,
}

/// Reads `#[param(...)]` metadata from a parameter's attributes.
///
/// The attributes themselves are consumed here and never reach the expanded
/// output of `#[tool]`, so `#[param]` needs no backing macro.
pub fn parse_param_attributes(attributes: &[syn::Attribute]) -> syn::Result<ParamAttributes> {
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

/// Joins the `///` doc comments found in `attributes`, trimmed.
///
/// Returns `None` when there is no non-empty doc text. Used as the fallback
/// description when `#[param(description = ...)]` is absent.
pub fn docs_from_attributes(attributes: &[syn::Attribute]) -> Option<String> {
    let docs: Vec<String> = attributes
        .iter()
        .filter_map(|attr| {
            attr.meta
                .require_name_value()
                .ok()
                .filter(|nv| nv.path.is_ident("doc"))
                .and_then(|nv| match &nv.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) => Some(s.value()),
                    _ => None,
                })
        })
        .collect();

    let joined = docs.join("\n").trim().to_string();

    (!joined.is_empty()).then_some(joined)
}

/// Extracts the value of a string literal, reporting `name` on failure.
fn string_literal(expr: &syn::Expr, name: &str) -> syn::Result<String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(s),
            ..
        }) => Ok(s.value()),
        _ => Err(Error::new_spanned(
            expr,
            format!("`{name}` must be a string literal"),
        )),
    }
}

/// Extracts the value of a boolean literal, reporting `name` on failure.
fn bool_literal(expr: &syn::Expr, name: &str) -> syn::Result<bool> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Bool(b),
            ..
        }) => Ok(b.value),
        _ => Err(Error::new_spanned(
            expr,
            format!("`{name}` must be `true` or `false`"),
        )),
    }
}
