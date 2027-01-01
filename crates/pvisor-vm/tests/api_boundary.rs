//! Cross-platform API and implementation boundary guards. No hypervisor is required.
use pvisor_vm::api::{
    self, SnapshotControl, VmBuilder, VmConfig, VmConfiguration, VmControl, VmRuntime,
};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;
use syn::visit::Visit;

#[path = "../../../tests/api_boundary.rs"]
mod boundary;

#[test]
fn api_is_unconditional_and_contains_no_implementation() {
    boundary::check_root(Some("runtime_modules.rs"));
    boundary::check_api(&[
        "crate::control_handles::{FrozenMachine, VmmHandle}",
        "pvisor_core::guest_kernel::{GuestKernel, VmShape}",
    ]);
}

#[test]
fn concrete_owners_implement_the_declared_contracts() {
    fn config<T: VmConfiguration + VmRuntime>() {}
    fn control<
        T: VmControl
            + api::VmOffload
            + SnapshotControl
            + api::ColdRamControl
            + api::RamDedupControl
            + api::VcpuObservationControl,
    >() {
    }
    fn frozen<T: api::SnapshotCapture + api::FrozenMemory>() {}
    fn snapshot<T: api::SnapshotState>() {}
    fn restore<T: api::RestoreState>() {}
    fn ram<T: api::RamAccess>() {}
    config::<VmBuilder>();
    control::<api::VmmHandle>();
    frozen::<api::FrozenMachine<'_>>();
    snapshot::<api::MachineSnapshot>();
    restore::<api::MachineRestore>();
    ram::<api::RamBlock>();
    fn platform<T: api::RuntimeSupport>() {}
    platform::<api::VmPlatform>();
    let _object_safe: Option<&dyn VmControl> = None;
    let _dedup_object_safe: Option<&dyn api::RamDedupControl> = None;
    let _observation_object_safe: Option<&dyn api::VcpuObservationControl> = None;
    assert!(VmBuilder::from_config(VmConfig {
        shape: api::VmShape {
            cpus: 0,
            memory_mib: 128
        },
        kernel: api::GuestKernel::Linux,
    })
    .is_err());
    assert!(VmBuilder::from_config(VmConfig {
        shape: api::VmShape {
            cpus: 1,
            memory_mib: 0
        },
        kernel: api::GuestKernel::Linux,
    })
    .is_err());
}

#[test]
fn explicit_configuration_keeps_kernel_and_shape_together() {
    let config = VmConfig::default();
    assert_eq!(config.kernel, api::GuestKernel::Linux);
    assert_eq!((config.shape.cpus, config.shape.memory_mib), (2, 512));
    let wire = serde_json::json!({"shape":{"cpus":1,"memory_mib":256},"kernel":"rust-native"});
    let native: VmConfig = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(native).unwrap(), wire);
    assert_eq!(native.kernel, api::GuestKernel::RustNative);
    use api::RuntimeSupport;
    assert!(api::VmPlatform::bundled_firmware_path(native.kernel)
        .unwrap()
        .is_none());
}

#[test]
fn private_adapters_do_not_define_public_inherent_methods() {
    boundary::check_adapters(Some(private_backend_impl), |_, _| {});
}

fn api_types() -> BTreeSet<String> {
    // Opaque owners may be re-exported instead of declared in api.rs.
    struct Exports(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Exports {
        fn visit_use_name(&mut self, name: &'ast syn::UseName) {
            self.0.insert(name.ident.to_string());
        }
    }

    let api = syn::parse_file(include_str!("../src/api.rs")).unwrap();
    let mut exports = Exports(BTreeSet::new());
    for item in api.items {
        let ident = match item {
            syn::Item::Struct(item) => item.ident,
            syn::Item::Enum(item) => item.ident,
            syn::Item::Type(item) => item.ident,
            syn::Item::Use(item) if matches!(item.vis, syn::Visibility::Public(_)) => {
                exports.visit_use_tree(&item.tree);
                continue;
            }
            _ => continue,
        };
        exports.0.insert(ident.to_string());
    }
    exports.0
}

fn private_backend_impl(path: &Path, item: &syn::ItemImpl) -> bool {
    let syn::Type::Path(ty) = &*item.self_ty else {
        return false;
    };
    if ty.path.segments.len() != 1 {
        return false;
    }
    let name = ty.path.segments[0].ident.to_string();
    // The Unix backend Builder<B> is not the API's VmBuilder.
    if path == Path::new("builder.rs") {
        return name == "Builder";
    }
    // These backend records share names with distinct types declared in api.rs.
    if (path == Path::new("vmm/ram.rs") && name == "RamBlock")
        || (path == Path::new("vmm/snapshot.rs") && name == "MachineRestore")
    {
        return true;
    }
    static API_TYPES: LazyLock<BTreeSet<String>> = LazyLock::new(api_types);
    let backend_path = path.strip_prefix("windows").unwrap_or(path);
    let imported = [
        "arch", "arch_gen", "cpuid", "devices", "hvf", "kernel", "polly", "smbios", "utils", "vmm",
    ]
    .iter()
    .any(|backend| backend_path.starts_with(backend));
    imported && !API_TYPES.contains(&name)
}

#[test]
fn private_backend_exceptions_do_not_cover_api_owners_or_new_adapters() {
    for (path, owner, allowed) in [
        ("builder.rs", "Builder<B>", true),
        ("builder.rs", "VmBuilder", false),
        ("windows/builder.rs", "Builder", false),
        ("windows/vmm/new.rs", "Device", true),
        ("vmm/ram.rs", "RamBlock", true),
        ("vmm/ram.rs", "api::RamBlock", false),
        ("vmm/ram.rs", "VmmHandle", false),
        ("windows/vmm/new.rs", "FrozenMachine<'_>", false),
        ("control_handles.rs", "VmmHandle", false),
        ("windows/new.rs", "Owner", false),
    ] {
        let item = syn::parse_str(&format!("impl {owner} {{ pub fn bypass() {{}} }}")).unwrap();
        assert_eq!(
            private_backend_impl(Path::new(path), &item),
            allowed,
            "{path}: {owner}"
        );
    }
}
