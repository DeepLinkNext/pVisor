use std::{fs, path::Path};
use syn::{
    Visibility,
    visit::{self, Visit},
};

#[path = "../../../tests/api_boundary.rs"]
mod boundary;

#[test]
fn only_api_is_public_and_declarations_are_uniform() {
    boundary::check_root(None);
    boundary::check_api(&[
        "crate::bandwidth::BandwidthRegistry",
        "crate::egress::EgressRuntime",
        "crate::interception::InterceptionMetrics",
        "crate::server::OverlayServerState",
        "crate::vm::VmNetwork",
    ]);
}

#[test]
fn private_sources_cannot_add_public_paths_or_inherent_methods() {
    struct Private;
    impl<'ast> Visit<'ast> for Private {
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            if matches!(item.vis, Visibility::Public(_)) {
                assert!(matches!(
                    item.ident.to_string().as_str(),
                    "BandwidthRegistry"
                        | "EgressRuntime"
                        | "InterceptionMetrics"
                        | "OverlayServerState"
                        | "VmNetwork"
                ));
                assert!(
                    item.fields
                        .iter()
                        .all(|field| matches!(field.vis, Visibility::Inherited)),
                    "opaque owners must keep state private"
                );
                for field in &item.fields {
                    self.visit_field(field);
                }
            } else {
                visit::visit_item_struct(self, item);
            }
        }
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
fn callers_use_declared_api_items_even_in_platform_specific_sources() {
    use std::collections::BTreeSet;
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let api = syn::parse_file(&fs::read_to_string(manifest.join("src/api.rs")).unwrap()).unwrap();
    let names: BTreeSet<String> = api
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(item) => Some(item.ident.to_string()),
            syn::Item::Enum(item) => Some(item.ident.to_string()),
            syn::Item::Trait(item) => Some(item.ident.to_string()),
            syn::Item::Const(item) => Some(item.ident.to_string()),
            syn::Item::Use(item) if matches!(item.vis, Visibility::Public(_)) => {
                let mut tree = &item.tree;
                while let syn::UseTree::Path(path) = tree {
                    tree = &path.tree;
                }
                let syn::UseTree::Name(name) = tree else {
                    panic!("explicit owner required")
                };
                Some(name.ident.to_string())
            }
            _ => None,
        })
        .collect();
    struct Caller<'a> {
        names: &'a BTreeSet<String>,
        file: &'a Path,
    }
    impl Caller<'_> {
        fn check(&self, path: &[String]) {
            if path.first().is_some_and(|name| name == "pvisor_overlaynet") {
                assert_eq!(
                    path.get(1).map(String::as_str),
                    Some("api"),
                    "{}: use api",
                    self.file.display()
                );
                if let Some(name) = path.get(2) {
                    assert!(
                        self.names.contains(name),
                        "{}: undeclared API item {name}",
                        self.file.display()
                    );
                }
            }
        }
        fn imports(&self, tree: &syn::UseTree, mut path: Vec<String>) {
            match tree {
                syn::UseTree::Path(item) => {
                    path.push(item.ident.to_string());
                    self.imports(&item.tree, path);
                }
                syn::UseTree::Group(group) => {
                    for item in &group.items {
                        self.imports(item, path.clone());
                    }
                }
                syn::UseTree::Name(item) => {
                    path.push(item.ident.to_string());
                    self.check(&path);
                }
                syn::UseTree::Rename(item) => {
                    path.push(item.ident.to_string());
                    self.check(&path);
                }
                syn::UseTree::Glob(_) => {
                    path.push("*".into());
                    self.check(&path);
                }
            }
        }
    }
    impl<'ast> Visit<'ast> for Caller<'_> {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            self.check(
                &path
                    .segments
                    .iter()
                    .map(|segment| segment.ident.to_string())
                    .collect::<Vec<_>>(),
            );
            visit::visit_path(self, path);
        }
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            self.imports(&item.tree, Vec::new());
        }
    }
    fn scan(dir: &Path, names: &BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, names);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).unwrap();
                if source.contains("pvisor_overlaynet::") {
                    Caller { names, file: &path }.visit_file(&syn::parse_file(&source).unwrap());
                }
            }
        }
    }
    let workspace = manifest.parent().unwrap().parent().unwrap();
    scan(&workspace.join("crates"), &names);
    scan(&workspace.join("guest/pvisor-init"), &names);
    scan(&workspace.join("apps"), &names);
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
        ("InterceptionCoverage", vec!["explicit_proxy", "vm_smoltcp"]),
        ("InterceptionObservation", vec!["snapshot"]),
        (
            "EgressControl",
            vec![
                "for_peer_network",
                "with_bandwidth_registry",
                "replace_policy",
            ],
        ),
        ("VmNetworkConfiguration", vec!["new", "guest_mac"]),
        (
            "VmNetworkRuntime",
            vec![
                "start_with_io",
                "start_with_tcp",
                "start_with_ports",
                "check",
                "shutdown",
            ],
        ),
        ("DownloadWait", vec!["waiting", "ready", "cancel"]),
        (
            "OverlaySink",
            vec![
                "request_context",
                "handle",
                "download_wait",
                "accepts",
                "observe",
            ],
        ),
        (
            "OverlayProxy",
            vec![
                "new",
                "with_resolved_address_policy",
                "with_interception_metrics",
                "with_bandwidth_registry",
                "into_router",
            ],
        ),
        (
            "ForwardingHeaders",
            vec![
                "skip_upstream_forward_header",
                "skip_response_header_after_reframing",
                "is_websocket_upgrade",
            ],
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
    assert_eq!(constants, ["ROUTER_IPV4", "GUEST_IPV4"]);
}
