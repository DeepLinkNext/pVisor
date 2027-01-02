// SPDX-License-Identifier: MPL-2.0

use super::{support::page, *};
use std::{
    fs::File,
    io::{Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt},
};

pub(super) fn register(s: &mut Suite) {
    s.contract("sysfs/cpu/masks", Scope::Portable, || {
        let count = fs::read_to_string("/proc/cpuinfo")?
            .lines()
            .filter(|line| line.starts_with("processor"))
            .count();
        ensure!(count > 0);
        let mask = if count == 1 {
            "0\n".into()
        } else {
            format!("0-{}\n", count - 1)
        };
        for name in ["possible", "online", "present"] {
            ensure!(fs::read_to_string(format!("/sys/devices/system/cpu/{name}"))? == mask);
        }
        Ok(())
    });
    const PATH: &str = "/sys/class/mem/null/dev";
    s.case("sysfs/mem.null.dev/stat", [page(), page(), 0], || {
        let m = File::open(PATH)?.metadata()?;
        Ok(json!([m.len(), m.blksize(), m.blocks()]))
    });
    s.case("sysfs/mem.null.dev/seek-end", page(), || {
        Ok(json!(File::open(PATH)?.seek(SeekFrom::End(0))?))
    });
    s.case("sysfs/mem.null.dev/pread", b"1:3\n", || {
        let mut buf = [0; 8];
        let n = File::open(PATH)?.read_at(&mut buf, 0)?;
        Ok(json!(&buf[..n]))
    });
}
