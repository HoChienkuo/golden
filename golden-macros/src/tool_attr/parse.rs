use super::model::ToolAttributes;
use syn::{
    Error, Meta, Token,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};

impl Parse for ToolAttributes {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let arguments = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;
        let mut attrs = Self::default();
        for argument in &arguments {
            let path = argument.path();
            if path.is_ident("name") || path.is_ident("description") {
                let (key, slot) = if path.is_ident("name") {
                    ("name", &mut attrs.name)
                } else {
                    ("description", &mut attrs.description)
                };
                let Meta::NameValue(pair) = argument else {
                    return Err(Error::new_spanned(
                        argument,
                        format!("`{key}` must be a string literal"),
                    ));
                };
                *slot = Some(string_literal(&pair.value, key)?);
                continue;
            }

            let flags = &mut attrs.annotations;
            let (key, slot) = [
                ("return_direct", &mut attrs.return_direct),
                ("read_only", &mut flags.read_only),
                ("destructive", &mut flags.destructive),
                ("idempotent", &mut flags.idempotent),
                ("open_world", &mut flags.open_world),
            ]
            .into_iter()
            .find(|(key, _)| path.is_ident(key))
            .ok_or_else(|| {
                Error::new_spanned(path,
                    "unsupported `#[tool]` argument; expected `name`, `description`, `return_direct`, \
                     `read_only`, `destructive`, `idempotent`, or `open_world`")
            })?;
            *slot = match argument {
                Meta::Path(_) => true,
                Meta::NameValue(pair) => bool_literal(&pair.value, key)?,
                Meta::List(_) => {
                    return Err(Error::new_spanned(
                        argument,
                        format!("`{key}` takes no list; write it bare or as `{key} = true`"),
                    ));
                }
            };
        }
        Ok(attrs)
    }
}

/// Joins the `///` doc comments found in `attributes`, trimmed.
///
/// Returns `None` when there is no non-empty doc text. Used as the fallback
/// description when `#[tool(description = ...)]` is absent.
pub(super) fn docs_from_attributes(attributes: &[syn::Attribute]) -> Option<String> {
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
pub(super) fn string_literal(expr: &syn::Expr, name: &str) -> syn::Result<String> {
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
pub(super) fn bool_literal(expr: &syn::Expr, name: &str) -> syn::Result<bool> {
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
