//! B-FS-ENG: guest-issued writes to one WAL file; a read-only host observer.

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    time::Instant,
};

const OPERATIONS: usize = 128;
const OBJECTS: usize = 16;
const BLOCK: usize = 4096;
const RECORD: usize = 1 + BLOCK;
const HEADER: usize = 16;
const SEAL: usize = 16;
const MAX_COUNT: usize = 32;
const MAGIC: [u8; 4] = *b"GW01";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn segment(first: usize, count: usize) -> (Vec<u8>, [u8; SEAL]) {
    let mut bytes = Vec::with_capacity(HEADER + count * RECORD);
    bytes.extend(MAGIC);
    bytes.extend((first as u32).to_le_bytes());
    bytes.extend((count as u32).to_le_bytes());
    bytes.extend([0; 4]);
    for i in first..first + count {
        bytes.push((i % OBJECTS) as u8);
        bytes.extend(std::iter::repeat_n(i as u8, BLOCK));
    }
    let mut seal = [0; SEAL];
    seal[..8].copy_from_slice(b"COMMIT01");
    seal[8..].copy_from_slice(&checksum(&bytes).to_le_bytes());
    (bytes, seal)
}

fn read_prefix(file: &File) -> io::Result<(usize, BTreeMap<u8, Vec<u8>>)> {
    let mut offset = 0;
    let mut next = 0;
    let mut state = BTreeMap::new();
    loop {
        let mut header = [0; HEADER];
        match file.read_exact_at(&mut header, offset) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        let first = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if header[..4] != MAGIC
            || header[12..] != [0; 4]
            || first != next
            || !(1..=MAX_COUNT).contains(&count)
            || count > OPERATIONS - next
        {
            return Err(invalid("invalid segment header or sequence"));
        }
        let body_len = HEADER + count * RECORD;
        let mut seal = [0; SEAL];
        match file.read_exact_at(&mut seal, offset + body_len as u64) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        let mut body = vec![0; body_len];
        file.read_exact_at(&mut body, offset)?;
        if &seal[..8] != b"COMMIT01"
            || seal[8..] != checksum(&body).to_le_bytes()
            || body[..HEADER] != header
        {
            return Err(invalid("invalid seal or body"));
        }
        for record in body[HEADER..].chunks_exact(RECORD) {
            if usize::from(record[0]) >= OBJECTS {
                return Err(invalid("invalid object"));
            }
            state.insert(record[0], record[1..].to_vec());
        }
        next += count;
        offset += (body_len + SEAL) as u64;
    }
    Ok((next, state))
}

fn verify(path: &Path, expected: usize) -> io::Result<()> {
    if expected > OPERATIONS {
        return Err(invalid("invalid expected prefix"));
    }
    let (count, state) = read_prefix(&File::open(path)?)?;
    if count != expected
        || state.len() != expected.min(OBJECTS)
        || (0..expected.min(OBJECTS)).any(|object| {
            let last = object + (expected - 1 - object) / OBJECTS * OBJECTS;
            state.get(&(object as u8)).is_none_or(|bytes| {
                bytes.len() != BLOCK || bytes.iter().any(|&byte| byte != last as u8)
            })
        })
    {
        return Err(invalid("replayed prefix differs from oracle"));
    }
    println!("WAL_VERIFIED {count}");
    Ok(())
}

fn write_log(path: &Path, batch: usize, inspect_tail: bool) -> io::Result<()> {
    if !matches!(batch, 1 | MAX_COUNT) {
        return Err(invalid("batch must be 1 or 32"));
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let start = Instant::now();
    for first in (0..OPERATIONS).step_by(batch) {
        let (body, seal) = segment(first, batch);
        file.write_all(&body)?;
        file.sync_data()?;
        if inspect_tail && first + batch == OPERATIONS {
            // Hold an unsealed tail open while the observer verifies the prefix.
            println!("WAL_UNSEALED {}", OPERATIONS - batch);
            io::stdout().flush()?;
            let mut response = [0];
            io::stdin().read_exact(&mut response)?;
            if response != *b"!" {
                return Err(invalid("unexpected observer response"));
            }
            break;
        }
        file.write_all(&seal)?;
        file.sync_data()?;
    }
    println!(
        "WAL_DONE {} {} {}",
        batch,
        file.metadata()?.len(),
        start.elapsed().as_nanos()
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, path, number] = args.as_slice() else {
        return Err(invalid("expected write|unsealed|verify PATH NUMBER"));
    };
    let number = number.parse().map_err(|_| invalid("invalid number"))?;
    match mode.as_str() {
        "write" => write_log(Path::new(path), number, false),
        "unsealed" => write_log(Path::new(path), number, true),
        "verify" => verify(Path::new(path), number),
        _ => Err(invalid("invalid mode")),
    }
}
