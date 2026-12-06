use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

const MAX_ENTRIES: usize = 4096;
const WINDOW: usize = 16;
const WORKERS: usize = 4;

type Page = Arc<[(u64, usize)]>;
type Key = (u32, u32, u64);

#[derive(Default)]
struct State {
    entries: HashMap<u64, (Page, usize)>,
    next: Option<Key>,
    ready: HashMap<Key, Vec<u8>>,
    busy: bool,
}

#[derive(Default)]
pub(in crate::devices::virtio::fs) struct ReadAhead(Mutex<State>);

impl ReadAhead {
    pub(in crate::devices::virtio::fs) fn register(&self, mut files: Vec<(Vec<u8>, u64, usize)>) {
        if files.len() < 2 || files.len() > MAX_ENTRIES {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if state.entries.len() + files.len() > MAX_ENTRIES
            || files.iter().any(|f| state.entries.contains_key(&f.1))
        {
            return;
        }
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let entries: Page = files.into_iter().map(|(_, id, len)| (id, len)).collect();
        for (index, &(id, _)) in entries.iter().enumerate() {
            state.entries.insert(id, (entries.clone(), index));
        }
    }

    pub(in crate::devices::virtio::fs) fn clear(&self) {
        *self.0.lock().unwrap() = State::default();
    }

    pub(in crate::devices::virtio::fs) fn forget(&self, nodes: impl Iterator<Item = u64>) {
        let mut state = self.0.lock().unwrap();
        for node in nodes {
            if state.entries.contains_key(&node) {
                // Release whole pages so sparse FORGETs cannot pin unbounded directory arrays.
                state.entries.clear();
                state.next = None;
                state.ready.clear();
                break;
            }
        }
    }

    pub(in crate::devices::virtio::fs) fn read(
        &self,
        uid: u32,
        gid: u32,
        node: u64,
        size: usize,
        read: impl Fn(u64, usize) -> io::Result<Vec<u8>> + Sync,
    ) -> io::Result<Vec<u8>> {
        let key = (uid, gid, node);
        let mut state = self.0.lock().unwrap();
        let sequential = state.next.take() == Some(key);
        let Some((page, index)) = state.entries.get(&node).cloned() else {
            drop(state);
            return read(node, size);
        };
        state.next = page.get(index + 1).map(|&(id, _)| (uid, gid, id));
        if let Some(bytes) = state.ready.remove(&key) {
            if bytes.len() == size {
                return Ok(bytes);
            }
        }
        if !sequential || state.busy || page[index].1 != size {
            drop(state);
            return read(node, size);
        }
        state.busy = true;
        state.ready.clear();
        drop(state);

        let window = &page[index..page.len().min(index + WINDOW)];
        let load = |chunk: &[(u64, usize)]| {
            chunk
                .iter()
                .filter_map(|&(id, len)| read(id, len).ok().map(|bytes| ((uid, gid, id), bytes)))
                .collect::<Vec<_>>()
        };
        let (current, prepared) = std::thread::scope(|scope| {
            let mut chunks = window.chunks(WINDOW / WORKERS);
            let first = chunks.next().unwrap();
            let workers: Vec<_> = chunks
                .filter_map(|chunk| {
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || load(chunk))
                        .ok()
                })
                .collect();
            let current = read(node, size);
            let mut prepared = load(&first[1..]);
            for worker in workers {
                if let Ok(batch) = worker.join() {
                    prepared.extend(batch);
                }
            }
            (current, prepared)
        });
        let mut state = self.0.lock().unwrap();
        state.busy = false;
        if state
            .entries
            .get(&node)
            .is_some_and(|(registered, _)| Arc::ptr_eq(registered, &page))
        {
            state.ready.extend(prepared);
        }
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[rstest]
    #[case::same_opener(1, 2, false, false, true)]
    #[case::another_user(3, 2, false, false, false)]
    #[case::another_group(1, 3, false, false, false)]
    #[case::forgotten(1, 2, true, false, false)]
    #[case::denied_during_prefetch(1, 2, false, true, false)]
    fn speculative_results_require_a_matching_successful_open(
        #[case] uid: u32,
        #[case] gid: u32,
        #[case] forget: bool,
        #[case] denied: bool,
        #[case] hit: bool,
    ) {
        let ahead = ReadAhead::default();
        ahead.register((1..=8).rev().map(|id| (vec![id as u8], id, 1)).collect());
        let calls = AtomicUsize::new(0);
        let read = |id, _| {
            calls.fetch_add(1, Ordering::Relaxed);
            if denied && id == 3 {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            Ok(vec![id as u8])
        };
        assert_eq!(ahead.read(1, 2, 1, 1, read).unwrap(), [1]);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(ahead.read(1, 2, 2, 1, read).unwrap(), [2]);
        if forget {
            ahead.forget(std::iter::once(3));
        }
        let result = ahead.read(uid, gid, 3, 1, |_, _| {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        if hit {
            assert_eq!(result.unwrap(), [3]);
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }
}
