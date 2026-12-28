#![cfg(unix)]
//! Bounded offline integration/chaos tests. One loopback server, <=2 clients,
//! 128 KiB payloads, no real credentials, external buckets, VMs or stress loops.
use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    time::Duration,
};

struct Fixture {
    _root: tempfile::TempDir,
    images: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let images = root.path().join("images");
        std::fs::create_dir(&images).unwrap();
        let store_root = images.join("store");
        let store = pvisor::docker::Store::open(store_root.clone()).unwrap();
        let context = root.path().join("context");
        std::fs::create_dir(&context).unwrap();
        std::fs::write(context.join("hello"), b"hello from repository").unwrap();
        std::fs::write(context.join("unused"), vec![17; 128 * 1024]).unwrap();
        let file = context.join("Dockerfile");
        std::fs::write(
            &file,
            "FROM scratch\nCOPY hello /hello\nCOPY unused /unused\n",
        )
        .unwrap();
        pvisor::docker::build::build(
            &store,
            &pvisor::docker::build::BuildOptions {
                context,
                file,
                tags: vec!["tiny:latest".into()],
                build_args: BTreeMap::new(),
                target: None,
                // Repository byte/metadata tests do not require CPU emulation.
                platform: None,
                pull: false,
                no_cache: false,
                cpus: 1,
                memory_mib: 128,
                network: false,
                timeout: Duration::from_secs(10),
                quiet: true,
                output: None,
            },
        )
        .unwrap();
        Self {
            _root: root,
            images,
        }
    }

    fn environment(
        &self,
        server: &Server,
        images: &Path,
        executable: impl AsRef<std::ffi::OsStr>,
    ) -> Command {
        let mut command = Command::new(executable);
        // Only synthetic credentials for the loopback S3 fixture.
        for (key, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("AWS_"))
        {
            command.env_remove(key);
        }
        command.envs([
            ("AWS_ACCESS_KEY_ID", "local-test-key"),
            ("AWS_SECRET_ACCESS_KEY", "local-test-secret"),
            ("AWS_DEFAULT_REGION", "us-east-1"),
            ("AWS_ENDPOINT", &server.url),
            ("AWS_ALLOW_HTTP", "true"),
            ("AWS_VIRTUAL_HOSTED_STYLE_REQUEST", "false"),
            ("AWS_EC2_METADATA_DISABLED", "true"),
        ]);
        // dirs::cache_dir uses HOME/Library/Caches on macOS, not XDG_CACHE_HOME.
        // Keep both platform paths private so prior verified bytes cannot bypass faults.
        command.env("HOME", images.join("home"));
        command
            .env("PVISOR_DOCKER_HOME", images.join("store"))
            .env_remove("PVISOR_IMAGE_STORE");
        command.env("XDG_CACHE_HOME", images.join("cache"));
        command.env("NO_PROXY", "127.0.0.1");
        command
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSL_CERT_DIR");
        command
    }

    fn pull(&self, server: &Server, images: &Path, source: &str) -> Command {
        let mut command = self.environment(server, images, env!("CARGO_BIN_EXE_pvisor"));
        command.args(["image", "pull", "tiny:latest", "--from", source]);
        command
    }

    fn reader(&self, server: &Server, images: &Path, cache_tag: &str) -> Command {
        let mut command = self.environment(server, images, std::env::current_exe().unwrap());
        command.args(["--exact", "repository_reader_child", "--ignored"]);
        command.env("HOME", images.join(cache_tag).join("home"));
        command.env("XDG_CACHE_HOME", images.join(cache_tag));
        command
    }

    fn publish_to(&self, server: &Server, destination: &str) -> Output {
        self.environment(server, &self.images, env!("CARGO_BIN_EXE_pvisor"))
            .args(["image", "publish", "tiny:latest", "--to", destination])
            .output()
            .unwrap()
    }
    fn publish(&self, server: &Server) -> Output {
        self.publish_to(server, "s3://images/releases")
    }
}

fn imported(images: &Path) -> pvisor::docker::Image {
    let mut images = pvisor::docker::Store::open(images.join("store"))
        .unwrap()
        .images()
        .unwrap();
    assert_eq!(images.len(), 1);
    images.pop().unwrap()
}

fn pull_ok(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Digest: sha256:")
    );
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    BusyOnce,
    Missing,
    Denied,
    WrongRange,
    IgnoreRange,
    Corrupt,
    Truncate,
    Redirect,
    FailUpload,
    LostWriteAck,
}

#[derive(Default)]
struct Data {
    objects: BTreeMap<String, Vec<u8>>,
    requests: Vec<(String, String, bool)>,
    fault: Option<(Fault, &'static str)>,
    injected: usize,
}

struct Server {
    url: String,
    data: Arc<Mutex<Data>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        self.task.take().unwrap().join().unwrap();
    }
}

impl Server {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let data = Arc::new(Mutex::new(Data::default()));
        let state = data.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let app = axum::Router::new()
                        .route("/{*key}", any(serve))
                        .with_state(state);
                    axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                        .with_graceful_shutdown(async {
                            let _ = stopped.await;
                        })
                        .await
                        .unwrap();
                });
        });
        Self {
            url,
            data,
            stop: Some(stop),
            task: Some(task),
        }
    }

    fn inject(&self, fault: Fault, suffix: &'static str) {
        let mut data = self.data.lock().unwrap();
        data.fault = Some((fault, suffix));
        data.injected = 0;
    }
}

async fn serve(State(state): State<Arc<Mutex<Data>>>, request: Request) -> Response {
    let method = request.method().to_string();
    let key = request.uri().path().trim_start_matches('/').to_string();
    let headers = request.headers().clone();
    let body = to_bytes(request.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let mut data = state.lock().unwrap();
    data.requests.push((
        method.clone(),
        key.clone(),
        headers.contains_key("authorization"),
    ));
    let fault = data
        .fault
        .filter(|(_, suffix)| {
            (key.ends_with(suffix) || key.contains(suffix))
                && (method == "GET"
                    || matches!(
                        data.fault,
                        Some((Fault::FailUpload | Fault::LostWriteAck, _))
                    ))
        })
        .map(|(fault, _)| fault);
    if fault.is_some() {
        data.injected += 1;
    }
    if let Some(Fault::BusyOnce) = fault {
        data.fault = None;
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("Retry-After", "0")],
            "busy",
        )
            .into_response();
    }
    if let Some(Fault::Missing) = fault {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(Fault::Denied) = fault {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(Fault::Redirect) = fault {
        return (
            StatusCode::FOUND,
            [("Location", "http://127.0.0.1:9/forbidden")],
        )
            .into_response();
    }
    if method == "PUT" {
        if let Some(Fault::FailUpload) = fault {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [("Retry-After", "0")],
                "busy",
            )
                .into_response();
        }
        if headers.get("if-none-match").is_some_and(|h| h == "*") && data.objects.contains_key(&key)
        {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
        if let Some(expected) = headers.get("if-match")
            && !data
                .objects
                .get(&key)
                .is_some_and(|bytes| expected == etag(bytes).as_str())
        {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
        data.objects.insert(key.clone(), body.to_vec());
        if let Some(Fault::LostWriteAck) = fault {
            data.fault = None;
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [("Retry-After", "0")],
                "lost acknowledgement",
            )
                .into_response();
        }
        return (StatusCode::OK, [("ETag", etag(&body))]).into_response();
    }
    let Some(value) = data.objects.get(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response_headers = HeaderMap::new();
    response_headers.insert("ETag", etag(value).parse().unwrap());
    response_headers.insert(
        "Last-Modified",
        "Wed, 01 Jan 2025 00:00:00 GMT".parse().unwrap(),
    );
    let (status, mut bytes) = if let Some(range) = headers
        .get("range")
        .filter(|_| !matches!(fault, Some(Fault::IgnoreRange)))
    {
        let (start, end) = range
            .to_str()
            .unwrap()
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        let start: usize = start.parse().unwrap();
        let end: usize = end.parse().unwrap();
        if end >= value.len() {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
        let reported = if matches!(fault, Some(Fault::WrongRange)) {
            start + 1
        } else {
            start
        };
        response_headers.insert(
            "Content-Range",
            format!("bytes {reported}-{end}/{}", value.len())
                .parse()
                .unwrap(),
        );
        (StatusCode::PARTIAL_CONTENT, value[start..=end].to_vec())
    } else {
        (StatusCode::OK, value.clone())
    };
    if matches!(fault, Some(Fault::Corrupt)) && !bytes.is_empty() {
        bytes[0] ^= 1;
    }
    if matches!(fault, Some(Fault::Truncate)) {
        response_headers.insert("Content-Length", bytes.len().to_string().parse().unwrap());
        let prefix = bytes[..bytes.len() / 2].to_vec();
        let stream = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from(prefix)),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "injected body reset",
            )),
        ]);
        return (status, response_headers, Body::from_stream(stream)).into_response();
    }
    (status, response_headers, bytes).into_response()
}

fn etag(bytes: &[u8]) -> String {
    format!(
        "\"{}\"",
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

fn success(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
#[ignore = "isolated subprocess helper invoked by repository integration tests"]
fn repository_reader_child() {
    let image = pvisor::docker::Store::discover()
        .unwrap()
        .images()
        .unwrap()
        .pop()
        .unwrap();
    let location = image.cache.repository.unwrap();
    let mut repositories = vec![location];
    repositories.extend(image.cache.mirrors);
    let client = pvisor::cache::CacheClient::from_repositories(&repositories).unwrap();
    let (_, bytes) = client
        .request(pvisor::cache::Request::Read {
            digest: image.cache.handle,
            path: b"hello".to_vec(),
            offset: 6,
            length: 4,
        })
        .unwrap();
    assert_eq!(bytes, b"from");
}

#[test]
fn s3_publication_http_mirror_and_signed_lazy_reads() {
    let fixture = Fixture::new();
    let server = Server::new();
    let published = success(fixture.publish(&server));
    let source = published["source"].as_str().unwrap();
    assert!(source.starts_with("s3://images/releases/"));
    assert_eq!(
        success(fixture.publish(&server))["source"],
        source,
        "idempotent publication"
    );
    assert!(!fixture.images.join(".ipfs").exists());
    let http = format!("{}/{}", server.url, source.strip_prefix("s3://").unwrap());
    let import_start = server.data.lock().unwrap().requests.len();
    for (name, repository) in [("s3-reader", source), ("http-reader", http.as_str())] {
        let images = fixture._root.path().join(name);
        pull_ok(&mut fixture.pull(&server, &images, repository));
        let installed = imported(&images);
        assert_eq!(installed.cache.repository.as_deref(), Some(repository));
        assert!(
            !installed.cache.location.exists(),
            "must not pull a complete local pool"
        );
        assert!(!images.join(".ipfs").exists());
        assert!(
            !fixture
                .pull(&server, &images, repository)
                .output()
                .unwrap()
                .status
                .success(),
            "never overwrite"
        );
    }
    let before_read = server.data.lock().unwrap().requests.len();
    for name in ["s3-reader", "http-reader"] {
        let output = fixture
            .reader(&server, &fixture._root.path().join(name), "read-cache")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let guard = server.data.lock().unwrap();
    let requests = &guard.requests;
    assert!(
        requests
            .iter()
            .filter(|(method, _, _)| method == "PUT")
            .all(|(_, _, signed)| *signed)
    );
    assert!(
        !requests[import_start..before_read]
            .iter()
            .any(|(method, key, _)| method == "GET" && key.contains("/data/")),
        "import may fetch metadata, never complete file contents"
    );
    let data_reads = requests[before_read..]
        .iter()
        .filter(|(method, key, _)| method == "GET" && key.contains("/data/blobs/"))
        .map(|(_, key, _)| key)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        data_reads.len(),
        1,
        "only the requested small-file blob is read"
    );
    assert!(
        guard
            .objects
            .keys()
            .filter(|key| key.contains("/data/blobs/"))
            .count()
            > 1,
        "fixture must contain additional unread data blobs"
    );
    assert!(
        requests[import_start..]
            .iter()
            .any(|(_, _, signed)| *signed),
        "S3 reader must authenticate"
    );
    assert!(
        requests[import_start..]
            .iter()
            .any(|(_, _, signed)| !signed),
        "HTTP reader must be anonymous"
    );
}

#[test]
#[cfg(target_arch = "x86_64")]
fn sandbox_pin_survives_ordinary_image_removal_without_rebuilding_or_retagging() {
    use pvisor::docker::Store;
    let root = tempfile::tempdir().unwrap();
    let docker = root.path().join("docker");
    let context = root.path().join("context");
    std::fs::create_dir(&context).unwrap();
    std::fs::write(context.join("payload"), b"local-only").unwrap();
    std::fs::write(
        context.join("Dockerfile"),
        "FROM scratch\nCOPY payload /payload\nENV EXAMPLE=value\nENTRYPOINT [\"/original\"]\nCMD [\"original-arg\"]\n",
    ).unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pvisor"));
        cmd.current_dir(root.path())
            .env("PVISOR_DOCKER_HOME", &docker)
            .env_remove("PVISOR_IMAGE_STORE")
            .env("PVISOR_DAEMON_HOME", root.path().join("daemon"))
            .env("HOME", root.path());
        cmd
    };
    let tag = "127.0.0.1:1/local:offline";
    let built = cli()
        .args(["build", "-t", tag])
        .arg(&context)
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");
    let catalog = docker.join("images.json");
    let original = std::fs::read(&catalog).unwrap();
    let records: Vec<pvisor::docker::Image> = serde_json::from_slice(&original).unwrap();
    let source = records.iter().find(|image| image.reference == tag).unwrap();
    let local = Store::open(docker.clone()).unwrap();
    assert!(
        local
            .pin_local_image("127.0.0.1:1/missing:offline")
            .is_err()
    );
    let (image, lease) = local.pin_local_image(tag).unwrap();
    for image in [&image, &local.pin_local_image(tag).unwrap().0] {
        assert_eq!(image.id, source.id);
        assert_eq!(image.digest, source.digest);
        assert_eq!(image.cache.handle, source.cache.handle);
        assert_eq!(image.cache.location, source.cache.location);
        assert_eq!(image.entrypoint, ["/original"]);
        assert_eq!(image.cmd, ["original-arg"]);
        assert_eq!(image.env["EXAMPLE"], "value");
    }
    assert_eq!(std::fs::read(catalog).unwrap(), original);
    assert!(!root.path().join("daemon").exists());
    assert_eq!(local.pool_usage().unwrap().revisions, 1);
    let removed = cli().args(["image", "rm", tag]).output().unwrap();
    assert!(removed.status.success(), "{removed:?}");
    let pruned = cli()
        .args(["image", "prune", "--all", "--force"])
        .output()
        .unwrap();
    assert!(pruned.status.success(), "{pruned:?}");
    let destination = root.path().join("export");
    local.export_image_pool(&image, &destination).unwrap();
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    image.pin_generation(first).unwrap();
    image.pin_generation(second).unwrap();
    drop(lease);
    let prune = || {
        local
            .prune_images(&pvisor::docker::PoolPruneOptions {
                all: true,
                ..Default::default()
            })
            .unwrap()
            .removed_revisions
    };
    assert_eq!(prune(), 0);
    image.release_generation(first).unwrap();
    image.release_generation(first).unwrap();
    assert_eq!(prune(), 0);
    image.release_generation(second).unwrap();
    assert_eq!(prune(), 1);
}

#[test]
fn failed_refresh_preserves_the_ordinary_binding() {
    let fixture = Fixture::new();
    let server = Server::new();
    let published = success(fixture.publish(&server));
    let source = published["source"].as_str().unwrap();
    let images = fixture._root.path().join("receiver");
    pull_ok(&mut fixture.pull(&server, &images, source));
    let path = images.join("store/images.json");
    let before = std::fs::read(&path).unwrap();
    server.inject(Fault::Corrupt, "image.json");
    assert!(
        !fixture
            .pull(&server, &images, source)
            .arg("--refresh")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(server.data.lock().unwrap().injected > 0);
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn chaos_publication_failure_and_lost_ack_reconcile_without_partial_visibility() {
    let fixture = Fixture::new();
    let server = Server::new();
    server.inject(Fault::FailUpload, "format.json");
    assert!(!fixture.publish(&server).status.success());
    assert!(
        !server
            .data
            .lock()
            .unwrap()
            .objects
            .keys()
            .any(|key| key.ends_with("/image.json"))
    );
    assert!(!fixture.images.join(".distribution/tiny.json").exists());
    server.inject(Fault::LostWriteAck, "image.json");
    let publication = success(fixture.publish(&server));
    assert!(
        publication["image_handle"]
            .as_str()
            .unwrap()
            .starts_with("pvisor-image-pack:v1:")
    );
    assert!(!fixture.images.join(".distribution/tiny.json").exists());
    assert!(server.data.lock().unwrap().injected > 0);
}

#[test]
fn filesystem_export_can_be_served_by_an_ordinary_static_mirror() {
    let fixture = Fixture::new();
    let server = Server::new();
    let destination = format!("file://{}", fixture._root.path().join("mirror").display());
    let result = success(fixture.publish_to(&server, &destination));
    let root = PathBuf::from(
        result["source"]
            .as_str()
            .unwrap()
            .strip_prefix("file://")
            .unwrap(),
    );
    fn mirror(root: &Path, dir: &Path, data: &mut Data) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                mirror(root, &path, data);
            } else {
                data.objects.insert(
                    format!("cdn/{}", path.strip_prefix(root).unwrap().display()),
                    std::fs::read(path).unwrap(),
                );
            }
        }
    }
    mirror(&root, &root, &mut server.data.lock().unwrap());
    let images = fixture._root.path().join("mirror-reader");
    pull_ok(&mut fixture.pull(&server, &images, &format!("{}/cdn", server.url)));
    let output = fixture
        .reader(&server, &images, "mirror-cache")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!fixture.images.join(".ipfs").exists());
}

#[test]
fn chaos_import_faults_fail_closed_and_recover_without_poisoning_cache() {
    let fixture = Fixture::new();
    let server = Server::new();
    let published = success(fixture.publish(&server));
    let source = published["source"].as_str().unwrap();
    let http = format!("{}/{}", server.url, source.strip_prefix("s3://").unwrap());
    // Fixed fault inventory, not an unbounded randomized load generator.
    for (round, (fault, suffix)) in [
        (Fault::Missing, "COMMIT.json"),
        (Fault::Denied, "COMMIT.json"),
        (Fault::WrongRange, "index.bin"),
        (Fault::IgnoreRange, "index.bin"),
        (Fault::Corrupt, "root.bin"),
        (Fault::Corrupt, "image.json"),
        (Fault::Truncate, "index.bin"),
        (Fault::Redirect, "COMMIT.json"),
    ]
    .into_iter()
    .enumerate()
    {
        let images = fixture._root.path().join(format!("fault-{round}"));
        server.inject(fault, suffix);
        let output = fixture.pull(&server, &images, &http).output().unwrap();
        assert!(!output.status.success(), "{fault:?} unexpectedly accepted");
        assert!(
            server.data.lock().unwrap().injected > 0,
            "fault did not reach transport"
        );
        assert!(
            !images.join("store/images.json").exists(),
            "failed import became visible"
        );
        server.data.lock().unwrap().fault = None;
        pull_ok(&mut fixture.pull(&server, &images, &http));
    }
    let images = fixture._root.path().join("transient");
    server.inject(Fault::BusyOnce, "COMMIT.json");
    pull_ok(&mut fixture.pull(&server, &images, &http));
}

#[test]
fn chaos_file_content_faults_are_verified_and_recover_for_both_transports() {
    let fixture = Fixture::new();
    let server = Server::new();
    let published = success(fixture.publish(&server));
    let s3 = published["source"].as_str().unwrap();
    let http = format!("{}/{}", server.url, s3.strip_prefix("s3://").unwrap());
    for (transport, source) in [("http", http.as_str()), ("s3", s3)] {
        let images = fixture._root.path().join(transport);
        pull_ok(&mut fixture.pull(&server, &images, source));
        for (round, fault) in [
            Fault::Corrupt,
            Fault::WrongRange,
            Fault::Truncate,
            Fault::Denied,
        ]
        .into_iter()
        .enumerate()
        {
            let cache = format!("isolated-{round}");
            server.inject(fault, "data/blobs/");
            let output = fixture.reader(&server, &images, &cache).output().unwrap();
            assert!(!output.status.success(), "{transport} accepted {fault:?}");
            assert!(server.data.lock().unwrap().injected > 0);
            server.data.lock().unwrap().fault = None;
            let output = fixture.reader(&server, &images, &cache).output().unwrap();
            assert!(
                output.status.success(),
                "{transport} did not recover: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

/// Explicit special runner: stdlib Python TLS/Range server and OpenSSL create an
/// ephemeral self-signed certificate. No disabled validation or committed keys.
#[test]
#[ignore = "requires python3 and openssl; run explicitly with nextest"]
fn https_repository_checks_certificates_and_reads_ranges() {
    use std::io::BufRead;
    let fixture = Fixture::new();
    let server = Server::new();
    let published = success(fixture.publish(&server));
    let source = published["source"]
        .as_str()
        .unwrap()
        .strip_prefix("s3://")
        .unwrap();
    let web = fixture._root.path().join("web");
    for (key, bytes) in &server.data.lock().unwrap().objects {
        let path = web.join(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let cert = fixture._root.path().join("test-ca.pem");
    let key = fixture._root.path().join("test-key.pem");
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ed25519",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-days",
            "1",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let script = r#"
import http.server, pathlib, ssl, sys, urllib.parse
root = pathlib.Path(sys.argv[1]).resolve()
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        path = (root / urllib.parse.unquote(self.path).lstrip('/')).resolve()
        if not path.is_relative_to(root) or not path.is_file():
            self.send_error(404); return
        data = path.read_bytes()
        start, end = 0, len(data) - 1
        partial = self.headers.get('Range')
        if partial:
            start, end = map(int, partial.removeprefix('bytes=').split('-'))
            if start < 0 or end >= len(data):
                self.send_error(416); return
        self.send_response(206 if partial else 200)
        self.send_header('Content-Length', str(end - start + 1))
        if partial: self.send_header('Content-Range', f'bytes {start}-{end}/{len(data)}')
        self.end_headers()
        self.wfile.write(data[start:end+1])
server = http.server.HTTPServer(('127.0.0.1', 0), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[2], sys.argv[3])
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_port, flush=True)
server.serve_forever()
"#;
    let mut child = Command::new("python3")
        .args(["-u", "-c", script])
        .arg(&web)
        .arg(&cert)
        .arg(&key)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    struct Process(std::process::Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _process = Process(child);
    let (send, receive) = std::sync::mpsc::channel();
    let readiness = std::thread::spawn(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .unwrap();
        let _ = send.send(line);
    });
    let port: u16 = receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .trim()
        .parse()
        .expect("TLS server did not publish a valid port");
    readiness.join().unwrap();
    let location = format!("https://127.0.0.1:{port}/{source}");
    let images = fixture._root.path().join("tls-reader");
    assert!(
        !fixture
            .pull(&server, &images, &location)
            .output()
            .unwrap()
            .status
            .success(),
        "untrusted CA accepted"
    );
    assert!(!images.join("store/images.json").exists());
    let mismatch = fixture._root.path().join("tls-hostname");
    let rejected = fixture
        .pull(
            &server,
            &mismatch,
            &location.replace("127.0.0.1", "localhost"),
        )
        .env("SSL_CERT_FILE", &cert)
        .output()
        .unwrap();
    assert!(
        !rejected.status.success(),
        "hostname verification was bypassed"
    );
    assert!(!mismatch.join("store/images.json").exists());
    pull_ok(
        fixture
            .pull(&server, &images, &location)
            .env("SSL_CERT_FILE", &cert),
    );
    let output = fixture
        .reader(&server, &images, "tls-cache")
        .env("SSL_CERT_FILE", &cert)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
