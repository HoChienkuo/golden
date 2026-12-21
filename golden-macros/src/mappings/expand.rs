use super::{
    model::{DefaultValue, FieldSource, RequestField},
    parse,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::collections::HashSet;
use syn::{Error, FnArg, ItemFn, LitStr, Type, ext::IdentExt};

/// Build a route-local extractor while keeping the handler directly callable.
pub fn handler(
    function: &mut ItemFn,
    path_parameters: &HashSet<String>,
    rejection: Option<Type>,
    boot: &TokenStream,
) -> syn::Result<TokenStream> {
    let name = &function.sig.ident;
    let mut native = Vec::new();
    let mut args = Vec::new();
    let mut fields = Vec::new();
    let mut body = None;
    for (index, input) in function.sig.inputs.iter_mut().enumerate() {
        let FnArg::Typed(param) = input else {
            return Err(Error::new_spanned(input, "expected a free function"));
        };
        let var = format_ident!("__golden_arg_{index}");
        args.push(var.clone());
        if let Some(mut field) = parse::parse_field(param)? {
            // Use positional bindings so parameter names cannot shadow extraction locals.
            let key = match &field.source {
                FieldSource::PathVariable { name: Some(name) } => name.clone(),
                _ => LitStr::new(&field.ident.unraw().to_string(), field.ident.span()),
            };
            if matches!(field.source, FieldSource::PathVariable { .. })
                && !path_parameters.contains(&key.value())
            {
                return Err(Error::new_spanned(
                    &key,
                    format!("mapping path has no parameter `{{{}}}`", key.value()),
                ));
            }
            if matches!(field.source, FieldSource::RequestBody { .. })
                && body.replace(fields.len()).is_some()
            {
                return Err(Error::new_spanned(
                    &field.ident,
                    "a handler can contain at most one request body",
                ));
            }
            field.ident = var;
            fields.push((field, key));
        } else {
            let ty = &param.ty;
            native.push(quote!(#var: #ty));
        }
    }
    if fields.is_empty() {
        if let Some(ty) = rejection {
            return Err(Error::new_spanned(
                ty,
                "rejection requires annotated parameters",
            ));
        }
        return Ok(quote!(#name));
    }
    let rejection = rejection
        .map(|ty| quote!(#ty))
        .unwrap_or_else(|| quote!(#boot::RequestError));
    let mut setup = TokenStream::new();
    if fields
        .iter()
        .any(|(f, _)| matches!(f.source, FieldSource::PathVariable { .. }))
    {
        setup.extend(quote! { let paths = #boot::__private::extract::paths(parts).await?; });
    }
    if fields
        .iter()
        .any(|(f, _)| matches!(f.source, FieldSource::RequestParam { .. }))
    {
        setup.extend(quote! { let params = #boot::__private::extract::query(parts)?; });
    }
    let names: Vec<_> = fields.iter().map(|(f, _)| &f.ident).collect();
    let types = fields.iter().map(|(f, _)| &f.ty);
    let extracted = quote!(__GoldenParams(#(#names),*): __GoldenParams);
    let mut statements = TokenStream::new();
    for (i, (field, key)) in fields.iter().enumerate() {
        if Some(i) != body {
            statements.extend(extract(field, key, boot));
        }
    }
    // Only the final Axum extractor may consume the body.
    let implementation = if let Some(i) = body {
        native.push(extracted);
        let last = extract(&fields[i].0, &fields[i].1, boot);
        let prepare = (fields.len() > 1).then(|| {
            quote! {
                let (mut head, raw) = request.into_parts();
                let parts = &mut head;
                #setup
                #statements
                let request = #boot::Request::from_parts(head, raw);
            }
        });
        quote! {
            impl<__GoldenState: Send + Sync>
                #boot::__private::axum::extract::FromRequest<__GoldenState> for __GoldenParams
            {
                type Rejection = #rejection;

                async fn from_request(
                    request: #boot::Request,
                    _: &__GoldenState,
                ) -> ::std::result::Result<Self, Self::Rejection> {
                    #prepare
                    #last
                    Ok(Self(#(#names),*))
                }
            }
        }
    } else {
        native.insert(0, extracted);
        quote! {
            impl<__GoldenState: Send + Sync>
                #boot::__private::axum::extract::FromRequestParts<__GoldenState> for __GoldenParams
            {
                type Rejection = #rejection;

                async fn from_request_parts(
                    parts: &mut #boot::__private::axum::http::request::Parts,
                    _: &__GoldenState,
                ) -> ::std::result::Result<Self, Self::Rejection> {
                    #setup
                    #statements
                    Ok(Self(#(#names),*))
                }
            }
        }
    };
    Ok(quote!({
        struct __GoldenParams(#(#types),*);
        #implementation
        |#(#native),*| #name(#(#args),*)
    }))
}

fn extract(field: &RequestField, key: &LitStr, boot: &TokenStream) -> TokenStream {
    let var = &field.ident;
    let ty = &field.inner_ty;
    let full = &field.ty;
    let runtime = quote!(#boot::__private::extract);
    let value = match &field.source {
        FieldSource::PathVariable { .. } => quote!(#runtime::path(&paths, #key)?),
        FieldSource::RequestParam { name, default } => {
            let key = name.as_ref().unwrap_or(key);
            let parsed = quote!(#runtime::param::<#ty>(&params, #key)?);
            match default {
                Some(DefaultValue::DefaultTrait) => quote!(#parsed.unwrap_or_default()),
                Some(DefaultValue::Expression(expr)) => {
                    quote!(match #parsed { Some(value) => value, None => #expr })
                }
                None if field.optional => parsed,
                None => quote!(#parsed.ok_or(#boot::RequestError::MissingQuery { name: #key })?),
            }
        }
        FieldSource::RequestHeader { name } if field.optional => {
            quote!(#runtime::header(parts, &(#name))?)
        }
        FieldSource::RequestHeader { name } => quote!({
            let header: #boot::HeaderName = #name;
            #runtime::header(parts, &header)?.ok_or_else(|| #boot::RequestError::MissingHeader {
                name: header.to_string(),
            })?
        }),
        FieldSource::RequestQuery { .. } => quote!(#runtime::query(parts)?),
        FieldSource::RequestBody { .. } => quote!(#runtime::body(request).await?),
    };
    let validation = matches!(
        field.source,
        FieldSource::RequestQuery { validate: true } | FieldSource::RequestBody { validate: true }
    )
    .then(|| quote!(#runtime::validate(&#var)?;));
    quote! {
        let #var: #full = #value;
        #validation
    }
}
