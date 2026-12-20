//! Static workload for B-UKSM-COW. The original process owns the mapping.
#[path = "../criterion/src/memory/fixture.rs"]
mod fixture;

use std::{fs, io::Write, thread, time::Duration};

const HALF: usize = fixture::SIZE / 4096 / 2;

fn fill(data: &mut [u8], id: u64, from: usize, to: usize) {
    for (index, page) in data.chunks_exact_mut(4096).enumerate() {
        if (from..to).contains(&(index % HALF)) {
            page.copy_from_slice(&fixture::page(
                "random-shared",
                id,
                index,
                if id == 0 { 0 } else { 100 },
            ));
        }
    }
}

fn check(data: &[u8], id: u64, changed: usize) {
    for (index, page) in std::hint::black_box(data).chunks_exact(4096).enumerate() {
        let percent = if index % HALF < changed { 100 } else { 0 };
        assert!(
            page == fixture::page("random-shared", id, index, percent),
            "page {index} changed"
        );
    }
}

fn ack(message: &str) {
    println!("UKSM-COW {message}");
    std::io::stdout().flush().unwrap();
}

fn receive() -> String {
    for _ in 0..1200 {
        match fs::read_to_string("/command") {
            Ok(command) => {
                fs::remove_file("/command").unwrap();
                return command;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                thread::sleep(Duration::from_millis(200))
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("command timeout")
}

fn main() {
    if let Some(command) = std::env::args().nth(1) {
        fs::write("/next", command).unwrap();
        fs::rename("/next", "/command").unwrap();
        return;
    }
    let mut data = vec![0; fixture::SIZE];
    fill(&mut data[..fixture::SIZE / 2], 0, 0, HALF);
    ack("base");
    let start = receive();
    let id = start
        .strip_prefix("start-")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=4).contains(&id));
    check(&data[..fixture::SIZE / 2], 0, 0);
    for (i, page) in data[fixture::SIZE / 2..].chunks_exact_mut(4096).enumerate() {
        page.copy_from_slice(&fixture::page("random-shared", 0, HALF + i, 0));
    }
    check(&data, id, 0);
    ack(&start);
    let mut changed = 0;
    for (phase, next) in [
        ("read", 0),
        ("quarter", HALF / 4),
        ("full", HALF),
        ("verify", HALF),
    ] {
        let command = receive();
        assert_eq!(command, format!("{phase}-{id}"));
        check(&data, id, changed);
        fill(&mut data, id, changed, next);
        check(&data, id, next);
        changed = next;
        ack(&command);
    }
}

#[test]
fn quarter_write_splits_both_halves_and_leaves_peers_unchanged() {
    let mut bytes = vec![0; fixture::SIZE];
    fill(&mut bytes, 0, 0, HALF);
    fill(&mut bytes, 3, 0, HALF / 4);
    for (index, page) in bytes.chunks_exact(4096).enumerate() {
        let written = index < 2048 || (8192..10240).contains(&index);
        let original = fixture::page("random-shared", 0, index, 0);
        if written {
            assert!(page != original);
            assert!(page != fixture::page("random-shared", 4, index, 100));
        } else {
            assert!(page == original);
        }
    }
    check(&bytes, 3, HALF / 4);
    fill(&mut bytes, 3, HALF / 4, HALF);
    check(&bytes, 3, HALF);
}
