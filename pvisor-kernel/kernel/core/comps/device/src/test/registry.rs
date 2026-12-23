// SPDX-License-Identifier: MPL-2.0

//! Registry initialization tests.

use ostd::prelude::ktest;

use super::utils;

#[ktest]
fn system_cpu_lists_are_read_only() {
    crate::init_for_ktest();
    let cpu = utils::lookup("/devices/system/cpu")
        .unwrap()
        .cast_to_node()
        .unwrap();
    let attrs = cpu.node_attrs();
    let expected = match ostd::cpu::all_cpus().count() {
        1 => alloc::string::String::from("0\n"),
        n => alloc::format!("0-{}\n", n - 1),
    };
    for name in ["possible", "present", "online"] {
        let perms = attrs.get(name).unwrap().perms();
        assert!(perms.can_read() && !perms.can_write());
        assert_eq!(cpu.show_attr(name).unwrap(), expected);
    }
    assert!(cpu.show_attr("unknown").is_err());
}

#[ktest]
fn roots_exist() {
    crate::init_for_ktest();

    for path in [
        "/devices",
        "/devices/virtual",
        "/bus",
        "/class",
        "/dev/char",
        "/dev/block",
    ] {
        assert!(utils::lookup(path).is_some(), "{path} missing");
    }
}
