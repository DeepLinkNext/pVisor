//! One directly searchable, immutable generation. Names refer to inode states.
use crate::{OverlayCore, PathFingerprint, backend, core, profile::Profile};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(crate) const MAX_BYTES: u64 = 1 << 30;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataIndex {
    root: (u64, u64),
    paths: Vec<(Vec<u8>, usize)>,
    states: Vec<PathFingerprint>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Reference {
    Name(usize),
    Alias(usize, Vec<u8>),
}

fn valid_key(key: &[u8]) -> bool {
    key.split(|b| *b == b'/')
        .all(|p| !matches!(p, b"" | b"." | b"..") && !p.contains(&0))
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid workspace metadata index",
    )
}

/// Index a private, quiescent generation using its verified regular-file digests.
/// Include every regular name, including hard-link aliases. The caller must keep
/// the root and its contents immutable while any stage references this index.
/// Missing, duplicate, malformed or surplus receipts fail without publishing
/// anything. Authenticate the returned bytes with the generation's seal.
pub fn encode_workspace_index<'a>(
    root: &Path,
    files: impl IntoIterator<Item = (&'a Path, &'a str)>,
) -> io::Result<Vec<u8>> {
    let mut known = BTreeMap::new();
    for (path, digest) in files {
        OverlayCore::validate_rel(path)?;
        crate::content_index::decode(digest)?;
        if known.insert(path, digest).is_some() {
            return Err(invalid());
        }
    }
    let index = MetadataIndex::build(root, |path, _| {
        known
            .remove(path)
            .map(|s| Some(s.to_owned()))
            .ok_or_else(invalid)
    })?;
    if !known.is_empty() {
        return Err(invalid());
    }
    index.encode()
}

impl MetadataIndex {
    pub(crate) fn build(
        root: &Path,
        mut digest: impl FnMut(&Path, &fs::Metadata) -> io::Result<Option<String>>,
    ) -> io::Result<Self> {
        let generation = identity(root)?;
        let mut paths = Vec::new();
        let mut states = Vec::new();
        let mut links = BTreeMap::new();
        let mut pending = vec![PathBuf::new()];
        let profile = Profile::default();
        while let Some(path) = pending.pop() {
            let full = root.join(&path);
            let meta = backend::symlink_metadata(&full)?;
            if meta.is_dir() {
                let start = pending.len();
                for item in backend::read_dir(&full)? {
                    pending.push(path.join(item?.file_name()));
                }
                pending[start..].sort_unstable();
            }
            let known = if meta.is_file() {
                digest(&path, &meta)?
            } else {
                None
            };
            let id = (meta.dev(), meta.ino());
            let row = if let Some(&row) = links.get(&id) {
                if let Some(expected) = known
                    && !matches!(&states[row], PathFingerprint::File { sha256, .. } if sha256 == &expected)
                {
                    return Err(invalid());
                }
                row
            } else {
                let row = states.len();
                if meta.nlink() > 1 && !meta.is_dir() {
                    links.insert(id, row);
                }
                states.push(core::fingerprint_entry(
                    Some((full, meta)),
                    &profile,
                    known,
                )?);
                row
            };
            paths.push((path.as_os_str().as_bytes().to_vec(), row));
        }
        paths.sort_unstable();
        Ok(Self {
            root: generation,
            paths,
            states,
        })
    }

    pub(crate) fn encode(&self) -> io::Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        let index: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if index.paths.windows(2).any(|p| p[0].0 >= p[1].0)
            || index.paths.iter().any(|(_, i)| *i >= index.states.len())
            || !matches!(index.get(b""), Some(PathFingerprint::Directory { .. }))
        {
            return Err(invalid());
        }
        for (key, _) in &index.paths {
            if !key.is_empty() && !valid_key(key) {
                return Err(invalid());
            }
        }
        if index.states.iter().any(|s| s.xattrs().is_none()) {
            return Err(invalid());
        }
        Ok(index)
    }

    pub(crate) fn check(&self, root: &Path) -> io::Result<()> {
        if self.root != identity(root)? {
            return Err(invalid());
        }
        Ok(())
    }

    fn position(&self, path: &[u8]) -> Option<usize> {
        self.paths
            .binary_search_by(|(key, _)| key.as_slice().cmp(path))
            .ok()
    }

    pub(crate) fn get(&self, path: &[u8]) -> Option<&PathFingerprint> {
        self.states.get(self.paths[self.position(path)?].1)
    }

    pub(crate) fn resolve(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<Option<(&[u8], &PathFingerprint)>> {
        Ok(self.resolve_position(root, path)?.map(|pos| {
            let (key, row) = &self.paths[pos];
            (key.as_slice(), &self.states[*row])
        }))
    }

    fn resolve_position(&self, root: &Path, path: &Path) -> io::Result<Option<usize>> {
        let pos = if let Some(pos) = self.position(path.as_os_str().as_bytes()) {
            pos
        } else {
            // Native case and normalization aliases may differ from the inventory spelling.
            let Some(file) = core::layer_path(root, path)? else {
                return Ok(None);
            };
            let actual =
                crate::content_index::actual_path(root, path, &fs::symlink_metadata(file)?)?;
            self.position(actual.as_os_str().as_bytes())
                .ok_or_else(invalid)?
        };
        Ok(Some(pos))
    }

    pub(crate) fn reference(
        &self,
        root: &Path,
        entry: &crate::PathPreimage,
    ) -> io::Result<Option<Reference>> {
        if matches!(entry.state, PathFingerprint::Absent) {
            return Ok(None);
        }
        let Some(pos) = self.resolve_position(root, &entry.relative_path())? else {
            return Ok(None);
        };
        let (key, row) = &self.paths[pos];
        Ok((self.states[*row] == entry.state).then(|| {
            if *key == entry.path {
                Reference::Name(pos)
            } else {
                Reference::Alias(pos, entry.path.clone())
            }
        }))
    }

    pub(crate) fn entry(&self, reference: &Reference) -> io::Result<crate::PathPreimage> {
        let (position, alias) = match reference {
            Reference::Name(pos) => (*pos, None),
            Reference::Alias(pos, name) if valid_key(name) => (*pos, Some(name)),
            Reference::Alias(..) => return Err(invalid()),
        };
        let (path, row) = self.paths.get(position).ok_or_else(invalid)?;
        Ok(crate::PathPreimage {
            path: alias.unwrap_or(path).clone(),
            state: self.states[*row].clone(),
        })
    }

    pub(crate) fn descendants<'a>(
        &'a self,
        path: &[u8],
    ) -> impl Iterator<Item = (&'a [u8], &'a PathFingerprint)> {
        let mut prefix = path.to_vec();
        if !prefix.is_empty() {
            prefix.push(b'/');
        }
        let start = self.paths.partition_point(|(key, _)| key < &prefix);
        self.paths[start..]
            .iter()
            .take_while(move |(key, _)| key.starts_with(&prefix))
            .map(|(key, row)| (key.as_slice(), &self.states[*row]))
    }
}

fn identity(root: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(test)]
mod tests {
    use super::{MetadataIndex, encode_workspace_index};
    use crate::{PathFingerprint, fingerprint_at};
    use rstest::rstest;
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    use std::{fs, path::Path};

    #[rstest]
    fn complete_index_preserves_native_names_hardlinks_and_subtree_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("a")).unwrap();
        fs::write(root.join("a/value"), b"abc").unwrap();
        fs::hard_link(root.join("a/value"), root.join("a-sibling")).unwrap();
        let raw = if cfg!(target_os = "linux") {
            Path::new(OsStr::from_bytes(b"a/\xff"))
        } else {
            Path::new("a/link")
        };
        symlink("../a-sibling", root.join(raw)).unwrap();
        let PathFingerprint::File { sha256, .. } =
            fingerprint_at(root, Path::new("a/value")).unwrap()
        else {
            panic!()
        };
        let files = [
            (Path::new("a/value"), sha256.as_str()),
            (Path::new("a-sibling"), sha256.as_str()),
        ];
        let bytes = encode_workspace_index(root, files).unwrap();
        assert_eq!(
            bytes,
            encode_workspace_index(root, files.into_iter().rev()).unwrap()
        );
        let index = MetadataIndex::decode(&bytes).unwrap();
        assert!(
            index
                .entry(&super::Reference::Alias(1, b"../escape".to_vec()))
                .is_err()
        );
        assert!(index.entry(&super::Reference::Name(usize::MAX)).is_err());
        assert_eq!(index.paths.len(), 5);
        assert_eq!(index.states.len(), 4);
        assert_eq!(index.descendants(b"a").count(), 2);
        for path in [
            Path::new(""),
            Path::new("a"),
            Path::new("a/value"),
            Path::new("a-sibling"),
            raw,
        ] {
            let state = fingerprint_at(root, path).unwrap();
            assert_eq!(index.get(path.as_os_str().as_bytes()), Some(&state));
        }
        assert!(encode_workspace_index(root, [files[0]]).is_err());
        assert!(
            encode_workspace_index(root, [files[0], (files[1].0, "ab".repeat(32).as_str())])
                .is_err()
        );
        let other = tempfile::tempdir().unwrap();
        assert!(index.check(other.path()).is_err());

        let mut index = index;
        let pos = index.position(raw.as_os_str().as_bytes()).unwrap();
        index.paths[pos].0 = b"a/\xff".to_vec();
        index.paths.sort_unstable();
        let decoded = MetadataIndex::decode(&index.encode().unwrap()).unwrap();
        assert!(matches!(
            decoded.get(b"a/\xff"),
            Some(PathFingerprint::Symlink { .. })
        ));
    }

    #[rstest]
    #[case::out_of_bounds("index")]
    #[case::duplicate("duplicate")]
    #[case::unsafe_path("unsafe")]
    #[case::missing_root("root")]
    fn malformed_index_fails_closed(#[case] corruption: &str) {
        let temp = tempfile::tempdir().unwrap();
        let mut index = MetadataIndex::build(temp.path(), |_, _| Ok(None)).unwrap();
        match corruption {
            "index" => index.paths[0].1 = usize::MAX,
            "duplicate" => index.paths.push(index.paths[0].clone()),
            "unsafe" => index.paths.push((b"../escape".to_vec(), 0)),
            "root" => index.paths.clear(),
            _ => unreachable!(),
        }
        assert!(MetadataIndex::decode(&index.encode().unwrap()).is_err());
    }
}
