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
    // Unset flags repeat the conservative ToolAnnotations defaults, so the
    // generated literal always sets every field.
    let read_only = attributes.annotations.read_only.unwrap_or(false);
    let destructive = attributes.annotations.destructive.unwrap_or(true);
    let idempotent = attributes.annotations.idempotent.unwrap_or(false);
    let open_world = attributes.annotations.open_world.unwrap_or(true);

    let tool_root = crate::crate_path::tool_root()?;

    // Parameter names and their types, used to deserialize the call arguments.
    let params = collect_params(&function)?;
    let schemars = quote!(#tool_root::__private::schemars).to_string();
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

    let required = params.iter().map(|param| {
        param
            .required
            .unwrap_or_else(|| !type_named(&param.ty, "Option"))
    });
    let unwrap_result = match &function.sig.output {
        ReturnType::Type(_, ty) if type_named(ty, "Result") => Some(quote! {
            .map_err(|err| #tool_root::ToolError::from_result(#tool_name, err))?
        }),
        _ => None,
    };

    // A `String` result is already the text the model should read, so serializing it
    // would quote and escape it a second time.
    let plain_text = match &function.sig.output {
        ReturnType::Type(_, ty) if type_named(value_type(ty), "String") => {
            Some(quote! { Ok(__golden_output) })
        }
        _ => None,
    };
    let encode_output = plain_text.unwrap_or_else(|| {
        quote! {
            // Serialize the result back to a JSON string.
            #tool_root::__private::serde_json::to_string(&__golden_output)
                .map_err(|err| #tool_root::ToolError::other(#tool_name,err))
        }
    });

    Ok(quote! {
        #function

        #[doc(hidden)]
        fn #schema_ident() -> #tool_root::__private::serde_json::Value {
            #[allow(dead_code)]
            #[derive(#tool_root::__private::schemars::JsonSchema)]
            #[schemars(crate = #schemars, deny_unknown_fields)]
            struct __GoldenToolArguments {
                #(#fields,)*
            }
            #tool_root::__private::input_schema::<__GoldenToolArguments>()
        }

        #[doc(hidden)]
        fn #register_ident(
            __golden_args: #tool_root::__private::serde_json::Value,
        ) -> #tool_root::__private::futures_util::future::BoxFuture<
            'static,
            ::std::result::Result<String, #tool_root::ToolError>,
        > {
            ::std::boxed::Box::pin(async move {
                let mut __golden_args_obj: #tool_root::__private::serde_json::Map<::std::string::String,#tool_root::__private::serde_json::Value> =
                    #tool_root::parse_arguments(#tool_name,__golden_args)?;
                #(
                    let #param_names: #param_types = {
                        let key = stringify!(#param_names);
                        let value = __golden_args_obj.remove(key);
                        if #required && value.is_none() {
                            return Err(#tool_root::ToolError::invalid_arguments(#tool_name,format!("missing argument: {}",key)));
                        }
                        #tool_root::__private::serde_json::from_value(value.unwrap_or_default())
                            .map_err(|err| #tool_root::ToolError::invalid_arguments(#tool_name,format!("{}: {}",key,err)))?
                    };
                )*
                if let Some(key) = __golden_args_obj.keys().next() {
                    return Err(#tool_root::ToolError::invalid_arguments(#tool_name,format!("unknown argument: {}",key)));
                }
                let __golden_output = #function_name(#(#param_names,)*).await #unwrap_result;

                #encode_output
            })
        }

        #tool_root::__private::inventory::submit! {
            #tool_root::__private::ToolDefinition {
                name: #tool_name,
                description: #description,
                schema: #schema_ident,
                call: #register_ident,
                return_direct: #return_direct,
                annotations: #tool_root::__private::ToolAnnotations {
                    read_only: #read_only,
                    destructive: #destructive,
                    idempotent: #idempotent,
                    open_world: #open_world,
                },
            }
        }
    })
}

struct ToolAttributes {
    name: Option<String>,
    description: Option<String>,
    return_direct: bool,
    annotations: Annotations,
}

/// The `#[tool]` flags describing what a tool does to the world. An unset flag
/// keeps the conservative `ToolAnnotations` default, so a tool that declares
/// nothing is still treated as able to destroy state.
#[derive(Default)]
struct Annotations {
    read_only: Option<bool>,
    destructive: Option<bool>,
    idempotent: Option<bool>,
    open_world: Option<bool>,
}

impl Annotations {
    /// The name of each flag and the slot holding its declared value.
    fn slots(&mut self) -> [(&'static str, &mut Option<bool>); 4] {
        [
            ("read_only", &mut self.read_only),
            ("destructive", &mut self.destructive),
            ("idempotent", &mut self.idempotent),
            ("open_world", &mut self.open_world),
        ]
    }
}

fn parse_attributes(arguments: TokenStream) -> syn::Result<ToolAttributes> {
    let mut name = None;
    let mut description = None;
    let mut return_direct = false;
    let mut annotations = Annotations::default();

    if arguments.is_empty() {
        return Ok(ToolAttributes {
            name,
            description,
            return_direct,
            annotations,
        });
    }

    // `Meta` accepts both `name = "..."` pairs and the bare `return_direct`
    // flag.
    let parser = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
    let arguments = parser.parse(arguments)?;

    for argument in &arguments {
        let path = argument.path();
        if path.is_ident("return_direct") {
            return_direct = parse_flag(argument, "`return_direct`")?;
            continue;
        }
        if let Some((key, slot)) = annotations
            .slots()
            .into_iter()
            .find(|(key, _)| path.is_ident(key))
        {
            *slot = Some(parse_flag(argument, &format!("`{key}`"))?);
            continue;
        }

        if !path.is_ident("name") && !path.is_ident("description") {
            return Err(Error::new_spanned(
                path,
                "unsupported `#[tool]` argument; expected `name`, `description`, `return_direct`, \
                 `read_only`, `destructive`, `idempotent`, or `open_world`",
            ));
        }

        let syn::Meta::NameValue(name_value) = argument else {
            let which = if path.is_ident("name") {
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
        annotations,
    })
}

/// Reads a boolean flag written bare (`read_only`) or explicit
/// (`read_only = true` / `false`).
fn parse_flag(argument: &syn::Meta, label: &str) -> syn::Result<bool> {
    match argument {
        syn::Meta::Path(_) => Ok(true),
        syn::Meta::NameValue(name_value) => match &name_value.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Bool(value),
                ..
            }) => Ok(value.value()),
            _ => Err(Error::new_spanned(
                &name_value.value,
                format!("{label} must be `true` or `false`"),
            )),
        },
        _ => Err(Error::new_spanned(
            argument,
            format!("{label} takes no list; write it bare or as `{label} = true`"),
        )),
    }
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

/// Returns the type a tool hands to the model, looking through the `Ok` arm of a
/// `Result` signature.
fn value_type(ty: &Type) -> &Type {
    let Type::Path(path) = ty else {
        return ty;
    };
    let Some(segment) = path
        .path
        .segments
        .last()
        .filter(|part| part.ident == "Result")
    else {
        return ty;
    };
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return ty;
    };
    match arguments.args.first() {
        Some(syn::GenericArgument::Type(inner)) => inner,
        _ => ty,
    }
}

fn type_named(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name),
        Type::Paren(inner) => type_named(&inner.elem, name),
        Type::Group(inner) => type_named(&inner.elem, name),
        _ => false,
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
