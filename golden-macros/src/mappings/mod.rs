mod expand;
mod model;
mod parse;
mod validate;

use crate::crate_path;
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::ItemFn;

#[derive(Clone, Copy)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    Trace,
    Connect,
}

impl HttpMethod {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
            Self::Connect => "CONNECT",
        }
    }

    fn routing_function(self) -> syn::Ident {
        let name = match self {
            Self::Get => "get",
            Self::Post => "post",
            Self::Put => "put",
            Self::Patch => "patch",
            Self::Delete => "delete",
            Self::Head => "head",
            Self::Options => "options",
            Self::Trace => "trace",
            Self::Connect => "connect",
        };

        syn::Ident::new(name, proc_macro2::Span::call_site())
    }

    fn register_function(self, handler_name: &syn::Ident) -> syn::Ident {
        let method = self.routing_function();

        format_ident!("__golden_register_{}_{}", method, handler_name,)
    }
}

pub fn expand(
    arguments: TokenStream,
    item: TokenStream,
    method: HttpMethod,
) -> syn::Result<TokenStream2> {
    let model::Mapping { path, rejection } = syn::parse(arguments)?;
    let mut function = syn::parse::<ItemFn>(item)?;

    let path_parameters = validate::path(&path)?;
    validate::handler(&function)?;
    let golden_boot = crate_path::golden_boot()?;
    let handler = expand::handler(&mut function, &path_parameters, rejection, &golden_boot)?;
    let state_type = validate::handler_state_type(&function)?;

    let function_name = &function.sig.ident;
    let register_function = method.register_function(function_name);

    let routing_function = method.routing_function();
    let method_name = method.name();

    let handler_name = quote! {
        concat!(module_path!(), "::", stringify!(#function_name))
    };

    let register_route = if let Some(state_type) = state_type {
        quote! {
            let state = state
                .downcast_ref::<#state_type>()
                .ok_or(#golden_boot::ApplicationError::StateTypeMismatch {
                    handler: #handler_name,
                    expected: ::std::any::type_name::<#state_type>(),
                    actual: application_state_type,
                })?;

            Ok(router.route(
                #path,
                #golden_boot::__private::axum::routing::#routing_function(
                    #handler
                )
                .with_state(state.clone()),
            ))
        }
    } else {
        quote! {
            let _ = (state, application_state_type);

            Ok(router.route(
                #path,
                #golden_boot::__private::axum::routing::#routing_function(
                    #handler
                ),
            ))
        }
    };

    Ok(quote! {
        #function

        #[doc(hidden)]
        fn #register_function(
            router: #golden_boot::__private::axum::Router,
            state: &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
            application_state_type: &'static str,
        ) -> ::std::result::Result<
            #golden_boot::__private::axum::Router,
            #golden_boot::ApplicationError,
        > {
            #register_route
        }

        #golden_boot::__private::inventory::submit! {
            #golden_boot::__private::RouteDefinition {
                method: #method_name,
                path: #path,
                handler_name: #handler_name,
                register: #register_function,
            }
        }
    })
}
