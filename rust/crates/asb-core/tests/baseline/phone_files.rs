//! `test/phone-files.test.mjs`: the tests of the store. In later parts: every test through a gateway or a server (2E, 2F, 2G), "canAttach
//! ..." (2D), "the chat hides attachment paths ..." (1H). The engine has the timer of a slow upload, so only its answer is here.

use std::fs;
use std::io;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};

use asb_core::folder::read_dir_sorted;
use asb_core::phone_files::{
    BROKEN_UPLOAD, FILE_IN_FLIGHT, FILE_TOO_LARGE, FOLDER_CAP_BYTES, FOLDER_CAP_COUNT, FOLDER_FULL, FileClaim,
    FileUpload, FolderStatus, INVALID_FILE, MAX_FILE_BYTES, PhoneFileError, PhoneFiles, PhoneFilesOptions, RATE_LIMIT,
    RATE_WINDOW_MS, SENT_TTL_MS, SLOW_UPLOAD, StoredFile, TOO_MANY_FILES, UNSENT_TTL_MS, UPLOAD_SLOW, decode_file_name,
    format_attachment_size, safe_file_name,
};
use tempfile::TempDir;

use crate::support::at;

/// A clock that a test moves.
#[derive(Clone)]
struct Clock(Arc<AtomicI64>);

impl Clock {
    fn new(now_ms: i64) -> Self {
        Self(Arc::new(AtomicI64::new(now_ms)))
    }

    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, SeqCst);
    }

    fn options(&self, dir: impl Into<String>) -> PhoneFilesOptions {
        let clock = self.clone();
        PhoneFilesOptions { now: Box::new(move || clock.0.load(SeqCst)), ..PhoneFilesOptions::new(dir) }
    }
}

fn receive(store: &PhoneFiles, name: &str, data: &[u8]) -> StoredFile {
    store.receive("d1", name, data).unwrap()
}

/// The status and the text of a refused upload.
fn refused(store: &PhoneFiles, data: &[u8]) -> (u16, &'static str) {
    match store.receive("d1", "a.txt", data) {
        Err(PhoneFileError::Refused(refusal)) => (refusal.status, refusal.message),
        other => panic!("{other:?}"),
    }
}

fn claim(store: &PhoneFiles, file: &StoredFile) -> FileClaim {
    store.claim_for_send("d1", &[&file.file_id]).unwrap().unwrap()
}

#[test]
fn safe_file_name_and_decode_file_name_handle_parent_folders_absolute_paths_nul_trailing_dots_con_txt_and_300_characters()
 {
    let long = format!("{}.txt", "a".repeat(300));
    let short = format!("{}.txt", "a".repeat(100));
    let long_emoji = format!("{}.png", "\u{1f600}".repeat(120));
    let short_emoji = format!("{}.png", "\u{1f600}".repeat(100));
    for (raw, wanted) in [
        ("../secret.png", "secret.png"),
        ("../../dir/sub/pic.JPG", "pic.jpg"),
        ("../", "file.bin"),
        ("..", "file.bin"),
        ("/etc/passwd", "file.bin"),
        ("/abs/path/notes.txt", "notes.txt"),
        ("C:\\Users\\demo\\doc.pdf", "doc.pdf"),
        ("bad\0name.png", "badname.png"),
        ("\0.png", "file.bin"),
        ("NUL.txt", "file.txt"),
        ("note.txt.", "note.txt"),
        ("note..txt", "note.txt"),
        ("note.txt   ", "note.txt"),
        ("note.", "file.bin"),
        ("CON.txt", "file.txt"),
        ("prn.md", "file.md"),
        ("aux.json", "file.json"),
        ("COM1.log", "file.log"),
        ("lpt9.zip", "file.zip"),
        ("con.extra.png", "file.png"),
        (&long, &short),
        (&long_emoji, &short_emoji),
        (".hidden.png", "hidden.png"),
        ("a:*?\"<>|b.csv", "ab.csv"),
        ("script.sh", "script.sh"),
        ("archive.exe", "archive.exe"),
        // Unicode bidi controls U+202A-U+202E and U+2066-U+2069 are stripped.
        ("photo\u{202e}gnp.exe", "photognp.exe"),
        ("a.12345678901234567", "file.bin"),
        ("a.rs_1", "file.bin"),
        ("a.rs!", "file.bin"),
        ("photo\u{202e}gnp.png", "photognp.png"),
        ("report\u{2066}draft\u{2069}.pdf", "reportdraft.pdf"),
        ("\u{2067}rtl\u{2068}fsi\u{2069}.txt", "rtlfsi.txt"),
        ("a\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}b.md", "ab.md"),
    ] {
        assert_eq!(safe_file_name(raw), wanted, "{raw:?}");
    }
    for extension in ["png", "jpg", "jpeg", "webp", "gif", "heic", "pdf", "txt", "md", "json", "csv", "log", "zip"] {
        assert_eq!(safe_file_name(&format!("sample.{}", extension.to_uppercase())), format!("sample.{extension}"));
    }
    assert_eq!(decode_file_name("photo.png").as_deref(), Some("photo.png"));
    // The last one has more than 1024 raw bytes.
    for header in ["", "%FF", "%C0%AF", "%2", &"a".repeat(256), &"a".repeat(300), &"%61".repeat(350)] {
        assert_eq!(decode_file_name(header), None, "{header:?}");
    }
    assert_eq!(format_attachment_size(100), "1 KB");
    assert_eq!(format_attachment_size(2048), "2 KB");
    assert_eq!(format_attachment_size(1024 * 1024 * 3 / 2), "1.5 MB");
}

#[test]
fn read_file_body_rejects_a_false_content_length_more_than_10_mib_an_empty_body_and_an_invalid_header() {
    let begin = |length: Option<&str>, max_bytes| FileUpload::begin(Some("a.txt"), length, max_bytes);
    // Too short: it declares 5 and gives 20 bytes.
    let error = begin(Some("5"), MAX_FILE_BYTES).unwrap().push(b"01234567890123456789").unwrap_err();
    assert_eq!((error.status, error.message), (400, INVALID_FILE));
    // Too long: it declares 50 and ends at 5 bytes.
    let mut upload = begin(Some("50"), MAX_FILE_BYTES).unwrap();
    upload.push(b"12345").unwrap();
    let error = upload.finish().unwrap_err();
    assert_eq!((error.status, error.message), (400, INVALID_FILE));
    // Declared sizes that are refused before any byte.
    let error = begin(Some(&(MAX_FILE_BYTES + 1).to_string()), MAX_FILE_BYTES).unwrap_err();
    assert_eq!((error.status, error.message), (413, FILE_TOO_LARGE));
    let error = begin(Some("0"), MAX_FILE_BYTES).unwrap_err();
    assert_eq!((error.status, error.message), (400, INVALID_FILE));
    // Without a declared size, the read stops at the limit.
    let mut upload = begin(None, 16).unwrap();
    upload.push(&[1; 10]).unwrap();
    let error = upload.push(&[1; 7]).unwrap_err();
    assert_eq!((error.status, error.message), (413, FILE_TOO_LARGE));
    assert_eq!((SLOW_UPLOAD.status, SLOW_UPLOAD.message), (408, UPLOAD_SLOW));
    assert_eq!((BROKEN_UPLOAD.status, BROKEN_UPLOAD.message), (400, INVALID_FILE));
}

#[cfg(unix)]
#[test]
fn a_symlink_as_an_id_folder_or_as_phone_files_itself_is_never_followed_by_sweep_or_delete_all() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let outside = at(&root, "outside");
    fs::create_dir(&outside).unwrap();
    let canary = at(&outside, "canary.txt");
    fs::write(&canary, "do-not-delete").unwrap();
    let canary_stays = || assert_eq!(fs::read_to_string(&canary).unwrap(), "do-not-delete");

    // A symlink as a 32-hex ID folder inside phone-files.
    let dir = at(&root, "phone-files-1");
    let clock = Clock::new(10_000_000);
    let store = PhoneFiles::new(clock.options(&*dir)).unwrap();
    receive(&store, "ok.txt", b"hello");
    let link = at(&dir, &"a".repeat(32));
    symlink(&outside, &link).unwrap();
    let unrelated = at(&dir, "unrelated.txt");
    fs::write(&unrelated, "keep").unwrap();
    let all_stay = || {
        canary_stays();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "keep");
    };
    clock.advance(UNSENT_TTL_MS + 1000);
    store.sweep().unwrap();
    all_stay();
    store.delete_all().unwrap();
    all_stay();

    // A symlink as phone-files itself.
    let dir = at(&root, "phone-files-sym");
    symlink(&outside, &dir).unwrap();
    let store = PhoneFiles::new(clock.options(dir)).unwrap();
    store.sweep().unwrap();
    canary_stays();
    assert_eq!(store.status().unwrap(), FolderStatus::default());
    assert_eq!(store.delete_all().unwrap(), FolderStatus::default());
    canary_stays();
    assert_eq!(refused(&store, b"hi"), (507, FOLDER_FULL));
    canary_stays();
}

#[test]
fn sweep_deletes_unsent_files_at_10_minutes_and_sent_files_at_7_days_and_touches_nothing_else() {
    let root = TempDir::new().unwrap();
    let dir = at(&root, "phone-files");
    let clock = Clock::new(1_700_000_000_000);
    let store = PhoneFiles::new(clock.options(&*dir)).unwrap();
    let unsent = receive(&store, "unsent.txt", b"unsent");
    let sent = receive(&store, "sent.png", &[7; 24]);
    // An unrelated entry that is not a 32-hex folder.
    fs::write(at(&dir, "other-file.txt"), "stay").unwrap();
    claim(&store, &sent).mark_used();

    // At 9m 59s: both files stay.
    clock.advance(UNSENT_TTL_MS - 1000);
    store.sweep().unwrap();
    assert_eq!(store.status().unwrap(), FolderStatus { count: 2, bytes: 30.0 });

    // At 10m: unsent is deleted, sent stays.
    clock.advance(1000);
    store.sweep().unwrap();
    assert_eq!(store.status().unwrap(), FolderStatus { count: 1, bytes: 24.0 });
    assert!(!fs::exists(at(&dir, &unsent.file_id)).unwrap());

    // At 6d 23h 59m: sent stays, also with a new store after a restart.
    clock.advance(SENT_TTL_MS - UNSENT_TTL_MS - 60_000);
    let restarted = PhoneFiles::new(clock.options(&*dir)).unwrap();
    restarted.sweep().unwrap();
    assert_eq!(restarted.status().unwrap(), FolderStatus { count: 1, bytes: 24.0 });

    // At 7d after the send: sent is deleted; the unrelated file is untouched.
    clock.advance(60_000);
    restarted.sweep().unwrap();
    assert_eq!(restarted.status().unwrap(), FolderStatus::default());
    assert_eq!(fs::read_to_string(at(&dir, "other-file.txt")).unwrap(), "stay");
}

#[test]
fn the_folder_cap_evicts_the_oldest_sent_files_spares_fresh_unsent_files_and_gives_507_when_full_or_enospc() {
    let root = TempDir::new().unwrap();
    let clock = Clock::new(1_700_000_000_000);
    let dir = at(&root, "phone-files");
    let store = PhoneFiles::new(PhoneFilesOptions { folder_cap_bytes: 100, ..clock.options(&*dir) }).unwrap();
    assert_eq!(FOLDER_CAP_BYTES, 200 * 1024 * 1024);

    let first = receive(&store, "old.txt", &[0x41; 60]);
    claim(&store, &first).mark_used();
    clock.advance(1000);
    let fresh = receive(&store, "fresh.txt", &[0x42; 40]);

    // 50 B more evict the oldest sent file (60 B) and keep the fresh unsent file (40 B).
    clock.advance(1000);
    receive(&store, "third.txt", &[0x43; 50]);
    assert!(!fs::exists(at(&dir, &first.file_id)).unwrap());
    assert!(fs::exists(at(&dir, &fresh.file_id)).unwrap());

    // 40 B and 50 B are both unsent and younger than 10 minutes: 20 B more must not evict them.
    assert_eq!(refused(&store, &[0x44; 20]), (507, FOLDER_FULL));

    // A full disk removes the partial file and its folder.
    let full_dir = at(&root, "enospc");
    let full = PhoneFiles::new(PhoneFilesOptions {
        write_file: Some(Box::new(|write| {
            fs::write(write.temporary_path, "partial")?;
            Err(io::ErrorKind::StorageFull.into())
        })),
        ..clock.options(&*full_dir)
    })
    .unwrap();
    assert_eq!(refused(&full, b"abc"), (507, FOLDER_FULL));
    assert!(read_dir_sorted(full_dir).unwrap().is_empty());
}

#[test]
fn the_folder_count_cap_evicts_the_oldest_sent_folders_first_spares_fresh_unsent_uploads_and_gives_507_when_full() {
    assert_eq!(FOLDER_CAP_COUNT, 2000);
    let root = TempDir::new().unwrap();
    let clock = Clock::new(1_700_000_000_000);
    let dir = at(&root, "phone-files");
    let store = PhoneFiles::new(PhoneFilesOptions { folder_cap_count: 3, ..clock.options(&*dir) }).unwrap();
    let upload = |text: &str| {
        let file = receive(&store, &format!("{text}.txt"), text.as_bytes());
        clock.advance(1000);
        file
    };
    let is_kept = |file: &StoredFile| fs::exists(at(&dir, &file.file_id)).unwrap();
    let (first, second, third) = (upload("1"), upload("2"), upload("3"));

    // All 3 are fresh and unsent: the 4th upload deletes nothing.
    assert_eq!(refused(&store, b"4"), (507, FOLDER_FULL));
    assert_eq!(store.status().unwrap().count, 3);

    // The second is sent before the first, so it is the oldest sent folder, though the first came earlier.
    claim(&store, &second).mark_used();
    clock.advance(1000);
    claim(&store, &first).mark_used();
    clock.advance(1000);
    let fourth = upload("4");
    assert_eq!([&first, &second, &third].map(is_kept), [true, false, true]);

    // The 5th upload evicts the other sent folder.
    let fifth = upload("5");
    assert_eq!([&first, &third, &fourth, &fifth].map(is_kept), [false, true, true, true]);

    // Three fresh unsent folders again.
    assert_eq!(refused(&store, b"6"), (507, FOLDER_FULL));
    assert_eq!(store.status().unwrap().count, 3);
}

#[test]
fn claim_for_send_refuses_duplicate_ids_in_one_call_and_claims_nothing() {
    let root = TempDir::new().unwrap();
    let store = PhoneFiles::new(PhoneFilesOptions::new(at(&root, "phone-files"))).unwrap();
    let (a, b) = (receive(&store, "a.txt", b"a").file_id, receive(&store, "b.txt", b"b").file_id);
    assert!(store.claim_for_send("d1", &[&a, &a]).unwrap().is_none());
    assert!(store.claim_for_send("d1", &[&a, &b, &a]).unwrap().is_none());
    // The refused calls claimed nothing.
    let claim = store.claim_for_send("d1", &[&a, &b]).unwrap().unwrap();
    assert_eq!(claim.files.len(), 2);
    claim.release();
}

/// The parts of a claim that the baseline tests only through the gateway.
#[test]
fn a_claim_blocks_a_second_send_until_its_release_and_remove_deletes_the_files() {
    let root = TempDir::new().unwrap();
    let dir = at(&root, "phone-files");
    let store = PhoneFiles::new(PhoneFilesOptions::new(&*dir)).unwrap();
    let file = receive(&store, "a.txt", b"abc");
    let ids = [&file.file_id];
    let first = claim(&store, &file);
    assert_eq!(first.files[0].path, at(&dir, &format!("{}/a.txt", file.file_id)));
    let data = asb_core::phone_files::read_claimed_file(&first.files[0].path, 3).unwrap();
    assert_eq!(data.as_deref(), Some(&b"abc"[..]));
    assert_eq!(asb_core::phone_files::read_claimed_file(&first.files[0].path, 4).unwrap(), None);
    assert!(store.claim_for_send("d1", &ids).unwrap().is_none());
    first.release();
    assert!(store.claim_for_send("another phone", &ids).unwrap().is_none());
    // An ended claim does nothing more.
    first.remove();
    let second = claim(&store, &file);
    second.remove();
    assert!(read_dir_sorted(&dir).unwrap().is_empty());
    assert!(store.claim_for_send("d1", &ids).unwrap().is_none());
}

#[test]
fn a_used_up_quota_is_an_error_of_the_disk_and_leaves_no_folder() {
    let root = TempDir::new().unwrap();
    let dir = at(&root, "phone-files");
    let store = PhoneFiles::new(PhoneFilesOptions {
        write_file: Some(Box::new(|_| Err(io::ErrorKind::QuotaExceeded.into()))),
        ..PhoneFilesOptions::new(&*dir)
    })
    .unwrap();
    assert!(matches!(store.receive("d1", "a.txt", b"abc"), Err(PhoneFileError::Io(_))));
    assert!(read_dir_sorted(dir).unwrap().is_empty());
}

/// Takes the place of `close`: the files of an upload give this error. No file system of a test does it.
#[cfg(target_os = "linux")]
const CLOSE_ERROR: &str = r#"
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
int close(int file) {
  char link[64], name[4096];
  snprintf(link, sizeof link, "/proc/self/fd/%d", file);
  ssize_t size = readlink(link, name, sizeof name - 1);
  name[size < 0 ? 0 : size] = 0;
  int result = syscall(SYS_close, file);
  if (!strstr(name, "/.tmp-") && !strstr(name, "/.sent")) return result;
  errno = atoi(getenv("ASB_TEST_CLOSE"));
  return -1;
}"#;

/// NFS, SMB, and FUSE report a full disk or a write error only at `close`. The results are the ones of `createPhoneFiles` with the same library: 507 for
/// ENOSPC, another error as it is, and no folder in each case.
#[cfg(target_os = "linux")]
#[test]
fn an_error_at_the_close_of_an_upload_is_an_error_of_the_disk_and_leaves_no_folder() {
    let name = "phone_files::an_error_at_the_close_of_an_upload_is_an_error_of_the_disk_and_leaves_no_folder";
    let temp = TempDir::new().unwrap();
    let Ok(errno) = std::env::var("ASB_TEST_CLOSE") else {
        let (source, library) = (at(&temp, "close.c"), at(&temp, "close.so"));
        fs::write(&source, CLOSE_ERROR).unwrap();
        let mut compiler = std::process::Command::new("cc");
        let output = crate::support::output_of(compiler.args(["-shared", "-fPIC", "-o", &library, &source])).unwrap();
        assert!(output.status.success(), "{output:?}");
        // ENOSPC, EIO, EDQUOT, and EINTR, for which libuv gives no error.
        for errno in ["28", "5", "122", "4"] {
            crate::support::in_own_process(name, &[("LD_PRELOAD", &library), ("ASB_TEST_CLOSE", errno)]);
        }
        return;
    };
    let store = PhoneFiles::new(Clock::new(1000).options(at(&temp, "phone-files"))).unwrap();
    let result = store.receive("d1", "a.txt", b"text");
    let error = match &result {
        Err(PhoneFileError::Refused(refusal)) => format!("{} {refusal}", refusal.status),
        result => result.as_ref().err().map(ToString::to_string).unwrap_or_default(),
    };
    let wanted = match &*errno {
        "28" => "507 The phone files folder is full.",
        "5" => "EIO: i/o error, close",
        "122" => "Unknown system error -122: Unknown system error -122, close",
        _ => "",
    };
    assert_eq!(error, wanted);
    let kept = result.is_ok();
    assert_eq!(store.status().unwrap().count, usize::from(kept));
    assert_eq!(read_dir_sorted(store.dir()).unwrap().len(), usize::from(kept));
}

/// The baseline sets no time for a marker that it cannot close. The file still counts as sent.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_sent_marker_with_an_error_at_its_close_keeps_the_time_of_the_disk() {
    let temp = TempDir::new().unwrap();
    let store = PhoneFiles::new(Clock::new(1000).options(at(&temp, "phone-files"))).unwrap();
    let files = [receive(&store, "a.txt", b"text"), receive(&store, "b.txt", b"text")];
    let claims = files.each_ref().map(|file| claim(&store, file));
    claims[0].mark_used();
    crate::support::with_refused_call("close", rustix::io::Errno::IO, || claims[1].mark_used());
    let is_of_the_clock = files.each_ref().map(|file| {
        assert!(store.claim_for_send("d1", &[&file.file_id]).unwrap().is_none());
        let marker = fs::metadata(at(&temp, &format!("phone-files/{}/.sent", file.file_id))).unwrap();
        marker.modified().unwrap() == std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)
    });
    assert_eq!(is_of_the_clock, [true, false]);
}

/// The clock of a PC with an empty battery.
#[cfg(unix)]
#[test]
fn a_file_before_1970_keeps_its_time() {
    use std::os::unix::fs::MetadataExt;
    let temp = TempDir::new().unwrap();
    let store = PhoneFiles::new(Clock::new(-1500).options(at(&temp, "phone-files"))).unwrap();
    let file = receive(&store, "a.txt", b"text");
    claim(&store, &file).mark_used();
    for name in ["a.txt", ".sent"] {
        let info = fs::metadata(at(&temp, &format!("phone-files/{}/{name}", file.file_id))).unwrap();
        assert_eq!((info.mtime(), info.mtime_nsec()), (-2, 500_000_000), "{name}");
    }
}

#[test]
fn a_phone_can_upload_80_files_in_a_minute_and_one_at_a_time() {
    let root = TempDir::new().unwrap();
    let clock = Clock::new(1_700_000_000_000);
    let store = PhoneFiles::new(clock.options(at(&root, "phone-files"))).unwrap();
    // A refused empty upload counts too.
    for _ in 0..RATE_LIMIT {
        assert_eq!(refused(&store, b""), (400, INVALID_FILE));
    }
    clock.advance(RATE_WINDOW_MS - 1);
    assert_eq!(refused(&store, b"a"), (429, TOO_MANY_FILES));
    assert!(store.receive("another phone", "a.txt", b"a").is_ok());
    clock.advance(1);
    receive(&store, "a.txt", b"a");

    // The second upload comes while the disk write of the first one runs.
    let same: Arc<OnceLock<PhoneFiles>> = Arc::default();
    let inner = same.clone();
    let store = PhoneFiles::new(PhoneFilesOptions {
        write_file: Some(Box::new(move |write| {
            assert_eq!(refused(inner.get().unwrap(), b"b"), (409, FILE_IN_FLIGHT));
            fs::write(write.final_path, write.data)
        })),
        ..clock.options(at(&root, "slow"))
    })
    .unwrap();
    assert!(same.set(store.clone()).is_ok());
    receive(&store, "a.txt", b"a");
    receive(&store, "b.txt", b"b");
}

#[test]
fn safe_file_name_preserves_code_extensions_and_unlabeled_peer_attachments_parse_from_line_0() {
    use asb_core::phone_files::{Attachment, apply_phone_attachments};

    for (raw, wanted) in
        [("lib.rs", "lib.rs"), ("App.TS", "App.ts"), ("script.py", "script.py"), ("changes.DIFF", "changes.diff")]
    {
        assert_eq!(safe_file_name(raw), wanted, "{raw:?}");
    }

    let id = "0123456789abcdef0123456789abcdef";
    let secret_path = format!("/home/owner/.local/state/asb/phone-files/{id}/changes.diff");
    let unlabeled_peer = format!("Attached file: {secret_path} (changes.diff, 2 KB)\nPlease review this diff.");
    let parsed_tools = apply_phone_attachments(&unlabeled_peer, false, true, true).unwrap();
    assert_eq!(parsed_tools.text, "Please review this diff.");
    assert!(!parsed_tools.text.contains(&secret_path));
    assert_eq!(parsed_tools.attachments, Some(vec![Attachment { name: "changes.diff".into(), size: 2048 }]));

    let parsed_plain = apply_phone_attachments(&unlabeled_peer, false, true, false).unwrap();
    assert_eq!(parsed_plain.text, "Attached file: changes.diff (2 KB)\nPlease review this diff.");
    assert!(!parsed_plain.text.contains(&secret_path));
    assert_eq!(parsed_plain.attachments, None);

    let legacy_peer = format!(
        "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: {secret_path} (changes.diff, 2 KB)\nReview."
    );
    let legacy = apply_phone_attachments(&legacy_peer, false, true, true).unwrap();
    assert_eq!(legacy.text, "[Sent from the owner's phone (Pixel) through ASB.]\nReview.");
    assert!(!legacy.text.contains(&secret_path));
    assert_eq!(legacy.attachments, Some(vec![Attachment { name: "changes.diff".into(), size: 2048 }]));
}
