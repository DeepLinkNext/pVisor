//! B-FS-ENG: generic namespace transaction replay through the RNGK WAL window.

extern crate alloc;

#[path = "wal_namespace_model.rs"]
mod namespace;

use namespace::{
    Error, Namespace, Operation, Outcome,
    wire::{WireError, Writer, replay_prefix},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    time::Instant,
};

const PAGE: u64 = 4096;
const CAPACITY: usize = 1024 * 1024;
const COUNT: usize = 128;
const RECORDS: usize = 3 * COUNT / 2 + COUNT;
const BASELINE: u64 = 41;
const SOURCE: u64 = 7;
const DESTINATION: u64 = 19;

fn io_error(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

fn name(i: usize) -> Vec<u8> {
    format!("entry-{i:04}").into_bytes()
}

fn initial(generation: u64) -> Namespace {
    Namespace::new(
        BASELINE,
        generation,
        vec![SOURCE, DESTINATION],
        vec![(DESTINATION, name(0), 900)],
        RECORDS,
    )
    .unwrap()
}

fn expected(view: &Namespace, completed: usize) -> io::Result<()> {
    if !matches!(completed, 0 | COUNT | RECORDS) || view.records().len() != completed {
        return Err(io_error("wrong committed transaction count"));
    }
    let (source_count, destination_count) = match completed {
        0 => (0, 1),
        COUNT => (COUNT, 1),
        _ => (0, COUNT / 2),
    };
    if view.entries(SOURCE).count() != source_count
        || view.entries(DESTINATION).count() != destination_count
    {
        return Err(io_error("unexpected number of names"));
    }
    for i in 0..COUNT {
        let source = (completed == COUNT).then_some(901 + i as u64);
        let destination = if completed == RECORDS {
            (i % 2 == 1).then_some(901 + i as u64)
        } else {
            (i == 0).then_some(900)
        };
        if view.lookup(SOURCE, &name(i)).map_err(io_error)? != source
            || view.lookup(DESTINATION, &name(i)).map_err(io_error)? != destination
        {
            return Err(io_error("namespace differs from independent expected IDs"));
        }
    }
    Ok(())
}

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    if ack != *b"!" {
        return Err(io_error("expected observer acknowledgement"));
    }
    Ok(())
}

fn write_guest(mode: &str, generation: u64) -> io::Result<()> {
    let batch = match mode {
        "one" => 1,
        "batch" | "tail" => 32,
        _ => return Err(io_error("unknown producer mode")),
    };
    let mut guest = Writer::new(initial(generation), CAPACITY);
    let device = OpenOptions::new().write(true).open("/dev/pvisor-wal")?;
    let mut published = 0;
    let mut commits = 0;
    let mut publish = |writer: &Writer| -> io::Result<()> {
        let bytes = writer.bytes();
        if bytes.len() != published {
            device.write_all_at(&bytes[published..], PAGE + published as u64)?;
            device.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            published = bytes.len();
        }
        Ok(())
    };
    println!("WAL_NAMESPACE_READY");
    wait()?;
    let start = Instant::now();
    let mut submit = |op| {
        let outcome = guest.commit(op).map_err(io_error)?;
        commits += 1;
        if commits % batch == 0 {
            publish(&guest)?;
        }
        Ok::<_, io::Error>(outcome)
    };
    for i in 0..COUNT {
        assert_eq!(
            submit(Operation::Create {
                directory: SOURCE,
                name: name(i),
                mode: 0o644,
                owner: None,
            })?,
            Outcome::Created(901 + i as u64)
        );
    }
    if mode == "tail" {
        guest
            .commit(Operation::Rename {
                from_directory: SOURCE,
                from: name(0),
                to_directory: DESTINATION,
                to: name(0),
                replace: true,
            })
            .map_err(io_error)?;
        // Transfer a replacement frame without publishing its end.
        device.write_all_at(&guest.bytes()[published..], PAGE + published as u64)?;
    } else {
        for i in 0..COUNT {
            assert_eq!(
                submit(Operation::Rename {
                    from_directory: SOURCE,
                    from: name(i),
                    to_directory: DESTINATION,
                    to: name(i),
                    replace: true,
                })?,
                Outcome::Renamed {
                    object: 901 + i as u64,
                    replaced: (i == 0).then_some(900)
                }
            );
        }
        for i in (0..COUNT).step_by(2) {
            assert_eq!(
                submit(Operation::Unlink {
                    directory: DESTINATION,
                    name: name(i),
                })?,
                Outcome::Unlinked(901 + i as u64)
            );
        }
        publish(&guest)?;
        expected(guest.view(), RECORDS)?;
        assert!(matches!(
            guest.commit(Operation::Create {
                directory: SOURCE,
                name: name(0),
                mode: 0o644,
                owner: None,
            }),
            Err(WireError::State(Error::Full))
        ));
    }
    let elapsed = start.elapsed().as_nanos();
    println!("WAL_NAMESPACE_DONE {published} {elapsed}");
    wait()
}

fn observe(path: &str, generation: u64, completed: usize) -> io::Result<()> {
    let file = File::open(path)?;
    let mut cursor = [0; 8];
    file.read_exact_at(&mut cursor, 0)?;
    let length = u64::from_le_bytes(cursor);
    if length > CAPACITY as u64 {
        return Err(io_error("published length outside the window"));
    }
    let mut bytes = vec![0; length as usize];
    file.read_exact_at(&mut bytes, PAGE)?;
    let mut host = initial(generation);
    let mut cursor = 0;
    replay_prefix(&mut host, &bytes, &mut cursor).map_err(io_error)?;
    expected(&host, completed)?;
    println!("WAL_NAMESPACE_VERIFIED {completed} {length}");
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, generation] => write_guest(mode, generation.parse().map_err(io_error)?),
        [mode, path, generation, completed] if mode == "verify" => observe(
            path,
            generation.parse().map_err(io_error)?,
            completed.parse().map_err(io_error)?,
        ),
        _ => Err(io_error(
            "expected (one|batch|tail) GENERATION or verify PATH GENERATION COUNT",
        )),
    }
}
