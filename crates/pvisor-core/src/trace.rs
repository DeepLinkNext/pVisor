//! Explicit JSONL recording. No event history or dependency graph is kept in memory.
use crate::persistence::Persistence;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub const VERSION: u16 = 6;
pub const MAX_TRACE_BYTES: usize = 1024 * 1024;

/// Capture and replay data, interpreted by the owning domain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub domain: String,
    pub name: String,
    pub version: u16,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceEntry {
    pub id: String,
    pub trace_id: String,
    pub observed_at_unix_ms: u64,
    pub caused_by: Vec<String>,
    pub data: Observation,
}

impl TraceEntry {
    pub fn name(&self) -> &str {
        &self.data.name
    }

    pub fn validate(&self) -> Result<()> {
        for id in [&self.id, &self.trace_id] {
            ensure!(
                !id.trim().is_empty() && id.len() <= 256,
                "invalid trace identity"
            );
        }
        ensure!(
            self.caused_by.len() <= 1
                && self
                    .caused_by
                    .iter()
                    .all(|id| !id.is_empty() && id.len() <= 256 && id != &self.id),
            "invalid trace reference"
        );
        crate::operation::symbol(&self.data.domain)?;
        crate::operation::symbol(&self.data.name)?;
        ensure!(self.data.version > 0, "invalid observation version");
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_TRACE_BYTES,
            "event exceeds size limit"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub journal: String,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub position: Position,
    pub event: TraceEntry,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    format: String,
    journal: String,
}

struct Writer {
    file: File,
    next: Position,
    failed: bool,
}

/// One local trace file. Clones share the writer lock and the next line number.
#[derive(Clone)]
pub struct TraceFile(Arc<Mutex<Writer>>);

impl TraceFile {
    /// Create or resume a private recording, repairing only an incomplete final line.
    pub fn open(path: &Path) -> Result<Self> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Persistence::create_dir_all_durable(parent)?;
        let mut file = open_file(path, true)?;
        let next = if file.metadata()?.len() == 0 {
            let header = Header {
                format: format!("pvisor.trace/{VERSION}"),
                journal: Uuid::new_v4().to_string(),
            };
            serde_json::to_writer(&mut file, &header)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Persistence::sync_directory(parent)?;
            Position {
                journal: header.journal,
                offset: 0,
            }
        } else {
            scan(&mut file, true, |_| Ok(()))?
        };
        Ok(Self(Arc::new(Mutex::new(Writer {
            file,
            next,
            failed: false,
        }))))
    }

    fn writer(&self) -> Result<std::sync::MutexGuard<'_, Writer>> {
        let writer = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("trace writer lock poisoned"))?;
        ensure!(!writer.failed, "reopen trace after write failure");
        Ok(writer)
    }

    /// Append exactly one new line per call. A write error can leave bytes on disk;
    /// close all handles before recovery. Never retry an external effect based on this file.
    pub fn append(&self, event: TraceEntry) -> Result<Position> {
        event.validate()?;
        let mut writer = self.writer()?;
        let record = Record {
            position: writer.next.clone(),
            event,
        };
        let mut bytes = serde_json::to_vec(&record)?;
        // Serde can serialize deeper JSON than its reader accepts.
        serde_json::from_slice::<Record>(&bytes).context("unreadable trace record")?;
        bytes.push(b'\n');
        writer.failed = true;
        writer.file.write_all(&bytes)?;
        writer.file.sync_data()?;
        writer.next.offset += 1;
        writer.failed = false;
        drop(writer);
        log::debug!(target: "pvisor::trace", "{} offset={}", record.event.name(), record.position.offset);
        Ok(record.position)
    }

    /// Read a closed recording under a shared lock, without repair.
    pub fn read(path: &Path) -> Result<Vec<Record>> {
        read_records(&mut open_file(path, false)?)
    }

    /// Read a consistent prefix while holding the writer lock.
    pub fn records(&self) -> Result<Vec<Record>> {
        read_records(&mut self.writer()?.file)
    }

    /// Visit a consistent prefix one validated record at a time, without repair.
    /// The callback runs under the writer lock and must not reenter this trace.
    /// On error the file is unchanged; discard any partial projection.
    pub fn visit(&self, visit: impl FnMut(Record) -> Result<()>) -> Result<()> {
        scan(&mut self.writer()?.file, false, visit)?;
        Ok(())
    }
}

fn open_file(path: &Path, write: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(write)
        .create(write)
        .mode(0o600)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "trace must be a regular file");
    if write {
        file.try_lock().context("trace already has a writer")?;
        file.set_permissions(Permissions::from_mode(0o600))?;
    } else {
        file.try_lock_shared()
            .context("close the trace writer before reading")?;
    }
    Ok(file)
}

fn read_records(file: &mut File) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    scan(file, false, |record| {
        records.push(record);
        Ok(())
    })?;
    Ok(records)
}

fn scan(
    file: &mut File,
    repair: bool,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<Position> {
    const LIMIT: u64 = MAX_TRACE_BYTES as u64 + 4096;
    file.rewind()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut valid = 0;
    let mut next: Option<Position> = None;
    loop {
        line.clear();
        let size = reader
            .by_ref()
            .take(LIMIT + 1)
            .read_until(b'\n', &mut line)? as u64;
        ensure!(size <= LIMIT, "trace record exceeds size limit");
        if size == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            ensure!(repair && next.is_some(), "incomplete trace line");
            reader.get_mut().set_len(valid)?;
            reader.get_mut().sync_all()?;
            break;
        }
        if let Some(position) = &mut next {
            let record: Record =
                serde_json::from_slice(&line).context("corrupt complete trace record")?;
            ensure!(record.position == *position, "trace position discontinuity");
            record.event.validate()?;
            visit(record)?;
            position.offset += 1;
        } else {
            let header: Header = serde_json::from_slice(&line).context("not a trace file")?;
            ensure!(
                header.format == format!("pvisor.trace/{VERSION}")
                    && (1..=256).contains(&header.journal.len()),
                "unsupported trace header"
            );
            next = Some(Position {
                journal: header.journal,
                offset: 0,
            });
        }
        valid += size;
    }
    next.context("missing trace header")
}
