//! Host-only guest control messages; process policy belongs to the launch contract.
#![deny(missing_docs)]
#[cfg(test)]
use crate::api::Request;
use crate::api::{GuestFrameRead, GuestFrameWrite, GuestSignal, MAX_FRAME};
use serde::Serialize;
use std::io::{self, Read, Write};

impl GuestSignal for str {
    fn parse_signal(&self) -> io::Result<i32> {
        let value = self;
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported image stop signal {value}"),
            )
        };
        if let Ok(number) = value.parse::<i32>() {
            return if (1..=64).contains(&number) {
                Ok(number)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid signal",
                ))
            };
        }
        Ok(match value.strip_prefix("SIG").unwrap_or(value) {
            "TERM" | "" => 15,
            "KILL" => 9,
            "INT" => 2,
            "QUIT" => 3,
            "HUP" => 1,
            "USR1" => 10,
            "USR2" => 12,
            "WINCH" => 28,
            _ => return Err(invalid()),
        })
    }
}

/// Write one bounded frame. Failure may follow a partial write; do not retry it.
impl<W: Write + ?Sized> GuestFrameWrite for W {
    fn write_frame<T: Serialize>(&mut self, value: &T) -> io::Result<()> {
        // A separate length write costs a second vsock packet even for Ready.
        let mut frame = Vec::with_capacity(128);
        frame.extend_from_slice(&[0; 4]);
        serde_json::to_writer(&mut frame, value)?;
        let len = frame.len() - 4;
        if len > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest control frame exceeds 1 MiB",
            ));
        }
        frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
        self.write_all(&frame)
    }
}

/// Read one frame without allocating beyond the protocol bound.
impl<R: Read + ?Sized> GuestFrameRead for R {
    fn read_frame<T: serde::de::DeserializeOwned>(&mut self) -> io::Result<T> {
        let mut size = [0; 4];
        self.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if size > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "guest control frame exceeds 1 MiB",
            ));
        }
        let mut bytes = vec![0; size];
        self.read_exact(&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_stop_signals_have_one_host_independent_parser() {
        for (spelling, expected) in [
            ("", 15),
            ("TERM", 15),
            ("SIGTERM", 15),
            ("KILL", 9),
            ("SIGINT", 2),
            ("QUIT", 3),
            ("HUP", 1),
            ("USR1", 10),
            ("SIGUSR2", 12),
            ("WINCH", 28),
            ("1", 1),
            ("64", 64),
        ] {
            assert_eq!(GuestSignal::parse_signal(spelling).unwrap(), expected);
        }
        for invalid in ["0", "65", "-1", "term", "SIGUNKNOWN", "15x"] {
            assert!(GuestSignal::parse_signal(invalid).is_err(), "{invalid}");
        }
    }
    #[rstest::rstest]
    #[case(usize::MAX)]
    #[case(2)]
    fn frame_writes_keep_the_wire_format_with_short_writes(#[case] limit: usize) {
        struct Sink {
            bytes: Vec<u8>,
            limit: usize,
            calls: usize,
        }
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                let n = self.limit.min(bytes.len());
                self.bytes.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut sink = Sink {
            bytes: Vec::new(),
            limit,
            calls: 0,
        };
        let ping = Request::Ping {};
        let body = serde_json::to_vec(&ping).unwrap();
        sink.write_frame(&ping).unwrap();
        assert_eq!(sink.calls, (4 + body.len()).div_ceil(limit));
        assert_eq!(&sink.bytes[..4], &(body.len() as u32).to_be_bytes());
        assert_eq!(&sink.bytes[4..], body);
        let calls = sink.calls;
        assert!(sink.write_frame(&"x".repeat(MAX_FRAME)).is_err());
        assert_eq!(sink.calls, calls);
    }

    #[test]
    fn frames_reject_oversize_and_unknown_operations() {
        assert!(
            GuestFrameRead::read_frame::<Request>(&mut &((MAX_FRAME + 1) as u32).to_be_bytes()[..])
                .is_err()
        );
        let mut bytes = Vec::new();
        GuestFrameWrite::write_frame(&mut bytes, &Request::Stop { signal: 15 }).unwrap();
        assert!(matches!(
            GuestFrameRead::read_frame::<Request>(&mut &bytes[..]).unwrap(),
            Request::Stop { signal: 15 }
        ));
        assert!(
            serde_json::from_str::<Request>(r#"{"operation":"Ping","host_path":"/"}"#).is_err()
        );
    }

    #[test]
    fn allocator_request_has_no_machine_code_or_address_input() {
        let request = Request::ReclaimAllocator {
            pid: 23,
            generation: 4,
            trim: true,
        };
        let mut frame = Vec::new();
        GuestFrameWrite::write_frame(&mut frame, &request).unwrap();
        assert!(matches!(
            GuestFrameRead::read_frame::<Request>(&mut &frame[..]).unwrap(),
            Request::ReclaimAllocator {
                pid: 23,
                generation: 4,
                trim: true
            }
        ));
        assert!(serde_json::from_str::<Request>(
            r#"{"operation":"ReclaimAllocator","pid":23,"generation":4,"trim":true,"shellcode":[204]}"#
        ).is_err());
    }
}
