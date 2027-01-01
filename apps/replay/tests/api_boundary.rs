use std::{fs, path::Path};
use syn::{Visibility, visit::Visit};

#[path = "../../../tests/api_boundary.rs"]
mod boundary;

#[test]
fn only_api_is_public_and_declarations_are_uniform() {
    boundary::check_root(None);
    boundary::check_api(&[]);
}

#[test]
fn private_sources_cannot_add_public_paths_or_inherent_methods() {
    struct Private;
    impl<'ast> Visit<'ast> for Private {
        fn visit_visibility(&mut self, vis: &'ast Visibility) {
            assert!(
                !matches!(vis, Visibility::Public(_)),
                "declare public contracts in api.rs; use crate visibility internally"
            );
        }
    }
    boundary::check_adapters(None, |_, file| Private.visit_file(file));
}

#[test]
fn public_behavior_has_one_canonical_surface() {
    use std::collections::BTreeMap;
    let api = syn::parse_file(
        &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api.rs")).unwrap(),
    )
    .unwrap();
    let mut traits = BTreeMap::new();
    let mut constants = Vec::new();
    for item in &api.items {
        match item {
            syn::Item::Trait(item) => {
                let methods = item
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        syn::TraitItem::Fn(method) => Some(method.sig.ident.to_string()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                traits.insert(item.ident.to_string(), methods);
            }
            syn::Item::Const(item) => constants.push(item.ident.to_string()),
            _ => {}
        }
    }
    let expected = BTreeMap::from([
        (
            "AgentProfile",
            vec!["as_str", "supported_version", "profile"],
        ),
        ("ReplayConfiguration", vec!["from_file", "into_request"]),
        ("ReplayRequest", vec!["from_json", "execute"]),
        (
            "ReplayErrorClassification",
            vec!["category", "exit_code", "retryable"],
        ),
    ])
    .into_iter()
    .map(|(name, methods)| {
        (
            name.to_owned(),
            methods.into_iter().map(str::to_owned).collect::<Vec<_>>(),
        )
    })
    .collect::<BTreeMap<_, _>>();
    assert_eq!(
        traits, expected,
        "new behavior needs one owning contract, not a duplicate entry"
    );
    assert_eq!(
        constants,
        ["REQUEST_SCHEMA_VERSION", "RESULT_SCHEMA_VERSION"]
    );
}
