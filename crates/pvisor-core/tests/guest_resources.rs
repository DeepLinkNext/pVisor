use proptest::prelude::*;
use pvisor_core::{
    guest_kernel::{GuestKernel, VmShape},
    parse_container_memory_mib as memory,
};

proptest! {
    #[test]
    fn container_units_agree(mib in 16..=u32::MAX) {
        for size in [format!("{mib}m"), format!("{mib}MB"), format!("{mib}MiB"),
                     format!("{}kIb", u64::from(mib) << 10),
                     format!("{}b", u64::from(mib) << 20)] {
            prop_assert_eq!(memory(&size).unwrap(), mib);
        }
    }
}

#[test]
fn memory_boundaries_are_checked_after_rounding() {
    assert_eq!(memory("15728641").unwrap(), 16);
    assert_eq!(memory("1GiB").unwrap(), 1024);
    for size in [
        "",
        "-16m",
        "15728640",
        "1.5g",
        "16mi",
        "4294967296m",
        "18446744073709551615g",
    ] {
        assert!(memory(size).is_err(), "{size}");
    }
}

#[test]
fn runner_and_node_select_the_same_kernel() {
    for kernel in [GuestKernel::Linux, GuestKernel::RustNative] {
        let name = kernel.as_env();
        assert_eq!(GuestKernel::parse(Some(name.as_ref())).unwrap(), kernel);
        assert_eq!(serde_json::to_value(kernel).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<GuestKernel>(name.into()).unwrap(),
            kernel
        );
    }
    assert_eq!(GuestKernel::parse(None).unwrap(), GuestKernel::Linux);
    for value in ["", "native", "Linux"] {
        assert_eq!(
            GuestKernel::parse(Some(value.as_ref())).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn native_shape_limits_are_inclusive() {
    let native = GuestKernel::RustNative;
    let (max, minimum) = if cfg!(target_arch = "x86_64") {
        (64, 96)
    } else {
        (1, 256)
    };
    native
        .validate_shape(VmShape {
            cpus: max,
            memory_mib: minimum,
        })
        .unwrap();
    for (cpus, mib) in [(0, minimum), (max + 1, minimum), (max, minimum - 1)] {
        assert_eq!(
            native
                .validate_shape(VmShape {
                    cpus,
                    memory_mib: mib
                })
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::Unsupported
        );
        GuestKernel::Linux
            .validate_shape(VmShape {
                cpus,
                memory_mib: mib,
            })
            .unwrap();
    }
}
