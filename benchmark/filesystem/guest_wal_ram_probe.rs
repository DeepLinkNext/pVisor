//! B-FS-ENG: the guest publishes bytes directly in shared physical RAM.
//! The host observer's page discovery is diagnostic only, outside the clock.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

const PAGE: usize = 4096;
const PREFIX: usize = 64;
const FRAME: usize = PAGE - PREFIX;
const DATA_PAGES: usize = 132;
const BLOCK: usize = 4096;
const RECORDS: usize = 128;
const BATCH: usize = 32;
const SEAL: &[u8; 8] = b"COMMIT02";
const MARK: &[u8; 8] = b"GWFRAME2";

unsafe extern "C" {
    fn mmap(
        address: *mut u8,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

// One process per VM; the region stays mapped until the observer is done.
struct Ram(*mut u8);

impl Ram {
    fn new(nonce: &[u8; 16]) -> io::Result<Self> {
        // Private anonymous guest pages are backed by MAP_SHARED host guest RAM.
        let base = unsafe {
            mmap(
                std::ptr::null_mut(),
                (1 + DATA_PAGES) * PAGE,
                3,
                0x22,
                -1,
                0,
            )
        };
        if base.addr() == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        for page in 0..=DATA_PAGES {
            // Fault in each page and identify it independently. GPA contiguity
            // is neither required nor assumed by the observer.
            let h = unsafe { std::slice::from_raw_parts_mut(base.add(page * PAGE), PREFIX) };
            h[..8].copy_from_slice(MARK);
            h[8..24].copy_from_slice(nonce);
            h[24..28].copy_from_slice(&(page as u32).to_le_bytes());
            h[28..32].copy_from_slice(&(!(page as u32)).to_le_bytes());
        }
        Ok(Self(base))
    }

    fn copy(&mut self, mut offset: usize, mut bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > (DATA_PAGES * FRAME).saturating_sub(offset) {
            return Err(invalid("WAL capacity exceeded"));
        }
        while !bytes.is_empty() {
            let in_frame = offset % FRAME;
            let n = bytes.len().min(FRAME - in_frame);
            // Only the current guest producer writes these frames.
            let dst = unsafe { self.0.add((offset / FRAME + 1) * PAGE + PREFIX + in_frame) };
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n) };
            offset += n;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn publish(&self, end: usize) {
        // The control entry is 8-byte aligned, initialized to zero, and is
        // the only word updated atomically in the diagnostic region.
        unsafe { AtomicU64::from_ptr(self.0.add(32).cast()) }.store(end as u64, Ordering::Release);
    }
}

enum Sink {
    File(File),
    Ram(Ram),
    Window(File),
}

impl Sink {
    fn put(&mut self, offset: usize, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::File(file) => file.write_all(bytes),
            Self::Ram(ram) => ram.copy(offset, bytes),
            Self::Window(file) => file.write_all_at(bytes, (PAGE + offset) as u64),
        }
    }

    fn publish(&self, end: usize) -> io::Result<()> {
        match self {
            Self::File(_) => {}
            Self::Ram(ram) => ram.publish(end),
            Self::Window(file) => file.write_all_at(&(end as u64).to_le_bytes(), 0)?,
        }
        Ok(())
    }
}

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

fn wait_for_observer() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    if ack == *b"!" {
        Ok(())
    } else {
        Err(invalid("missing observer acknowledgement"))
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, hex] = args.as_slice() else {
        return Err(invalid(
            "expected file|ram|ram-tail|window|window-tail and nonce",
        ));
    };
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid nonce"));
    }
    let mut nonce = [0; 16];
    for (i, b) in nonce.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    let mut sink = match mode.as_str() {
        "file" => Sink::File(File::create_new("/guest.wal")?),
        "ram" | "ram-tail" => Sink::Ram(Ram::new(&nonce)?),
        "window" | "window-tail" => {
            let file = OpenOptions::new().write(true).open("/dev/pvisor-wal")?;
            if mode == "window-tail" {
                // The window must reject both an overflowing write and cursor.
                if file.write_at(&[1], (PAGE + 1024 * 1024) as u64).is_ok()
                    || file.write_at(&u64::MAX.to_le_bytes(), 0).is_ok()
                {
                    return Err(invalid("window accepted out-of-range write"));
                }
            }
            Sink::Window(file)
        }
        _ => return Err(invalid("invalid mode")),
    };
    println!("WAL_RAM_READY");
    wait_for_observer()?;

    let start = Instant::now();
    let mut end = 0;
    for first in (0..RECORDS).step_by(BATCH) {
        let mut body = Vec::with_capacity(16 + BATCH * BLOCK);
        body.extend(b"GWALRAM2");
        body.extend((first as u32).to_le_bytes());
        body.extend((BATCH as u32).to_le_bytes());
        for record in first..first + BATCH {
            body.extend(std::iter::repeat_n(record as u8, BLOCK));
        }
        sink.put(end, &body)?;
        if mode.ends_with("-tail") && first + BATCH == RECORDS {
            break;
        }
        let mut footer = [0; 16];
        footer[..8].copy_from_slice(SEAL);
        footer[8..].copy_from_slice(&checksum(&body).to_le_bytes());
        sink.put(end + body.len(), &footer)?;
        end += body.len() + footer.len();
        sink.publish(end)?;
        if mode == "window-tail"
            && let Sink::Window(file) = &sink
            && (file.write_at(&[1], PAGE as u64).is_ok()
                || file.write_at(&0u64.to_le_bytes(), 0).is_ok())
        {
            return Err(invalid("window permitted modifying sealed bytes"));
        }
    }
    println!("WAL_RAM_DONE {end} {}", start.elapsed().as_nanos());
    wait_for_observer()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_write_past_capacity_before_touching_ram() {
        let mut ram = Ram(std::ptr::null_mut());
        let cap = DATA_PAGES * FRAME;
        assert!(ram.copy(cap, &[1]).is_err());
        assert!(ram.copy(cap - 1, &[1, 2]).is_err());
        assert!(ram.copy(usize::MAX, &[1]).is_err());
    }
}
