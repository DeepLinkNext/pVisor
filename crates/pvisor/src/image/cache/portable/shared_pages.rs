//! Read-only descriptors for authenticated image chunks owned by a local cache service.
use super::super::{
    Metrics,
    protocol::{read_frame, write_frame},
    server::{ConnectionPermit, ensure_same_user},
};
use super::{MAX_READ, PortableCache, frames::Flights, verified_pages::MAX_SLOTS};
use anyhow::{Context, ensure};
use fs2::FileExt as _;
use lru::LruCache;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    num::NonZeroUsize,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicUsize},
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize, Hash, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ChunkRequest {
    image: String,
    path: Vec<u8>,
    offset: u64,
}

pub(in crate::image::cache) fn socket_path(root: &Path) -> PathBuf {
    root.join("verified-image-pages.sock")
}

struct Pages {
    cache: Arc<PortableCache>,
    files: Mutex<LruCache<ChunkRequest, Arc<File>>>,
    misses: Flights,
    metrics: Arc<Metrics>,
}

impl Pages {
    fn open(&self, request: ChunkRequest) -> anyhow::Result<Arc<File>> {
        ensure!(
            request.offset.is_multiple_of(u64::from(MAX_READ)),
            "unaligned image block"
        );
        if let Some(file) = self.files.lock().unwrap().get(&request).cloned() {
            self.metrics.observe_verified_block(true);
            return Ok(file);
        }
        let key = serde_json::to_string(&request)?;
        let owner = self.misses.acquire(&key)?;
        let _miss = owner.lock().unwrap();
        if let Some(file) = self.files.lock().unwrap().get(&request).cloned() {
            self.metrics.observe_verified_block(true);
            return Ok(file);
        }
        let (bytes, _) =
            self.cache
                .read_verified(&request.image, &request.path, request.offset, MAX_READ)?;
        ensure!(!bytes.is_empty(), "empty image block");
        let temporary = tempfile::NamedTempFile::new()?;
        let file = Arc::new(File::open(temporary.path())?);
        let (mut writer, name) = temporary.into_parts();
        name.close()?;
        writer.write_all(&bytes)?;
        drop(writer);
        self.files.lock().unwrap().put(request, file.clone());
        self.metrics.observe_verified_block(false);
        Ok(file)
    }
}

pub(in crate::image::cache) fn start(
    path: &Path,
    cache: Arc<PortableCache>,
    active: Arc<AtomicUsize>,
    metrics: Arc<Metrics>,
) -> anyhow::Result<()> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("sock.lock"))?;
    lock.try_lock_exclusive()
        .context("image page service already running")?;
    match fs::symlink_metadata(path) {
        Ok(attr) => {
            ensure!(
                attr.file_type().is_socket(),
                "image page path is not a socket"
            );
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let mut files = LruCache::unbounded();
    files.resize(NonZeroUsize::new(MAX_SLOTS).unwrap());
    let pages = Arc::new(Pages {
        cache,
        files: Mutex::new(files),
        misses: Flights::default(),
        metrics,
    });
    thread::Builder::new()
        .name("image-pages".into())
        .spawn(move || {
            let _lock = lock;
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let Ok(permit) = ConnectionPermit::acquire(&active) else {
                    continue;
                };
                let pages = pages.clone();
                let _ = thread::Builder::new()
                    .name("image-page".into())
                    .spawn(move || {
                        let _permit = permit;
                        if let Err(error) = grant(stream, &pages) {
                            tracing::debug!("image page request failed: {error:#}");
                        }
                    });
            }
        })?;
    Ok(())
}

fn grant(mut stream: UnixStream, pages: &Pages) -> anyhow::Result<()> {
    ensure_same_user(&stream)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let request = read_frame(&mut stream)?;
    let file = pages.open(request)?;
    write_frame(&mut stream, &file.metadata()?.len())?;
    crate::ram_backing::ipc::send_mapping_fd(&stream, file.as_raw_fd())?;
    Ok(())
}

pub(in crate::image::cache) struct SharedReader {
    socket: PathBuf,
    files: Mutex<LruCache<(u64, u64), Arc<File>>>,
}

impl SharedReader {
    pub(in crate::image::cache) fn discover(pool: &Path) -> Option<Self> {
        use crate::image::store::LocalStore;

        if pool.file_name()? != LocalStore::POOL_DIR
            || std::env::var_os(super::super::SERVER_ENV).as_deref() == Some("off".as_ref())
        {
            return None;
        }
        let socket = socket_path(pool.parent()?);
        if !fs::symlink_metadata(&socket).ok()?.file_type().is_socket() {
            return None;
        }
        let mut files = LruCache::unbounded();
        files.resize(NonZeroUsize::new(MAX_SLOTS).unwrap());
        Some(Self {
            socket,
            files: Mutex::new(files),
        })
    }

    pub(in crate::image::cache) fn read(
        &self,
        image: &str,
        object: super::super::backend::ContentObject<'_>,
        offset: u64,
        length: usize,
        sink: &mut dyn Write,
    ) -> io::Result<Option<usize>> {
        let block_size = u64::from(MAX_READ);
        let base = offset / block_size * block_size;
        let len = (object.size - base).min(block_size);
        let key = (object.inode, base);
        let file = self.files.lock().unwrap().get(&key).cloned();
        let file = match file {
            Some(file) => file,
            None => {
                let Ok(file) = self.open(image, object.path, base, len) else {
                    return Ok(None);
                };
                let file = Arc::new(file);
                self.files.lock().unwrap().put(key, file.clone());
                file
            }
        };
        let start = offset - base;
        let count = length.min((len - start) as usize);
        let mut bytes = vec![0; count];
        if file.read_exact_at(&mut bytes, start).is_err() {
            self.files.lock().unwrap().pop(&key);
            return Ok(None);
        }
        sink.write_all(&bytes)?;
        Ok(Some(count))
    }

    fn open(&self, image: &str, path: &[u8], offset: u64, expected: u64) -> anyhow::Result<File> {
        let mut stream = UnixStream::connect(&self.socket)?;
        ensure_same_user(&stream)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        write_frame(
            &mut stream,
            &ChunkRequest {
                image: image.to_owned(),
                path: path.to_owned(),
                offset,
            },
        )?;
        let length = read_frame::<u64>(&mut stream)?;
        ensure!(length == expected, "shared image block size changed");
        let fd = crate::ram_backing::ipc::receive_mapping_fd(&mut stream, TIMEOUT)?;
        let file = File::from(fd);
        let attr = file.metadata()?;
        ensure!(
            attr.is_file() && attr.len() == length,
            "invalid shared image block"
        );
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn independent_peers_receive_the_same_verified_read_only_block() {
        let (_temp, cache, store, image) = super::super::tests::fixture();
        let (canonical, _) = crate::image::oci::cache_reference("example:test").unwrap();
        cache.publish(&store, &image, "amd64", &canonical).unwrap();
        let handle = super::super::tests::read_handle(&cache);
        let metrics = Arc::new(Metrics::new());
        let pages = Pages {
            cache: Arc::new(cache),
            files: Mutex::new(LruCache::new(NonZeroUsize::new(2).unwrap())),
            misses: Flights::default(),
            metrics: metrics.clone(),
        };
        let request = ChunkRequest {
            image: handle,
            path: b"large".to_vec(),
            offset: u64::from(MAX_READ),
        };
        let mut files = Vec::new();
        for _ in 0..2 {
            let (mut client, server) = UnixStream::pair().unwrap();
            write_frame(&mut client, &request).unwrap();
            grant(server, &pages).unwrap();
            assert_eq!(read_frame::<u64>(&mut client).unwrap(), u64::from(MAX_READ));
            let fd = crate::ram_backing::ipc::receive_mapping_fd(&mut client, TIMEOUT).unwrap();
            let mut file = File::from(fd);
            let mut bytes = [0; 16];
            file.read_exact_at(&mut bytes, 512).unwrap();
            assert_eq!(bytes, [42; 16]);
            assert!(file.write(&[1]).is_err());
            files.push(file.metadata().unwrap());
        }
        assert_eq!(files[0].nlink(), 0);
        assert_eq!(
            (files[0].dev(), files[0].ino()),
            (files[1].dev(), files[1].ino())
        );
        let observed: serde_json::Value = serde_json::from_str(&metrics.snapshot()).unwrap();
        assert_eq!(observed["verified_block_loads"], 1);
        assert_eq!(observed["verified_block_hits"], 1);
    }
}
