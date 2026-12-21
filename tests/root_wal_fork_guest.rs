//! Static guest for tests/hardware/root_wal_fork.py.
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    thread,
    time::Duration,
};
const M: usize = 1 << 20;
const SEED: usize = 24 * M;
fn write(path: &str, bytes: &[u8]) {
    let mut f = fs::File::create(path).unwrap();
    f.write_all(bytes).unwrap();
    f.sync_all().unwrap();
}
fn main() {
    let args: Vec<_> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("set") => write("/cmd", args[2].as_bytes()),
        Some("get") => print!("{}", fs::read_to_string("/result").unwrap_or_default()),
        Some("pending") => fs::write("/pending", b"before fork").unwrap(),
        Some("synced") => write("/pending", b"before fork"),
        Some("scratch") => {
            let dir = env::temp_dir();
            assert_eq!(dir, std::path::Path::new("/dev/shm"));
            let path = dir.join("fork-scratch");
            fs::write(&path, b"temporary").unwrap();
            fs::remove_file(path).unwrap();
        }
        Some("random") => {
            let mut bytes = [0u8; 32];
            fs::File::open("/dev/urandom")
                .unwrap()
                .read_exact(&mut bytes)
                .unwrap();
            for byte in bytes {
                print!("{byte:02x}");
            }
        }
        Some("check") => {
            let bytes = fs::read("/seed").unwrap();
            assert_eq!(bytes.len(), SEED);
            assert!(bytes[1..].iter().all(|&b| b == 42));
            print!("{}", bytes[0])
        }
        _ => {
            let mut x = vec![0u8; 48 * M];
            std::hint::black_box(&mut x);
            let mut detached = fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open("/detached")
                .unwrap();
            fs::remove_file("/detached").unwrap();
            detached.write_all(&vec![53; 2 * M]).unwrap();
            detached.sync_all().unwrap();
            // Exceed the guest clean page budget before reading the unlinked file.
            write("/seed", &vec![42; SEED]);
            write("/stable", &vec![17; M / 4]);
            let mut fd = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/seed")
                .unwrap();
            write("/result", b"ready");
            let mut common = Vec::new();
            let mut prev = String::new();
            for _ in 0..4800 {
                thread::sleep(Duration::from_millis(50));
                let Ok(cmd) = fs::read_to_string("/cmd") else {
                    continue;
                };
                if cmd == prev || cmd.is_empty() {
                    continue;
                }
                match cmd.as_str() {
                    "prime" => {
                        fs::remove_file("/cmd").unwrap();
                        x.fill(71);
                        std::hint::black_box(&mut x);
                        fd.seek(SeekFrom::Start(M as u64 + 19)).unwrap();
                    }
                    "share" => {
                        common.resize(16 * M, 0x6au8);
                        for (i, page) in common.chunks_exact_mut(4096).enumerate() {
                            page[..8].copy_from_slice(&(i as u64).to_le_bytes());
                        }
                        std::hint::black_box(&mut common);
                    }
                    "read" => {
                        assert!(x.iter().all(|&v| v == 71));
                        assert!(!fs::exists("/detached").unwrap());
                        detached.seek(SeekFrom::Start(0)).unwrap();
                        let mut data = Vec::new();
                        detached.read_to_end(&mut data).unwrap();
                        assert_eq!(data, vec![53; 2 * M]);
                    }
                    "verify" => {
                        assert_eq!(fs::read("/image-data").unwrap(), vec![83; 4096]);
                        assert!(x[..8 * M].iter().all(|&v| v == x[0]));
                        assert!(x[8 * M..].iter().all(|&v| v == 71));
                        assert_eq!(fd.stream_position().unwrap(), 1);
                        assert_eq!(fs::read("/stable").unwrap(), vec![17; M / 4]);
                        assert_eq!(fs::read("/delta").unwrap(), vec![x[0]; 2 * M]);
                    }
                    "append" => write("/delta", &vec![x[0]; 2 * M]),
                    _ => {
                        let id = cmd.parse::<u8>().unwrap();
                        assert!(x.iter().all(|&v| v == 71));
                        assert_eq!(fd.stream_position().unwrap(), M as u64 + 19);
                        let mut b = [0; 1];
                        fd.read_exact(&mut b).unwrap();
                        assert_eq!(b, [42]);
                        x[..8 * M].fill(id);
                        std::hint::black_box(&mut x);
                        fd.seek(SeekFrom::Start(0)).unwrap();
                        fd.write_all(&[id]).unwrap();
                        fd.sync_all().unwrap();
                    }
                }
                prev = cmd;
                write(
                    "/result",
                    format!("{prev}:{}:{}", x[0], x[47 * M]).as_bytes(),
                );
            }
        }
    }
}
