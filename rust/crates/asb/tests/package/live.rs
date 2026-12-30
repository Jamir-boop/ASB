//! Runs that need more than this PC always has. Start them with `--ignored`.

use super::*;

/// Plays installs on a file system with less and less space.
#[test]
#[ignore = "needs unshare with user namespaces"]
fn a_full_disk_leaves_the_previous_install() {
    const FOLDER: &str = "ASB_TEST_SMALL_DISK";
    let Ok(folder) = std::env::var(FOLDER) else {
        let folder = tempfile::tempdir().unwrap();
        let test = "live::a_full_disk_leaves_the_previous_install";
        let mut unshare = Command::new("unshare");
        unshare.args(["--user", "--map-root-user", "--mount", "sh", "-c"]);
        unshare.arg(format!(
            "mount -t tmpfs -o size=8m none \"${FOLDER}\" && exec \"$0\" {test} --exact --ignored --nocapture"
        ));
        unshare.arg(std::env::current_exe().unwrap()).env(FOLDER, folder.path());
        let output = unshare.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        return assert!(output.status.success() && stdout.contains("1 passed"), "{output:?}");
    };
    for had_install in [false, true] {
        let mut home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
        home.env["XDG_DATA_HOME"] = format!("{folder}/data");
        let data = || tree(format!("{folder}/data"));
        if had_install {
            home.install();
        }
        write(home.path("source/README.md"), "New.\n");
        write(home.path("source/gnome-shell/model.js"), "New.\n");
        home.env["ASB_NODE"] = home.path("programs/openssl");
        let before = data();
        let launcher = fs::read(home.launcher()).ok();
        let filler = format!("{folder}/filler");
        // The file that takes the whole disk gets smaller by one block each time.
        let block = vec![1_u8; 4096];
        let mut size = 0;
        let mut file = fs::File::create(&filler).unwrap();
        while io::Write::write_all(&mut file, &block).is_ok() {
            size += block.len() as u64;
        }
        let mut failures = 0;
        while let Err(error) = home.try_install() {
            assert!(error.to_string().starts_with("ENOSPC: no space left on device, "), "{error}");
            assert_eq!(data(), before, "{failures}");
            assert_eq!(fs::read(home.launcher()).ok(), launcher, "{failures}");
            assert!(!is_there(format!("{folder}/data/asb/.install-lock")));
            failures += 1;
            size -= block.len() as u64;
            file.set_len(size).unwrap();
        }
        assert!(failures > 80, "{failures}");
        assert_eq!(home.uninstall().kept, <[String; 0]>::default());
        fs::remove_file(filler).unwrap();
        fs::remove_dir_all(format!("{folder}/data")).unwrap();
    }
}
