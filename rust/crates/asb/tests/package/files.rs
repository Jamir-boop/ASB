//! The list of the runtime files, with the real files of the repository.

use asb::package::PackageSource;
use asb::package_build::{DEBIAN_LICENSE, pkgbuild, write_payload};
use asb::panel::PANEL_UUID;

use super::*;

fn repository(file: &str) -> Vec<u8> {
    fs::read(Path::new(REPOSITORY).join(file)).unwrap()
}

/// The board of 2.0.0 has its icons in its program: the package has them for the engine, the phone, and the way back to 1.26.0.
#[test]
fn release_runtime_includes_every_asb_symbolic_icon() {
    let icons: Vec<_> = names(Path::new(REPOSITORY).join("assets/icons"));
    let icons: Vec<_> = icons.iter().filter(|name| name.ends_with("-symbolic.svg")).collect();
    assert!(icons.iter().any(|name| *name == "asb-discard-symbolic.svg"));
    for name in icons {
        assert!(RUNTIME_FILES.contains(&&*format!("assets/icons/{name}")), "{name}");
    }
}

#[test]
fn release_runtime_includes_the_confirmed_filled_background_glyphs_with_matching_android_cut_outs() {
    let expected = [
        ("command", "88a37fdf3abefe034bc30c0831acaca4f1022a1b7e42adc496ceab91ad4798e4"),
        ("agent", "8bf79f4821db73627666b3de954d76358cb59ddc401e1b398aadbd4ce2119472"),
    ];
    let after = |text: &str, start: &str| text.split_once(start).unwrap().1.split('"').next().unwrap().to_owned();
    for (kind, digest) in expected {
        let file = format!("assets/icons/asb-{kind}-symbolic.svg");
        assert!(RUNTIME_FILES.contains(&&*file));
        let svg = String::from_utf8(repository(&file)).unwrap();
        assert_eq!(sha256_hex(svg.as_bytes()), digest);
        let android = repository(&format!("android/app/src/main/res/drawable/ic_bg_{kind}.xml"));
        let android = String::from_utf8(android).unwrap();
        assert_eq!(after(&android, "android:pathData=\""), after(&svg, " d=\""));
        assert!(svg.contains("fill-rule=\"evenodd\"") && android.contains("android:fillType=\"evenOdd\""));
        assert!(android.contains("android:viewportWidth=\"12\"") && android.contains("android:viewportHeight=\"12\""));
    }
}

#[test]
fn release_runtime_includes_the_board_pets_byte_for_byte_as_shipped_on_android() {
    assert!(RUNTIME_FILES.contains(&"assets/pets/pets.json") && RUNTIME_FILES.contains(&"assets/pets/README.md"));
    assert_eq!(repository("android/app/src/main/assets/pets/pets.json"), repository("assets/pets/pets.json"));
}

/// The stamp of a build from a checkout has its test in `program.rs`.
#[test]
fn build_metadata_is_shipped_and_git_archives_substitute_its_commit_and_time() {
    assert!(RUNTIME_FILES.contains(&"src/build.txt"));
    let attributes = String::from_utf8(repository(".gitattributes")).unwrap();
    assert!(attributes.lines().any(|line| line == "src/build.txt export-subst"));
    let git = |args: &[&str]| Command::new("git").args(["-C", REPOSITORY]).args(args).output().ok();
    let Some(archive) = git(&["archive", "HEAD", "src/build.txt"]).filter(|output| output.status.success()) else {
        return eprintln!("Git archive check skipped outside a git checkout.");
    };
    assert_eq!(repository("src/build.txt"), b"$Format:%H %ct$\n");
    let stamp = git(&["log", "-1", "--format=%H %ct"]).unwrap().stdout;
    assert_eq!(archive.stdout[..100].split(|byte| *byte == 0).next().unwrap(), b"pax_global_header");
    assert!(archive.stdout.windows(stamp.len()).any(|bytes| bytes == stamp));
}

/// The paths in `from '...'`, `import('...')`, and `import '...'`.
fn imports(source: &str) -> Vec<&str> {
    let is_word = |char: char| char.is_ascii_alphanumeric() || char == '_';
    let mut found = Vec::new();
    for word in ["from", "import"] {
        for (at, _) in source.match_indices(word) {
            if source[..at].ends_with(is_word) {
                continue;
            }
            let after = source[at + word.len()..].trim_start();
            let after = after.strip_prefix('(').filter(|_| word == "import").map_or(after, str::trim_start);
            let Some(quote) = after.chars().next().filter(|char| matches!(char, '\'' | '"')) else { continue };
            found.extend(after[1..].split_once(quote).map(|(path, _)| path));
        }
    }
    found
}

/// Each script of a package works alone, except the one of the desktop entry, which only a package starts.
#[test]
fn asb_payload_imports_are_complete() {
    assert_eq!(
        imports("import a from './a';\nimport { b } from \"b\"; await import( 'c' ); import 'd'; reimport('e')"),
        ["./a", "b", "c", "d"]
    );
    let scripts: Vec<_> = RUNTIME_FILES.into_iter().filter(|file| file.ends_with(".mjs")).collect();
    assert_eq!(scripts.len(), 4);
    let sources = scripts.iter().map(|script| String::from_utf8(repository(script)).unwrap()).collect::<Vec<_>>();
    let shared = |source: &str| {
        let (_, part) = source.split_once("// The next part is the same in ").unwrap();
        part.split_once("// The end of the same part.\n").unwrap().0.to_owned()
    };
    for (script, source) in scripts.iter().zip(&sources) {
        let own: Vec<_> = imports(source).into_iter().filter(|path| !path.starts_with("node:")).collect();
        if *script == "scripts/asb-desktop.mjs" {
            assert_eq!(own, ["./asb.mjs"]);
            continue;
        }
        assert_eq!(own, <[&str; 0]>::default(), "{script}");
        assert_eq!(shared(source), shared(sources.last().unwrap()), "{script}");
    }
}

/// The half of "the npm package has the runtime files, the asb command, and no tests, ..." that needs no npm. The three files are in each npm package.
#[test]
fn the_npm_package_has_the_runtime_files() {
    let package: Value = serde_json::from_slice(&repository("package.json")).unwrap();
    let entries: Vec<_> = package["files"].as_array().unwrap().iter().map(|entry| entry.as_str().unwrap()).collect();
    for file in RUNTIME_FILES {
        let is_shipped = |entry: &&str| match entry.split_once('*') {
            Some((start, end)) => {
                file.strip_prefix(start).and_then(|rest| rest.strip_suffix(end)).is_some_and(|name| !name.contains('/'))
            }
            None => file == *entry || entry.ends_with('/') && file.starts_with(entry),
        };
        assert!(entries.iter().any(is_shipped) || ["LICENSE", "README.md", "package.json"].contains(&file), "{file}");
    }
    let is_private = |file: &str| {
        let folders =
            ["android/", "demo/", "docs/", "test/", "nix/", "dist/", ".impeccable/", "bridge/src/", "bridge/test/"];
        folders.iter().any(|folder| file.starts_with(folder)) || file.starts_with("flake.")
    };
    assert!(!RUNTIME_FILES.into_iter().chain(entries).any(is_private));
    assert_eq!(package["bin"], json!({ "asb": "scripts/asb.mjs" }));
    assert!(executable("scripts/asb.mjs"));
}

/// "The PKGBUILD has the version ...": the line that prints the launcher. The other lines have their test in `build.rs`.
#[test]
fn the_pkgbuild_prints_the_launcher() {
    let recipe = pkgbuild(VERSION, &["a".repeat(64), "b".repeat(64)]);
    let line = r#"  printf '%s\n' '#!/bin/sh' 'export ASB_SYSTEM_INSTALL=1' 'export ASB_INSTALLED_LAUNCHER=/usr/bin/asb' 'exec /usr/lib/asb/scripts/asb "$@"' > asb.sh"#;
    assert!(recipe.lines().any(|found| found == line), "{recipe}");
}

/// The other half: what npm itself packs. A new file in one of the folders must not reach the package by accident.
#[test]
fn npm_packs_only_the_runtime_files_and_the_programs() {
    let home = tempfile::tempdir().unwrap();
    let mut npm = Command::new("npm");
    npm.args(["pack", "--dry-run", "--json", "--ignore-scripts", "--offline"]).current_dir(REPOSITORY);
    npm.envs([("HOME", home.path()), ("npm_config_cache", home.path())]);
    let output = match npm.output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return eprintln!("skipped: no npm here"),
        output => output.unwrap(),
    };
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let packed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = packed[0]["files"].as_array().unwrap();
    let runs = |file: &&Value| file["mode"].as_u64().unwrap() & 0o111 != 0;
    let mut executables: Vec<_> = files.iter().filter(runs).map(|file| file["path"].as_str().unwrap()).collect();
    executables.sort_unstable();
    assert_eq!(executables, ["install.sh", "scripts/asb", "scripts/asb.mjs", "uninstall.sh"]);
    let files = files.iter().map(|file| file["path"].as_str().unwrap());
    let (programs, mut files): (Vec<_>, Vec<_>) = files.partition(|file| file.starts_with("programs/"));
    files.sort_unstable();
    assert_eq!(files, RUNTIME_FILES);
    assert!(programs.contains(&"programs/sha256.json"), "{programs:?}");
    assert!(programs.iter().all(|file| *file == "programs/sha256.json" || file.ends_with(".tar.gz")), "{programs:?}");
}

/// The half of "the Nix package stages the runtime files and wraps the launcher like the Debian package" for the files of `write_payload`.
#[test]
fn the_nix_package_has_the_desktop_entry_and_the_extension_of_the_debian_package() {
    let nix = String::from_utf8(repository("nix/package.nix")).unwrap();
    let panel = format!("cp -r $out/lib/asb/gnome-shell $out/share/gnome-shell/extensions/{PANEL_UUID}");
    for line in
        ["mkdir -p $out/share/gnome-shell/extensions", &panel, &format!("install -Dm644 assets/icons/{APP_ID}.svg")]
    {
        assert!(nix.contains(line), "{line}");
    }
    let entry = nix.split_once("<<EOF\n").and_then(|(_, rest)| rest.split_once("\n    EOF\n")).unwrap().0;
    let entry: Vec<_> = entry.lines().map(|line| line.strip_prefix("    ").unwrap_or(line)).collect();
    let temporary = tempfile::tempdir().unwrap();
    let root = text(temporary.path().join("source"));
    write_real_source(Path::new(&root));
    let source = PackageSource { root: &root, system: SYSTEM };
    let payload = text(temporary.path().join("payload"));
    write_payload(&payload, source, DEBIAN_LICENSE, &|_, _, _| Err(RunError::default())).unwrap();
    let debian = fs::read_to_string(format!("{payload}/usr/share/applications/{APP_ID}.desktop")).unwrap();
    let is_same = |line: &&str| !line.starts_with("Exec=") && !line.starts_with("Icon=");
    assert!(entry.iter().copied().filter(is_same).eq(debian.lines().filter(is_same)));
    assert!(entry.contains(&"Exec=$out/bin/asb"));
    assert!(entry.contains(&&*format!("Icon=$out/share/icons/hicolor/scalable/apps/{APP_ID}.svg")));
}

/// The other half: the wrapper, the inputs, the flake, and the job of the workflow.
#[test]
fn the_nix_package_wraps_the_launcher_like_the_debian_package() {
    let read = |file: &str| String::from_utf8(repository(file)).unwrap().replace("\r\n", "\n");
    let nix = read("nix/package.nix");
    for word in [
        "rustPlatform.buildRustPackage {",
        "cargoLock.lockFile = ../rust/Cargo.lock;",
        "for file in ${lib.escapeShellArgs runtimeFiles} programs/sha256.json; do",
        "mv $out/bin $out/lib/asb/bin",
        "ln $out/lib/asb/bin/asb $out/lib/asb/bridge/bin/asb",
        "} $out/lib/asb/bin/asb-tray\n",
        "--set ASB_SYSTEM_INSTALL 1",
        "--set ASB_INSTALLED_LAUNCHER $out/bin/asb",
        "--prefix PATH : ${tools}",
        "\"''${gappsWrapperArgs[@]}\"",
        "dontWrapGApps = true;",
        "makeWrapper $out/lib/asb/scripts/asb $out/bin/asb",
    ] {
        assert!(nix.contains(word), "{word}");
    }
    let list = |head: &str| -> Vec<String> {
        let rest = nix.split_once(&format!("{head} [")).unwrap_or_else(|| panic!("{head}")).1;
        rest.split_once(']').unwrap().0.split_whitespace().map(|word| word.trim_matches('"').to_owned()).collect()
    };
    assert_eq!(list("nativeBuildInputs ="), ["makeWrapper", "pkg-config", "wrapGAppsHook4"]);
    assert_eq!(list(" buildInputs ="), ["gtk4", "libadwaita"]);
    assert_eq!(list("tools = lib.makeBinPath"), ["xdg-utils", "openssl", "pipewire", "alsa-utils"]);
    assert_eq!(list("cargoBuildFlags ="), ["-p", "asb", "-p", "asb-board", "-p", "asb-tray"]);
    // The gapps arguments exist only after the install phase, so the wrapper is made in postFixup.
    assert!(nix.find("postFixup = ''").unwrap() < nix.find("makeWrapper $out/lib/asb").unwrap());

    let flake = read("flake.nix");
    for word in [
        "github:NixOS/nixpkgs/nixos-26.05",
        "\"x86_64-linux\"",
        "\"aarch64-linux\"",
        "callPackage ./nix/package.nix",
        "packages = ",
        "apps = ",
        "/bin/asb\"",
    ] {
        assert!(flake.contains(word), "{word}");
    }
    let job = format!(
        "      - run: nix build\n      - run: test -f ./result/share/gnome-shell/extensions/{PANEL_UUID}/metadata.json\n"
    );
    assert!(read(".github/workflows/distros.yml").contains(&job));
}

/// `scripts/asb` is executable for the owner of a checkout.
#[test]
fn the_repository_has_every_runtime_file() {
    for file in RUNTIME_FILES {
        assert!(Path::new(REPOSITORY).join(file).is_file(), "{file}");
    }
    assert!(RUNTIME_FILES.is_sorted());
    assert_eq!(mode(Path::new(REPOSITORY).join("scripts/asb")) & 0o100, 0o100);
}
