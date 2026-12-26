// SPDX-License-Identifier: MPL-2.0

//! The real-object reference model beneath the overlay namespace.
//!
//! One [`RealObject`] is one underlying filesystem entry as seen from one layer: the mount-level
//! layer index it carries and the real dentry that anchors it. [`RealObject::new_upper`] builds
//! the upper's object and pins the index to `UPPER_LAYER_INDEX`, and [`RealObject::new_lower`]
//! takes the index the layer stack assigned, so the side a value stands on is carried by the value
//! and by its enumerated construction points.
//!
//! The type offers two exits to the real side: [`RealObject::real_inode`] hands out the real inode
//! of the anchored dentry, and [`RealObject::dentry`] hands out that dentry itself, which some
//! real-inode writes take as their anchor. Neither exit is side-restricted: the read take point
//! `OverlayInode::real_object` also hands out lower objects, and the type does not stop a caller
//! from writing through one. Review visibility of the write paths is the only thing keeping those
//! writes honest, so a new write site must issue from a take point that has already promoted the
//! object.
//!
//! Real-directory enumeration lives here: it walks only the real side and holds no overlay state.
//!
//! Anchor validity follows the overlay lifetime: the owning layer strongly
//! holds its root dentry together with the filesystem it is rooted on, so a
//! reachable logical object never observes a dead anchor.

use core::cmp::min;

use crate::{
    fs::{
        file::{InodeType, StatusFlags},
        utils::DirentVisitor,
        vfs::{
            inode::Inode,
            path::{self, Dentry},
        },
    },
    prelude::*,
    process::{posix_thread::AsPosixThread, signal::HandlePendingSignal},
};

/// The layer index every upper real object carries: layer 0 is reserved for the upper.
const UPPER_LAYER_INDEX: usize = 0;

// Keep the common 64 KiB transfer, but do not require a high-order
// allocation to promote a small file or to make progress under fragmentation.
fn copy_buffer_size(size: usize, mut reserve: impl FnMut(usize) -> bool) -> Result<usize> {
    let mut chunk = size.min(64 * 1024);
    while chunk != 0 && !reserve(chunk) {
        if chunk <= PAGE_SIZE {
            return_errno!(Errno::ENOMEM);
        }
        chunk = (chunk / 2).max(PAGE_SIZE);
    }
    Ok(chunk)
}

/// One underlying filesystem entry as seen from one layer: its layer index and dentry.
#[derive(Debug)]
pub(super) struct RealObject {
    layer_index: usize,
    dentry: Arc<Dentry>,
}

impl RealObject {
    /// Returns this real object's mount-level layer index.
    pub(super) fn layer_index(&self) -> usize {
        self.layer_index
    }

    pub(super) fn dentry(&self) -> &Arc<Dentry> {
        &self.dentry
    }

    pub(super) fn real_inode(&self) -> &Arc<dyn Inode> {
        self.dentry.inode()
    }

    /// Returns the status flags a read of this real object carries.
    ///
    /// A lower read takes `O_NOATIME`, so it never updates the lower's atime.
    pub(super) fn status_flags_for_read(&self, status_flags: StatusFlags) -> StatusFlags {
        if self.layer_index == UPPER_LAYER_INDEX {
            status_flags
        } else {
            status_flags | StatusFlags::O_NOATIME
        }
    }

    /// Builds the upper-side object of one upper entry; the upper is layer 0 by construction.
    pub(super) fn new_upper(dentry: Arc<Dentry>) -> Self {
        Self {
            layer_index: UPPER_LAYER_INDEX,
            dentry,
        }
    }

    /// Builds the lower-side object; `layer_index` is the mount-level index the stack assigned.
    pub(super) fn new_lower(layer_index: usize, dentry: Arc<Dentry>) -> Self {
        debug_assert!(layer_index != UPPER_LAYER_INDEX);
        Self {
            layer_index,
            dentry,
        }
    }

    /// Writes `self`'s owner, group, mode, and (regular files) size onto `temp_dentry`.
    ///
    /// A symlink's mode is left alone, as in Linux `ovl_set_attr`.
    ///
    /// Reference:
    /// <https://elixir.bootlin.com/linux/latest/source/fs/overlayfs/copy_up.c#L392-L416>.
    pub(super) fn copy_metadata_to(&self, temp_dentry: &Dentry) -> Result<()> {
        let source_inode = self.real_inode();
        let temp_inode = temp_dentry.inode();
        if crate::fs::fs_impls::virtiofs::copy_up_image_directory(
            source_inode.as_ref(),
            temp_inode.as_ref(),
        )? {
            return Ok(());
        }
        temp_inode.set_owner(temp_dentry, source_inode.owner()?)?;
        temp_inode.set_group(temp_dentry, source_inode.group()?)?;
        if !matches!(source_inode.type_(), InodeType::SymLink) {
            temp_inode.set_mode(temp_dentry, source_inode.mode()?)?;
        }
        if source_inode.type_().is_regular_file() {
            temp_inode.resize(temp_dentry, source_inode.size())?;
        }
        Ok(())
    }

    /// Copies the lower file into the workdir temp before it is published.
    pub(super) fn copy_data_to(&self, temp_dentry: &Dentry) -> Result<()> {
        let source = self.real_inode();
        let target = temp_dentry.inode();
        let size = source.size();
        let mut offset = 0;
        let mut buffer = Vec::new();
        let capacity = copy_buffer_size(size, |len| buffer.try_reserve_exact(len).is_ok())?;
        buffer.resize(capacity, 0u8);
        let task = ostd::task::Task::current();
        let thread = task.as_ref().and_then(|t| t.as_posix_thread());
        loop {
            // WorkdirTemp still owns the unpublished file. Abort between
            // transfers, never halfway through a write or publication.
            if thread.is_some_and(|t| t.has_pending_sigkill()) {
                return_errno!(Errno::EINTR);
            }
            if offset == size {
                break;
            }
            let chunk = min(buffer.len(), size - offset);
            let mut writer = VmWriter::from(&mut buffer[..chunk]).to_fallible();
            let read_len = source.read_at(offset, &mut writer, StatusFlags::empty())?;
            if read_len == 0 {
                return_errno_with_message!(Errno::EIO, "unexpected EOF during copy-up");
            }
            let mut remaining = &buffer[..read_len];
            while !remaining.is_empty() {
                let mut reader = VmReader::from(remaining).to_fallible();
                let written = target.write_at(offset, &mut reader, StatusFlags::empty())?;
                if written == 0 || written > remaining.len() {
                    return_errno_with_message!(Errno::EIO, "invalid write count during copy-up");
                }
                remaining = &remaining[written..];
                offset += written;
            }
        }
        super::super::copy_stats::DATA_BYTES
            .fetch_add(offset as u64, core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Writes `self`'s three timestamps onto `temp_dentry`.
    pub(super) fn copy_timestamps_to(&self, temp_dentry: &Dentry) -> Result<()> {
        let source_inode = self.real_inode();
        let temp_inode = temp_dentry.inode();
        temp_inode.set_times(
            temp_dentry,
            Some(source_inode.atime()),
            Some(source_inode.mtime()),
            source_inode.ctime(),
        )
    }
}

/// The ordered real objects behind one logical overlay object, and which supplies its metadata.
#[derive(Debug)]
pub(super) struct RealObjectStack {
    pub(super) upper: Option<RealObject>,
    pub(super) lowers: Vec<RealObject>,
}

impl RealObjectStack {
    pub(super) fn new(upper: Option<RealObject>, lowers: Vec<RealObject>) -> Self {
        debug_assert!(upper.is_some() || !lowers.is_empty());
        Self { upper, lowers }
    }

    pub(super) fn upper_only(upper: RealObject) -> Self {
        Self {
            upper: Some(upper),
            lowers: Vec::new(),
        }
    }

    pub(super) fn lower_only(lower: RealObject) -> Self {
        Self {
            upper: None,
            lowers: vec![lower],
        }
    }

    pub(super) fn visible_source(&self) -> &RealObject {
        match &self.upper {
            Some(upper) => upper,
            None => &self.lowers[0],
        }
    }
}

// Keep the complete snapshot for validation before deletion, without a
// directory-sized contiguous allocation.
pub(super) struct ChildNames(LinkedList<Vec<String>>);

impl ChildNames {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &String> {
        self.0.iter().flatten()
    }
}

impl DirentVisitor for ChildNames {
    fn visit(&mut self, name: &str, _: u64, _: InodeType, _: usize) -> Result<()> {
        if path::is_dot_or_dotdot(name) {
            return Ok(());
        }
        const COUNT: usize = PAGE_SIZE / size_of::<String>();
        if self.0.back().is_none_or(|batch| batch.len() == COUNT) {
            let mut batch = Vec::new();
            batch
                .try_reserve_exact(COUNT)
                .map_err(|_| Error::new(Errno::ENOMEM))?;
            self.0.push_back(batch);
        }
        self.0.back_mut().unwrap().push(name.into());
        Ok(())
    }
}

pub(super) fn read_child_names(real_dir: &Arc<dyn Inode>) -> Result<ChildNames> {
    let mut names = ChildNames(LinkedList::new());
    real_dir.read_all_dirents(&mut names)?;
    Ok(names)
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use ostd::prelude::ktest;

    #[ktest]
    fn copy_up_buffer_handles_empty_small_and_fragmented_files() {
        assert_eq!(copy_buffer_size(0, |_| unreachable!()).unwrap(), 0);
        assert_eq!(copy_buffer_size(23, |_| true).unwrap(), 23);
        assert_eq!(copy_buffer_size(1 << 20, |_| true).unwrap(), 64 << 10);
        let mut attempts = Vec::new();
        let len = copy_buffer_size(1 << 20, |n| {
            attempts.push(n);
            n <= PAGE_SIZE
        })
        .unwrap();
        assert_eq!(len, PAGE_SIZE);
        assert_eq!(*attempts.last().unwrap(), PAGE_SIZE);
        assert!(attempts.windows(2).all(|p| p[0] > p[1]));
        assert_eq!(
            copy_buffer_size(PAGE_SIZE + 1, |n| n == PAGE_SIZE).unwrap(),
            PAGE_SIZE
        );
        assert_eq!(
            copy_buffer_size(1 << 20, |_| false).unwrap_err().error(),
            Errno::ENOMEM
        );
    }
}
