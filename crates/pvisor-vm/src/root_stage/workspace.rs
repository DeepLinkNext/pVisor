//! Replay an isolated RNGK upper directly into a versioned publication.
use super::*;
use crate::api::{StageCommit, StageContent, StageNode, StageRequest};

const MAX_DATA: usize = 32 << 20;
const MAX_OBJECTS: u64 = 16_384;
pub(super) const MAX_STREAM: u64 = 64 << 20;
// Bound repeated full-upper publication, including hardlink fan-out.
const MAX_PUBLICATION_BYTES: usize = 256 << 20;

struct PublishedFile {
    barrier: usize,
    path: PathBuf,
    size: usize,
}

struct Node {
    mode: u32,
    owner: (u32, u32),
    mtime: Duration,
    data: Vec<u8>,
    high_water: usize,
    extent: Option<PublishedFile>,
}

impl Node {
    fn size(&self) -> usize {
        self.extent.as_ref().map_or(self.data.len(), |e| e.size)
    }

    fn materialize(&mut self, publish: &mut StageCommit, size: usize) -> io::Result<()> {
        if let Some(e) = self.extent.take() {
            if size != 0 {
                publish(StageRequest::Restore {
                    barrier: e.barrier,
                    path: &e.path,
                    data: &mut self.data,
                })?;
                if self.data.len() != e.size {
                    return Err(invalid("wrong restored workspace length"));
                }
            }
        }
        self.data
            .try_reserve_exact(size.saturating_sub(self.data.len()))
            .map_err(io::Error::other)?;
        self.data.resize(size, 0);
        Ok(())
    }
}

pub(super) struct Workspace {
    view: Namespace,
    nodes: BTreeMap<u64, Node>,
    barrier: usize,
    end: usize,
    allocated: usize,
    remaining: usize,
    publish: StageCommit,
    failed: bool,
}

impl RootStage {
    pub(crate) fn bind_workspace(&mut self, publish: StageCommit) -> io::Result<()> {
        let (base, generation) = self.session_ids();
        // WalStage imports the two empty seed directories in byte order.
        let view = Namespace::new(
            base,
            generation,
            vec![1, 2, 3],
            vec![(1, b"upper".to_vec(), 1), (1, b"work".to_vec(), 2)],
            131_072,
        )
        .map_err(|_| invalid("invalid workspace seed"))?;
        let mut nodes = BTreeMap::new();
        for id in [1, 2] {
            let meta =
                std::fs::metadata(self.template.scratch.path().join("wal").join(if id == 1 {
                    "upper"
                } else {
                    "work"
                }))?;
            nodes.insert(
                id,
                Node {
                    mode: meta.mode(),
                    owner: (meta.uid(), meta.gid()),
                    mtime: meta
                        .modified()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(io::Error::other)?,
                    data: Vec::new(),
                    high_water: 0,
                    extent: None,
                },
            );
        }
        self.workspace = Some(std::sync::Mutex::new(Workspace {
            view,
            nodes,
            barrier: 0,
            end: 0,
            allocated: 0,
            remaining: MAX_PUBLICATION_BYTES,
            publish,
            failed: false,
        }));
        Ok(())
    }

    pub(crate) fn stream_limit(&self) -> u64 {
        if self.workspace.is_some() {
            MAX_STREAM
        } else {
            u64::MAX
        }
    }
}

impl Workspace {
    pub(super) fn commit(&mut self, file: &File, staged: u64) -> io::Result<u64> {
        if self.failed {
            return Err(invalid("workspace publication failed"));
        }
        self.failed = true;
        let end = published_end(file, self.end)?;
        if end as u64 > staged.min(MAX_STREAM) {
            return Err(invalid("workspace WAL outside staging budget"));
        }
        if end != self.end {
            let mut cursor = self.end;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?;
            read_frames(
                &mut cursor,
                end,
                |buf, at| read_staged_wal(file, 0, at as u64, buf),
                |frame, _| {
                    replay_prefix(&mut self.view, frame, &mut 0)
                        .map_err(|e| invalid(format!("workspace WAL: {e:?}")))?;
                    let record = self
                        .view
                        .drain_records()
                        .next()
                        .ok_or_else(|| invalid("empty workspace record"))?;
                    self.apply(&record, now)
                },
            )?;
            if self.view.lookup(1, b"upper") != Ok(Some(1))
                || self.view.lookup(1, b"work") != Ok(Some(2))
                || self.view.entries(1).count() != 2
            {
                return Err(invalid("workspace seed replaced"));
            }
            self.checkpoint()?;
            self.end = end;
        }
        self.failed = false;
        Ok(end as u64)
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        let names = snapshot(&self.view, &self.nodes)?;
        for (path, id, _) in &names {
            let node = self.nodes.get_mut(id).unwrap();
            let attrs = self
                .view
                .file_xattrs(*id)
                .into_iter()
                .flatten()
                .map(|(k, v)| 4 + k.len() + v.len())
                .sum::<usize>();
            // An inode moved through work/ may have skipped a publication.
            if node
                .extent
                .as_ref()
                .is_some_and(|e| e.barrier + 1 != self.barrier)
            {
                node.materialize(&mut self.publish, node.size())?;
            }
            // Reused extents publish only a source path, not another payload.
            let content = node
                .extent
                .as_ref()
                .map_or(node.data.len(), |e| e.path.as_os_str().len());
            self.remaining = self
                .remaining
                .checked_sub(512 + path.as_os_str().len() + content + attrs)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOSPC))?;
        }
        let entries: Vec<_> = names
            .into_iter()
            .map(|(path, object, opaque)| {
                let node = &self.nodes[&object];
                let data = match &node.extent {
                    Some(e) => StageContent::Previous {
                        path: &e.path,
                        size: e.size,
                    },
                    _ => StageContent::Bytes(&node.data),
                };
                StageNode {
                    path,
                    object,
                    opaque,
                    mode: node.mode,
                    owner: node.owner,
                    mtime: node.mtime,
                    xattrs: self.view.file_xattrs(object),
                    data,
                }
            })
            .collect();
        (self.publish)(StageRequest::Publish(&entries))?;
        let published: Vec<_> = entries
            .into_iter()
            .filter(|n| n.mode & 0o170000 == 0o100000)
            .map(|n| (n.object, n.path))
            .collect();
        for (id, path) in published {
            let node = self.nodes.get_mut(&id).unwrap();
            let size = node.size();
            node.data = Vec::new();
            node.extent = (size != 0).then_some(PublishedFile {
                barrier: self.barrier,
                path,
                size,
            });
        }
        self.barrier += 1;
        Ok(())
    }

    fn apply(&mut self, record: &Record, now: Duration) -> io::Result<()> {
        use Operation::*;
        if self.view.next_object() > MAX_OBJECTS + 1 {
            return Err(invalid("workspace object limit"));
        }
        if record.result() == Outcome::NoChange {
            return Ok(());
        }
        // Directory IDs are one greater than their object IDs. Apply in WAL
        // order so a later explicit SetTimes wins over namespace changes.
        let mut touch = |directory: u64| -> io::Result<()> {
            self.object(directory - 1)?.mtime = now;
            Ok(())
        };
        match record.operation() {
            Create { directory, .. }
            | Mkdir { directory, .. }
            | Rmdir { directory, .. }
            | Socket { directory, .. }
            | Fifo { directory, .. }
            | Symlink { directory, .. }
            | Whiteout { directory, .. }
            | Link { directory, .. }
            | Unlink { directory, .. } => touch(*directory)?,
            Rename {
                from_directory,
                to_directory,
                ..
            }
            | Exchange {
                from_directory,
                to_directory,
                ..
            } => {
                touch(*from_directory)?;
                touch(*to_directory)?;
            }
            _ => {}
        }
        let node = |mode, owner, data| Node {
            mode,
            owner,
            mtime: now,
            high_water: 0,
            extent: None,
            data,
        };
        let mut insert = |mode, owner, data| {
            let Outcome::Created(id) = record.result() else {
                return Err(invalid("missing workspace object"));
            };
            self.nodes.insert(id, node(mode, owner, data));
            Ok(())
        };
        match record.operation() {
            Create { mode, owner, .. } => insert(
                0o100000 | u32::from(*mode),
                owner.unwrap_or_default(),
                vec![],
            )?,
            Mkdir { mode, owner, .. } => insert(
                0o040000 | u32::from(*mode),
                owner.unwrap_or_default(),
                vec![],
            )?,
            Symlink { owner, target, .. } => {
                if target.len() > MAX_DATA - self.allocated {
                    return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                }
                self.allocated += target.len();
                insert(0o120777, *owner, target.as_bytes().to_vec())?;
            }
            Whiteout { .. } => insert(0, (0, 0), vec![])?,
            Rename {
                whiteout: Some(id), ..
            } => {
                self.nodes.insert(*id, node(0, (0, 0), vec![]));
            }
            Resize { object, size } => self.resize(*object, *size, now)?,
            Write {
                object,
                offset,
                data,
            } => {
                let end = offset
                    .checked_add(data.len() as u64)
                    .ok_or_else(|| invalid("workspace write overflow"))?;
                let size = self
                    .nodes
                    .get(object)
                    .ok_or_else(|| invalid("unknown workspace file"))?
                    .size() as u64;
                self.resize(*object, size.max(end), now)?;
                self.object(*object)?.data[*offset as usize..end as usize].copy_from_slice(data);
            }
            SetAttrs {
                object,
                mode,
                uid,
                gid,
            } => {
                let n = self.object(*object)?;
                n.mode = (n.mode & 0o170000) | u32::from(*mode);
                n.owner = (*uid, *gid);
            }
            Chmod { object, mode } => {
                let n = self.object(*object)?;
                n.mode = (n.mode & 0o170000) | u32::from(*mode);
            }
            SetTimes { object, mtime, .. } => self.object(*object)?.mtime = *mtime,
            Socket { mode, owner, .. } => insert(0o140000 | u32::from(*mode), *owner, vec![])?,
            Fifo { mode, owner, .. } => insert(0o010000 | u32::from(*mode), *owner, vec![])?,
            // The decoder owns names, links and the current attributes per object.
            FileXattr { .. }
            | DirectoryXattr { .. }
            | Exchange { .. }
            | Link { .. }
            | Rename { .. }
            | Unlink { .. }
            | Rmdir { .. }
            | PrivateData { .. } => {}
        }
        Ok(())
    }

    fn object(&mut self, id: u64) -> io::Result<&mut Node> {
        self.nodes
            .get_mut(&id)
            .ok_or_else(|| invalid("unknown workspace inode"))
    }

    fn resize(&mut self, id: u64, size: u64, now: Duration) -> io::Result<()> {
        let size = usize::try_from(size).map_err(io::Error::other)?;
        let n = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| invalid("unknown workspace file"))?;
        // Charge the high-water allocation including unlinked and truncated files.
        if size > n.high_water {
            let extra = size - n.high_water;
            if extra > MAX_DATA - self.allocated {
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
            self.allocated += extra;
            n.high_water = size;
        }
        n.materialize(&mut self.publish, size)?;
        n.mtime = now;
        Ok(())
    }
}

fn snapshot(
    view: &Namespace,
    nodes: &BTreeMap<u64, Node>,
) -> io::Result<Vec<(PathBuf, u64, bool)>> {
    let mut entries = Vec::new();
    let mut pending = vec![(PathBuf::new(), 1u64)];
    let mut paths = 0usize;
    while let Some((path, object)) = pending.pop() {
        let node = nodes
            .get(&object)
            .ok_or_else(|| invalid("unresolved workspace inode"))?;
        let mut opaque = false;
        if node.mode & 0o170000 == 0o040000 {
            let directory = object + 1;
            opaque = view
                .directory_xattrs(directory)
                .any(|(name, v)| name == b"user.overlay.opaque" && v == b"y");
            for (name, child) in view.entries(directory) {
                let name = OsStr::from_bytes(name);
                pvisor_overlay_core::OverlayCore::validate_name(name)?;
                let child_path = path.join(name);
                paths += child_path.as_os_str().len();
                if child_path.as_os_str().len() > 4095
                    || paths > 4 << 20
                    || pending.len() + entries.len() >= 65535
                {
                    return Err(invalid("workspace namespace budget"));
                }
                pending.push((child_path, child));
            }
        }
        entries.push((path, object, opaque));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root_stage::tests::root_fixture;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[rstest::rstest]
    fn checkpoint_reuses_renamed_data_and_restores_only_dirty_objects() -> io::Result<()> {
        let (_owner, mut stage, mut writer) = root_fixture(false)?;
        let mut round = 0;
        stage.bind_workspace(Box::new(move |request| {
            let nodes = match request {
                StageRequest::Publish(nodes) => nodes,
                StageRequest::Restore {
                    barrier,
                    path,
                    data,
                } => {
                    assert_eq!(path, Path::new("b"));
                    *data = match barrier {
                        2 => b"abcd".to_vec(),
                        3 => b"aXcd".to_vec(),
                        _ => panic!("unexpected restore"),
                    };
                    return Ok(());
                }
            };
            round += 1;
            let file = &nodes[1];
            let value = file
                .xattrs
                .and_then(|attrs| attrs.get(b"user.binary".as_slice()));
            assert_eq!(
                value.map(Vec::as_slice),
                (round == 2).then_some(&[0, 255][..])
            );
            match round {
                1 => assert_eq!(file.data, StageContent::Bytes(b"abcd")),
                2 => {
                    assert_eq!(file.path, Path::new("b"));
                    assert_eq!(
                        file.data,
                        StageContent::Previous {
                            path: Path::new("a"),
                            size: 4
                        }
                    );
                }
                3 => assert_eq!(
                    file.data,
                    StageContent::Previous {
                        path: Path::new("b"),
                        size: 4
                    }
                ),
                4 => assert_eq!(file.data, StageContent::Bytes(b"aXcd")),
                5 => assert_eq!(file.data, StageContent::Bytes(b"aX\0\0")),
                _ => panic!("unexpected publication"),
            }
            Ok(())
        }))?;
        let file = Arc::new(tempfile::tempfile()?);
        file.set_len(WAL_WINDOW_SIZE as u64)?;
        let mut sync = |ops: Vec<Operation>| -> io::Result<()> {
            for op in ops {
                writer.commit(op).unwrap();
            }
            let bytes = writer.bytes();
            let end = bytes.len() as u64;
            file.write_all_at(bytes, WAL_HEADER_SIZE as u64)?;
            file.write_all_at(&end.to_le_bytes(), 0)?;
            stage.commit_batch(&file, end)?;
            let state = stage.workspace.as_ref().unwrap().lock().unwrap();
            assert_eq!(state.nodes[&3].data.capacity(), 0);
            Ok(())
        };
        sync(vec![
            Operation::Create {
                directory: 2,
                name: b"a".to_vec(),
                mode: 0o644,
                owner: None,
            },
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"abcd".to_vec(),
            },
        ])?;
        sync(vec![
            Operation::FileXattr {
                object: 3,
                name: b"user.binary".to_vec(),
                value: Some(vec![0, 255]),
            },
            Operation::Rename {
                from_directory: 2,
                from: b"a".to_vec(),
                to_directory: 2,
                to: b"b".to_vec(),
                replace: false,
                whiteout: None,
            },
        ])?;
        sync(vec![
            Operation::FileXattr {
                object: 3,
                name: b"user.binary".to_vec(),
                value: None,
            },
            Operation::Chmod {
                object: 3,
                mode: 0o600,
            },
        ])?;
        sync(vec![Operation::Write {
            object: 3,
            offset: 1,
            data: b"X".to_vec(),
        }])?;
        sync(vec![
            Operation::Resize { object: 3, size: 2 },
            Operation::Resize { object: 3, size: 4 },
        ])?;
        let state = stage.workspace.as_ref().unwrap().lock().unwrap();
        assert_eq!(state.barrier, 5);
        // Five root/file pairs, three inline writes, two references and one xattr.
        let expected = 5 * (2 * 512 + 1) + 3 * 4 + 2 + 4 + b"user.binary".len() + 2;
        assert_eq!(MAX_PUBLICATION_BYTES - state.remaining, expected);
        Ok(())
    }

    #[rstest::rstest]
    #[case::corrupt("corrupt")]
    #[case::overflow("overflow")]
    #[case::failed_sink("sink")]
    #[case::wrong_epoch("epoch")]
    #[case::reserved_name("name")]
    #[case::success("ok")]
    fn workspace_barrier_checks_frames_and_never_republishes(#[case] case: &str) -> io::Result<()> {
        let (_owner, mut stage, mut writer) = root_fixture(false)?;
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let fail = case == "sink";
        stage.bind_workspace(Box::new(move |request| {
            let StageRequest::Publish(nodes) = request else {
                panic!("unexpected restore")
            };
            seen.fetch_add(1, Ordering::Relaxed);
            assert_eq!(nodes.len(), 2);
            assert_eq!(nodes[1].path, Path::new("visible"));
            assert_eq!(nodes[1].data, StageContent::Bytes(b"\0\0value"));
            if fail {
                return Err(io::Error::other("injected receipt failure"));
            }
            Ok(())
        }))?;
        if case == "epoch" {
            stage.workspace.as_ref().unwrap().lock().unwrap().view =
                Namespace::new(1, 3, vec![1, 2, 3], vec![], 128).unwrap();
        }
        writer
            .commit(Operation::Create {
                directory: 2,
                name: if case == "name" {
                    b".wh.bad".to_vec()
                } else {
                    b"visible".to_vec()
                },
                mode: 0o644,
                owner: Some((5, 6)),
            })
            .unwrap();
        writer
            .commit(Operation::Write {
                object: 3,
                offset: 2,
                data: b"value".to_vec(),
            })
            .unwrap();
        if case == "overflow" {
            writer
                .commit(Operation::Resize {
                    object: 3,
                    size: MAX_DATA as u64 + 1,
                })
                .unwrap();
        }
        let file = Arc::new(tempfile::tempfile()?);
        file.set_len(WAL_WINDOW_SIZE as u64)?;
        let mut bytes = writer.bytes().to_vec();
        if case == "corrupt" {
            *bytes.last_mut().unwrap() ^= 1;
        }
        file.write_all_at(&bytes, WAL_HEADER_SIZE as u64)?;
        let end = bytes.len() as u64;
        file.write_all_at(&end.to_le_bytes(), 0)?;
        for _ in 0..2 {
            assert_eq!(stage.commit_batch(&file, end).is_ok(), case == "ok");
            assert_eq!(stage.synced(), if case == "ok" { end } else { 0 });
        }
        assert_eq!(
            calls.load(Ordering::Relaxed),
            usize::from(matches!(case, "ok" | "sink"))
        );
        Ok(())
    }
}
