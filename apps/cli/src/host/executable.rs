use super::uid;
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    sync::OnceLock,
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Executable {
    pub(super) path: PathBuf,
    device: u64,
    inode: u64,
    pub(super) digest: String,
}
// Only metadata sampled around a successful content hash is reusable. In
// particular, dev/ino alone misses in-place builds and preserved mtimes.
#[derive(Debug, PartialEq, Eq)]
struct ImageIdentity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
    uid: u32,
    gid: u32,
}
impl ImageIdentity {
    fn of(m: &fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
        }
    }
}
struct RunningImage {
    digest: String,
    identity: ImageIdentity,
    // Pin the verified inode for the lifetime of the cached identity.
    _file: File,
}
fn hash_file(mut file: impl Read) -> anyhow::Result<String> {
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().to_hex().to_string())
}
fn running_image() -> anyhow::Result<&'static RunningImage> {
    static IMAGE: OnceLock<RunningImage> = OnceLock::new();
    if let Some(image) = IMAGE.get() {
        return Ok(image);
    }
    #[cfg(target_os = "linux")]
    let file = File::open("/proc/self/exe")?;
    #[cfg(not(target_os = "linux"))]
    let file = File::open(std::env::current_exe()?)?;
    #[cfg(target_os = "macos")]
    let file = {
        let mut file = file;
        super::macho::attest(&mut file)?;
        file
    };
    let mut file = file;
    let identity = ImageIdentity::of(&file.metadata()?);
    let digest = hash_file(&mut file)?;
    ensure!(
        identity == ImageIdentity::of(&file.metadata()?),
        "running executable changed during content verification"
    );
    let _ = IMAGE.set(RunningImage {
        digest,
        identity,
        _file: file,
    });
    IMAGE.get().context("running image is not initialized")
}
pub(super) fn running_digest() -> anyhow::Result<String> {
    Ok(running_image()?.digest.clone())
}
fn verified_digest(
    file: &mut File,
    image: &RunningImage,
    before: ImageIdentity,
) -> anyhow::Result<String> {
    let digest = if before == image.identity {
        image.digest.clone()
    } else {
        file.rewind()?;
        hash_file(&mut *file)?
    };
    ensure!(
        before == ImageIdentity::of(&file.metadata()?),
        "owner executable changed during content verification"
    );
    Ok(digest)
}
pub(super) fn verified_executable() -> anyhow::Result<Executable> {
    let path = fs::canonicalize(std::env::current_exe()?)?;
    let m = fs::symlink_metadata(&path)?;
    let executable = Executable {
        path,
        device: m.dev(),
        inode: m.ino(),
        digest: running_digest()?,
    };
    validate_executable(&executable)?;
    Ok(executable)
}
fn validate_executable(executable: &Executable) -> anyhow::Result<()> {
    for parent in executable.path.ancestors().skip(1) {
        let m = fs::symlink_metadata(parent)?;
        #[cfg(target_os = "linux")]
        let sticky_bit = libc::S_ISVTX;
        // Darwin's mode_t is u16, while MetadataExt::mode() returns u32.
        #[cfg(not(target_os = "linux"))]
        let sticky_bit = libc::S_ISVTX as u32;
        let sticky_root = m.uid() == 0 && m.mode() & sticky_bit != 0;
        ensure!(
            m.is_dir() && [0, uid()].contains(&m.uid()) && (m.mode() & 0o022 == 0 || sticky_root),
            "unsafe owner executable ancestor {} (owner uid {}, mode {:04o}) for {}. \
             Expected a directory owned by uid {} or root, not writable by group/others \
             except for root-owned sticky directories. Check `command -v pvisor` and \
             `id -u`. If root appears as uid 65534, check the sandbox UID mapping. \
             Use a trusted installation path; do not loosen system directory permissions.",
            parent.display(),
            m.uid(),
            m.mode() & 0o7777,
            executable.path.display(),
            uid()
        );
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&executable.path)?;
    let m = file.metadata()?;
    ensure!(
        executable.path.is_absolute()
            && fs::canonicalize(&executable.path)? == executable.path
            && m.is_file()
            && [0, uid()].contains(&m.uid())
            && m.mode() & 0o022 == 0
            && m.mode() & 0o111 != 0
            && m.dev() == executable.device
            && m.ino() == executable.inode,
        "owner executable ownership/identity mismatch"
    );
    ensure!(
        verified_digest(&mut file, running_image()?, ImageIdentity::of(&m))? == executable.digest,
        "owner executable content changed, including an in-place build"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_image_reuses_hash_but_detects_in_place_and_inode_changes() {
        use std::io::Seek;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image");
        fs::write(&path, b"before").unwrap();
        let file = File::open(&path).unwrap();
        let metadata = file.metadata().unwrap();
        let image = RunningImage {
            digest: hash_file(File::open(&path).unwrap()).unwrap(),
            identity: ImageIdentity::of(&metadata),
            _file: file,
        };
        let mut unchanged = File::open(&path).unwrap();
        let before = ImageIdentity::of(&unchanged.metadata().unwrap());
        assert_eq!(
            verified_digest(&mut unchanged, &image, before).unwrap(),
            image.digest
        );
        assert_eq!(
            unchanged.stream_position().unwrap(),
            0,
            "cache hit read file contents"
        );

        // Same inode, size and restored mtime: ctime must still invalidate the
        // verified identity. Do not trust a timestamp/size-only cache.
        fs::write(&path, b"after!").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
            .unwrap();
        let mut changed = File::open(&path).unwrap();
        assert_eq!(changed.metadata().unwrap().ino(), image.identity.inode);
        let before = ImageIdentity::of(&changed.metadata().unwrap());
        assert_ne!(
            verified_digest(&mut changed, &image, before).unwrap(),
            image.digest
        );

        fs::remove_file(&path).unwrap();
        fs::write(&path, b"before").unwrap();
        let mut replaced = File::open(&path).unwrap();
        assert_ne!(replaced.metadata().unwrap().ino(), image.identity.inode);
        let before = ImageIdentity::of(&replaced.metadata().unwrap());
        assert_eq!(
            verified_digest(&mut replaced, &image, before).unwrap(),
            image.digest
        );
        assert_eq!(
            replaced.stream_position().unwrap(),
            6,
            "replacement was not hashed"
        );
    }
}
