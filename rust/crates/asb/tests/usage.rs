//! Ported baseline tests (`test/asb-usage.test.mjs`) and edge-case tests for `asb::usage`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use asb::instance::service_runtime_path;
use asb::usage::{MAX_BYTES, UsageOptions, format_number_en_us, format_size, format_stamp, main as usage_main};
use asb_core::js;
use asb_core::platform::{Env, Platform};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::LocalSet;

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn run_local<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = LocalSet::new();
    local.block_on(&runtime, future)
}

#[cfg(unix)]
fn chmod(path: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct MockEngine {
    _temp: tempfile::TempDir,
    home: String,
    env: Env,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl MockEngine {
    async fn start(replies: Vec<(u16, String)>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_str().unwrap().to_owned();
        let folder = |name: &str| temp.path().join(name).to_str().unwrap().to_owned();
        let env = Env::from([
            ("HOME".to_owned(), home.clone()),
            ("XDG_RUNTIME_DIR".to_owned(), folder("runtime")),
            ("LOCALAPPDATA".to_owned(), folder("local")),
        ]);
        let service_file = service_runtime_path(&env, Platform::CURRENT, &home);
        let asb_dir = Path::new(&service_file).parent().unwrap();
        fs::create_dir_all(asb_dir).unwrap();
        #[cfg(unix)]
        chmod(asb_dir, 0o700);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(
            &service_file,
            format!("{{\"schema\":1,\"pid\":{},\"port\":{port},\"sourceToken\":\"{TOKEN}\"}}\n", std::process::id()),
        )
        .unwrap();
        #[cfg(unix)]
        chmod(&service_file, 0o600);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen.clone();
        let mut queue = VecDeque::from(replies);
        tokio::task::spawn_local(async move {
            while let Some((status, body)) = queue.pop_front() {
                let Ok((mut socket, _)) = listener.accept().await else { break };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 8192];
                let mut content_len = 0usize;
                let mut header_end = None;
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.split("\r\n") {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                let end = header_end.unwrap_or(raw.len());
                let head = String::from_utf8_lossy(&raw[..end]);
                assert!(head.contains(&format!("\r\nX-ASB-Source-Token: {TOKEN}\r\n")), "{head}");
                let first_line = head.split("\r\n").next().unwrap_or("");
                let route = first_line.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                let req_body = String::from_utf8_lossy(&raw[end..raw.len().min(end + content_len)]).into_owned();
                seen_clone.lock().unwrap().push((route, req_body));
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });

        Self { _temp: temp, home, env, seen }
    }

    async fn run(&self, args: &[&str], now_ms: Option<i64>, cwd: Option<&str>) -> (i32, Vec<String>, Vec<String>) {
        let out = RefCell::new(Vec::new());
        let err = RefCell::new(Vec::new());
        let print = |line: &str| out.borrow_mut().push(line.to_owned());
        let print_error = |line: &str| err.borrow_mut().push(line.to_owned());
        let mut opts = UsageOptions::new(&self.env, &self.home, Platform::CURRENT);
        opts.print = &print;
        opts.print_error = &print_error;
        opts.now_ms = now_ms;
        opts.cwd = cwd;
        let code = usage_main(args, &opts).await;
        (code, out.into_inner(), err.into_inner())
    }
}

#[test]
fn formatting_helpers_preserve_en_us_commas_1024_kb_bug_and_js_half_up_mb() {
    assert_eq!(format_number_en_us(0), "0");
    assert_eq!(format_number_en_us(1201), "1,201");
    assert_eq!(format_number_en_us(1_000_000), "1,000,000");

    assert_eq!(format_size(0.0), "0 bytes");
    assert_eq!(format_size(1.0), "1 byte");
    assert_eq!(format_size(1023.0), "1,023 bytes");
    assert_eq!(format_size(1024.0), "1 KB");
    // Baseline bug (`scripts/asb-usage.mjs:49`): 1048064..=1048575 prints `1024 KB`, not `1.0 MB`.
    assert_eq!(format_size(1_048_064.0), "1024 KB");
    assert_eq!(format_size(1_048_575.0), "1024 KB");
    assert_eq!(format_size(1_048_576.0), "1.0 MB");
    // JS toFixed(1) rounds half-up: 1_310_720 / 1_048_576 = 1.25 -> `1.3 MB`, not IEEE half-to-even `1.2 MB`.
    assert_eq!(format_size(1_310_720.0), "1.3 MB");
    assert_eq!(format_size(1_310_719.0), "1.2 MB");

    let stamp = format_stamp(1_760_000_000_000.0);
    assert_eq!(stamp.len(), 16);
    assert_eq!(&stamp[4..5], "-");
    assert_eq!(&stamp[10..11], " ");
    assert_eq!(&stamp[13..14], ":");
}

#[test]
fn export_and_import_cover_commas_surrogates_modes_a_large_file_a_pipe_and_baseline_bugs() {
    run_local(async {
        let export_json = r#"{"schema":1,"machines":[{"name":"pc-\ud83d","records":[[1,"claude","m",1,0,0,1]]},{"name":"b","records":[[1,"codex","m",1,0,0,1],[2,"codex","m",1,0,0,1]]}]}"#.to_owned();
        let import_reply = r#"{"machines":[{"name":"pc-\ud83d","hours":1201},{"name":"b","hours":1}]}"#.to_owned();
        let engine = MockEngine::start(vec![(200, export_json.clone()), (200, import_reply)]).await;
        let out_file = Path::new(&engine.home).join("usage-out.json");
        let out_str = out_file.to_str().unwrap();

        // Export writes compact JSON with mode 0600, keeping lone surrogate intact.
        let (code, out, err) = engine.run(&["export", out_str], None, None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out, vec![format!("Saved the usage of 2 machines (3 hours) to {out_str}.")]);
        assert_eq!(fs::read_to_string(&out_file).unwrap(), export_json);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::symlink_metadata(&out_file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // Exporting again to an existing file refuses before calling the engine.
        let (code, _, err) = engine.run(&["export", out_str], None, None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec![format!("asb usage: {out_str} exists. Choose a new file name.")]);

        // Baseline bug #1 (`scripts/asb-usage.mjs:27`): non-ENOENT stat error (ENOTDIR) prints `<file> exists...`.
        // Windows gives ENOENT there.
        #[cfg(unix)]
        {
            let not_dir_target = format!("{out_str}/nested.json");
            let (code, _, err) = engine.run(&["export", &not_dir_target], None, None).await;
            assert_eq!(code, 1);
            assert_eq!(err, vec![format!("asb usage: {not_dir_target} exists. Choose a new file name.")]);
        }

        // Import posts JSON and prints en-US commas + lone surrogate as U+FFFD.
        let (code, out, err) = engine.run(&["import", out_str], None, None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out, vec!["Imported the usage of 2 machines: pc-\u{fffd} (1,201 hours), b (1 hour)."]);
        assert_eq!(engine.seen.lock().unwrap()[1].0, "POST /api/usage/import");

        // Import rejects a missing file, invalid JSON, a folder, and a sparse file above 64 MiB.
        let missing = Path::new(&engine.home).join("missing.json");
        let (code, _, err) = engine.run(&["import", missing.to_str().unwrap()], None, None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec![format!("asb usage: Cannot read {}.", missing.display())]);

        let bad = Path::new(&engine.home).join("bad.json");
        fs::write(&bad, "not-json").unwrap();
        let (code, _, err) = engine.run(&["import", bad.to_str().unwrap()], None, None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec!["asb usage: This file is not an ASB usage export."]);

        let huge = Path::new(&engine.home).join("huge.json");
        let f = fs::File::create(&huge).unwrap();
        f.set_len((MAX_BYTES as u64) + 1).unwrap();
        let (code, _, err) = engine.run(&["import", huge.to_str().unwrap()], None, None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec!["asb usage: The file is too large for an ASB usage export."]);

        let (code, _, err) = engine.run(&["import", &engine.home], None, None).await;
        assert_eq!((code, err), (1, vec!["asb usage: This file is not an ASB usage export.".to_owned()]));

        // A pipe with a writer: `asb usage import <(zcat usage.json.gz)`.
        #[cfg(unix)]
        {
            let engine = MockEngine::start(vec![(200, r#"{"machines":[]}"#.into())]).await;
            let fifo = Path::new(&engine.home).join("pipe.json");
            rustix::fs::mknodat(
                rustix::fs::CWD,
                &fifo,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
                0,
            )
            .unwrap();
            let writer = std::thread::spawn({
                let fifo = fifo.clone();
                move || fs::write(fifo, "{\"schema\": 1, \"machines\": []}\n").unwrap()
            });
            let (code, out, err) = engine.run(&["import", fifo.to_str().unwrap()], None, None).await;
            writer.join().unwrap();
            assert_eq!((code, out), (0, vec!["Imported the usage of 0 machines: .".to_owned()]), "{err:?}");
            assert_eq!(engine.seen.lock().unwrap()[0].1, r#"{"schema":1,"machines":[]}"#);
        }

        let mut records = String::from(r#"{"schema":1,"machines":[{"name":"big","records":["#);
        for i in 0..25_000 {
            if i > 0 {
                records.push(',');
            }
            records.push_str("[1700000000000,\"claude\",\"claude-sonnet-4\",100,200,300,400]");
        }
        records.push_str("]}]}");
        assert!(records.len() > 1024 * 1024);
        let big_engine = MockEngine::start(vec![
            (200, records.clone()),
            (200, r#"{"machines":[{"name":"big","hours":25000}]}"#.into()),
        ])
        .await;
        let big_file = Path::new(&big_engine.home).join("big.json");
        let (code, out, err) = big_engine.run(&["export", big_file.to_str().unwrap()], None, None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out, vec![format!("Saved the usage of 1 machine (25,000 hours) to {}.", big_file.display())]);
        assert_eq!(fs::read_to_string(&big_file).unwrap(), records);

        let (code, out, err) = big_engine.run(&["import", big_file.to_str().unwrap()], None, None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out, vec!["Imported the usage of 1 machine: big (25,000 hours)."]);
    });
}

#[test]
fn backup_commands_status_formatting_options_errors_and_null_made_bug() {
    run_local(async {
        let now_ms = 1_760_000_000_000i64;
        let status_body = format!(
            "{{\"enabled\":true,\"time\":\"03:00\",\"keep\":1,\"folder\":\"\",\"path\":\"/cfg/backups\",\"nextAtMs\":{},\"running\":true,\"files\":[{{\"name\":\"a.json\",\"modifiedAtMs\":{},\"bytes\":1}},{{\"name\":\"b.json\",\"modifiedAtMs\":{},\"bytes\":1048064}},{{\"name\":\"c.json\",\"modifiedAtMs\":{},\"bytes\":1310720}}],\"lastError\":{{\"atMs\":{},\"message\":\"disk full\"}}}}",
            now_ms + 3_600_000,
            now_ms - 60_000,
            now_ms - 120_000,
            now_ms - 180_000,
            now_ms - 30_000,
        );
        let updated_status = format!(
            "{{\"enabled\":true,\"time\":\"04:30\",\"keep\":7,\"folder\":\"/work/custom\",\"path\":\"/work/custom\",\"nextAtMs\":{},\"running\":false,\"files\":[],\"lastError\":null}}",
            now_ms - 1000
        );
        let engine = MockEngine::start(vec![
            (200, status_body.clone()),
            (200, status_body),
            (200, updated_status),
            (200, r#"{"made":{"machines":1,"hours":1201,"path":"/cfg/backups/f.json"}}"#.into()),
            (200, r#"{"made":null}"#.into()),
            (404, r#"{"error":"Not found"}"#.into()),
        ])
        .await;

        // 1. `backup` status printing.
        let (code, out, err) = engine.run(&["backup"], Some(now_ms), None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out[0], "Daily backup: on, at 03:00. Keeps 1 file.");
        assert_eq!(out[1], "Folder: /cfg/backups (default)");
        assert!(out[2].starts_with("Next backup: "), "{out:?}");
        assert_eq!(out[3], "A backup is running.");
        assert_eq!(out[4], "Backups:");
        assert!(out[5].contains("  a.json  ") && out[5].ends_with("  1 byte"), "{}", out[5]);
        assert!(out[6].contains("  b.json  ") && out[6].ends_with("  1024 KB"), "{}", out[6]);
        assert!(out[7].contains("  c.json  ") && out[7].ends_with("  1.3 MB"), "{}", out[7]);
        assert!(out[8].starts_with("Last backup failed (") && out[8].ends_with("): disk full"), "{}", out[8]);

        // 2. `backup on --time 04:30 --keep 07 --folder rel/dir` resolves relative folder against cwd.
        let work = if cfg!(windows) { r"C:\work" } else { "/work" };
        let (code, out, err) = engine
            .run(&["backup", "on", "--time", "04:30", "--keep", "07", "--folder", "rel/dir"], Some(now_ms), Some(work))
            .await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out[0], "Daily backup: on, at 04:30. Keeps the last 7 files.");
        assert_eq!(out[1], "Folder: /work/custom");
        assert_eq!(out[2], "Next backup: in a few minutes.");
        assert_eq!(out[3], "Backups: none yet.");
        let posted = js::parse_lossless(&engine.seen.lock().unwrap()[2].1).unwrap();
        assert_eq!(posted.get("keep"), Some(&asb_core::js::Lossless::Number(7.0)));
        let folder = asb_core::path::join(&[work, "rel", "dir"]);
        assert_eq!(posted.get("folder"), Some(&asb_core::js::Lossless::String(folder.as_str().into())));

        // 3. `backup now` prints saved summary.
        let (code, out, err) = engine.run(&["backup", "now"], Some(now_ms), None).await;
        assert_eq!(code, 0, "{err:?}");
        assert_eq!(out, vec!["Saved the usage of 1 machine (1,201 hours) to /cfg/backups/f.json."]);

        // 4. Baseline bug #3 (`scripts/asb-usage.mjs:78-79`): `made: null` prints exact V8 TypeError text.
        let (code, _, err) = engine.run(&["backup", "now"], Some(now_ms), None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec!["asb usage: Cannot read properties of null (reading 'machines')"]);

        // 5. 404 gives NO_BACKUPS text.
        let (code, _, err) = engine.run(&["backup"], Some(now_ms), None).await;
        assert_eq!(code, 1);
        assert_eq!(err, vec!["asb usage: This ASB engine has no usage backups. Update ASB, then start it again."]);

        // 6. CLI argument validation -> exit code 2 without hitting engine.
        for bad_args in [
            vec![],
            vec!["export"],
            vec!["export", "a", "b"],
            vec!["backup", "now", "--time", "03:00"],
            vec!["backup", "on", "--time"],
            vec!["backup", "on", "--time", "03:00", "--time", "04:00"],
            vec!["backup", "on", "--folder", "--time"],
            vec!["backup", "unknown"],
        ] {
            let (code, _, _) = engine.run(&bad_args, Some(now_ms), None).await;
            assert_eq!(code, 2, "{bad_args:?}");
        }
        let (code, _, err) = engine.run(&["backup", "on", "--time", "24:00"], Some(now_ms), None).await;
        assert_eq!(code, 2);
        assert_eq!(err, vec!["asb usage: Use --time as HH:MM, for example 03:00."]);
        let (code, _, err) = engine.run(&["backup", "on", "--keep", "31"], Some(now_ms), None).await;
        assert_eq!(code, 2);
        assert_eq!(err, vec!["asb usage: Use --keep with a number from 1 to 30."]);
    });
}

const USAGE: &str = "Usage: asb usage export <file> | import <file> | backup [now | on | off] [--time HH:MM] [--keep N] [--folder <path>|default]";
const NO_BACKUPS: &str = "asb usage: This ASB engine has no usage backups. Update ASB, then start it again.";

/// `asb-usage.test.mjs` 51 and 181: a wrong word or value asks the engine nothing.
#[test]
fn each_wrong_argument_gives_the_usage_or_the_rule_of_its_value() {
    run_local(async {
        let engine = MockEngine::start(vec![(500, "{}".to_owned())]).await;
        for words in [
            &[][..],
            &["export"],
            &["import"],
            &["list", "x"],
            &["export", "a", "b"],
            &["import", "a", "--yes"],
            &["backup", "x"],
            &["backup", "--time", "02:00"],
            &["backup", "now", "--keep", "3"],
            &["backup", "now", "x"],
            &["backup", "on", "x"],
            &["backup", "on", "--days", "3"],
            &["backup", "on", "--keep", "3", "--keep", "4"],
            &["backup", "on", "--time"],
            &["backup", "off", "--folder"],
            &["backup", "on", "--folder", ""],
        ] {
            assert_eq!(engine.run(words, None, None).await, (2, vec![], vec![USAGE.to_owned()]), "{words:?}");
        }
        for time in ["3:00", "24:00", "03:60", "x"] {
            let error = "asb usage: Use --time as HH:MM, for example 03:00.".to_owned();
            assert_eq!(engine.run(&["backup", "on", "--time", time], None, None).await, (2, vec![], vec![error]));
        }
        for keep in ["0", "31", "2.5", "x", "-1"] {
            let error = "asb usage: Use --keep with a number from 1 to 30.".to_owned();
            assert_eq!(engine.run(&["backup", "off", "--keep", keep], None, None).await, (2, vec![], vec![error]));
        }
        assert_eq!(*engine.seen.lock().unwrap(), []);
    });
}

/// `asb-usage.test.mjs` 61, 81, 93, 115, 153, and 181
#[test]
fn an_error_of_the_engine_is_the_only_line_and_an_export_leaves_no_file() {
    run_local(async {
        let error = |status: u16, text: &str| (status, format!(r#"{{"error":"{text}"}}"#));
        let no_id = "ASB has no machine ID yet. Start ASB again.";
        let unsaved = "ASB could not save the usage ledger. Keep the export file and try again.";
        let engine = MockEngine::start(vec![
            error(409, no_id),
            error(400, "This file is not an ASB usage export."),
            error(500, unsaved),
            error(409, no_id),
            error(404, "Route is not available in ASB."),
            error(404, "Route is not available in ASB."),
            (200, r#"{"enabled":true,"time":"03:00","keep":5,"folder":"/old"}"#.to_owned()),
            error(400, "This folder does not exist."),
        ])
        .await;
        let file = |name: &str| Path::new(&engine.home).join(name).to_str().unwrap().to_owned();
        let (failed, export) = (file("failed.json"), file("usage.json"));
        fs::write(&export, r#"{"format":"asb-usage-export","version":1,"machines":[]}"#).unwrap();
        for (words, message) in [
            (&["export", &failed][..], format!("asb usage: {no_id}")),
            (&["import", &export], "asb usage: This file is not an ASB usage export.".to_owned()),
            (&["import", &export], format!("asb usage: {unsaved}")),
            (&["backup", "now"], format!("asb usage: {no_id}")),
            (&["backup", "now"], NO_BACKUPS.to_owned()),
            (&["backup", "on"], NO_BACKUPS.to_owned()),
            (&["backup", "on", "--folder", "default"], "asb usage: This folder does not exist.".to_owned()),
        ] {
            assert_eq!(engine.run(words, None, None).await, (1, vec![], vec![message]), "{words:?}");
        }
        // With no engine
        fs::remove_file(service_runtime_path(&engine.env, Platform::CURRENT, &engine.home)).unwrap();
        for words in [["export", &failed], ["import", &export]] {
            let message = "asb usage: ASB is not running. Start it: asb engine start.".to_owned();
            assert_eq!(engine.run(&words, None, None).await, (1, vec![], vec![message]), "{words:?}");
        }
        assert!(!Path::new(&failed).exists());
    });
}

/// `asb-usage.test.mjs` 132 and 153
#[test]
fn the_backup_lines_have_their_stamps_and_a_setting_that_nobody_names_stays() {
    run_local(async {
        let (next, modified, failed) = (1_893_574_800_000_i64, 1_792_998_000_000_i64, 1_792_911_600_000_i64);
        let status = r#"{"enabled":true,"time":"03:00","keep":5,"folder":"/old","path":"/old","nextAtMs":NEXT,"running":false,"files":[],"lastError":null}"#
            .replace("NEXT", &next.to_string());
        let with_files = format!(
            r#"{{"enabled":false,"time":"03:00","keep":1,"folder":"/data/backups","path":"/data/backups","nextAtMs":null,"running":true,"files":[{{"name":"a.json","modifiedAtMs":{modified},"bytes":512}},{{"name":"b.json","modifiedAtMs":{modified},"bytes":1003520}},{{"name":"c.json","modifiedAtMs":{modified},"bytes":1258291}}],"lastError":{{"atMs":{failed},"message":"The disk is full."}}}}"#
        );
        let engine = MockEngine::start(vec![
            (200, status.clone()),
            (200, with_files),
            (200, status.clone()),
            (200, status.clone()),
            (200, status.clone()),
            (200, status),
            (200, r#"{"made":{"machines":2,"hours":3071,"path":"/b/a.json"}}"#.to_owned()),
        ])
        .await;
        let stamp = |ms: i64| format_stamp(ms as f64);
        let (code, out, err) = engine.run(&["backup"], Some(modified), None).await;
        assert_eq!((code, err), (0, vec![]));
        assert_eq!(
            out,
            [
                "Daily backup: on, at 03:00. Keeps the last 5 files.".to_owned(),
                "Folder: /old".to_owned(),
                format!("Next backup: {}.", stamp(next)),
                "Backups: none yet.".to_owned(),
            ]
        );
        let (code, out, err) = engine.run(&["backup"], Some(modified), None).await;
        assert_eq!((code, err), (0, vec![]));
        assert_eq!(
            out,
            [
                "Daily backup: off. Keeps 1 file.".to_owned(),
                "Folder: /data/backups".to_owned(),
                "A backup is running.".to_owned(),
                "Backups:".to_owned(),
                format!("  a.json  {}  512 bytes", stamp(modified)),
                format!("  b.json  {}  980 KB", stamp(modified)),
                format!("  c.json  {}  1.2 MB", stamp(modified)),
                format!("Last backup failed ({}): The disk is full.", stamp(failed)),
            ]
        );
        assert_eq!(engine.run(&["backup", "on"], Some(modified), None).await.0, 0);
        assert_eq!(engine.run(&["backup", "off", "--folder", "default"], Some(modified), None).await.0, 0);
        let (code, out, _) = engine.run(&["backup", "now"], Some(modified), None).await;
        assert_eq!((code, out), (0, vec!["Saved the usage of 2 machines (3,071 hours) to /b/a.json.".to_owned()]));
        let seen = engine.seen.lock().unwrap();
        let settings = "POST /api/usage/backup/settings";
        for (place, route, body) in [
            (2, "GET /api/usage/backup", ""),
            (3, settings, r#"{"enabled":true,"time":"03:00","keep":5,"folder":"/old"}"#),
            (5, settings, r#"{"enabled":false,"time":"03:00","keep":5,"folder":""}"#),
            (6, "POST /api/usage/backup/now", "{}"),
        ] {
            assert_eq!((seen[place].0.as_str(), seen[place].1.as_str()), (route, body));
        }
    });
}

/// These cases need a program of their own: a line that the output does not take ends it with code 1, and an absolute folder needs no working folder.
#[cfg(unix)]
#[test]
fn a_lost_line_is_an_error_and_an_absolute_folder_needs_no_working_folder() {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::process::{Command, Stdio};

    const NAME: &str = "a_lost_line_is_an_error_and_an_absolute_folder_needs_no_working_folder";
    if let Ok(case) = std::env::var("ASB_TEST_CASE") {
        let env = Env::new();
        let options = UsageOptions::new(&env, "/", Platform::Linux);
        match case.as_str() {
            "print" => {
                // The parent closes the output only here, after the lines of the test program.
                std::io::stderr().write_all(b"ready\n").unwrap();
                std::io::stdin().read_line(&mut String::new()).unwrap();
                (options.print)("made-up");
            }
            "print_error" => (options.print_error)("made-up"),
            _ => run_local(async {
                let status = r#"{"enabled":true,"time":"03:00","keep":5,"folder":"","path":"/made-up","files":[]}"#;
                let engine = MockEngine::start(vec![(200, status.to_owned()), (200, status.to_owned())]).await;
                let gone = Path::new(&engine.home).join("gone");
                fs::create_dir(&gone).unwrap();
                std::env::set_current_dir(&gone).unwrap();
                fs::remove_dir(&gone).unwrap();
                let (code, _, err) =
                    engine.run(&["backup", "on", "--folder", "/made-up/../absolute"], None, None).await;
                assert_eq!((code, err), (0, vec![]));
                assert!(engine.seen.lock().unwrap()[1].1.ends_with(r#""folder":"/absolute"}"#));
                let (code, _, err) = engine.run(&["backup", "on", "--folder", "relative"], None, None).await;
                assert_eq!(code, 1, "{err:?}");
            }),
        }
        std::process::exit(0);
    }
    let start = |case: &str, stderr: Stdio| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", NAME, "--nocapture"]).env("ASB_TEST_CASE", case);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(stderr).spawn().unwrap()
    };
    let mut child = start("print", Stdio::piped());
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    errors.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut text = String::new();
    errors.read_to_string(&mut text).unwrap();
    assert_eq!((child.wait().unwrap().code(), text.contains("write EPIPE")), (Some(1), true), "{text}");

    #[cfg(target_os = "linux")]
    {
        let full = fs::File::options().write(true).open("/dev/full").unwrap();
        assert_eq!(start("print_error", full.into()).wait().unwrap().code(), Some(1));
    }

    let output = start("gone folder", Stdio::piped()).wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
