//! `test/asb-windows.test.mjs`: the claude.ai cache.

use std::fs;

use asb_core::claude::desktop::DesktopLoad;
use asb_core::claude::remote::{ClaudeSources, RemoteReader};
use asb_core::platform::Platform::Windows;
use asb_core::reader::{FileScan, ProviderStatus, ReaderSource};
use tempfile::TempDir;

use crate::support::at;

#[test]
fn claude_web_sessions_are_not_read_on_windows_the_source_warns_only_when_the_cache_folder_exists() {
    let folder = TempDir::new().unwrap();
    let is_unread = || {
        let app_dir = folder.path().to_str().unwrap();
        let load = RemoteReader::default().load(app_dir, Windows, &FileScan::untrusted(), 0.0).unwrap();
        assert!(load.threads.is_empty() && !load.is_partial);
        load.is_unread
    };
    assert!(!is_unread());
    fs::create_dir_all(at(&folder, "Cache/Cache_Data")).unwrap();
    fs::write(at(&folder, "Cache/Cache_Data/index"), "blockfile index").unwrap();
    assert!(is_unread());

    // The source with an empty session folder: a good load with no rows.
    fs::create_dir(at(&folder, "claude-code-sessions")).unwrap();
    let source = ReaderSource {
        data_dir: folder.path().to_str().unwrap().into(),
        projects_dir: at(&folder, "projects"),
        ..ReaderSource::default()
    };
    let provider = || {
        let scan = FileScan::untrusted();
        let load =
            DesktopLoad { platform: Windows, strict_metadata_read: true, ..DesktopLoad::new(&source, &scan, 0.0) };
        let loaded = ClaudeSources::default().load_threads(&load).unwrap();
        assert!(loaded.threads.is_empty() && !loaded.provider.installed);
        (loaded.provider.status, loaded.provider.message)
    };
    assert_eq!(provider(), (ProviderStatus::Warning, "Claude web sessions are not read on Windows.".into()));
    fs::remove_dir_all(at(&folder, "Cache")).unwrap();
    let (status, message) = provider();
    assert_ne!(status, ProviderStatus::Warning);
    assert_eq!(message, "");
}
