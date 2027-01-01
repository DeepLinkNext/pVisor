use std::fs;
use std::panic::catch_unwind;
use std::path::Path;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{File, Item, UseTree, Visibility};

fn parse(path: &Path) -> File {
    let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    syn::parse_file(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn public(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

pub fn check_root(include: Option<&str>) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let lib = parse(&src.join("lib.rs"));
    assert!(lib.attrs.iter().any(|attr| attr.path().is_ident("deny")
        && attr.meta.require_list().unwrap().tokens.to_string() == "missing_docs"));
    assert_root(&lib, include.map(|name| (name, parse(&src.join(name)))));
}

fn assert_root(lib: &File, include: Option<(&str, File)>) {
    for attr in &lib.attrs {
        assert!(!attr.path().is_ident("cfg"), "conditional crate root");
        if attr.path().is_ident("cfg_attr") {
            let terms = attr
                .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .unwrap();
            for term in terms.iter().skip(1) {
                assert!(
                    term.path().is_ident("deny") || term.path().is_ident("allow"),
                    "only lints may be conditional at the crate root"
                );
            }
        }
    }
    let modules = if let Some((name, fragment)) = &include {
        let mut includes = 0;
        for item in &lib.items {
            match item {
                Item::Mod(module) if !public(&module.vis) && module.ident != "api" => {
                    assert!(module.content.is_none());
                }
                Item::ExternCrate(item) if !public(&item.vis) => {}
                Item::Macro(item) if item.mac.path.is_ident("include") => {
                    assert!(item.attrs.is_empty(), "root include must be unconditional");
                    assert_eq!(&item.mac.parse_body::<syn::LitStr>().unwrap().value(), name);
                    includes += 1;
                }
                _ => panic!("unexpected item outside {name} in lib.rs"),
            }
        }
        assert_eq!(includes, 1, "expected one include of {name}");
        assert!(fragment.attrs.is_empty());
        &fragment.items
    } else {
        &lib.items
    };
    let mut apis = 0;
    for item in modules {
        let Item::Mod(module) = item else {
            panic!("crate root must contain only module declarations");
        };
        assert!(module.content.is_none(), "use out-of-line modules");
        assert_eq!(
            public(&module.vis),
            module.ident == "api",
            "only api is public"
        );
        if module.ident != "api" {
            continue;
        }
        apis += 1;
        if include.is_some() {
            let [attr] = module.attrs.as_slice() else {
                panic!("included API must point directly to api.rs");
            };
            assert!(attr.path().is_ident("path"));
            assert!(matches!(
                &attr.meta.require_name_value().unwrap().value,
                syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(name), .. }) if name.value() == "api.rs"
            ));
        } else {
            assert!(module.attrs.is_empty(), "API must be unconditional");
        }
    }
    assert_eq!(apis, 1, "expected exactly one pub mod api");
}

pub fn check_api(exports: &[&str]) -> File {
    let api = parse(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api.rs"));
    Declarations { exports }.visit_file(&api);
    api
}

struct Declarations<'a> {
    exports: &'a [&'a str],
}

impl<'ast> Visit<'ast> for Declarations<'_> {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        assert!(
            !attr.path().is_ident("cfg") && !attr.path().is_ident("cfg_attr"),
            "API shape must not depend on target or feature"
        );
        visit::visit_attribute(self, attr);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        match item {
            Item::Struct(_) | Item::Enum(_) | Item::Trait(_) | Item::Type(_) | Item::Const(_) => {}
            Item::Use(item) => {
                if public(&item.vis) {
                    let path = export_path(&item.tree);
                    assert!(
                        item.leading_colon.is_none() && self.exports.contains(&path.as_str()),
                        "unexpected API export: {path}"
                    );
                }
            }
            _ => panic!("api.rs accepts data and trait declarations, not implementations"),
        }
        visit::visit_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(method) if method.default.is_none() => {}
            syn::TraitItem::Type(ty) if ty.default.is_none() => {}
            syn::TraitItem::Const(value) if value.default.is_none() => {}
            _ => panic!("API traits must not contain default implementations or macros"),
        }
        visit::visit_trait_item(self, item);
    }

    fn visit_macro(&mut self, _: &'ast syn::Macro) {
        panic!("API declarations must not be hidden in macros");
    }

    fn visit_block(&mut self, _: &'ast syn::Block) {
        panic!("API declarations must not contain executable blocks");
    }

    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {
        panic!("API declarations must not contain closures");
    }
}

fn export_path(tree: &UseTree) -> String {
    match tree {
        UseTree::Path(path) => format!("{}::{}", path.ident, export_path(&path.tree)),
        UseTree::Name(name) => name.ident.to_string(),
        UseTree::Group(group) => {
            let names = group.items.iter().map(export_path).collect::<Vec<_>>();
            format!("{{{}}}", names.join(", "))
        }
        _ => panic!("no blanket or renamed API exports"),
    }
}

type PrivateImpl = fn(&Path, &syn::ItemImpl) -> bool;

struct Methods<'a> {
    path: &'a Path,
    private_impl: Option<PrivateImpl>,
}

impl<'ast> Visit<'ast> for Methods<'_> {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if item.trait_.is_none()
            && !self
                .private_impl
                .is_some_and(|allow| allow(self.path, item))
        {
            for member in &item.items {
                if let syn::ImplItem::Fn(method) = member {
                    assert!(
                        !public(&method.vis),
                        "{}: public inherent method {} belongs in an API trait",
                        self.path.display(),
                        method.sig.ident
                    );
                }
            }
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        assert!(
            !exports_macro(&attr.meta),
            "{}: root macro export",
            self.path.display()
        );
        visit::visit_attribute(self, attr);
    }
}

fn exports_macro(meta: &syn::Meta) -> bool {
    if meta.path().is_ident("cfg_attr") {
        let args = meta
            .require_list()
            .unwrap()
            .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
            .unwrap();
        return args.iter().skip(1).any(exports_macro);
    }
    meta.path().is_ident("macro_export")
}

pub fn check_adapters(private_impl: Option<PrivateImpl>, extra: fn(&Path, &File)) {
    let check = |path: &Path, file: &File| {
        Methods { path, private_impl }.visit_file(file);
        extra(path, file);
    };
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    scan(&src, &src, &check);

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(root.join("api.rs"), "pub struct Contract;").unwrap();
    fs::write(root.join("lib.rs"), "pub mod api;").unwrap();
    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    scan(root, root, &check);
    for name in ["api.rs", "lib.rs", "new_adapter.rs"] {
        let path = nested.join(name);
        fs::write(&path, "impl Owner { pub fn bypass() {} }").unwrap();
        assert!(
            catch_unwind(|| scan(root, root, &check)).is_err(),
            "guard missed {}",
            path.display()
        );
        fs::remove_file(path).unwrap();
    }
}

fn scan(root: &Path, dir: &Path, check: &impl Fn(&Path, &File)) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(root, &path, check);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let relative = path.strip_prefix(root).unwrap();
            if relative != Path::new("lib.rs") && relative != Path::new("api.rs") {
                check(relative, &parse(&path));
            }
        }
    }
}

#[test]
fn root_rejects_extra_exports_and_conditional_or_missing_api() {
    assert_root(
        &syn::parse_file("pub mod api; #[cfg(unix)] mod imp;").unwrap(),
        None,
    );
    for source in [
        "mod imp;",
        "mod api;",
        "pub mod api; pub mod api;",
        "pub mod api; pub mod imp;",
        "pub mod api; pub use imp::Owner;",
        "pub mod api; pub fn bypass() {}",
        "pub mod api; pub struct Bypass;",
        "pub mod api {}",
        "#[cfg(unix)] pub mod api;",
        "#[cfg_attr(unix, path = \"alt.rs\")] pub mod api;",
        "#![cfg(windows)] pub mod api;",
    ] {
        let lib = syn::parse_file(source).unwrap();
        assert!(
            catch_unwind(|| assert_root(&lib, None)).is_err(),
            "{source}"
        );
    }
}

#[test]
fn included_root_checks_both_files() {
    const LIB: &str = r#"#[macro_use] extern crate log; include!("runtime_modules.rs");"#;
    const MODULES: &str = r#"#[path = "api.rs"] pub mod api;"#;
    fn check(lib: &File, modules: File) {
        assert_root(lib, Some(("runtime_modules.rs", modules)));
    }
    check(
        &syn::parse_file(LIB).unwrap(),
        syn::parse_file(MODULES).unwrap(),
    );
    for (lib, modules) in [
        ("", MODULES),
        (r#"include!("other.rs");"#, MODULES),
        (r#"#[cfg(unix)] include!("runtime_modules.rs");"#, MODULES),
        (
            r#"include!("runtime_modules.rs"); pub use api::*;"#,
            MODULES,
        ),
        (LIB, r#"#[path = "other.rs"] pub mod api;"#),
        (LIB, r#"#[cfg(unix)] #[path = "api.rs"] pub mod api;"#),
        (LIB, r#"#[path = "api.rs"] pub mod api; pub fn bypass() {}"#),
    ] {
        let root = syn::parse_file(lib).unwrap();
        let items = syn::parse_file(modules).unwrap();
        assert!(
            catch_unwind(|| check(&root, items)).is_err(),
            "{lib} {modules}"
        );
    }
}

#[test]
fn declarations_reject_implementations_and_nested_conditionals() {
    let exports = &["crate::imp::Owner"];
    Declarations { exports }.visit_file(
        &syn::parse_file("pub use crate::imp::Owner; pub trait Run { fn run(); }").unwrap(),
    );
    for source in [
        "pub fn bypass() {}",
        "impl Owner {}",
        "pub trait Run { fn run() {} }",
        "pub trait Run { #[cfg(unix)] fn run(); }",
        "pub trait Run { fn run(#[cfg(unix)] arg: bool); }",
        "pub struct Data { #[cfg_attr(unix, doc(hidden))] pub value: u8 }",
        "pub enum Data { #[cfg(unix)] Variant }",
        "pub mod imp;",
        "declare_api!();",
        "pub trait Run { declare_method!(); }",
        "pub use crate::imp::*;",
        "pub use crate::imp::Other;",
        "pub const RUN: fn() = || work();",
    ] {
        let file = syn::parse_file(source).unwrap();
        assert!(
            catch_unwind(|| Declarations { exports }.visit_file(&file)).is_err(),
            "{source}"
        );
    }
}

#[test]
fn adapters_reject_nested_public_methods_and_macro_exports() {
    let check = |file: &File| {
        Methods {
            path: Path::new("adapter.rs"),
            private_impl: None,
        }
        .visit_file(file);
    };
    check(&syn::parse_file("impl Owner { pub(crate) fn helper() {} }").unwrap());
    for source in [
        "#[cfg(windows)] mod inner { impl Owner { pub fn bypass() {} } }",
        "#[macro_export] macro_rules! bypass { () => {} }",
        "#[cfg_attr(unix, macro_export)] macro_rules! bypass { () => {} }",
    ] {
        let file = syn::parse_file(source).unwrap();
        assert!(catch_unwind(|| check(&file)).is_err(), "{source}");
    }
}
