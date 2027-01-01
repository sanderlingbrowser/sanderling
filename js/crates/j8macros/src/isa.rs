//! `#[isa]`: the instruction set enum of j8bytecode becomes `Op` with its opcode tables.
//!
//! Every variant carries one `#[op(...)]`:
//! `code = 0x010, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "add"`,
//! and optionally `args = [reg, reg, imm]` (the text operands in print order, see `j8bytecode::Arg`) and
//! `wasm = 0xfd_000e` (the WebAssembly operator it implements: its opcode, a prefixed one as `prefix << 16 | index`).

use std::collections::BTreeMap;

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{Expr, ExprArray, Ident, ItemEnum, LitInt, LitStr};

const FORMATS: [&str; 4] = ["R", "I", "B", "U"];
const EXTENSIONS: [&str; 7] = ["Base", "J", "F", "M", "G", "V", "E"];
const FEEDBACK: [&str; 7] = ["None", "Property", "Global", "Call", "TypeHistory", "LoopCounter", "Allocation"];
const ARGS: [&str; 6] = ["none", "reg", "imm", "off", "pool", "count"];

struct Spec {
    variant: Ident,
    code: u16,
    fmt: Ident,
    ext: Ident,
    feedback: Ident,
    safepoint: bool,
    asm: LitStr,
    args: Vec<Ident>,
    wasm: Option<u32>,
}

fn idents(e: &ExprArray) -> syn::Result<Vec<Ident>> {
    e.elems
        .iter()
        .map(|x| match x {
            Expr::Path(p) => p.path.require_ident().cloned(),
            other => Err(syn::Error::new_spanned(other, "expected a name")),
        })
        .collect()
}

fn one_of(id: &Ident, allowed: &[&str], what: &str) -> syn::Result<()> {
    if allowed.iter().any(|a| id == a) { Ok(()) } else { Err(syn::Error::new_spanned(id, format!("unknown {what} `{id}`, expected one of: {}", allowed.join(", ")))) }
}

impl Spec {
    fn parse(variant: &syn::Variant) -> syn::Result<Self> {
        let mut attrs = variant.attrs.iter().filter(|a| a.path().is_ident("op"));
        let attr = attrs.next().ok_or_else(|| syn::Error::new_spanned(&variant.ident, "missing #[op(...)]"))?;
        if let Some(extra) = attrs.next() {
            return Err(syn::Error::new_spanned(extra, "only one #[op(...)] per instruction"));
        }
        if !matches!(variant.fields, syn::Fields::Unit) || variant.discriminant.is_some() {
            return Err(syn::Error::new_spanned(variant, "an instruction is a unit variant; its number is `code`"));
        }
        let (mut code, mut fmt, mut ext, mut asm, mut args) = (None, None, None, None, None);
        let mut feedback = Ident::new("None", Span::call_site());
        let mut safepoint = false;
        let mut wasm = None;
        attr.parse_nested_meta(|m| {
            let key = m.path.require_ident()?.to_string();
            match key.as_str() {
                "code" => code = Some(m.value()?.parse::<LitInt>()?.base10_parse::<u16>()?),
                "fmt" => fmt = Some(m.value()?.parse::<Ident>()?),
                "ext" => ext = Some(m.value()?.parse::<Ident>()?),
                "feedback" => feedback = m.value()?.parse::<Ident>()?,
                "asm" => asm = Some(m.value()?.parse::<LitStr>()?),
                "safepoint" => safepoint = true,
                "wasm" => wasm = Some(m.value()?.parse::<LitInt>()?.base10_parse::<u32>()?),
                "args" => args = Some(idents(&m.value()?.parse::<ExprArray>()?)?),
                _ => return Err(m.error(format!("unknown key `{key}`"))),
            }
            Ok(())
        })?;
        let missing = |k: &str| syn::Error::new_spanned(attr, format!("#[op(...)] needs `{k}`"));
        let code = code.ok_or_else(|| missing("code"))?;
        if code >= 1 << 12 {
            return Err(syn::Error::new_spanned(attr, format!("code {code:#x} does not fit the 12-bit opcode field")));
        }
        let fmt = fmt.ok_or_else(|| missing("fmt"))?;
        one_of(&fmt, &FORMATS, "format")?;
        let ext = ext.ok_or_else(|| missing("ext"))?;
        one_of(&ext, &EXTENSIONS, "extension")?;
        one_of(&feedback, &FEEDBACK, "feedback kind")?;
        let asm = asm.ok_or_else(|| missing("asm"))?;
        let text = asm.value();
        if text.is_empty() || text.chars().any(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.')) {
            return Err(syn::Error::new_spanned(&asm, "a mnemonic is lowercase letters, digits and dots"));
        }
        let fmt_s = fmt.to_string();
        let width = if fmt_s == "U" { 2 } else { 3 };
        let args = match args {
            Some(a) => a,
            None => {
                let d: &[&str] = match fmt_s.as_str() {
                    "R" => &["reg", "reg", "reg"],
                    "I" => &["reg", "reg", "imm"],
                    "B" => &["reg", "reg", "off"],
                    _ => &["reg", "imm"],
                };
                d.iter().map(|s| Ident::new(s, Span::call_site())).collect()
            }
        };
        if args.len() != width {
            return Err(syn::Error::new_spanned(attr, format!("format {fmt_s} has {width} operand fields, `args` lists {}", args.len())));
        }
        for a in &args {
            one_of(a, &ARGS, "operand kind")?;
        }
        Ok(Self { variant: variant.ident.clone(), code, fmt, ext, feedback, safepoint, asm, args, wasm })
    }

    fn spec(&self) -> TokenStream {
        let Self { fmt, ext, feedback, safepoint, asm, .. } = self;
        let args = self.args.iter().map(|a| {
            let mut s = a.to_string();
            s[..1].make_ascii_uppercase();
            let v = Ident::new(&s, a.span());
            quote!(::j8bytecode::Arg::#v)
        });
        let args = if self.args.len() == 2 { quote!([#(#args,)* ::j8bytecode::Arg::None]) } else { quote!([#(#args),*]) };
        quote! {
            ::j8bytecode::OpSpec::new(
                ::j8bytecode::Fmt::#fmt,
                ::j8bytecode::Ext::#ext,
                ::j8bytecode::FeedbackKind::#feedback,
                #safepoint,
                #asm,
                #args,
            )
        }
    }
}

pub fn expand(attr: TokenStream, item: &ItemEnum) -> syn::Result<TokenStream> {
    if !attr.is_empty() {
        return Err(syn::Error::new_spanned(attr, "#[isa] takes no arguments"));
    }
    let specs = item.variants.iter().map(Spec::parse).collect::<syn::Result<Vec<_>>>()?;
    let mut codes = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut wasm = BTreeMap::new();
    for s in &specs {
        if let Some(w) = s.wasm
            && let Some(other) = wasm.insert(w, &s.variant)
        {
            return Err(syn::Error::new_spanned(&s.variant, format!("WebAssembly operator {w:#x} is already implemented by `{other}`")));
        }
        if let Some(other) = codes.insert(s.code, &s.variant) {
            return Err(syn::Error::new_spanned(&s.variant, format!("code {:#05x} is already used by `{other}`", s.code)));
        }
        if let Some(other) = names.insert(s.asm.value(), &s.variant) {
            return Err(syn::Error::new_spanned(&s.asm, format!("mnemonic already used by `{other}`")));
        }
    }

    let ItemEnum { attrs, vis, ident, generics, .. } = item;
    if !generics.params.is_empty() {
        return Err(syn::Error::new_spanned(generics, "the instruction set enum takes no generics"));
    }
    let variants = item.variants.iter().zip(&specs).map(|(v, s)| {
        let keep = v.attrs.iter().filter(|a| !a.path().is_ident("op"));
        let name = &v.ident;
        let code = LitInt::new(&format!("{:#05x}", s.code), Span::call_site());
        quote!(#(#keep)* #name = #code)
    });
    let count = specs.len();
    let all = specs.iter().map(|s| &s.variant);
    let from_code = specs.iter().map(|s| {
        let (v, code) = (&s.variant, LitInt::new(&format!("{:#05x}", s.code), Span::call_site()));
        quote!(#code => ::core::option::Option::Some(Self::#v))
    });
    let spec = specs.iter().map(|s| {
        let (v, body) = (&s.variant, s.spec());
        quote!(Self::#v => #body)
    });
    let from_mnemonic = specs.iter().map(|s| {
        let (v, asm) = (&s.variant, &s.asm);
        quote!(#asm => ::core::option::Option::Some(Self::#v))
    });
    let from_wasm = specs.iter().filter_map(|s| {
        let (v, w) = (&s.variant, LitInt::new(&format!("{:#x}", s.wasm?), Span::call_site()));
        Some(quote!(#w => ::core::option::Option::Some(Self::#v)))
    });
    let blocks = specs.iter().map(|s| {
        let (ext, code) = (&s.ext, LitInt::new(&format!("{:#05x}", s.code), Span::call_site()));
        let msg = format!("{}: code {:#05x} lies outside the block of extension {}", s.variant, s.code, s.ext);
        quote!(::core::assert!(::j8bytecode::Ext::#ext.holds(#code), #msg);)
    });

    Ok(quote! {
        #(#attrs)*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(u16)]
        #vis enum #ident {
            #(#variants,)*
        }

        impl #ident {
            /// Every instruction, in definition order.
            pub const ALL: [Self; #count] = [#(Self::#all),*];

            /// The 12-bit opcode.
            #[inline]
            pub const fn code(self) -> u16 {
                self as u16
            }

            // Sanderling: allow cross-crate inlining of `Op::from_code` into `Insn::op` hot loops.
            #[inline]
            pub const fn from_code(code: u16) -> ::core::option::Option<Self> {
                match code {
                    #(#from_code,)*
                    _ => ::core::option::Option::None,
                }
            }

            /// Format, extension, feedback kind, safepoint, mnemonic and operand kinds.
            pub const fn spec(self) -> ::j8bytecode::OpSpec {
                match self {
                    #(#spec,)*
                }
            }

            /// The instruction implementing the WebAssembly operator `code` (a prefixed one as `prefix << 16 | index`),
            /// when one instruction does.
            pub const fn from_wasm(code: u32) -> ::core::option::Option<Self> {
                match code {
                    #(#from_wasm,)*
                    _ => ::core::option::Option::None,
                }
            }

            /// The instruction whose mnemonic is `name`.
            pub fn from_mnemonic(name: &str) -> ::core::option::Option<Self> {
                match name {
                    #(#from_mnemonic,)*
                    _ => ::core::option::Option::None,
                }
            }
        }

        const _: () = {
            #(#blocks)*
        };
    })
}
