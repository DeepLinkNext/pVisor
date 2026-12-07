//! Decode the kernel mount table for the final guest-to-host writeback barrier.
use std::{ffi::OsString, io, os::unix::ffi::OsStringExt, path::PathBuf};

pub(crate) fn skip_wal_sync(cmdline: &str) -> bool {
    cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .find_map(|arg| arg.strip_prefix("pvisor_wal_stage="))
        .is_some_and(|value| {
            value.split_once(',').is_some_and(|(baseline, generation)| {
                baseline.parse::<u64>().is_ok() && generation.parse::<u64>().is_ok()
            })
        })
}

pub(crate) fn writeback_mounts(bytes: &[u8], skip_volatile_wal: bool) -> io::Result<Vec<PathBuf>> {
    if bytes.len() > 1 << 20 {
        return Err(io::Error::other("guest mount table exceeds 1 MiB"));
    }
    let mut paths = Vec::new();
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let fields: Vec<_> = line
            .split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty())
            .collect();
        if fields.len() != 6 {
            return Err(io::Error::other("invalid guest mount record"));
        }
        let root_overlay = fields[1] == b"/" && fields[2] == b"overlay";
        let virtiofs =
            fields[2] == b"virtiofs" && !(skip_volatile_wal && fields[0] == b"pvisor-wal-stage");
        if !root_overlay && !virtiofs {
            continue;
        }
        let mut path = Vec::new();
        let mut rest = fields[1];
        while let Some((&byte, tail)) = rest.split_first() {
            if byte == b'\\' {
                let decoded = match tail.get(..3) {
                    Some(b"040") => b' ',
                    Some(b"011") => b'\t',
                    Some(b"012") => b'\n',
                    Some(b"134") => b'\\',
                    _ => return Err(io::Error::other("invalid guest mount escape")),
                };
                path.push(decoded);
                rest = &tail[3..];
            } else {
                if byte == 0 {
                    return Err(io::Error::other("NUL in guest mount path"));
                }
                path.push(byte);
                rest = tail;
            }
        }
        let path = PathBuf::from(OsString::from_vec(path));
        if !path.is_absolute() {
            return Err(io::Error::other("relative guest mount path"));
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_all_virtiofs_mounts_and_decodes_paths() {
        let paths = writeback_mounts(b"root / virtiofs rw 0 0\nproc /proc proc rw 0 0\nwork /a\\040b\\134c virtiofs rw 0 0\nwork /a\\040b\\134c virtiofs rw 0 0\nraw /x\xff virtiofs rw 0 0\n", false).unwrap();
        assert_eq!(
            paths,
            [
                PathBuf::from("/"),
                PathBuf::from("/a b\\c"),
                PathBuf::from(OsString::from_vec(b"/x\xff".to_vec()))
            ]
        );
    }

    #[test]
    fn syncs_an_overlay_root_and_its_independently_mounted_volume() {
        let mounts =
            b"overlay / overlay rw 0 0\nvol /work virtiofs rw 0 0\ntmp /tmp overlay rw 0 0\n";
        assert_eq!(
            writeback_mounts(mounts, false).unwrap(),
            [PathBuf::from("/"), PathBuf::from("/work")]
        );
    }

    #[test]
    fn rejects_malformed_or_unbounded_tables() {
        for line in [
            b"root / virtiofs\n".as_slice(),
            b"root relative virtiofs rw 0 0\n",
            b"root /a\\777 virtiofs rw 0 0\n",
            b"root /a\0 virtiofs rw 0 0\n",
        ] {
            assert!(writeback_mounts(line, false).is_err());
        }
        assert!(writeback_mounts(&vec![b' '; (1 << 20) + 1], false).is_err());
    }

    #[test]
    fn skips_only_the_immediate_wal_stage_at_exit() {
        let table = b"root / virtiofs rw 0 0\npvisor-wal-stage /stage virtiofs rw 0 0\nother /work virtiofs rw 0 0\n";
        for args in [
            "",
            "pvisor_wal_stage=bad",
            "pvisor_wal_stage=41,31,checkpoint",
            "pvisor_wal_stage=41,31,checkpoint pvisor_wal_stage=41,31",
            "root=/dev/root -- pvisor_wal_stage=1,2",
        ] {
            assert_eq!(
                writeback_mounts(table, skip_wal_sync(args)).unwrap().len(),
                3
            );
        }
        let paths = writeback_mounts(
            table,
            skip_wal_sync("root=/dev/root pvisor_wal_stage=41,31 --"),
        )
        .unwrap();
        assert_eq!(paths, [PathBuf::from("/"), PathBuf::from("/work")]);
    }
}
