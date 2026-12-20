//! Bounded rootfs trace. The guest's FUSE unique is a label, never an index.

use std::io::{ErrorKind, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Request;

const LIMIT: usize = 32768;

pub(super) struct Trace {
    epoch: Instant,
    samples: Mutex<Samples>,
}

#[derive(serde::Serialize)]
struct Samples {
    // unique, opcode, queue, inline, start_ns, service_ns
    requests: Vec<(u64, u32, usize, bool, u64, u64)>,
    dropped: u64,
}

impl Trace {
    pub(super) fn new() -> Self {
        Self {
            epoch: Instant::now(),
            samples: Mutex::new(Samples {
                requests: Vec::with_capacity(LIMIT),
                dropped: 0,
            }),
        }
    }

    pub(super) fn record(&self, request: &Request, inline: bool, start: Instant) {
        let elapsed = start.elapsed().as_nanos() as u64;
        let mut samples = self.samples.lock().unwrap();
        if samples.requests.len() == LIMIT {
            samples.dropped += 1;
            return;
        }
        samples.requests.push((
            request.header.unique,
            request.header.opcode,
            request.queue,
            inline,
            start.duration_since(self.epoch).as_nanos() as u64,
            elapsed,
        ));
    }

    pub(super) fn emit(&self) {
        let samples = self.samples.lock().unwrap();
        let mut line = b"rngk-fs-trace ".to_vec();
        if serde_json::to_writer(&mut line, &*samples).is_err() {
            return;
        }
        line.push(b'\n');
        // Task stdio may leave stderr nonblocking. A full pipe must neither
        // truncate a healthy reader's trace nor indefinitely delay VM exit.
        let mut stderr = std::io::stderr().lock();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut pending = line.as_slice();
        while !pending.is_empty() && Instant::now() < deadline {
            match stderr.write(pending) {
                Ok(0) => break,
                Ok(n) => pending = &pending[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
    }
}
