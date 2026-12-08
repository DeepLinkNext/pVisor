//! B-FS-ENG paired first scan, using a fresh VM and window per invocation.
use criterion::{Criterion, SamplingMode};
use std::{env, fs, io::Write, path::Path, process::Command, time::Duration};

fn main() {
    let mut args = env::args().skip(1);
    let out = args.next().expect("output directory");
    let expected = args.next().expect("fixture file and byte counts");
    let data = Path::new(&out);
    let mut raw = fs::File::create_new(data.join("trials.tsv")).unwrap();
    writeln!(raw, "block\tarm\tfiles\tbytes\telapsed_ns").unwrap();
    let mut criterion = Criterion::default()
        .without_plots()
        .output_directory(&data.join("criterion"));
    let mut group = criterion.benchmark_group("wal-repository-first-scan");
    group
        .sample_size(20)
        .sampling_mode(SamplingMode::Flat)
        .warm_up_time(Duration::from_millis(1))
        .measurement_time(Duration::from_millis(100));
    let arms = [
        "native",
        "vfs-control",
        "vfs-wal",
        "rootfs-control",
        "rootfs-wal",
    ];
    let mut block = 0;
    group.bench_function("five-arm-block", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                // Rotate starts and reverse direction every five blocks.
                for position in 0..arms.len() {
                    let offset = if block / arms.len() % 2 == 0 {
                        position
                    } else {
                        arms.len() - position
                    };
                    let arm = arms[(block + offset) % arms.len()];
                    let log = fs::File::create(data.join(format!("{block}-{arm}.stderr"))).unwrap();
                    let result = Command::new("timeout")
                        .args([
                            "90",
                            "/usr/bin/python3",
                            "benchmark/filesystem/wal_scan_launch.py",
                            arm,
                        ])
                        .stderr(log)
                        .output()
                        .unwrap();
                    assert!(
                        result.status.success(),
                        "block {block} {arm}: {}: {}",
                        result.status,
                        String::from_utf8_lossy(&result.stdout)
                    );
                    let stdout = String::from_utf8(result.stdout).unwrap();
                    let fields: Vec<_> = stdout.split_whitespace().collect();
                    assert_eq!(fields.len(), 4, "{stdout}");
                    assert_eq!(fields[0], "SCAN");
                    assert_eq!(format!("{} {}", fields[1], fields[2]), expected);
                    total += Duration::from_nanos(fields[3].parse().unwrap());
                    writeln!(
                        raw,
                        "{block}\t{arm}\t{}\t{}\t{}",
                        fields[1], fields[2], fields[3]
                    )
                    .unwrap();
                }
                block += 1;
            }
            total
        })
    });
    group.finish();
}
