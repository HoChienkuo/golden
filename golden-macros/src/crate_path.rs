use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

pub fn golden_boot() -> syn::Result<TokenStream> {
    match crate_name("golden-boot") {
        Ok(FoundCrate::Itself) => Ok(quote!(crate)),

        Ok(FoundCrate::Name(name)) => {
            let identifier = format_ident!("{}", name.replace('-', "_"),);

            Ok(quote!(::#identifier))
        }

        Err(error) => Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!("unable to locate the `golden-boot` crate: {error}"),
        )),
    }
}

#[cfg(feature = "agent")]
pub fn tool_root() -> syn::Result<TokenStream> {
    for package in [
        "golden-tools",
        "golden-agent",
        "golden-kernel",
        "golden-mcp",
    ] {
        let name = match crate_name(package) {
            Ok(FoundCrate::Itself) => package.to_owned(),
            Ok(FoundCrate::Name(name)) => name,
            Err(_) => continue,
        };
        let ident = format_ident!("{}", name.replace('-', "_"));
        return Ok(quote!(::#ident));
    }
    Err(syn::Error::new(
        proc_macro2::Span::call_site(),
        "expected golden-tools, golden-agent, golden-kernel or golden-mcp with the tool feature",
    ))
}
