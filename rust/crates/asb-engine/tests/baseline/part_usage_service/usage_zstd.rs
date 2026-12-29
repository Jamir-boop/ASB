//! `test/usage-zstd.test.mjs`, the test with the service. The other two are in `asb-core`.

use std::fs;

use super::*;

#[test]
fn plain_wins_over_its_compressed_copy_archived_and_valid_files_survive_a_corrupt_stream() {
    run(async {
        let bench = Bench::new();
        bench.add_source("codex", "codex", "");
        let rollout = |output: i64| codex_rollout(BASE - 60_000, 10, 3, output);
        let compressed = |output: i64| zstd::encode_all(rollout(output).as_bytes(), 3).unwrap();
        bench.write("codex/sessions/a.jsonl", &[rollout(5)]);
        fs::write(bench.path("codex/sessions/a.jsonl.zst"), compressed(99)).unwrap();
        fs::write(bench.path("codex/sessions/bad.jsonl.zst"), "broken").unwrap();
        fs::create_dir(bench.path("codex/archived_sessions")).unwrap();
        let archived = bench.path("codex/archived_sessions/b.jsonl.zst");
        fs::write(&archived, compressed(7)).unwrap();
        let usage = bench.service_without_ledger();
        let output = async || {
            usage.refresh().await;
            output_sum(&hourly(&usage, "24h")["usage"])
        };
        assert_eq!(output().await, 12);
        let read = usage.stats().bytes_read;
        assert_eq!(output().await, 12);
        assert_eq!(usage.stats().bytes_read, read + 6, "only the corrupt file is read again");
        fs::write(&archived, compressed(80)).unwrap();
        // The new file can have the same size, and a fast PC gives it the same time.
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        fs::File::options().append(true).open(&archived).unwrap().set_modified(later).unwrap();
        assert_eq!(output().await, 85);
        fs::write(&archived, "broken").unwrap();
        assert_eq!(output().await, 5, "a corrupt replacement does not retain old usage");
    });
}
