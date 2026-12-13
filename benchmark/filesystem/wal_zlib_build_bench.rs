//! Benchmark: B-FS-ENG (benchmark/REGISTRY.md#b-fs-eng), role engineering A/B.
//! Motivation: compare incremental zlib build cost across ext4, ordinary rootfs stage and WAL rootfs stage.
//! Conclusion sought: retain paired guest build clocks and per-arm artifact checks for CI regression review.
//! Design: 24 rotated paired blocks; each operation primes zlib, changes adler32.c, then times one archive update.
use criterion::{Criterion, SamplingMode};
use std::{env, fs, io::Write, process::Command, time::Duration};

fn main() {
    let mut args = env::args().skip(1);
    let output = args.next().expect("output directory");
    let data = std::path::Path::new(&output);
    let mut raw = fs::File::create_new(data.join("zlib-build-trials.tsv")).unwrap();
    writeln!(raw, "block\tarm\telapsed_ns\tobject_bytes\tarchive_bytes").unwrap();
    let mut criterion = Criterion::default()
        .without_plots()
        .output_directory(&data.join("criterion"));
    let mut group = criterion.benchmark_group("wal-zlib-incremental-build");
    group
        .sample_size(24)
        .sampling_mode(SamplingMode::Flat)
        // Keep one three-arm block per Criterion sample; VM launches are outside the returned clock.
        .warm_up_time(Duration::from_nanos(1))
        .measurement_time(Duration::from_nanos(1));
    let arms = ["native", "rootfs-control", "rootfs-wal-zstd"];
    let mut block = 0;
    group.bench_function("three-arm-block", |bencher| {
        bencher.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                let mut artifacts = None;
                for offset in 0..arms.len() {
                    let arm = arms[(block + offset) % arms.len()];
                    let stderr =
                        fs::File::create(data.join(format!("{block}-{arm}.stderr"))).unwrap();
                    let output = Command::new("timeout")
                        .args([
                            "180",
                            "/usr/bin/python3",
                            "benchmark/filesystem/wal_scan_launch.py",
                            arm,
                            "zlib-build",
                        ])
                        .stderr(stderr)
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "block {block} {arm}: {}: {}",
                        output.status,
                        String::from_utf8_lossy(&output.stdout)
                    );
                    let stdout = String::from_utf8(output.stdout).unwrap();
                    let fields: Vec<_> = stdout.split_whitespace().collect();
                    assert_eq!(fields.len(), 4, "{stdout}");
                    assert_eq!(fields[0], "ZLIB_BUILD");
                    let elapsed_ns = fields[1].parse::<u64>().unwrap();
                    let object_bytes = fields[2].parse::<u64>().unwrap();
                    let archive_bytes = fields[3].parse::<u64>().unwrap();
                    assert!(elapsed_ns > 0 && object_bytes > 0 && archive_bytes > 0);
                    let current = (object_bytes, archive_bytes);
                    if let Some(expected) = artifacts {
                        assert_eq!(current, expected, "artifact sizes differ in block {block}");
                    } else {
                        artifacts = Some(current);
                    }
                    writeln!(
                        raw,
                        "{block}\t{arm}\t{elapsed_ns}\t{object_bytes}\t{archive_bytes}"
                    )
                    .unwrap();
                    total += Duration::from_nanos(elapsed_ns);
                }
                block += 1;
            }
            total
        })
    });
    group.finish();
}
