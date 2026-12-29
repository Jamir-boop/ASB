//! Ported baseline tests (`test/asb-icon.test.mjs`) and edge-case tests for `asb::icon`.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};

use asb::icon::exec_argument;
#[cfg(unix)]
use asb::icon::{ASB_APP_ID, GENERATED_MARKER, IconOptions, IconStatus, register_app_icon};
#[cfg(unix)]
use asb_core::platform::Env;

#[cfg(unix)]
const SAMPLE_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\"><circle r=\"20\"/></svg>\n";

#[cfg(unix)]
fn chmod(path: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
struct IconFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    project_root: PathBuf,
    data_dir: PathBuf,
    env: Env,
}

#[cfg(unix)]
impl IconFixture {
    fn new(project_name: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let project_root = root.join(project_name);
        fs::create_dir_all(project_root.join("assets").join("icons")).unwrap();
        fs::create_dir_all(project_root.join("scripts")).unwrap();
        fs::write(project_root.join("assets").join("icons").join(format!("{ASB_APP_ID}.svg")), SAMPLE_SVG).unwrap();
        let launcher = project_root.join("scripts").join("asb");
        fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&launcher, 0o755);
        let data_dir = root.join("data");
        Self { _temp: temp, root, project_root, data_dir, env: Env::new() }
    }

    fn options(&self) -> IconOptions<'_> {
        IconOptions {
            data_dir: Some(self.data_dir.to_str().unwrap()),
            project_root: Some(self.project_root.to_str().unwrap()),
            ..IconOptions::new(&self.env, "")
        }
    }
}

#[test]
fn exec_argument_escapes_reserved_desktop_entry_characters() {
    assert_eq!(exec_argument(r#"my "asb" $home %f `x` \dir"#), r#""my \\"asb\\" \\$home %%f \\`x\\` \\\\dir""#);
}

#[cfg(unix)]
#[test]
fn registration_writes_only_asb_files_and_preserves_siblings() {
    let f = IconFixture::new("project");
    let applications = f.data_dir.join("applications");
    let icons = f.data_dir.join("icons").join("hicolor").join("scalable").join("apps");
    fs::create_dir_all(&applications).unwrap();
    fs::create_dir_all(&icons).unwrap();
    fs::write(applications.join("other.desktop"), "User launcher\n").unwrap();
    fs::write(icons.join("other.svg"), "User icon\n").unwrap();

    let result = register_app_icon(&f.options()).unwrap();
    assert_eq!(result.status, IconStatus::Installed);
    assert_eq!(result.icon_path, icons.join(format!("{ASB_APP_ID}.svg")).to_str().unwrap());
    assert_eq!(result.desktop_path, applications.join(format!("{ASB_APP_ID}.desktop")).to_str().unwrap());
    assert_eq!(fs::read_to_string(&result.icon_path).unwrap(), SAMPLE_SVG);
    assert_eq!(fs::read_to_string(applications.join("other.desktop")).unwrap(), "User launcher\n");
    assert_eq!(fs::read_to_string(icons.join("other.svg")).unwrap(), "User icon\n");
    // No temporary file stays.
    let names = |folder| asb_core::folder::read_dir_sorted(folder).unwrap();
    assert_eq!(names(&applications), [format!("{ASB_APP_ID}.desktop"), "other.desktop".to_owned()]);
    assert_eq!(names(&icons), [format!("{ASB_APP_ID}.svg"), "other.svg".to_owned()]);

    let desktop = fs::read_to_string(&result.desktop_path).unwrap();
    let expected_exec = format!("Exec=\"{}/scripts/asb\"", f.project_root.display());
    for line in [
        "[Desktop Entry]",
        GENERATED_MARKER,
        "Type=Application",
        "Name=ASB",
        "GenericName=Agent Switch Board",
        &expected_exec,
        &format!("Icon={}", result.icon_path),
        "Terminal=false",
        &format!("StartupWMClass={ASB_APP_ID}"),
        "Categories=Development;",
    ] {
        assert!(desktop.split('\n').any(|item| item == line), "missing {line} in:\n{desktop}");
    }
    assert!(!desktop.contains("Autostart"));

    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::symlink_metadata(&result.desktop_path).unwrap().permissions().mode() & 0o700, 0o600);
}

#[cfg(unix)]
#[test]
fn registration_uses_xdg_data_home_or_home_and_rejects_empty_home() {
    let f = IconFixture::new("project");
    let mut env = Env::new();
    env.insert("XDG_DATA_HOME".into(), f.data_dir.to_str().unwrap().to_owned());
    let result = register_app_icon(&IconOptions {
        project_root: Some(f.project_root.to_str().unwrap()),
        ..IconOptions::new(&env, "")
    })
    .unwrap();
    assert_eq!(result.status, IconStatus::Installed);
    let data_dir = f.data_dir.display();
    assert_eq!(result.icon_path, format!("{data_dir}/icons/hicolor/scalable/apps/{ASB_APP_ID}.svg"));
    assert_eq!(result.desktop_path, format!("{data_dir}/applications/{ASB_APP_ID}.desktop"));

    // Without absolute XDG_DATA_HOME and with empty HOME, dataDir is relative and refused.
    let mut rel_env = Env::new();
    rel_env.insert("XDG_DATA_HOME".into(), "relative".into());
    let err = register_app_icon(&IconOptions {
        project_root: Some(f.project_root.to_str().unwrap()),
        ..IconOptions::new(&rel_env, "")
    })
    .unwrap_err();
    assert!(err.to_string().contains("dataDir must be an absolute path"), "{err}");
}

#[cfg(unix)]
#[test]
fn exec_and_icon_escape_reserved_path_characters() {
    let f = IconFixture::new("project $(touch bad); & %f");
    let special_data = f.root.join(r#"data "quoted" \ $HOME %f"#);
    let result =
        register_app_icon(&IconOptions { data_dir: Some(special_data.to_str().unwrap()), ..f.options() }).unwrap();
    let desktop = fs::read_to_string(&result.desktop_path).unwrap();
    let exec_line = desktop.split('\n').find(|l| l.starts_with("Exec=")).unwrap();
    assert!(exec_line.contains(r#"project \\$(touch bad); & %%f/scripts/asb""#), "{exec_line}");
    let icon_line = desktop.split('\n').find(|l| l.starts_with("Icon=")).unwrap();
    assert!(icon_line.contains(r#"data "quoted" \\ $HOME %f/icons/hicolor"#), "{icon_line}");
    // The text of the path is no command and makes no other file.
    let mut names = [r#"data "quoted" \ $HOME %f"#, "project $(touch bad); & %f"];
    names.sort_unstable();
    assert_eq!(asb_core::folder::read_dir_sorted(&f.root).unwrap(), names);
}

#[cfg(unix)]
#[test]
fn registration_is_idempotent_replaces_1_26_source_entry_and_preserves_installed_launcher() {
    let f = IconFixture::new("project");

    // First install from Rust 2.0 source, then re-run -> unchanged.
    let first = register_app_icon(&f.options()).unwrap();
    assert_eq!(first.status, IconStatus::Installed);
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Unchanged);

    // The source entry of another folder is replaced: of 1.26.0 (both forms) and of 2.0, also when that folder is gone.
    for old_exec in [
        format!("Exec=\"/made-up/node\" \"{}/scripts/asb-desktop.mjs\"", f.project_root.display()),
        "Exec=\"/made-up/node\" \"/gone/asb/scripts/asb-desktop.mjs\"".to_owned(),
        "Exec=\"/gone/asb/scripts/asb\"".to_owned(),
    ] {
        let old_desktop =
            format!("[Desktop Entry]\n{GENERATED_MARKER}\nType=Application\nName=ASB\n{old_exec}\nIcon={ASB_APP_ID}\n");
        fs::write(&first.desktop_path, old_desktop).unwrap();
        let updated = register_app_icon(&f.options()).unwrap();
        assert_eq!(updated.status, IconStatus::Updated);
        let text = fs::read_to_string(&first.desktop_path).unwrap();
        assert!(text.contains(&format!("Exec=\"{}/scripts/asb\"\n", f.project_root.display())));
    }

    // Installed launcher entry is preserved when a source run tries to register.
    let launcher = f.root.join("asb");
    fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
    chmod(&launcher, 0o755);
    let installed =
        register_app_icon(&IconOptions { launcher_executable: Some(launcher.to_str().unwrap()), ..f.options() })
            .unwrap();
    assert_eq!(installed.status, IconStatus::Updated);
    let desktop_bytes = fs::read(&installed.desktop_path).unwrap();
    let icon_bytes = fs::read(&installed.icon_path).unwrap();

    fs::write(f.project_root.join("assets").join("icons").join(format!("{ASB_APP_ID}.svg")), "<svg>v2</svg>\n")
        .unwrap();
    let conflict = register_app_icon(&f.options()).unwrap();
    assert_eq!(conflict.status, IconStatus::Conflict);
    assert!(conflict.message.as_deref().unwrap_or("").contains("different launcher"));
    assert_eq!(fs::read(&installed.desktop_path).unwrap(), desktop_bytes);
    assert_eq!(fs::read(&installed.icon_path).unwrap(), icon_bytes);

    // Installed launcher itself can update the icon.
    let updated =
        register_app_icon(&IconOptions { launcher_executable: Some(launcher.to_str().unwrap()), ..f.options() })
            .unwrap();
    assert_eq!(updated.status, IconStatus::Updated);
    assert_eq!(fs::read_to_string(&installed.icon_path).unwrap(), "<svg>v2</svg>\n");
}

/// 1.26.0 started a source run with Node.js, so its first word had no `=`.
#[cfg(unix)]
#[test]
fn a_source_run_in_a_folder_with_an_equals_sign_gets_its_icon_and_its_entry_stays_a_source_entry() {
    let f = IconFixture::new("a=b");
    let first = register_app_icon(&f.options()).unwrap();
    assert_eq!(first.status, IconStatus::Installed);
    let exec = format!("Exec=\"/bin/sh\" \"{}/scripts/asb\"\n", f.project_root.display());
    let entry = || fs::read_to_string(&first.desktop_path).unwrap();
    assert!(entry().contains(&exec), "{}", entry());
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Unchanged);

    // A source run in another folder replaces the entry, and the other way round.
    let other = IconFixture::new("other");
    let options = IconOptions { data_dir: Some(f.data_dir.to_str().unwrap()), ..other.options() };
    assert_eq!(register_app_icon(&options).unwrap().status, IconStatus::Updated);
    assert!(entry().contains(&format!("Exec=\"{}/scripts/asb\"\n", other.project_root.display())), "{}", entry());
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Updated);
    assert!(entry().contains(&exec), "{}", entry());

    // An installed launcher is the first word of its entry.
    let launcher = f.project_root.join("scripts/asb");
    let installed = IconOptions { launcher_executable: Some(launcher.to_str().unwrap()), ..f.options() };
    let error = register_app_icon(&installed).unwrap_err();
    assert_eq!(error.to_string(), "The Desktop Entry executable path cannot contain \"=\".");
}

#[cfg(unix)]
#[test]
fn conflicts_symlinks_fifo_check_only_and_invalid_paths() {
    let f = IconFixture::new("project");
    let icon_path = f.data_dir.join("icons/hicolor/scalable/apps").join(format!("{ASB_APP_ID}.svg"));
    let desktop_path = f.data_dir.join("applications").join(format!("{ASB_APP_ID}.desktop"));

    // check_only writes nothing and reports ready.
    let ready = register_app_icon(&IconOptions { check_only: true, ..f.options() }).unwrap();
    assert_eq!(ready.status, IconStatus::Ready);
    assert!(!f.data_dir.exists());

    // Foreign desktop file causes conflict without writing icon.
    fs::create_dir_all(desktop_path.parent().unwrap()).unwrap();
    fs::write(&desktop_path, "[Desktop Entry]\nName=My ASB\n").unwrap();
    let conflict = register_app_icon(&f.options()).unwrap();
    assert_eq!(conflict.status, IconStatus::Conflict);
    assert!(conflict.message.as_deref().unwrap().contains("Rename or remove"));
    assert!(!icon_path.exists());
    fs::remove_file(&desktop_path).unwrap();

    // Symlinked desktop file even with ASB marker causes conflict and leaves target untouched.
    let target = f.root.join("user.desktop");
    fs::write(&target, format!("{GENERATED_MARKER}\nKeep me\n")).unwrap();
    std::os::unix::fs::symlink(&target, &desktop_path).unwrap();
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Conflict);
    assert_eq!(fs::read_to_string(&target).unwrap(), format!("{GENERATED_MARKER}\nKeep me\n"));
    assert!(!icon_path.exists());
    fs::remove_file(&desktop_path).unwrap();

    // Named pipe (FIFO) in place of icon causes conflict immediately without hanging.
    fs::create_dir_all(icon_path.parent().unwrap()).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &icon_path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o644),
        0,
    )
    .unwrap();
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Conflict);
    fs::remove_file(&icon_path).unwrap();

    // Invalid paths and `=` in executable path fail before writing anything.
    assert!(register_app_icon(&IconOptions { data_dir: Some("relative"), ..f.options() }).is_err());
    let bad_root = format!("{}\nExec=bad", f.project_root.display());
    assert!(register_app_icon(&IconOptions { project_root: Some(&bad_root), ..f.options() }).is_err());
    let eq_launcher = f.root.join("asb=bad");
    fs::write(&eq_launcher, "#!/bin/sh\n").unwrap();
    chmod(&eq_launcher, 0o755);
    let err =
        register_app_icon(&IconOptions { launcher_executable: Some(eq_launcher.to_str().unwrap()), ..f.options() })
            .unwrap_err();
    assert!(err.to_string().contains("cannot contain \"=\""), "{err}");

    // Rollback when the second write (desktop file) fails: newly created icon is removed!
    fs::remove_dir_all(&f.data_dir).unwrap();
    let apps_dir = f.data_dir.join("applications");
    fs::create_dir_all(&apps_dir).unwrap();
    chmod(&apps_dir, 0o555);
    let err = register_app_icon(&f.options()).unwrap_err();
    chmod(&apps_dir, 0o755);
    assert!(err.to_string().contains("EACCES"), "{err}");
    assert!(!icon_path.exists(), "icon must be rolled back when desktop write fails");
}

/// `asb-icon.test.mjs` 23
#[test]
fn the_icon_is_the_approved_one() {
    use sha2::Digest as _;
    let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/icons/local.asb.AgentSwitchBoard.svg");
    let digest = sha2::Sha256::digest(std::fs::read(icon).unwrap());
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(digest, "c5c9c4472ef283ef8c3eaa1ff3f4758f5e52bb642ed91a3997b36f0a27bf41a0");
}

/// `asb-icon.test.mjs` 79 and 132: a file with the same bytes keeps its inode, because each write is a rename.
#[cfg(unix)]
#[test]
fn only_a_file_with_other_bytes_is_written_again() {
    use std::os::unix::fs::MetadataExt;
    let f = IconFixture::new("project");
    let first = register_app_icon(&f.options()).unwrap();
    let inode = |file: &str| fs::metadata(file).unwrap().ino();
    let (icon, desktop) = (inode(&first.icon_path), inode(&first.desktop_path));
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Unchanged);
    assert_eq!((inode(&first.icon_path), inode(&first.desktop_path)), (icon, desktop));
    // An old entry with the name of the icon in place of its file.
    let text = fs::read_to_string(&first.desktop_path).unwrap();
    let themed = text.replace(&format!("Icon={}\n", first.icon_path), &format!("Icon={ASB_APP_ID}\n"));
    assert_ne!(themed, text);
    fs::write(&first.desktop_path, themed).unwrap();
    assert_eq!(register_app_icon(&f.options()).unwrap().status, IconStatus::Updated);
    assert_eq!(fs::read_to_string(&first.desktop_path).unwrap(), text);
    assert_eq!(inode(&first.icon_path), icon);
}

/// `asb-icon.test.mjs` 235, and the first folder that the system refuses in the text of the error
#[cfg(unix)]
#[test]
fn a_refused_registration_makes_no_folder() {
    let f = IconFixture::new("project");
    let refused = |options: IconOptions<'_>| {
        let error = register_app_icon(&options).unwrap_err().to_string();
        assert!(!f.data_dir.exists(), "{error}");
        error
    };
    let bad_root = format!("{}\nExec=bad", f.project_root.display());
    assert!(refused(IconOptions { project_root: Some(&bad_root), ..f.options() }).contains("control characters"));
    let launcher = IconOptions { launcher_executable: Some("/asb=bad"), ..f.options() };
    assert!(refused(launcher).contains("cannot contain"));
    fs::remove_file(f.project_root.join(format!("assets/icons/{ASB_APP_ID}.svg"))).unwrap();
    assert!(refused(f.options()).starts_with("ENOENT"));

    // Root can write into each folder.
    if rustix::process::getuid().is_root() {
        return;
    }
    let f = IconFixture::new("project");
    fs::create_dir(&f.data_dir).unwrap();
    chmod(&f.data_dir, 0o555);
    let error = register_app_icon(&f.options()).unwrap_err().to_string();
    chmod(&f.data_dir, 0o755);
    assert_eq!(error, format!("EACCES: permission denied, mkdir '{}/icons'", f.data_dir.display()));
}
