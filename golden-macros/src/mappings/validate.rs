use std::collections::HashSet;
use syn::{Error, FnArg, GenericArgument, ItemFn, LitStr, PathArguments, Type};

/// Resolve the optional State extractor and reject ambiguous bindings.
pub(super) fn handler_state_type(function: &ItemFn) -> syn::Result<Option<Type>> {
    // Procedural macros see syntax but cannot resolve aliases. Supporting
    // automatic state binding therefore requires a directly written State<T>.
    let mut state_type = None;

    for input in &function.sig.inputs {
        let FnArg::Typed(argument) = input else {
            continue;
        };

        let Type::Path(type_path) = argument.ty.as_ref() else {
            continue;
        };

        let Some(segment) = type_path.path.segments.last() else {
            continue;
        };

        if segment.ident != "State" {
            continue;
        }

        let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
            return Err(Error::new_spanned(
                &argument.ty,
                "State extractor must declare an application state type",
            ));
        };

        let Some(GenericArgument::Type(current_state_type)) = arguments.args.first() else {
            return Err(Error::new_spanned(
                &argument.ty,
                "State extractor must declare an application state type",
            ));
        };

        if arguments.args.len() != 1 {
            return Err(Error::new_spanned(
                &argument.ty,
                "State extractor must contain exactly one application state type",
            ));
        }

        if state_type.is_some() {
            return Err(Error::new_spanned(
                &argument.ty,
                "a mapping handler can contain at most one State extractor",
            ));
        }

        state_type = Some(current_state_type.clone());
    }

    Ok(state_type)
}

/// Validate the route and return its declared path parameters.
pub(super) fn path(path: &LitStr) -> syn::Result<HashSet<String>> {
    let value = path.value();

    if value.is_empty() {
        return Err(Error::new_spanned(path, "mapping path cannot be empty"));
    }

    if !value.starts_with('/') {
        return Err(Error::new_spanned(path, "mapping path must start with `/`"));
    }

    if value.contains('?') {
        return Err(Error::new_spanned(
            path,
            "query parameters must not be declared in a mapping path",
        ));
    }

    if value.contains('#') {
        return Err(Error::new_spanned(
            path,
            "fragments must not be declared in a mapping path",
        ));
    }

    validate_path_segments(path, &value)
}

/// Check the signature before expanding handler arguments.
pub(super) fn handler(function: &ItemFn) -> syn::Result<()> {
    if function.sig.asyncness.is_none() {
        return Err(Error::new_spanned(
            function.sig.fn_token,
            "mapping handler must be async",
        ));
    }

    if !function.sig.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &function.sig.generics,
            "mapping handler cannot declare generic parameters",
        ));
    }

    if function.sig.constness.is_some() {
        return Err(Error::new_spanned(
            function.sig.constness,
            "mapping handler cannot be const",
        ));
    }

    if function.sig.unsafety.is_some() {
        return Err(Error::new_spanned(
            function.sig.unsafety,
            "mapping handler cannot be unsafe",
        ));
    }

    Ok(())
}

fn validate_path_segments(path: &LitStr, value: &str) -> syn::Result<HashSet<String>> {
    let mut parameters = HashSet::new();

    for segment in value.split('/').skip(1) {
        if segment.is_empty() {
            if value == "/" {
                continue;
            }

            return Err(Error::new_spanned(
                path,
                "mapping path cannot contain an empty segment",
            ));
        }

        if segment.starts_with(':') {
            return Err(Error::new_spanned(
                path,
                "GoldenBoot only supports `{id}` path parameters",
            ));
        }

        if segment.starts_with('*') {
            return Err(Error::new_spanned(
                path,
                "wildcard path parameters are not supported",
            ));
        }

        let contains_open = segment.contains('{');
        let contains_close = segment.contains('}');

        if !contains_open && !contains_close {
            continue;
        }

        if !segment.starts_with('{')
            || !segment.ends_with('}')
            || segment.matches('{').count() != 1
            || segment.matches('}').count() != 1
        {
            return Err(Error::new_spanned(
                path,
                "path parameter must occupy an entire segment, such as `{id}`",
            ));
        }

        let parameter = &segment[1..segment.len() - 1];

        if parameter.is_empty() {
            return Err(Error::new_spanned(
                path,
                "path parameter name cannot be empty",
            ));
        }

        if parameter.starts_with('*') {
            return Err(Error::new_spanned(
                path,
                "wildcard path parameters are not supported",
            ));
        }

        if syn::parse_str::<syn::Ident>(parameter).is_err() {
            return Err(Error::new_spanned(
                path,
                "path parameter must be a valid Rust identifier",
            ));
        }

        if !parameters.insert(parameter.to_owned()) {
            return Err(Error::new_spanned(
                path,
                format!("duplicate path parameter `{parameter}`"),
            ));
        }
    }

    Ok(parameters)
}
