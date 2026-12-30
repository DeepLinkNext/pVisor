//! Seeded byte-framing faults at reader-buffer and maximum-line boundaries.
#![cfg(unix)]
use pvisor_core::trace::{MAX_TRACE_BYTES, Observation, TraceEntry, TraceFile};
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn an_interrupted_visit_does_not_mutate_or_poison_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trace");
    let file = TraceFile::open(&path).unwrap();
    let event = |id: &str| TraceEntry {
        id: id.to_owned(),
        trace_id: "trace".into(),
        observed_at_unix_ms: 1,
        caused_by: vec![],
        data: Observation {
            domain: "llm".into(),
            name: "llm.request".into(),
            version: 1,
            payload: serde_json::json!({}),
        },
    };
    file.append(event("one")).unwrap();
    file.append(event("two")).unwrap();
    let before = fs::read(&path).unwrap();
    let mut visited = Vec::new();
    let error = file
        .visit(|record| {
            visited.push(record.event.id);
            anyhow::bail!("stop reading")
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "stop reading");
    assert_eq!(visited, ["one"]);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(file.append(event("three")).unwrap().offset, 2);
    let mut records = Vec::new();
    file.visit(|record| {
        records.push(record);
        Ok(())
    })
    .unwrap();
    assert_eq!(records, file.records().unwrap());
}

#[test]
fn seeded_framing_limits_reject_complete_damage_and_recover_bounded_tails() {
    let first = std::env::var("PVISOR_CHAOS_FIRST_SEED")
        .map(|value| value.parse::<u64>().unwrap())
        .unwrap_or(202611120001);
    let count = std::env::var("PVISOR_CHAOS_SEED_COUNT")
        .map(|value| value.parse::<u64>().unwrap())
        .unwrap_or(16);
    assert!((1..=4096).contains(&count));
    let limit = MAX_TRACE_BYTES + 4096;
    let mut repaired = 0;
    let mut oversized = 0;
    let mut complete_rejected = 0;
    for seed in first..first.checked_add(count).unwrap() {
        // Keep failure evidence; successful fixtures are explicitly removed.
        let root = tempfile::Builder::new()
            .prefix("frame-")
            .tempdir()
            .unwrap()
            .keep();
        eprintln!("framing seed={seed} fixture={}", root.display());
        let path = root.join("trace");
        let journal = TraceFile::open(&path).unwrap();
        let mut random = seed | 1;
        let mut events: Vec<TraceEntry> = Vec::new();
        let mut receipts = Vec::new();
        for index in 0..3 {
            let event = TraceEntry {
                id: format!("event-{seed}-{index}"),
                trace_id: format!("trace-{seed}"),
                observed_at_unix_ms: 1,
                caused_by: events
                    .last()
                    .map(|e| vec![e.id.clone()])
                    .unwrap_or_default(),
                data: Observation {
                    domain: "journal-framing".into(),
                    name: "prefix".into(),
                    version: 1,
                    payload: serde_json::json!({
                        "seed":seed,
                        "index":index,
                        "text":"零\n\0\\\"".repeat((next(&mut random) % 1024 + 1) as usize)
                    }),
                },
            };
            receipts.push(journal.append(event.clone()).unwrap());
            events.push(event);
        }
        let records = journal.records().unwrap();
        assert_eq!(records.len(), events.len());
        for (index, ((record, event), receipt)) in
            records.iter().zip(&events).zip(&receipts).enumerate()
        {
            assert_eq!(&record.event, event);
            assert_eq!(&record.position, receipt);
            assert_eq!(record.position.offset, index as u64);
            assert_eq!(record.position.journal, receipts[0].journal);
        }
        drop(journal);
        let good = fs::read(&path).unwrap();
        let serialized_record = serde_json::to_vec(&records[2]).unwrap();
        let sizes = [0, 1, 7, 8191, 8192, 8193, limit - 1, limit, limit + 1];
        for kind in 0..12 {
            let mut damaged = good.clone();
            let reject_complete = kind == 11;
            let reject_size = kind == 8;
            if kind < sizes.len() {
                // No newline anywhere: invalid UTF-8 still represents an
                // incomplete tail, not a corrupt complete frame.
                let pattern = [0x80, 0xff, b'{', b'"', b'\\', b' '];
                let byte = pattern[(next(&mut random) % pattern.len() as u64) as usize];
                damaged.extend(std::iter::repeat_n(byte, sizes[kind]));
            } else if kind == 9 {
                // Even a complete JSON value is uncommitted framing without LF.
                damaged.extend_from_slice(&serialized_record);
            } else if kind == 10 {
                let cut = 1 + next(&mut random) as usize % (serialized_record.len() - 1);
                damaged.extend_from_slice(&serialized_record[..cut]);
            } else {
                // A complete invalid frame must prevent all repair, including
                // truncating a later otherwise-repairable tail.
                match seed % 4 {
                    0 => damaged.extend_from_slice(b"\xff\n"),
                    1 => damaged.extend_from_slice(b"{}\n"),
                    2 => {
                        let mut invalid = serde_json::to_value(&records[0]).unwrap();
                        invalid["position"]["offset"] = 4.into();
                        damaged.extend(serde_json::to_vec(&invalid).unwrap());
                        damaged.push(b'\n');
                    }
                    _ => {
                        let mut invalid = serde_json::to_value(&records[0]).unwrap();
                        invalid["position"]["offset"] = 3.into();
                        invalid["event"]["id"] = format!("invalid-{seed}").into();
                        invalid["event"]["trace_id"] = serde_json::json!("");
                        damaged.extend(serde_json::to_vec(&invalid).unwrap());
                        damaged.push(b'\n');
                    }
                }
                damaged.extend(std::iter::repeat_n(
                    0xfe,
                    1 + (next(&mut random) % 8193) as usize,
                ));
            }
            fs::write(&path, &damaged).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            if kind == 0 {
                assert_eq!(TraceFile::read(&path).unwrap(), records);
            } else {
                assert!(TraceFile::read(&path).is_err(), "seed={seed} kind={kind}");
            }
            assert_eq!(fs::read(&path).unwrap(), damaged);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
            if reject_complete || reject_size {
                assert!(TraceFile::open(&path).is_err(), "seed={seed} kind={kind}");
                assert_eq!(fs::read(&path).unwrap(), damaged);
                if reject_complete {
                    complete_rejected += 1;
                } else {
                    oversized += 1;
                }
                // Explicit fixture repair, not product recovery of corruption.
                fs::write(&path, &good).unwrap();
            } else if kind != 0 {
                repaired += 1;
            }
            let recovered = TraceFile::open(&path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), good, "seed={seed} kind={kind}");
            assert_eq!(recovered.records().unwrap(), records);
            let mut healthy = events[2].clone();
            healthy.id = format!("healthy-{seed}-{kind}");
            let receipt = recovered.append(healthy.clone()).unwrap();
            assert_eq!(receipt.offset, 3);
            assert_eq!(receipt.journal, receipts[0].journal);
            let keeper = recovered.clone();
            drop(recovered);
            assert!(TraceFile::open(&path).is_err());
            assert!(TraceFile::read(&path).is_err());
            drop(keeper);
            let after = TraceFile::read(&path).unwrap();
            assert_eq!(after.len(), 4);
            assert_eq!(&after[..3], records.as_slice());
            assert_eq!(after[3].event, healthy);
            let reopened = TraceFile::open(&path).unwrap();
            assert_eq!(reopened.records().unwrap(), after);
            drop(reopened);
        }
        fs::remove_dir_all(&root).unwrap();
    }
    eprintln!(
        "framing seeds={count} cases={} repaired={repaired} oversized_rejected={oversized} complete_rejected={complete_rejected} healthy_appends={} reopen_checks={} failure_fixtures=0",
        count * 12,
        count * 12,
        count * 24
    );
}
