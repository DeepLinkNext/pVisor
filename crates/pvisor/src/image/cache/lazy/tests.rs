use super::*;
#[cfg(target_os = "linux")]
use crate::image::cache::{MAX_READ, backend::tests::fixture};
use std::sync::atomic::Ordering;
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a working host FUSE installation"]
fn native_mount_reads_lazily_and_unmounts() {
    use std::io::Read;
    let (temp, server, client, digest) = fixture();
    let filesystem =
        RemoteFs::new(client, digest, temp.path().join("client"), None, false).unwrap();
    let mount = mount(filesystem, temp.path()).unwrap();
    assert_eq!(
        fs::metadata(mount.path.join("large")).unwrap().len(),
        3 * MAX_READ as u64
    );
    assert_eq!(server.reads.load(Ordering::Relaxed), 0);
    assert_eq!(
        fs::read_link(mount.path.join("alias")).unwrap(),
        Path::new("large")
    );
    let mut file = std::fs::File::open(mount.path.join("large")).unwrap();
    let mut bytes = [0u8; 16];
    file.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [42; 16]);
    assert!(server.reads.load(Ordering::Relaxed) < 3);
    drop(file);
    let path = mount.path.clone();
    drop(mount);
    assert!(!path.exists());
}

#[test]
fn old_prepared_responses_default_to_rpc_without_metadata_capability_probe() {
    let (temp, server, client, handle, pages) =
        crate::image::cache::backend::tests::portable_fixture(false);
    let digest = format!("sha256:{}", "c".repeat(64));
    let response = serde_json::json!({
        "status": "prepared", "image_handle": handle,
        "metadata_generation": "legacy", "digest": digest,
        "architecture": architecture(), "env": {}, "entrypoint": [], "cmd": []
    });
    let response: Response = serde_json::from_value(response).unwrap();
    let (_, source) = prepare_remote(
        client,
        response,
        super::super::progress::Downloads::default(),
        None,
    )
    .unwrap();
    assert!(!source.metadata_pages);
    assert_eq!(server.reads.load(Ordering::Relaxed), 0);
    assert_eq!(pages.load(Ordering::Relaxed), 0);
    drop(source);
    drop(temp);
}

#[test]
fn a_retired_handle_cannot_fall_back_to_opaque_socket_reads() {
    let root = tempfile::tempdir().unwrap();
    let client = CacheClient::new(
        format!("unix://{}", root.path().join("absent").display()),
        None,
    )
    .unwrap();
    let handle = format!(
        "pvisor-v2:{}:linux-amd64:{}",
        "a".repeat(64),
        "b".repeat(64)
    );
    let result = client.request(CacheRequest::Stat {
        digest: handle.clone(),
        path: vec![],
    });
    assert!(result.unwrap_err().to_string().contains("Lazy Image V2"));
    let response = serde_json::from_value(serde_json::json!({
        "status": "prepared", "image_handle": handle,
        "metadata_generation": "legacy", "digest": format!("sha256:{}", "b".repeat(64)),
        "architecture": architecture(), "env": {}, "entrypoint": [], "cmd": []
    }))
    .unwrap();
    let result = prepare_remote(
        client,
        response,
        super::super::progress::Downloads::default(),
        None,
    );
    assert!(result.err().unwrap().to_string().contains("Image Pack V1"));
}
