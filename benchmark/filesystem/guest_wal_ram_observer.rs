//! Read-only oracle for the guest WAL RAM probe. Reads only while the guest is
//! stopped at the test's READY or DONE barrier.

use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::FileExt,
};

const PAGE: usize = 4096;
const PREFIX: usize = 64;
const FRAME: usize = PAGE - PREFIX;
const FRAMES: usize = 132;
const RECORDS: usize = 32;
const SEGMENT: usize = 16 + RECORDS * PAGE + 16;
const MAX_SEGMENTS: usize = 4;
const MAX_RAM: u64 = 512 * 1024 * 1024;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn discover(file: &mut File, nonce: &[u8; 16]) -> io::Result<[u64; FRAMES + 1]> {
    let len = file.metadata()?.len();
    if len > MAX_RAM || len % PAGE as u64 != 0 {
        return Err(invalid("invalid diagnostic RAM size"));
    }
    let mut offsets = [u64::MAX; FRAMES + 1];
    let mut buffer = vec![0; 256 * PAGE];
    let mut read = 0;
    while read < len {
        let count = (len - read).min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        for (i, page) in buffer[..count].chunks_exact(PAGE).enumerate() {
            if &page[..8] != b"GWFRAME2" || &page[8..24] != nonce {
                continue;
            }
            let index = u32::from_le_bytes(page[24..28].try_into().unwrap());
            let inverse = u32::from_le_bytes(page[28..32].try_into().unwrap());
            let entry = offsets
                .get_mut(index as usize)
                .ok_or_else(|| invalid("frame index out of bounds"))?;
            if *entry != u64::MAX || index != !inverse {
                return Err(invalid("duplicate or damaged frame marker"));
            }
            *entry = read + (i * PAGE) as u64;
        }
        read += count as u64;
    }
    if offsets.contains(&u64::MAX) {
        return Err(invalid("missing frame"));
    }
    Ok(offsets)
}

fn read_ram(file: &mut File, nonce: &[u8; 16], expected: usize) -> io::Result<Vec<u8>> {
    let offsets = discover(file, nonce)?;
    let mut cursor = [0; 8];
    file.read_exact_at(&mut cursor, offsets[0] + 32)?;
    if u64::from_le_bytes(cursor) != (expected * SEGMENT) as u64 {
        return Err(invalid("unexpected published prefix"));
    }
    let mut bytes = vec![0; expected * SEGMENT];
    for (dst, offset) in bytes.chunks_mut(FRAME).zip(&offsets[1..]) {
        file.read_exact_at(dst, offset + PREFIX as u64)?;
    }
    Ok(bytes)
}

fn validate(bytes: &[u8], expected: usize) -> io::Result<()> {
    if expected > MAX_SEGMENTS || bytes.len() != expected * SEGMENT {
        return Err(invalid("incorrect prefix length"));
    }
    for (i, segment) in bytes.chunks_exact(SEGMENT).enumerate() {
        let (body, seal) = segment.split_at(SEGMENT - 16);
        let first = (i * RECORDS) as u32;
        if &body[..8] != b"GWALRAM2"
            || body[8..12] != first.to_le_bytes()
            || body[12..16] != (RECORDS as u32).to_le_bytes()
            || &seal[..8] != b"COMMIT02"
        {
            return Err(invalid("invalid segment framing"));
        }
        let hash = body.iter().fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
        if seal[8..] != hash.to_le_bytes()
            || body[16..]
                .chunks_exact(PAGE)
                .enumerate()
                .any(|(j, record)| record.iter().any(|&b| b != (first as usize + j) as u8))
        {
            return Err(invalid("invalid segment contents"));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [path, hex, expected] = args.as_slice() else {
        return Err(invalid("expected PATH NONCE|file|window EXPECTED_SEGMENTS"));
    };
    let expected = expected.parse().map_err(|_| invalid("invalid count"))?;
    if expected > MAX_SEGMENTS {
        return Err(invalid("invalid count"));
    }
    let mut file = File::open(path)?;
    let bytes = if hex == "file" {
        let mut bytes = Vec::new();
        file.take((MAX_SEGMENTS * SEGMENT + 1) as u64)
            .read_to_end(&mut bytes)?;
        bytes
    } else if hex == "window" {
        let mut cursor = [0; 8];
        file.read_exact_at(&mut cursor, 0)?;
        if u64::from_le_bytes(cursor) != (expected * SEGMENT) as u64 {
            return Err(invalid("unexpected published prefix"));
        }
        let mut bytes = vec![0; expected * SEGMENT];
        file.read_exact_at(&mut bytes, PAGE as u64)?;
        bytes
    } else {
        if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("invalid nonce"));
        }
        let mut nonce = [0; 16];
        for (i, b) in nonce.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        read_ram(&mut file, &nonce, expected)?
    };
    validate(&bytes, expected)?;
    println!("WAL_RAM_VERIFIED {} {}", expected, bytes.len());
    Ok(())
}
