//! Procedural macros for mq builtins.

mod definitions;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{
    Attribute, Expr, Ident, LitStr, Meta, Token,
    parse::{Parse, ParseStream, Parser},
    parse_macro_input,
    punctuated::Punctuated,
};

struct DefinitionSpansInput {
    span_type: syn::Path,
    path: LitStr,
}

impl Parse for DefinitionSpansInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let span_type = input.parse()?;
        input.parse::<Token![,]>()?;
        Ok(Self {
            span_type,
            path: input.parse()?,
        })
    }
}

/// Expands to a `&[T]` describing every `def` in an mq file, called as
/// `definition_spans!(T, "file.mq")`. The path is relative to the crate's manifest directory.
///
/// `T` is a struct of the caller with the fields `name: &str`, `range: Range<usize>` (the
/// bytes up to the next `def`) and `line: u32`.
#[proc_macro]
pub fn definition_spans(input: TokenStream) -> TokenStream {
    let DefinitionSpansInput { span_type, path } = parse_macro_input!(input as DefinitionSpansInput);
    let error = |message: String| syn::Error::new(path.span(), message).to_compile_error().into();

    let full_path = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(directory) => format!("{directory}/{}", path.value()),
        Err(e) => return error(format!("CARGO_MANIFEST_DIR: {e}")),
    };
    let source = match std::fs::read_to_string(&full_path) {
        Ok(source) => source,
        Err(e) => return error(format!("{full_path}: {e}")),
    };
    let definitions = match definitions::definitions(&source) {
        Ok(definitions) => definitions,
        Err(e) => return error(format!("{full_path}: {e}")),
    };
    let spans = definitions
        .iter()
        .map(|definitions::Definition { name, start, end, line }| quote!(#span_type { name: #name, range: #start..#end, line: #line }));

    // `include_str!` makes the crate rebuild when the file changes.
    quote!({
        const _: &str = include_str!(#full_path);
        &[#(#spans),*]
    })
    .into()
}

/// Defines a builtin function and creates the corresponding `LazyLock<BuiltinFunction>` static.
///
/// The static name is derived by uppercasing the `name` attribute value.
///
/// # Parameters
/// - `name`: The string name of the builtin (e.g., `"sort_desc"`), also used as the static name
///   (`SORT_DESC`).
/// - `params`: The `ParamNum` variant without the `ParamNum::` prefix (e.g., `None`, `Fixed(1)`,
///   `Range(0, 255)`).
///
/// # Example
/// ```ignore
/// #[mq_fn(name = "sort_desc", params = Fixed(1))]
/// fn sort_desc_impl(
///     ident: &Ident,
///     _: &RuntimeValue,
///     mut args: Args,
///     _: &SharedEnv,
/// ) -> Result<RuntimeValue, Error> {
///     // implementation
/// }
/// // Generates: static SORT_DESC: LazyLock<BuiltinFunction> = LazyLock::new(|| ...);
/// // Register SORT_DESC in `builtin_dispatch!` to make it callable.
/// ```
#[proc_macro_attribute]
pub fn mq_fn(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item_fn = parse_macro_input!(item as syn::ItemFn);

    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = match parser.parse(attr) {
        Ok(m) => m,
        Err(e) => return e.to_compile_error().into(),
    };

    let mut name_lit: Option<LitStr> = None;
    let mut params_expr: Option<Expr> = None;

    for meta in &metas {
        match meta {
            Meta::NameValue(nv) if nv.path.is_ident("name") => {
                if let Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(s), ..
                }) = &nv.value
                {
                    name_lit = Some(s.clone());
                }
            }
            Meta::NameValue(nv) if nv.path.is_ident("params") => {
                params_expr = Some(nv.value.clone());
            }
            _ => {
                return syn::Error::new_spanned(meta, "unknown mq_fn attribute key")
                    .to_compile_error()
                    .into();
            }
        }
    }

    let name = match name_lit {
        Some(n) => n,
        None => {
            return syn::Error::new(Span::call_site(), "mq_fn requires `name = \"...\"`")
                .to_compile_error()
                .into();
        }
    };

    let params = match params_expr {
        Some(p) => p,
        None => {
            return syn::Error::new(Span::call_site(), "mq_fn requires `params = ...`")
                .to_compile_error()
                .into();
        }
    };

    let fn_ident = &item_fn.sig.ident;
    let static_name = name.value().to_uppercase();
    let static_ident = Ident::new(&static_name, Span::call_site());

    let cfg_attrs: Vec<&Attribute> = item_fn.attrs.iter().filter(|a| a.path().is_ident("cfg")).collect();

    quote! {
        #item_fn

        #(#cfg_attrs)*
        #[allow(non_upper_case_globals)]
        static #static_ident: ::std::sync::LazyLock<BuiltinFunction> =
            ::std::sync::LazyLock::new(|| BuiltinFunction::new(#name, ParamNum::#params, #fn_ident));
    }
    .into()
}

struct BuiltinEntry {
    attrs: Vec<Attribute>,
    ident: Ident,
    internal: bool,
}

impl Parse for BuiltinEntry {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let (internal_attrs, attrs): (Vec<_>, Vec<_>) = input
            .call(Attribute::parse_outer)?
            .into_iter()
            .partition(|attr| attr.path().is_ident("internal"));
        let ident: Ident = input.parse()?;
        let internal = !internal_attrs.is_empty() || ident.to_string().starts_with('_');

        Ok(BuiltinEntry { attrs, ident, internal })
    }
}

struct BuiltinDispatchInput {
    entries: Punctuated<BuiltinEntry, Token![,]>,
}

impl Parse for BuiltinDispatchInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        Ok(BuiltinDispatchInput {
            entries: Punctuated::parse_terminated(input)?,
        })
    }
}

/// Generates FNV-1a hash constants and the `get_builtin_functions_by_str` dispatch function
/// from a compact list of builtin static names.
///
/// The string name used for hashing and lookup is derived by lowercasing the static identifier.
/// The hash constant name strips any leading underscores from the static name (e.g., `_DIFF`
/// becomes `HASH_DIFF`).
///
/// Supports `#[cfg(...)]` attributes on individual entries.
///
/// Also generates `BUILTIN_FUNCTION_NAMES`, the names of the public builtins under the same
/// `#[cfg(...)]` gates. Entries whose static name starts with `_`, or that are marked
/// `#[internal]`, are internal: they are left out of it and listed in `INTERNAL_FUNCTION_NAMES`
/// instead.
///
/// # Example
/// ```ignore
/// builtin_dispatch! {
///     ABS,
///     ADD,
///     SORT_DESC,
///     #[cfg(feature = "file-io")]
///     READ_FILE,
///     #[internal]
///     IS_DEBUG_MODE,
/// }
/// ```
/// Generates `const HASH_ABS`, `const HASH_ADD`, `const HASH_SORT_DESC`, and
/// `pub fn get_builtin_functions_by_str` with a `match fnv1a_hash_64(name_str)` body.
#[proc_macro]
pub fn builtin_dispatch(input: TokenStream) -> TokenStream {
    let BuiltinDispatchInput { entries } = parse_macro_input!(input as BuiltinDispatchInput);

    let mut hash_consts: Vec<TokenStream2> = Vec::with_capacity(entries.len());
    let mut match_arms: Vec<TokenStream2> = Vec::with_capacity(entries.len());
    let mut public_names: Vec<TokenStream2> = Vec::with_capacity(entries.len());
    let mut internal_names: Vec<TokenStream2> = Vec::new();

    for entry in &entries {
        let ident = &entry.ident;
        let name_str = ident.to_string().to_lowercase();
        let hash_name = format!("HASH_{}", ident.to_string().trim_start_matches('_'));
        let hash_ident = Ident::new(&hash_name, ident.span());
        let attrs = &entry.attrs;

        hash_consts.push(quote! {
            #(#attrs)*
            const #hash_ident: u64 = fnv1a_hash_64(#name_str);
        });

        match_arms.push(quote! {
            #(#attrs)*
            #hash_ident => Some(&#ident),
        });

        let names = if entry.internal {
            &mut internal_names
        } else {
            &mut public_names
        };
        names.push(quote! {
            #(#attrs)*
            #name_str,
        });
    }

    quote! {
        #(#hash_consts)*

        /// Names of the public native builtins enabled by the current features.
        pub const BUILTIN_FUNCTION_NAMES: &[&str] = &[#(#public_names)*];

        /// Names of the internal native builtins enabled by the current features.
        pub const INTERNAL_FUNCTION_NAMES: &[&str] = &[#(#internal_names)*];

        pub fn get_builtin_functions_by_str(name_str: &str) -> Option<&'static BuiltinFunction> {
            match fnv1a_hash_64(name_str) {
                #(#match_arms)*
                _ => None,
            }
            .filter(|func| func.name == name_str)
            .map(|v| &**v)
        }
    }
    .into()
}
