//! The upload route of the phone files and the messages with files: `phone-files.test.mjs`, `phone-messages.test.mjs`, and `phone-members.test.mjs`. The
//! gateway before this route has its own tests.

use asb_core::phone_files::{FILE_MISSING, FILE_TOO_LARGE, INVALID_FILE, MAX_FILE_BYTES, TOO_MANY_FILES};
use tokio::task::{LocalSet, spawn_blocking};

use super::messages::{Frame, device, hello, message, ok};
use super::*;

const FILES: &str = "/api/files";
const PHONE: &str = services::DEVICE;
const OTHER: &str = "b1b2c3d4e5f6";
const NATIVE: &str = "Hello from the phone.";

fn local() -> Value {
    json!({ "id": "one", "provider": "claude-desktop-code", "surface": "app", "reference": "asb:1/made-up/one" })
}

async fn start(threads: Value) -> Engine {
    let engine = setup("phone relay bind group", threads).start().await;
    engine.fakes.turn("message", true);
    engine
}

fn with_files(id: &str, text: &str, files: &[&str]) -> Value {
    let mut body = message(id, text);
    body["files"] = json!(files);
    body
}

impl Engine {
    async fn upload(&self, device_id: &str, name: &str, data: &str) -> Answer {
        self.post_with(FILES, data, &[("x-asb-phone-device-id", device_id), ("x-asb-file-name", name)]).await
    }

    /// The ID of a good upload.
    async fn file(&self, device_id: &str, name: &str, data: &str) -> String {
        let answer = self.upload(device_id, name, data).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        let body = answer.json();
        assert_eq!((&body["name"], &body["size"]), (&json!(name), &json!(data.len())));
        str(&body["fileId"]).to_owned()
    }

    async fn kept(&self) -> (u64, u64) {
        let status = self.get("/api/phone/files").await.json();
        (status["count"].as_u64().unwrap(), status["bytes"].as_u64().unwrap())
    }

    async fn say_from(&self, device_id: &str, row: &str, body: &Value) -> Answer {
        self.say_as(row, body, &device(device_id, "Pixel")).await
    }

    fn head(&self, more: &str) -> String {
        format!(
            "POST {FILES} HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\nX-ASB-File-Name: a.png\r\n{more}\r\nConnection: close\r\n\r\n",
            self.port
        )
    }
}

/// `phone-files.test.mjs` 612
#[test]
fn an_upload_that_is_cut_too_large_or_has_a_false_length_leaves_no_file() {
    run(async {
        let engine = start(json!([])).await;
        let mib = 1024 * 1024;
        for (length, data) in [(9 * mib + 4096, 9 * mib), (10_000, 100)] {
            let head = engine.head(&format!("Content-Length: {length}"));
            drop(engine.connect(&[head.as_bytes(), &vec![b'X'; data]].concat()).await);
            settle_files().await;
            assert!(!engine.folder.path().join("phone-files").exists());
            assert_eq!(engine.kept().await, (0, 0));
        }
        let too_large = (413, FILE_TOO_LARGE.to_owned());
        let stream = engine.connect(engine.head(&format!("Content-Length: {}", MAX_FILE_BYTES + 1)).as_bytes()).await;
        assert_eq!(Engine::reply_on(&stream).await.error(), too_large);
        let chunk = [format!("{mib:x}\r\n").as_bytes(), &vec![b'a'; mib], b"\r\n"].concat();
        let body = [chunk.repeat(10), b"1\r\nZ\r\n0\r\n\r\n".to_vec()].concat();
        let head = engine.head("Transfer-Encoding: chunked");
        let stream = engine.connect(&[head.as_bytes(), &body].concat()).await;
        assert_eq!(Engine::reply_on(&stream).await.error(), too_large);
        assert_eq!(engine.upload(PHONE, &"%61".repeat(350), "ok").await.error(), (400, INVALID_FILE.to_owned()));
        assert_eq!(engine.kept().await, (0, 0));
    });
}

/// `phone-files.test.mjs` 765
#[test]
fn a_10_mib_upload_is_kept_whole() {
    run(async {
        let engine = start(json!([])).await;
        engine.file(PHONE, "full.txt", &"Z".repeat(MAX_FILE_BYTES)).await;
        assert_eq!(engine.kept().await, (1, MAX_FILE_BYTES.try_into().unwrap()));
    });
}

/// `phone-files.test.mjs` 775, without the gateway
#[test]
fn uploads_need_the_message_switch_and_have_a_limit_for_each_device() {
    run(async {
        let engine = start(json!([])).await;
        engine.fakes.turn("message", false);
        assert_eq!(engine.upload(PHONE, "a.png", "x").await.error(), (404, "Route is not available.".to_owned()));
        engine.fakes.turn("message", true);
        assert_eq!(engine.get(FILES).await.status, 405);
        let mut first = String::new();
        for number in 0..80 {
            let id = engine.file(PHONE, &format!("img-{number}.png"), "x").await;
            if number == 0 {
                first = id;
            }
        }
        assert_eq!(engine.upload(PHONE, "img-80.png", "x").await.error(), (429, TOO_MANY_FILES.to_owned()));
        engine.file(OTHER, "other.png", "x").await;
        for (path, mode) in [("", 0o700), (&*format!("/{first}"), 0o700), (&*format!("/{first}/img-0.png"), 0o600)] {
            let file = std::fs::metadata(at(&engine.folder, &format!("phone-files{path}"))).unwrap();
            assert_eq!(file.is_dir(), mode == 0o700, "{path}");
            #[cfg(unix)]
            assert_eq!(std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o777, mode, "{path}");
        }
        assert_eq!(engine.kept().await, (81, 81));
        engine.clock.add(60_001);
        engine.file(PHONE, "after.png", "x").await;
    });
}

/// `phone-files.test.mjs` 841 and `phone-messages.test.mjs` 734
#[test]
fn a_send_with_files_has_a_device_check_single_use_a_retry_on_not_sent_the_once_list_and_an_empty_text() {
    run(async {
        let member = json!({
            "id": "m:0123456789abcdef:one", "provider": "claude-desktop-code", "surface": "app", "remote": true, "canMessage": true,
            "hidden": { "memberPhoneMessage": true },
        });
        let pi = json!({ "id": "pi", "provider": "pi", "reference": "asb:1/made-up/pi" });
        let engine = start(json!([local(), member, pi])).await;
        let shot = &*engine.file(PHONE, "shot.png", &"p".repeat(68)).await;
        let notes = &*engine.file(PHONE, "notes.md", "# Hello\n").await;
        let foreign = &*engine.file(OTHER, "other.txt", "from B").await;
        let missing = (400, FILE_MISSING.to_owned());
        let five: Vec<String> = ["a", "b", "c", "d", "e"].map(|digit| digit.repeat(32)).to_vec();
        let five: Vec<&str> = five.iter().map(String::as_str).collect();
        for files in [&[][..], &[shot, shot], &["not-hex"], &five] {
            let answer = engine.say_from(PHONE, "one", &with_files("1", "hi", files)).await;
            assert_eq!(answer.error(), (400, "Invalid message.".to_owned()));
        }
        let answer = engine.say_from(PHONE, "one", &with_files("2", "check", &[foreign])).await;
        assert_eq!(answer.error(), missing);
        // The member takes no files: it gets nothing, and the file stays for another message.
        engine.calls();
        let answer = engine.say_from(PHONE, "m:0123456789abcdef:one", &with_files("3", "check", &[shot])).await;
        assert_eq!(answer.error(), (409, "This session cannot get messages from the phone.".to_owned()));
        assert_eq!(engine.calls(), [] as [Value; 0]);
        engine.reply_to("deliver", json!({ "outcome": "not-sent", "reason": "native-unavailable" }));
        let body = with_files("4", "", &[shot, notes]);
        assert_eq!(engine.say_from(PHONE, "one", &body).await.status, 409);
        engine.fakes.replies.borrow_mut().clear();
        engine.calls();
        // The files are not used, so the same message goes out now.
        ok(&engine.say_from(PHONE, "one", &body).await);
        let path = |id: &str, name: &str| at(&engine.folder, &format!("phone-files/{id}/{name}"));
        let prompt = format!(
            "Attached file: {} (shot.png, 1 KB)\nAttached file: {} (notes.md, 1 KB)",
            path(shot, "shot.png"),
            path(notes, "notes.md")
        );
        let Frame { message: sent, input, .. } = engine.frames().remove(0);
        assert_eq!((str(&sent["text"]), &*input), (&*prompt, &*prompt));
        assert_eq!(std::fs::read_to_string(path(notes, "notes.md")).unwrap(), "# Hello\n");
        ok(&engine.say_from(PHONE, "one", &body).await);
        assert_eq!(engine.frames().len(), 0);
        assert_eq!(engine.say_from(PHONE, "one", &with_files("5", "again", &[shot])).await.error(), missing);
        // A write with an unknown end uses the file too.
        let third = &*engine.file(PHONE, "u.txt", "unknown").await;
        engine.reply_to("deliver", json!({ "outcome": "unknown" }));
        ok(&engine.say_from(PHONE, "pi", &with_files("6", "with text", &[third])).await);
        let wanted = format!("Attached file: {} (u.txt, 1 KB)\nwith text", path(third, "u.txt"));
        assert_eq!(engine.frames()[0].input, wanted);
        assert_eq!(engine.say_from(PHONE, "one", &with_files("7", "again", &[third])).await.error(), missing);
        let late = &*engine.file(PHONE, "late.txt", "late").await;
        engine.clock.add(60 * 60_000);
        assert_eq!(engine.say_from(PHONE, "one", &with_files("8", "too late", &[late])).await.error(), missing);
    });
}

/// A disk error while claiming files clears `in_flight` so a retry with the same message ID succeeds.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_gives_a_500_and_clears_in_flight_so_a_retry_succeeds() {
    use std::os::unix::fs::PermissionsExt as _;
    run(async {
        let engine = start(json!([local()])).await;
        let file = engine.file(PHONE, "a.txt", "x").await;
        let folder = at(&engine.folder, "phone-files");
        let set_mode = |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        set_mode(0o000);
        let body = with_files("a", NATIVE, &[&file]);
        let failed = engine.say_from(PHONE, "one", &body).await;
        set_mode(0o700);
        // An account that can read everything gets no error.
        if failed.status != 200 {
            assert_eq!(failed.error(), (500, "Cannot send the message.".to_owned()));
            let again = engine.say_from(PHONE, "one", &body).await;
            ok(&again);
            assert_eq!(engine.frames().len(), 1);
        }
    });
}

/// `phone-members.test.mjs` 688
#[test]
fn forwarded_messages_with_files_share_the_device_window_with_local_messages() {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    // With one thread for the files, the test can hold a claim.
    let runtime = builder.enable_all().start_paused(true).max_blocking_threads(1).build().unwrap();
    let test = async {
        const REMOTE: &str = "m:0123456789abcdef:one";
        let remote = json!({
            "id": REMOTE, "machineId": "0123456789abcdef", "provider": "claude-desktop-code", "surface": "app", "remote": true,
            "canMessage": true, "canAttach": true, "hidden": { "memberPhoneMessage": true },
        });
        let engine = start(json!([local(), remote])).await;
        let (sent, slow) = (engine.file(PHONE, "sent.txt", "x").await, engine.file(PHONE, "slow.txt", "x").await);
        let numbered = |number: usize| json!({ "messageId": format!("{number:032x}"), "text": NATIVE });
        for number in 0..118 {
            ok(&engine.say_from(PHONE, REMOTE, &numbered(number)).await);
        }
        engine.calls();
        let with_sent = with_files("a", NATIVE, &[&sent]);
        ok(&engine.say_from(PHONE, REMOTE, &with_sent).await);
        assert_eq!(engine.calls()[0][4], json!([["sent.txt", 1]]));
        assert_eq!(engine.kept().await.0, 1);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let hold = spawn_blocking(move || held.recv());
        let with_slow = with_files("b", NATIVE, &[&slow]);
        let (pending, last) = tokio::join!(engine.say_from(PHONE, REMOTE, &with_slow), async {
            settle_files().await;
            let last = engine.say_from(PHONE, "one", &hello("f")).await;
            release.send(()).unwrap();
            last
        });
        hold.await.unwrap().unwrap();
        ok(&last);
        let too_many = (429, "Too many messages. Try again in a minute.".to_owned());
        assert_eq!(pending.error(), too_many);
        assert_eq!(engine.say_from(PHONE, REMOTE, &numbered(120)).await.error(), too_many);
        ok(&engine.say_from(PHONE, REMOTE, &with_sent).await);
        assert_eq!(engine.count_of("sendPhoneMessage"), 0);
        // The file of the refused message is free again.
        engine.clock.add(60_000);
        ok(&engine.say_from(PHONE, REMOTE, &with_slow).await);
    };
    runtime.block_on(LocalSet::new().run_until(test));
}

/// phone-files.test.mjs 262
#[test]
fn a_partial_upload_times_out_after_sixty_seconds() {
    run(async {
        let engine = start(json!([])).await;
        let stream = engine.connect(engine.head("Content-Length: 100").as_bytes()).await;
        settle_files().await;
        tokio::time::advance(Duration::from_secs(59)).await;
        settle_files().await;
        assert_eq!(stream.try_read(&mut [0; 1]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(Engine::reply_on(&stream).await.error(), (408, asb_core::phone_files::UPLOAD_SLOW.to_owned()));
    });
}
