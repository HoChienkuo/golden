use super::{
    model::{Annotations, Param, ToolAttributes},
    parse::docs_from_attributes,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{ItemFn, ReturnType, Type};

/// Emit the function, schema, argument decoder and inventory registration.
pub(super) fn tool(
    function: ItemFn,
    attributes: ToolAttributes,
    params: Vec<Param>,
    tool_root: TokenStream,
) -> TokenStream {
    let function_name = &function.sig.ident;
    let register_ident = format_ident!("__golden_register_tool_{}", function_name);
    let schema_ident = format_ident!("__golden_schema_tool_{}", function_name);

    let tool_name = attributes.name.unwrap_or_else(|| function_name.to_string());
    let description = attributes
        .description
        .unwrap_or_else(|| docs_from_attributes(&function.attrs).unwrap_or_default());
    let return_direct = attributes.return_direct;
    let Annotations {
        read_only,
        destructive,
        idempotent,
        open_world,
    } = attributes.annotations;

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

    quote! {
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
