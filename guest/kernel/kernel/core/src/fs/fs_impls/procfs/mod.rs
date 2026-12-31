// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU64, Ordering};

use template::{
    ListedEntry, ProcDir, ProcDirOps, ReaddirEntry, StaticDirEntry, keyed_readdir_entries,
    listed_entries_from_table, lookup_child_from_table, sequential_readdir_entries,
    visit_readdir_entries,
};

use self::{
    cmdline::CmdLineFileOps,
    cpuinfo::CpuInfoFileOps,
    loadavg::LoadAvgFileOps,
    meminfo::MemInfoFileOps,
    pid::{PidDirOps, TidDirOps},
    self_::SelfSymOps,
    static_link::StaticLink,
    sys::SysDirOps,
    thread_self::ThreadSelfSymOps,
    uptime::UptimeFileOps,
    version::VersionFileOps,
};
use crate::{
    fs::{
        file::{InodeType, mkmod},
        procfs::{filesystems::FileSystemsFileOps, stat::StatFileOps},
        pseudofs::AnonDeviceId,
        utils::NAME_MAX,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::{Inode, RevalidationPolicy},
            registry::{FsCreationCtx, FsType},
        },
    },
    prelude::*,
    process::pid_table::{self, PidEntryType},
};

mod cmdline;
mod cpuinfo;
mod filesystems;
mod loadavg;
mod meminfo;
mod net;
mod pid;
mod self_;
mod stat;
mod static_link;
mod sys;
mod template;
mod thread_self;
mod uptime;
mod version;

fn numeric_name<T: core::str::FromStr>(name: &str) -> Option<T> {
    if (name.len() > 1 && name.starts_with('0')) || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse().ok()
}

pub(super) fn init() {
    crate::fs::vfs::registry::register(&ProcFsType).unwrap();
}

pub(super) fn init_on_each_cpu() {
    cpuinfo::init_on_each_cpu();
}

/// Magic number.
const PROC_MAGIC: u64 = 0x9fa0;
/// Root Inode ID.
const PROC_ROOT_INO: u64 = 1;
/// Block size.
const BLOCK_SIZE: usize = 1024;

struct ProcFs {
    _anon_device_id: AnonDeviceId,
    sb: SuperBlock,
    root: Arc<dyn Inode>,
    inode_allocator: AtomicU64,
    fs_event_subscriber_stats: FsEventSubscriberStats,
}

impl ProcFs {
    pub(self) fn new() -> Arc<Self> {
        let anon_device_id = AnonDeviceId::acquire().expect("no device ID is available for procfs");
        let sb = SuperBlock::new(PROC_MAGIC, BLOCK_SIZE, NAME_MAX, anon_device_id.id());
        Arc::new_cyclic(|weak_fs| Self {
            _anon_device_id: anon_device_id,
            sb: sb.clone(),
            root: RootDirOps::new_inode(weak_fs.clone(), &sb),
            inode_allocator: AtomicU64::new(PROC_ROOT_INO + 1),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
        })
    }

    pub(self) fn alloc_id(&self) -> u64 {
        self.inode_allocator.fetch_add(1, Ordering::Relaxed)
    }
}

impl FileSystem for ProcFs {
    fn name(&self) -> &'static str {
        "proc"
    }

    fn sync(&self) -> Result<()> {
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn sb(&self) -> SuperBlock {
        self.sb.clone()
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

struct ProcFsType;

impl FsType for ProcFsType {
    type Key = ();

    fn name(&self) -> &'static str {
        "proc"
    }

    fn create(&self, _fs_creation_ctx: &FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        Ok(ProcFs::new())
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}

/// Represents the inode at `/proc`.
struct RootDirOps;

impl RootDirOps {
    pub(crate) fn new_inode(fs: Weak<ProcFs>, sb: &SuperBlock) -> Arc<dyn Inode> {
        // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/root.c#L368>
        let fs: Weak<dyn FileSystem> = fs;
        ProcDir::new_root(Self, fs, PROC_ROOT_INO, sb, mkmod!(a + rx))
    }

    fn entries() -> &'static [StaticEntry] {
        let start = usize::from(!crate::syscall::fs_trace::enabled());
        let end = Self::STATIC_ENTRIES.len() - usize::from(!crate::syscall::profile::enabled());
        &Self::STATIC_ENTRIES[start..end]
    }

    const STATIC_ENTRIES: &'static [StaticEntry] = &[
        ("rngk_fs_trace", InodeType::File, |parent| {
            template::ProcFile::new(FsTrace, parent, mkmod!(u + r))
        }),
        ("cmdline", InodeType::File, CmdLineFileOps::new_inode),
        ("cpuinfo", InodeType::File, CpuInfoFileOps::new_inode),
        (
            "filesystems",
            InodeType::File,
            FileSystemsFileOps::new_inode,
        ),
        ("loadavg", InodeType::File, LoadAvgFileOps::new_inode),
        ("meminfo", InodeType::File, MemInfoFileOps::new_inode),
        ("mounts", InodeType::SymLink, |parent| {
            StaticLink::new_inode("self/mounts", parent)
        }),
        ("net", InodeType::SymLink, |parent| {
            StaticLink::new_inode("self/net", parent)
        }),
        ("self", InodeType::SymLink, SelfSymOps::new_inode),
        ("stat", InodeType::File, StatFileOps::new_inode),
        ("sys", InodeType::Dir, SysDirOps::new_inode),
        (
            "thread-self",
            InodeType::SymLink,
            ThreadSelfSymOps::new_inode,
        ),
        ("uptime", InodeType::File, UptimeFileOps::new_inode),
        ("version", InodeType::File, VersionFileOps::new_inode),
        // Keep the opt-in entry last: entries() drops it on ordinary boots.
        ("rngk_syscalls", InodeType::File, |parent| {
            template::ProcFile::new(SyscallCounts, parent, mkmod!(u + r))
        }),
    ];
}

struct FsTrace;

impl template::ProcFileOps for FsTrace {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        crate::syscall::fs_trace::read(offset, writer)
    }
}

struct SyscallCounts;

impl template::ProcFileOps for SyscallCounts {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = aster_util::printer::VmPrinter::new_skip(writer, offset);
        // Stable row lengths keep offsets valid while counters advance between reads.
        crate::syscall::profile::visit(|name, count| {
            writeln!(printer, "{name} {count:20}")?;
            Ok(())
        })?;
        Ok(printer.bytes_written())
    }
}

impl ProcDirOps for RootDirOps {
    fn lookup_child(&self, this_dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        if let Some(pid) = numeric_name(name) {
            let pid_entry = {
                let pid_table = pid_table::pid_table_mut();
                pid_table.get_entry(pid)
            };
            if let Some(pid_entry) = pid_entry
                && let Some(type_) = pid_entry.type_()
            {
                return Ok(match type_ {
                    PidEntryType::Process => {
                        PidDirOps::new_inode(pid_entry, this_dir.this_weak().clone())
                    }
                    PidEntryType::Thread => {
                        TidDirOps::new_inode(pid_entry, this_dir.this_weak().clone())
                    }
                });
            }
        }

        if let Some(child) =
            lookup_child_from_table(name, Self::entries(), |f| (f)(this_dir.this_weak().clone()))
        {
            return Ok(child);
        }

        return_errno_with_message!(Errno::ENOENT, "the file does not exist");
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, mut visit_fn: F) -> Result<()>
    where
        F: FnMut(ReaddirEntry<'a>) -> Result<()>,
    {
        let entries = Self::entries();
        let first_pid_offset = 2 + entries.len();
        visit_readdir_entries(
            sequential_readdir_entries(offset, 2, listed_entries_from_table(entries)),
            &mut visit_fn,
        )?;

        // Collect PIDs before visiting entries, as `visit_fn` may copy data to user memory.
        let process_pids = {
            let pid_table = pid_table::pid_table_mut();
            pid_table
                .iter_processes()
                .filter_map(|process| usize::try_from(process.pid()).ok())
                .collect::<Vec<_>>()
        };

        visit_readdir_entries(
            keyed_readdir_entries(offset, first_pid_offset, process_pids, |process_pid| {
                ListedEntry::new(process_pid.to_string(), InodeType::Dir)
            }),
            visit_fn,
        )
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        RevalidationPolicy::REVALIDATE_EXISTS | RevalidationPolicy::REVALIDATE_ABSENT
    }

    fn revalidate_exists(&self, name: &str, child: &dyn Inode) -> bool {
        if numeric_name::<u32>(name).is_none() {
            // For non-numeric names, the set of valid children does not change over time,
            // so we can rely on the cache without revalidating.
            return true;
        };

        if let Some(child) = child.downcast_ref::<ProcDir<PidDirOps>>() {
            // If the child's `PidEntry` still has the associated process, it will not be removed
            // from the `PidTable` and remains alive.
            matches!(
                child.inner().pid_entry().type_(),
                Some(PidEntryType::Process)
            )
        } else if let Some(child) = child.downcast_ref::<ProcDir<TidDirOps>>() {
            // If the child's `PidEntry` still has the associated thread, it will not be removed
            // from the `PidTable` and remains alive.
            matches!(
                child.inner().pid_entry().type_(),
                Some(PidEntryType::Thread)
            )
        } else {
            false
        }
    }

    fn revalidate_absent(&self, name: &str) -> bool {
        let Some(pid) = numeric_name(name) else {
            return true;
        };

        let pid_entry = {
            let pid_table = pid_table::pid_table_mut();
            pid_table.get_entry(pid)
        };

        pid_entry.is_none_or(|pid_entry| pid_entry.type_().is_none())
    }
}

type StaticEntry = StaticDirEntry<fn(Weak<dyn Inode>) -> Arc<dyn Inode>>;
type StaticEntryWithOps<T> = StaticDirEntry<fn(&T, Weak<dyn Inode>) -> Arc<dyn Inode>>;
