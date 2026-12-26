//! Checked absence and projection ownership through the existing public service.
use pvisor_overlay_core::{
    FileAccessPolicy, OverlayCore, PathFingerprint,
    backend::{self, BackendAttachment, FileAttr, ReadOnlyBackend},
    load_preimages,
    service::FilesystemService,
};
use std::{
    fs, io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct MissingBackend(Arc<AtomicUsize>, i32);
impl ReadOnlyBackend for MissingBackend {
    fn prepare_metadata(&self, _: &Path) -> io::Result<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(io::Error::from_raw_os_error(self.1))
    }
    fn prepare_directory(&self, _: &Path) -> io::Result<()> {
        self.prepare_metadata(Path::new(""))
    }
    fn attributes(&self, _: &Path) -> io::Result<FileAttr> {
        self.prepare_metadata(Path::new(""))?;
        unreachable!()
    }
    fn read_at(&self, _: &Path, _: u64, _: u32) -> io::Result<Vec<u8>> {
        self.prepare_metadata(Path::new(""))?;
        unreachable!()
    }
    fn materialize_file(&self, _: &Path) -> io::Result<()> {
        self.prepare_metadata(Path::new(""))
    }
    fn materialize_tree(&self, _: &Path) -> io::Result<()> {
        self.prepare_metadata(Path::new(""))
    }
}

#[test]
fn namespace_operations_preserve_lower_errors_without_publishing_upper_changes() {
    use pvisor_overlay_core::{LayerMutability, OverlayLayout};
    type Operation = fn(&OverlayCore) -> io::Result<()>;
    let operations: &[(&str, Operation)] = &[
        ("create", |core| {
            core.create_file(Path::new("target"), 0o600, libc::O_WRONLY)
                .map(drop)
        }),
        ("mkdir", |core| core.create_dir(Path::new("target"), 0o700)),
        ("symlink", |core| {
            core.create_symlink(Path::new("target"), Path::new("source"))
        }),
        ("mknod", |core| {
            core.create_node(
                Path::new("target"),
                backend::FileType::NamedPipe.mode() | 0o600,
                0,
            )
        }),
        ("remove", |core| core.remove(Path::new("target"), false)),
        ("rename", |core| {
            core.rename(Path::new("source"), Path::new("target"), false)
        }),
        ("prepare rename", |core| {
            core.prepare_rename_copy_up(Path::new("source"), Path::new("target"), false, false)
                .map(drop)
        }),
        ("link", |core| {
            core.hard_link(Path::new("source"), Path::new("target"))
        }),
    ];
    for declaration in [LayerMutability::Mutable, LayerMutability::Immutable] {
        for errno in [libc::EIO, libc::EACCES] {
            for (name, operation) in operations {
                let temp = tempfile::tempdir().unwrap();
                let lower = temp.path().join("lower");
                fs::create_dir(&lower).unwrap();
                let lower = lower.canonicalize().unwrap();
                fs::write(lower.join("target"), b"original lower").unwrap();
                let upper = temp.path().join("upper");
                let core = OverlayCore::new_for_layout(
                    OverlayLayout::new(vec![lower.clone()], lower.clone())
                        .unwrap()
                        .with_lower_mutability(vec![declaration])
                        .unwrap(),
                    upper.clone(),
                    None,
                    vec![],
                    None,
                )
                .unwrap();
                fs::write(upper.join("source"), b"source").unwrap();
                let names = || {
                    let mut names: Vec<_> = fs::read_dir(&upper)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name())
                        .collect();
                    names.sort();
                    names
                };
                let before = names();
                let _attachment = BackendAttachment::new(
                    &lower,
                    Arc::new(MissingBackend(Arc::new(AtomicUsize::new(0)), errno)),
                )
                .unwrap();
                assert_eq!(
                    operation(&core).unwrap_err().raw_os_error(),
                    Some(errno),
                    "{name}: {declaration:?}"
                );
                assert_eq!(names(), before, "{name} published upper changes");
                assert_eq!(fs::read(upper.join("source")).unwrap(), b"source");
                assert_eq!(fs::read(lower.join("target")).unwrap(), b"original lower");
            }
        }
    }
}

#[test]
fn copied_source_survives_lower_probe_failure_and_reopen_before_retry() {
    let source = Path::new("source");
    let destination = Path::new("destination");
    for rename in [false, true] {
        for errno in [libc::EIO, libc::EACCES] {
            let temp = tempfile::tempdir().unwrap();
            let lower = temp.path().join("lower");
            fs::create_dir(&lower).unwrap();
            let lower = lower.canonicalize().unwrap();
            let upper = temp.path().join("upper");
            fs::write(lower.join(source), b"original").unwrap();
            fs::create_dir(&upper).unwrap();
            fs::copy(lower.join(source), upper.join(source)).unwrap();
            fs::write(upper.join(source), b"edited").unwrap();
            fs::write(upper.join(destination), b"keep").unwrap();
            let open = || {
                OverlayCore::open_existing(vec![lower.clone()], upper.clone(), None, vec![], None)
                    .unwrap()
            };
            let core = open();
            let operation = |core: &OverlayCore| {
                if rename {
                    core.rename(source, destination, false)
                } else {
                    core.remove(source, false)
                }
            };
            let attachment = BackendAttachment::new(
                &lower,
                Arc::new(MissingBackend(Arc::new(AtomicUsize::new(0)), errno)),
            )
            .unwrap();
            assert_eq!(operation(&core).unwrap_err().raw_os_error(), Some(errno));
            drop(attachment);
            drop(core);
            let core = open();
            let resolved = core.resolve_checked(source).unwrap().unwrap();
            assert_eq!(fs::read(resolved.path).unwrap(), b"edited");
            assert_eq!(fs::read(upper.join(destination)).unwrap(), b"keep");
            assert!(!upper.join(".wh.source").exists());
            operation(&core).unwrap();
            drop(core);
            assert!(open().resolve_checked(source).unwrap().is_none());
            assert!(upper.join(".wh.source").is_file());
            assert_eq!(fs::read(lower.join(source)).unwrap(), b"original");
            if rename {
                assert_eq!(fs::read(upper.join(destination)).unwrap(), b"edited");
            }
        }
    }
}

#[test]
fn failed_whiteout_creation_leaves_copied_file_intact() {
    let temp = tempfile::tempdir().unwrap();
    let lower = temp.path().join("lower");
    fs::create_dir(&lower).unwrap();
    let name = "x".repeat(255);
    let source = Path::new(&name);
    fs::write(lower.join(source), b"original").unwrap();
    let upper = temp.path().join("upper");
    fs::create_dir(&upper).unwrap();
    let copied = upper.join(source);
    fs::write(&copied, b"edited").unwrap();
    let core = OverlayCore::open_existing(vec![lower], upper, None, vec![], None).unwrap();
    assert_eq!(
        core.remove(source, false).unwrap_err().raw_os_error(),
        Some(libc::ENAMETOOLONG)
    );
    assert_eq!(fs::read(copied).unwrap(), b"edited");
}

#[test]
fn checked_missing_result_publishes_absence_and_keeps_the_old_error_contract() {
    let temp = tempfile::tempdir().unwrap();
    let lower = temp.path().join("lower");
    fs::create_dir_all(lower.join("dir")).unwrap();
    fs::write(lower.join("dir/file"), b"original").unwrap();
    let journal = temp.path().join("journal");
    let service = FilesystemService::new(
        OverlayCore::new_with_exclusions_and_preimages(
            vec![lower],
            temp.path().join("upper"),
            None,
            vec![],
            Some(journal.clone()),
        )
        .unwrap(),
    );
    let positive = service
        .metadata_for_backing_lookup_optional(Path::new("dir/file"))
        .unwrap()
        .unwrap();
    let ordinary = service
        .metadata_for_backing_lookup(Path::new("dir/file"))
        .unwrap();
    assert_eq!(positive.entry.metadata.len(), 8);
    assert_eq!(positive.parents, ordinary.parents);
    assert!(
        service
            .metadata_for_backing_lookup_optional(Path::new("dir/missing"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        service
            .metadata_for_backing_lookup(Path::new("dir/missing"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOENT)
    );
    let observations = load_preimages(&journal).unwrap();
    assert!(
        observations
            .iter()
            .any(|entry| entry.relative_path() == Path::new("dir/missing")
                && entry.state == PathFingerprint::Absent)
    );
    fs::remove_dir_all(&journal).unwrap();
    fs::write(&journal, b"not a directory").unwrap();
    let optional_error = service
        .metadata_for_backing_lookup_optional(Path::new("other"))
        .unwrap_err();
    let ordinary_error = service
        .metadata_for_backing_lookup(Path::new("other"))
        .unwrap_err();
    assert_eq!(optional_error.raw_os_error(), ordinary_error.raw_os_error());
    assert!(optional_error.raw_os_error().is_some());
}

#[test]
fn excluded_denied_and_backend_enoent_remain_errors_instead_of_checked_absence() {
    let temp = tempfile::tempdir().unwrap();
    let lower = temp.path().join("lower");
    fs::create_dir(&lower).unwrap();
    let lower = lower.canonicalize().unwrap();
    let service = FilesystemService::new(
        OverlayCore::new_with_exclusions_and_preimages(
            vec![lower.clone()],
            temp.path().join("upper"),
            None,
            vec!["hidden".into()],
            None,
        )
        .unwrap(),
    )
    .with_access_policy(&FileAccessPolicy::new(vec!["denied".into()], vec![]).unwrap());
    for (path, errno) in [("hidden", libc::ENOENT), ("denied", libc::EACCES)] {
        assert_eq!(
            service
                .metadata_for_backing_lookup_optional(Path::new(path))
                .unwrap_err()
                .raw_os_error(),
            Some(errno)
        );
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let attachment = BackendAttachment::new(
        &lower,
        Arc::new(MissingBackend(calls.clone(), libc::ENOENT)),
    )
    .unwrap();
    // The existing resolver interprets backend NotFound as a missing physical
    // candidate. This is observed absence, not a permanent remote guarantee.
    assert!(
        service
            .metadata_for_backing_lookup_optional(Path::new("missing"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        service
            .metadata_for_backing_lookup(Path::new("missing"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOENT)
    );
    assert!(calls.load(Ordering::Relaxed) > 0);
    drop(attachment);
    for errno in [libc::EIO, libc::EACCES] {
        let _attachment =
            BackendAttachment::new(&lower, Arc::new(MissingBackend(calls.clone(), errno))).unwrap();
        assert_eq!(
            service
                .metadata_for_backing_lookup_optional(Path::new("missing"))
                .unwrap_err()
                .raw_os_error(),
            Some(errno)
        );
        assert_eq!(
            service
                .metadata_for_backing_lookup(Path::new("missing"))
                .unwrap_err()
                .raw_os_error(),
            Some(errno)
        );
    }
}

#[test]
fn projection_overlap_query_is_scoped_readonly_and_does_not_materialize_missing_names() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("projection")).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let attachment = BackendAttachment::new(
        &root.join("projection"),
        Arc::new(MissingBackend(calls.clone(), libc::ENOENT)),
    )
    .unwrap();
    assert!(backend::attachment_overlaps(&root).unwrap());
    assert!(backend::attachment_overlaps(&root.join("projection/missing/child")).unwrap());
    assert!(!backend::attachment_overlaps(&root.join("sibling")).unwrap());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        backend::attachment_overlaps(Path::new("relative"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    drop(attachment);
    assert!(!backend::attachment_overlaps(&root).unwrap());
}

#[test]
fn exclusive_namespace_validation_rejects_journal_aliases_without_enabling_a_cache() {
    let temp = tempfile::tempdir().unwrap();
    let lower = temp.path().join("lower");
    fs::create_dir(&lower).unwrap();
    let upper = temp.path().join("upper");
    let service = FilesystemService::new(
        OverlayCore::new_with_exclusions_and_preimages(
            vec![lower],
            upper.clone(),
            None,
            vec![],
            Some(upper.join("journal")),
        )
        .unwrap(),
    );
    assert_eq!(
        service
            .validate_exclusive_upper_namespace()
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(!service.exclusive_upper_absence_cache_enabled());
}
