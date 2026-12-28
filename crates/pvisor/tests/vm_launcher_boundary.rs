//! The Unix runtime's VMM entry point must own sandbox installation.
use std::{fs, path::Path};

#[test]
fn only_the_launcher_can_enter_the_vmm() {
    fn check(dir: &Path, launcher: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                check(&path, launcher);
            } else if path.extension().is_some_and(|ext| ext == "rs") && path != launcher {
                let source = fs::read_to_string(&path).unwrap();
                assert!(
                    !source.contains("VmRuntime"),
                    "VM entry outside launcher: {}",
                    path.display()
                );
                assert!(
                    !source.contains("VmBuilder"),
                    "VM construction outside launcher: {}",
                    path.display()
                );
                assert_eq!(
                    source.matches("VmNetwork::start_with_io(").count(),
                    usize::from(path.ends_with("runtime/drivers.rs")),
                    "VM network startup must belong to VmNetworkAttachment: {}",
                    path.display()
                );
            }
        }
    }

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let launcher = src.join("executor/vm/launcher.rs");
    let source = fs::read_to_string(&launcher).unwrap();
    assert_eq!(source.matches("VmBuilder::from_config(").count(), 1);
    assert_eq!(source.matches("restrict_vm_runner(").count(), 1);
    check(&src, &launcher);
}
