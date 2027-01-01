use std::collections::HashSet;

use anyhow::{Result, anyhow};
use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Item, Meta, Token, Visibility};

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Level {
    Missing,
    Unsafe,
    Budget,
    Generated,
    Public,
}

pub struct Site {
    pub level: Level,
    pub key: String,
    pub label: String,
    pub line: usize,
}

#[derive(Default)]
pub struct Source {
    pub lines: usize,
    pub sites: Vec<Site>,
}

struct Scan<'a> {
    lines: Vec<&'a str>,
    code: HashSet<usize>,
    sites: Vec<Site>,
}

impl Source {
    pub fn parse(text: &str) -> Result<Self> {
        let file =
            syn::parse_file(text).map_err(|e| anyhow!("line {}: {e}", e.span().start().line))?;
        if test_only(&file.attrs) {
            return Ok(Self::default());
        }
        let mut scan = Scan {
            lines: text.lines().collect(),
            code: HashSet::new(),
            sites: Vec::new(),
        };
        scan.mark_code(file.to_token_stream());
        scan.visit_file(&file);
        Ok(Self {
            lines: scan.code.len(),
            sites: scan.sites,
        })
    }
}

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if let Some(last) = attr.path().segments.last()
            && (last.ident == "test" || last.ident == "rstest")
        {
            return true;
        }
        if !attr.path().is_ident("cfg") {
            return false;
        }
        match attr.parse_args::<Meta>() {
            Ok(Meta::Path(p)) => p.is_ident("test"),
            Ok(Meta::List(list)) if list.path.is_ident("all") => list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|args| args.iter().any(|m| m.path().is_ident("test"))),
            _ => false,
        }
    })
}

fn rationale(lines: &[&str], allow_docs: bool) -> bool {
    // rustfmt can wrap a let initializer before the `unsafe` keyword.
    let lines = match lines.split_last() {
        Some((last, rest)) if last.trim().starts_with("let ") && last.trim().ends_with('=') => rest,
        _ => lines,
    };
    let mut reason = Vec::new();
    for line in lines.iter().rev() {
        let Some(comment) = line.trim().strip_prefix("//") else {
            break;
        };
        let comment = comment.strip_prefix('/').unwrap_or(comment).trim();
        let start = comment
            .strip_prefix("SAFETY:")
            .or_else(|| (allow_docs && comment == "# Safety").then_some(""));
        if let Some(start) = start {
            reason.push(start);
            reason.reverse();
            let reason = reason.join(" ").trim().to_lowercase();
            return reason.chars().filter(|c| c.is_alphanumeric()).count() >= 12
                && !["todo", "fixme", "tbd", "placeholder"]
                    .iter()
                    .any(|s| reason.starts_with(s));
        }
        reason.push(comment);
    }
    false
}

impl Scan<'_> {
    fn mark_code(&mut self, tokens: TokenStream) {
        for token in tokens {
            let span = token.span();
            self.code.insert(span.start().line);
            if let TokenTree::Literal(_) = token {
                // A line inside a raw string cannot introduce a safety comment.
                for line in span.start().line + 1..span.end().line {
                    self.lines[line - 1] = "";
                }
            }
            if let TokenTree::Group(group) = token {
                self.code.insert(group.span_close().end().line);
                self.mark_code(group.stream());
            }
        }
    }

    fn exclude(&mut self, span: Span) {
        for line in span.start().line..=span.end().line {
            self.code.remove(&line);
        }
    }

    fn public(&mut self, vis: &Visibility, label: String) {
        if let Visibility::Public(token) = vis {
            self.declaration(token.span, label);
        }
    }

    fn declaration(&mut self, span: Span, label: String) {
        self.sites.push(Site {
            level: Level::Public,
            key: label.clone(),
            label,
            line: span.start().line,
        });
    }

    fn safety(&mut self, span: Span, label: &str, tokens: impl ToTokens, allow_docs: bool) {
        let line = span.start().line;
        let level = if rationale(&self.lines[..line - 1], allow_docs) {
            Level::Unsafe
        } else {
            Level::Missing
        };
        self.sites.push(Site {
            level,
            key: format!("{label} {}", tokens.to_token_stream()),
            label: label.into(),
            line,
        });
    }

    // syn leaves macro arguments opaque, including `assert!(unsafe { ... })`.
    fn macro_tokens(&mut self, tokens: TokenStream) {
        let mut tokens = tokens.into_iter().peekable();
        while let Some(token) = tokens.next() {
            match token {
                TokenTree::Group(group) => self.macro_tokens(group.stream()),
                TokenTree::Ident(id) if id == "unsafe" => match tokens.peek() {
                    Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                        self.safety(id.span(), "unsafe block (macro)", g, false);
                    }
                    Some(TokenTree::Ident(next)) if next == "impl" => {
                        let header: TokenStream = tokens.clone().take_while(|t| {
                            !matches!(t, TokenTree::Group(g) if g.delimiter() == Delimiter::Brace)
                        }).collect();
                        self.safety(id.span(), "unsafe impl (macro)", header, false);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if attr.path().is_ident("doc") {
            self.exclude(attr.span());
        }
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Const(i) => &i.attrs,
            Item::Enum(i) => &i.attrs,
            Item::Fn(i) => &i.attrs,
            Item::ForeignMod(i) => &i.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Macro(i) => &i.attrs,
            Item::Mod(i) => &i.attrs,
            Item::Static(i) => &i.attrs,
            Item::Struct(i) => &i.attrs,
            Item::Trait(i) => &i.attrs,
            Item::Type(i) => &i.attrs,
            Item::Union(i) => &i.attrs,
            Item::Use(i) => &i.attrs,
            _ => return visit::visit_item(self, item),
        };
        if test_only(attrs) {
            self.exclude(item.span());
            return;
        }
        match item {
            Item::Const(i) => self.public(&i.vis, format!("const {}", i.ident)),
            Item::Enum(i) => self.public(&i.vis, format!("enum {}", i.ident)),
            Item::Fn(i) => self.public(&i.vis, format!("fn {}", i.sig.ident)),
            Item::Mod(i) => self.public(&i.vis, format!("mod {}", i.ident)),
            Item::Static(i) => self.public(&i.vis, format!("static {}", i.ident)),
            Item::Struct(i) => self.public(&i.vis, format!("struct {}", i.ident)),
            Item::Type(i) => self.public(&i.vis, format!("type {}", i.ident)),
            Item::Union(i) => self.public(&i.vis, format!("union {}", i.ident)),
            Item::Use(i) => self.public(&i.vis, format!("use {}", i.tree.to_token_stream())),
            Item::Trait(i) => {
                self.public(&i.vis, format!("trait {}", i.ident));
                if let Some(token) = i.unsafety {
                    self.safety(token.span, "unsafe trait", &i.ident, true);
                }
                for member in &i.items {
                    if let Visibility::Public(_) = i.vis
                        && let syn::TraitItem::Fn(f) = member
                        && !test_only(&f.attrs)
                    {
                        self.declaration(
                            f.sig.ident.span(),
                            format!("fn {}::{}", i.ident, f.sig.ident),
                        );
                    }
                }
            }
            Item::Impl(i) if let Some(token) = i.unsafety => {
                let path = i.trait_.as_ref().map(|(_, path, _)| path);
                let ty = &i.self_ty;
                let params = &i.generics;
                let bounds = &params.where_clause;
                let label = format!("unsafe impl {}", quote!(#path for #ty));
                self.safety(token.span, &label, quote!(#params #bounds), false);
            }
            Item::ForeignMod(i) if let Some(token) = i.unsafety => {
                let abi = &i.abi;
                let declarations = &i.items;
                self.safety(
                    token.span,
                    "unsafe extern",
                    quote!(#abi #(#declarations)*),
                    false,
                );
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        if test_only(&method.attrs) {
            self.exclude(method.span());
            return;
        }
        self.public(&method.vis, format!("fn {}", method.sig.ident));
        visit::visit_impl_item_fn(self, method);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if let Some(id) = &field.ident {
            self.public(&field.vis, format!("field {id}"));
        }
        visit::visit_field(self, field);
    }

    fn visit_signature(&mut self, sig: &'ast syn::Signature) {
        if let Some(token) = sig.unsafety {
            self.safety(token.span, "unsafe fn", sig, true);
        }
        visit::visit_signature(self, sig);
    }

    fn visit_expr_unsafe(&mut self, expr: &'ast syn::ExprUnsafe) {
        if test_only(&expr.attrs) {
            self.exclude(expr.span());
            return;
        }
        self.safety(expr.unsafe_token.span, "unsafe block", &expr.block, false);
        visit::visit_expr_unsafe(self, expr);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_tokens(mac.tokens.clone());
    }
}
