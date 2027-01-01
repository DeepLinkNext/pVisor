//! Structural guards for the CLI and agent applications, including inactive platforms.
use std::{fs, path::Path};
use syn::{
    Visibility,
    visit::{self, Visit},
};

mod boundary {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/api_boundary.rs"
    ));
}

fn requires_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") || list.path.is_ident("any") => {
            use syn::parse::Parser;
            let terms = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .unwrap();
            if list.path.is_ident("all") {
                terms.iter().any(requires_test)
            } else {
                !terms.is_empty() && terms.iter().all(requires_test)
            }
        }
        _ => false,
    }
}

#[test]
fn production_guard_only_excludes_test_only_conditions() {
    for (condition, expected) in [
        ("test", true),
        ("all(test, windows)", true),
        ("any(test, all(test, unix))", true),
        ("any(test, unix)", false),
        ("not(test)", false),
        ("all(unix, not(test))", false),
    ] {
        assert_eq!(
            requires_test(&syn::parse_str(condition).unwrap()),
            expected,
            "{condition}"
        );
    }
}

#[test]
fn only_api_is_public() {
    boundary::check_root(None);
}

#[test]
fn api_has_only_uniform_documented_declarations() {
    struct Api;
    impl<'ast> Visit<'ast> for Api {
        fn visit_item_use(&mut self, _: &'ast syn::ItemUse) {
            panic!("CLI contracts must be declared in api.rs");
        }
    }
    Api.visit_file(&boundary::check_api(&[]));
}

#[test]
fn implementations_cannot_introduce_public_methods_or_exports() {
    struct Private;
    impl<'ast> Visit<'ast> for Private {
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            assert!(!matches!(item.vis, Visibility::Public(_)));
            visit::visit_item_fn(self, item);
        }

        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            assert!(!matches!(item.vis, Visibility::Public(_)));
            visit::visit_impl_item_fn(self, item);
        }

        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            assert!(!matches!(item.vis, Visibility::Public(_)));
            visit::visit_item_mod(self, item);
        }

        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            assert!(!matches!(item.vis, Visibility::Public(_)));
            visit::visit_item_use(self, item);
        }
    }
    boundary::check_adapters(None, |_, file| Private.visit_file(file));
}

#[test]
fn production_sources_do_not_unwrap_results_or_options() {
    struct Production;
    impl<'ast> Visit<'ast> for Production {
        fn visit_item(&mut self, item: &'ast syn::Item) {
            let attrs = match item {
                syn::Item::Mod(item) => &item.attrs,
                syn::Item::Fn(item) => &item.attrs,
                _ => return visit::visit_item(self, item),
            };
            if attrs.iter().any(|attr| {
                attr.path().is_ident("cfg") && requires_test(&attr.parse_args().unwrap())
            }) {
                return;
            }
            visit::visit_item(self, item);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            assert!(
                call.method != "unwrap" && call.method != "expect",
                "production {} must use typed state or propagate an error",
                call.method
            );
            visit::visit_expr_method_call(self, call);
        }
    }
    fn scan(path: &Path) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                Production.visit_file(
                    &syn::parse_file(&fs::read_to_string(&path).unwrap())
                        .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
                );
            }
        }
    }
    scan(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
}
