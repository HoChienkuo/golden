use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{Error, FnArg, ItemFn, Pat, ReturnType, Type, parse::Parser};

use crate::tool_params::{docs_from_attributes, parse_param_attributes};

/// Expands the `#[tool]` attribute macro.
pub fn expand(arguments: TokenStream, item: TokenStream) -> syn::Result<TokenStream2> {
    let mut function = syn::parse::<ItemFn>(item)?;

    validate_tool_function(&function)?;

    let attributes = parse_attributes(arguments)?;

    // Own the identifier so `function` can be mutated below without holding a borrow.
    let function_name = function.sig.ident.clone();
    let register_ident = format_ident!("__golden_register_tool_{}", function_name);
    let schema_ident = format_ident!("__golden_schema_tool_{}", function_name);

    let tool_name = attributes.name.unwrap_or_else(|| function_name.to_string());
    let description = attributes
        .description
        .unwrap_or_else(|| extract_docs(&function));
    let return_direct = attributes.return_direct;

    let golden_agent = crate::crate_path::golden_agent()?;

    // Parameter names and their types, used to deserialize the call arguments.
    let params = collect_params(&function)?;
    let schemars = quote!(#golden_agent::__private::schemars).to_string();
    let fields = params.iter().map(|param| {
        let Param {
            name,
            ty,
            description,
            required,
        } = param;
        let description = description
            .as_ref()
            .map(|text| quote!(#[schemars(description = #text)]));
        let field = match required {
            Some(true) => quote!(#[schemars(required)] #name: #ty),
            Some(false) => quote!(#name: ::std::option::Option<#ty>),
            None => quote!(#name: #ty),
        };
        quote!(#description #field)
    });
    let param_names: Vec<&syn::Ident> = params.iter().map(|p| &p.name).collect();
    let param_types: Vec<&Type> = params.iter().map(|p| &p.ty).collect();

    // `#[param(...)]` is metadata for this macro only; strip it so it never
    // reaches the emitted function, where rustc would report `unused attribute`.
    strip_param_attributes(&mut function);

    // The return type, used to type the output. Defaults to serde_json::Value.
    let return_ty = match &function.sig.output {
        ReturnType::Default => quote!(#golden_agent::__private::serde_json::Value),
        ReturnType::Type(_, ty) => quote!(#ty),
    };

    Ok(quote! {
        #function

        #[doc(hidden)]
        fn #schema_ident() -> #golden_agent::__private::serde_json::Value {
            #[allow(dead_code)]
            #[derive(#golden_agent::__private::schemars::JsonSchema)]
            #[schemars(crate = #schemars)]
            struct __GoldenToolArguments {
                #(#fields,)*
            }
            #golden_agent::__private::input_schema::<__GoldenToolArguments>()
        }

        #[doc(hidden)]
        fn #register_ident(
            __golden_args: #golden_agent::__private::serde_json::Value,
        ) -> #golden_agent::__private::futures_util::future::BoxFuture<
            'static,
            ::std::result::Result<String, #golden_agent::ToolError>,
        > {
            ::std::boxed::Box::pin(async move {
                // Deserialize each parameter from the JSON arguments object.
                let __golden_args_obj = __golden_args
                    .as_object()
                    .cloned()
                    .unwrap_or_default();

                #(
                    let #param_names: #param_types =
                        match #golden_agent::__private::serde_json::from_value(
                            __golden_args_obj.get(stringify!(#param_names)).cloned().unwrap_or(#golden_agent::__private::serde_json::Value::Null)
                        ) {
                            ::std::result::Result::Ok(v) => v,
                            ::std::result::Result::Err(e) => {
                                return ::std::result::Result::Err(
                                    #golden_agent::ToolError::invalid_arguments(
                                        #tool_name,
                                        e.to_string(),
                                    )
                                );
                            }
                        };
                )*

                // Run the function to completion.
                let __golden_output: #return_ty = #function_name(#(#param_names,)*).await;

                // Serialize the result back to a JSON string.
                #golden_agent::__private::serde_json::to_string(&__golden_output)
                    .map_err(|e| {
                        #golden_agent::ToolError::execution(
                            #tool_name,
                            format!("failed to serialize result: {e}"),
                        )
                    })
            })
        }

        #golden_agent::__private::inventory::submit! {
            #golden_agent::__private::ToolDefinition {
                name: #tool_name,
                description: #description,
                schema: #schema_ident,
                call: #register_ident,
                return_direct: #return_direct,
            }
        }
    })
}

struct ToolAttributes {
    name: Option<String>,
    description: Option<String>,
    return_direct: bool,
}

fn parse_attributes(arguments: TokenStream) -> syn::Result<ToolAttributes> {
    let mut name = None;
    let mut description = None;
    let mut return_direct = false;

    if arguments.is_empty() {
        return Ok(ToolAttributes {
            name,
            description,
            return_direct,
        });
    }

    // `Meta` accepts both `name = "..."` pairs and the bare `return_direct`
    // flag.
    let parser = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
    let arguments = parser.parse(arguments)?;

    for argument in &arguments {
        if argument.path().is_ident("return_direct") {
            return_direct = match argument {
                syn::Meta::Path(_) => true,
                syn::Meta::NameValue(name_value) => match &name_value.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Bool(value),
                        ..
                    }) => value.value(),
                    _ => {
                        return Err(Error::new_spanned(
                            &name_value.value,
                            "`return_direct` must be `true` or `false`",
                        ));
                    }
                },
                _ => {
                    return Err(Error::new_spanned(
                        argument,
                        "`return_direct` takes no list; write `return_direct` or `return_direct = true`",
                    ));
                }
            };
            continue;
        }

        if !argument.path().is_ident("name") && !argument.path().is_ident("description") {
            return Err(Error::new_spanned(
                argument.path(),
                "unsupported `#[tool]` argument; expected `name`, `description`, or `return_direct`",
            ));
        }

        let syn::Meta::NameValue(name_value) = argument else {
            let which = if argument.path().is_ident("name") {
                "name"
            } else {
                "description"
            };
            return Err(Error::new_spanned(
                argument,
                format!("`{which}` must be a string literal"),
            ));
        };

        let value = match &name_value.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => s.value(),
            _ => {
                let which = if name_value.path.is_ident("name") {
                    "name"
                } else {
                    "description"
                };
                return Err(Error::new_spanned(
                    &name_value.value,
                    format!("`{which}` must be a string literal"),
                ));
            }
        };

        if name_value.path.is_ident("name") {
            name = Some(value);
        } else {
            description = Some(value);
        }
    }

    Ok(ToolAttributes {
        name,
        description,
        return_direct,
    })
}

fn extract_docs(function: &ItemFn) -> String {
    docs_from_attributes(&function.attrs).unwrap_or_default()
}

struct Param {
    name: syn::Ident,
    ty: Type,
    description: Option<String>,
    required: Option<bool>,
}

fn collect_params(function: &ItemFn) -> syn::Result<Vec<Param>> {
    let mut params = Vec::new();

    for input in &function.sig.inputs {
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

        params.push(Param {
            name: pat_ident.ident.clone(),
            ty: (*pat_type.ty).clone(),
            description: meta.description,
            required: meta.required,
        });
    }

    Ok(params)
}

/// Removes every `#[param(...)]` attribute from the function's parameters.
///
/// `collect_params` reads them first; they are metadata for `#[tool]` only and
/// have no backing macro, so they must not be emitted.
fn strip_param_attributes(function: &mut ItemFn) {
    for input in &mut function.sig.inputs {
        let FnArg::Typed(pat_type) = input else {
            continue;
        };

        pat_type.attrs.retain(|attr| !attr.path().is_ident("param"));
    }
}

fn validate_tool_function(function: &ItemFn) -> syn::Result<()> {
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
