#[path = "../../../tests/api_boundary.rs"]
mod boundary;

#[test]
fn only_api_is_exported_and_it_contains_declarations() {
    boundary::check_root(None);
    boundary::check_api(&["crate::store::Store"]);
    boundary::check_adapters(None, |_, _| {});
}
