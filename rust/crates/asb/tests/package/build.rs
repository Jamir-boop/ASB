//! The release packages: the build of "release payloads are reproducible and ..." and `test/asb-package-formats.test.mjs`.

use std::os::unix::fs::MetadataExt;

use asb::package::PackageSource;
use asb::package_build::{
    BuildOptions, DEBIAN_LICENSE, PROCESSORS, RPM_LICENSE, debian_control, pkgbuild, rpm_spec, write_payload,
};
use asb::panel::PANEL_UUID;
use asb_core::package_files::panel_files;
use asb_core::process::run_command;

use super::*;

const LAUNCHER: &str = "#!/bin/sh\nexport ASB_SYSTEM_INSTALL=1\nexport ASB_INSTALLED_LAUNCHER=/usr/bin/asb\nexec /usr/lib/asb/scripts/asb \"$@\"\n";
const RPM_REQUIRES: [&str; 2] = ["openssl", "xdg-utils"];
const RPM_RECOMMENDS: [&str; 4] = [
    "(gtk4 >= 4.14 or libgtk-4-1 >= 4.14)",
    "(libglvnd-gles if gtk4)",
    "(libadwaita >= 1.5 or libadwaita-1-0 >= 1.5)",
    "(pipewire-utils or pipewire-tools or pulseaudio-utils or alsa-utils)",
];
const NO_RPM: &str = "ASB build: rpmbuild is not installed, so the build makes no RPM.";

/// A package with its finished programs for a build. The programs of the PC run, with a folder for made-up ones in front of them.
struct Factory {
    temporary: TempDir,
    version: String,
    env: Env,
    warnings: RefCell<Vec<String>>,
}

impl Factory {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let version = write_real_source(&temporary.path().join("source"));
        fs::create_dir_all(temporary.path().join("tmp")).unwrap();
        let path = format!("{}:/usr/bin:/bin", temporary.path().join("programs").display());
        let env = [("PATH", path), ("TMPDIR", text(temporary.path().join("tmp/")))];
        let env = env.map(|(name, value)| (name.to_owned(), value)).into();
        Self { temporary, version, env, warnings: RefCell::default() }
    }

    fn path(&self, name: &str) -> String {
        text(self.temporary.path().join(name))
    }

    fn try_build(&self, output: &str) -> io::Result<Vec<String>> {
        asb::package_build::build(&BuildOptions {
            source_root: &self.path("source"),
            output_dir: &self.path(output),
            env: &self.env,
            run: &run_command,
            warn: &|line| self.warnings.borrow_mut().push(line.to_owned()),
        })
    }

    fn build(&self, output: &str) -> Vec<String> {
        let artifacts = self.try_build(output).unwrap();
        assert_eq!(names(self.path("tmp")), <[String; 0]>::default());
        artifacts
    }

    fn error(&self) -> String {
        let error = self.try_build("dist").unwrap_err().to_string();
        assert_eq!(names(self.path("tmp")), <[String; 0]>::default());
        error
    }

    fn names(&self, has_rpm: bool) -> Vec<String> {
        let version = &self.version;
        let debs = PROCESSORS.map(|processor| format!("asb_{version}_{}.deb", processor.debian));
        let archives = PROCESSORS.map(|processor| format!("asb-{version}-{}.tar.gz", processor.system));
        let rpms = PROCESSORS.map(|processor| format!("asb-{version}-1.{}.rpm", processor.rpm));
        let rpms = rpms.into_iter().filter(|_| has_rpm);
        debs.into_iter().chain(archives).chain(rpms).chain(["PKGBUILD".into()]).collect()
    }
}

fn base_names(files: &[String]) -> Vec<String> {
    files.iter().map(|file| file.rsplit('/').next().unwrap().to_owned()).collect()
}

fn has(program: &str) -> bool {
    Command::new(program).arg("--version").output().is_ok_and(|output| output.status.success())
}

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn hash(file: &str) -> String {
    sha256_hex(&fs::read(file).unwrap())
}

fn values(spec: &str, name: &str) -> Vec<String> {
    let start = format!("{name}:");
    spec.lines().filter_map(|line| line.strip_prefix(&start)).map(|value| value.trim().to_owned()).collect()
}

#[test]
fn the_rpm_spec_has_the_fields_the_dependencies_and_the_file_list_of_the_plan() {
    let spec = rpm_spec("2.9.0");
    for (name, value) in [
        ("Name", "asb"),
        ("Version", "2.9.0"),
        ("Release", "1"),
        ("Summary", "Local session switch board for Codex and Claude Desktop Code"),
        ("License", "MIT"),
        ("URL", "https://github.com/Jamir-boop/ASB"),
        ("AutoReqProv", "no"),
    ] {
        assert_eq!(values(&spec, name), [value]);
    }
    // The packages hold programs, so none is for each processor type.
    assert_eq!(values(&spec, "BuildArch"), <[String; 0]>::default());
    assert_eq!(values(&spec, "Requires"), RPM_REQUIRES);
    assert_eq!(values(&spec, "Recommends"), RPM_RECOMMENDS);
    let start = "%global debug_package %{nil}\n%global __os_install_post %{nil}\n%global _build_id_links none\nName:";
    assert!(spec.starts_with(start) && spec.contains("\n%install\ncp -a %{payload}/. %{buildroot}/\n"));
    let files = format!(
        "\n%files\n/usr/lib/asb\n/usr/bin/asb\n/usr/share/applications/{APP_ID}.desktop\n/usr/share/icons/hicolor/scalable/apps/{APP_ID}.svg\n/usr/share/gnome-shell/extensions/{PANEL_UUID}\n%license /usr/share/licenses/asb/LICENSE\n"
    );
    assert!(spec.ends_with(&files));
}

#[test]
fn the_debian_and_rpm_payloads_differ_only_in_the_license_path_and_both_have_the_launcher() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    write_real_source(&source);
    let source_root = text(&source);
    let source = PackageSource { root: &source_root, system: SYSTEM };
    let license = fs::read(format!("{source_root}/LICENSE")).unwrap();
    let mut trees = Vec::new();
    for (name, path) in [("deb", DEBIAN_LICENSE), ("rpm", RPM_LICENSE)] {
        let root = text(temporary.path().join(name));
        write_payload(&root, source, path, &|_, _, _| Err(RunError::default())).unwrap();
        let mut files = tree(&root);
        assert_eq!(fs::read(format!("{root}/{path}")).unwrap(), license);
        assert!(files.remove(path).is_some());
        assert_eq!(fs::read_to_string(format!("{root}/usr/bin/asb")).unwrap(), LAUNCHER);
        assert_eq!(mode(format!("{root}/usr/bin/asb")) & 0o100, 0o100);
        for file in panel_files() {
            let bytes = fs::read(format!("{root}/usr/share/gnome-shell/extensions/{PANEL_UUID}/{file}")).unwrap();
            assert_eq!(bytes, fs::read(format!("{source_root}/gnome-shell/{file}")).unwrap());
        }
        let inner = files.keys().filter_map(|file| file.strip_prefix("usr/lib/asb/")).collect::<Vec<_>>();
        assert_eq!(inner, release_files(SYSTEM));
        trees.push(files);
    }
    assert_eq!(trees[0], trees[1]);
    assert_eq!([DEBIAN_LICENSE, RPM_LICENSE], ["usr/share/doc/asb/copyright", "usr/share/licenses/asb/LICENSE"]);
}

/// PKG-375: the files outside `/usr/lib/asb` keep an execute bit of their source.
#[test]
fn a_file_of_the_payload_outside_the_package_keeps_its_execute_bit() {
    let factory = Factory::new();
    chmod(factory.path("source/LICENSE"), 0o744);
    write_program(factory.path("programs/dpkg-deb"), "#!/bin/sh\ncd \"$5\" && find . -printf '%P %m\\n' > \"$6\"\n");
    let modes = fs::read_to_string(&factory.build("dist")[0]).unwrap();
    for line in [format!("{DEBIAN_LICENSE} 755"), "usr/lib/asb/LICENSE 644".into()] {
        assert!(modes.lines().any(|found| found == line), "{line}");
    }
}

/// Two builds, the second with `umask 077`: the umask counts for the whole process, so the program does it.
#[test]
fn release_payloads_are_reproducible() {
    if !has("dpkg-deb") {
        return eprintln!("dpkg-deb is not installed.");
    }
    let mut factory = Factory::new();
    let program = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut built = Vec::new();
    for umask in ["022", "077"] {
        let root = program.path().join(umask);
        write_real_source(&root);
        fs::create_dir(root.join("bin")).unwrap();
        fs::hard_link(env!("CARGO_BIN_EXE_asb"), root.join("bin/asb")).unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "umask $1; shift; exec \"$@\"", "sh", umask]).arg(root.join("bin/asb"));
        command.args(["--package", "build"]).env_clear();
        let output = command.env("PATH", "/usr/bin:/bin").env("TMPDIR", factory.path("tmp")).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let artifacts: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        let has_rpm = stderr.is_empty();
        assert!(has_rpm || stderr == format!("{NO_RPM}\n"), "{stderr}");
        assert_eq!(base_names(&artifacts), factory.names(has_rpm));
        assert!(artifacts[0].starts_with(&text(root.join("dist"))));
        let sums = fs::read_to_string(root.join("dist/SHA256SUMS")).unwrap();
        let wanted =
            artifacts.iter().zip(base_names(&artifacts)).map(|(file, name)| format!("{}  {name}\n", hash(file)));
        assert_eq!(sums, wanted.collect::<String>());
        built.push(sums);
    }
    assert_eq!(built[0], built[1]);

    // Another time gives other packages.
    factory.env.insert("SOURCE_DATE_EPOCH".into(), "1700000000".into());
    let artifacts = factory.build("dist");
    assert!(!built[0].contains(&hash(&artifacts[0])) && !built[0].contains(&hash(&artifacts[2])));
    let list = run("tar", &["-tvzf", &artifacts[2], "--utc"]);
    assert!(list.lines().all(|line| line.contains(" 2023-11-14 22:13 ") && line.contains(" 0/0 ")), "{list}");
}

/// `rust/release/check-release.sh` with the full output of a run of `programs.yml`: also the programs for a Mac, which only npm brings.
#[test]
fn the_release_check_takes_the_programs_for_a_mac_only_in_the_npm_package() {
    if !["dpkg-deb", "git", "node", "npm"].into_iter().all(has) {
        return eprintln!("dpkg-deb, git, Node.js, or npm is not installed.");
    }
    let temporary = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = |name: &str| temporary.path().join(name);
    let root = path("source");
    let version = write_real_source(&root);
    for file in [".gitignore", "rust/Cargo.toml", "rust/release/check-release.sh"] {
        write(root.join(file), fs::read(Path::new(REPOSITORY).join(file)).unwrap());
    }
    // The programs have their own check, and these are made up.
    write(root.join("rust/release/check-programs.sh"), "");
    write(root.join(format!("docs/releases/v{version}.md")), "");
    let mut hashes: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(root.join("programs/sha256.json")).unwrap()).unwrap();
    for system in ["darwin-x64", "darwin-arm64"] {
        write(root.join(format!("programs/{system}.tar.gz")), system);
        hashes.insert(system.into(), sha256_hex(system.as_bytes()));
    }
    write(root.join("programs/sha256.json"), serde_json::to_vec(&hashes).unwrap());
    // `npm run build` starts the `asb` of the archive, which is made up here: this one starts the real one.
    let npm = format!(
        "#!/bin/sh\n[ \"$1\" = run ] || exec '{}' \"$@\"\nmkdir bin && ln '{}' bin/asb && exec bin/asb --package build\n",
        run("sh", &["-c", "command -v npm"]).trim(),
        env!("CARGO_BIN_EXE_asb")
    );
    write_program(path("programs/npm"), &npm);
    fs::create_dir(path("tmp")).unwrap();
    let start = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        command.args(args).current_dir(&root).env_clear().env("HOME", temporary.path()).env("TMPDIR", path("tmp"));
        command.env("PATH", format!("{}:{}", path("programs").display(), std::env::var("PATH").unwrap()));
        let output = command.output().unwrap();
        let [stdout, stderr] = [output.stdout, output.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
        (output.status.success(), stdout, stderr)
    };
    let commit = "git init -q && git add . && git -c user.name=a -c user.email=a@example.com commit -qm a";
    let made = start("sh", &["-euc", commit]);
    assert!(made.0, "{}", made.2);

    let (is_good, stdout, stderr) = start("sh", &["rust/release/check-release.sh"]);
    assert!(is_good && stdout.ends_with("\n0 faults\n"), "{stdout}{stderr}");

    // The npm package needs them, and the other packages do not.
    fs::remove_file(root.join("programs/darwin-arm64.tar.gz")).unwrap();
    let (is_good, stdout, stderr) = start("sh", &["rust/release/check-release.sh"]);
    assert!(!is_good && stdout.contains("\n< programs/darwin-arm64.tar.gz\n"), "{stdout}{stderr}");
    let faults: Vec<_> = stderr.lines().filter(|line| line.starts_with("FAULT: ")).collect();
    assert_eq!(faults, ["FAULT: npm packs other files (< is missing, > is too much)"], "{stdout}{stderr}");
}

#[test]
fn each_package_has_the_programs_of_its_processor_type() {
    if !has("dpkg-deb") {
        return eprintln!("dpkg-deb is not installed.");
    }
    let factory = Factory::new();
    let artifacts = factory.build("dist");
    let version = &factory.version;
    let has_rpm = has("rpmbuild");
    assert_eq!(factory.warnings.take(), if has_rpm { vec![] } else { vec![NO_RPM] });
    assert_eq!(base_names(&artifacts), factory.names(has_rpm));
    let mut wanted = factory.names(has_rpm);
    wanted.push("SHA256SUMS".into());
    wanted.sort();
    assert_eq!(names(factory.path("dist")), wanted);
    let mut packed = None;
    for (index, processor) in PROCESSORS.into_iter().enumerate() {
        let (package, archive) = (&artifacts[index], &artifacts[index + 2]);
        let fields = ["Version", "Architecture", "Depends", "Recommends"];
        let fields = run("dpkg-deb", &[&["-f", package], &fields[..]].concat());
        let wanted = format!(
            "Version: {version}\nArchitecture: {}\nDepends: xdg-utils, openssl\nRecommends: libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.5), pipewire-bin | pulseaudio-utils | alsa-utils\n",
            processor.debian
        );
        assert_eq!(fields, wanted);
        let folder = |name: &str| factory.path(&format!("{}/{name}", processor.system));
        let (extracted, control, portable) = (folder("deb"), folder("control"), folder("portable"));
        fs::create_dir_all(&portable).unwrap();
        run("dpkg-deb", &["-x", package, &extracted]);
        run("dpkg-deb", &["-e", package, &control]);
        assert_eq!(names(&control), ["control"]);
        run("tar", &["-xzf", archive, "-C", &portable]);
        assert_eq!(names(&portable), [format!("asb-{version}")]);
        let payloads = [format!("{extracted}/usr/lib/asb"), format!("{portable}/asb-{version}")];
        assert_eq!(tree(&payloads[0]), tree(&payloads[1]));
        for payload in &payloads {
            assert_eq!(tree(payload).into_keys().collect::<Vec<_>>(), release_files(processor.system));
            for file in RUNTIME_FILES {
                let path = format!("{payload}/{file}");
                assert_eq!(hash(&path), hash(&factory.path(&format!("source/{file}"))), "{file}");
                assert_eq!(mode(&path), if executable(file) { 0o755 } else { 0o644 }, "{file}");
            }
            for name in program_names(processor.system) {
                let program = format!("{payload}/bin/{name}");
                assert_eq!(fs::read_to_string(&program).unwrap(), program_text(processor.system, name));
                assert_eq!(mode(program), 0o755);
            }
            let inode = |file: &str| fs::metadata(format!("{payload}/{file}")).unwrap().ino();
            assert_eq!(inode("bin/asb"), inode("bridge/bin/asb"));
            // Each package has the archives for all the other machines of a group.
            let archives = tree(format!("{payload}/programs"));
            assert_eq!(*packed.get_or_insert(archives.clone()), archives);
        }
        // The Debian chain: desktop entry, /usr/bin/asb, /usr/lib/asb/scripts/asb.
        let wrapper = fs::read_to_string(format!("{extracted}/usr/bin/asb")).unwrap();
        assert_eq!(wrapper, LAUNCHER);
        let exported = wrapper.replace("/usr/lib/asb/scripts/asb", "/usr/bin/env");
        let exported = Command::new("/bin/sh").args(["-c", &exported]).env_clear().output().unwrap();
        let exported = String::from_utf8(exported.stdout).unwrap();
        assert!(exported.lines().any(|line| line == "ASB_SYSTEM_INSTALL=1"), "{exported}");
        assert!(exported.lines().any(|line| line == "ASB_INSTALLED_LAUNCHER=/usr/bin/asb"), "{exported}");
        assert_eq!(mode(format!("{extracted}/usr/bin/asb")), 0o755);
        let entry = fs::read_to_string(format!("{extracted}/usr/share/applications/{APP_ID}.desktop")).unwrap();
        assert!(entry.lines().any(|line| line == "Exec=/usr/bin/asb"));
        let icon = hash(&format!("{extracted}/usr/share/icons/hicolor/scalable/apps/{APP_ID}.svg"));
        assert_eq!(icon, "c5c9c4472ef283ef8c3eaa1ff3f4758f5e52bb642ed91a3997b36f0a27bf41a0");
    }

    // The archives of the package are the ones that the installer and the other machines read.
    let programs = factory.path("linux-x64/portable") + &format!("/asb-{version}/programs");
    let hashes: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(format!("{programs}/sha256.json")).unwrap()).unwrap();
    assert_eq!(hashes.len(), SYSTEMS.len());
    for system in SYSTEMS {
        let archive = fs::read(format!("{programs}/{system}.tar.gz")).unwrap();
        assert_eq!(hashes[system], sha256_hex(&archive));
        for name in program_names(system) {
            let program = asb_core::machine_update::unpack_program(&archive, name).unwrap();
            assert_eq!(String::from_utf8(program).unwrap(), program_text(system, name));
        }
        let list = run("tar", &["-tvzf", &format!("{programs}/{system}.tar.gz")]);
        assert!(list.lines().all(|line| line.starts_with("-rwxr-xr-x 0/0 ")), "{list}");
    }
    check_recipe(&factory, &artifacts);
    check_start(&artifacts[0]);
    if has_rpm && has("rpm") {
        check_rpms(&factory, &artifacts[4..6]);
    } else {
        // `eprintln!` shows nothing in a test that passes.
        let text = b"The RPM check did not run: it needs rpmbuild and rpm.\n";
        std::io::Write::write_all(&mut std::io::stderr(), text).unwrap();
    }
}

/// The launcher of the unpacked Debian package starts the engine, up to the line with its address, and writes no app entry of the user. The programs of the
/// package are made up, so the real `asb` takes their place.
fn check_start(package: &str) {
    let temporary = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = |name: &str| text(temporary.path().join(name));
    run("dpkg-deb", &["-x", package, &path("deb")]);
    for name in ["bin/asb", "bridge/bin/asb"] {
        let program = path(&format!("deb/usr/lib/asb/{name}"));
        fs::remove_file(&program).unwrap();
        fs::hard_link(env!("CARGO_BIN_EXE_asb"), program).unwrap();
    }
    let probe = r#"{"gtk":[4,18,6],"adw":[1,7,6],"glib":[2,84,4],"trayHost":null}"#;
    write_program(path("deb/usr/lib/asb/bin/asb-tray"), &format!("#!/bin/sh\necho '{probe}'\n"));
    write_program(path("deb/usr/lib/asb/bin/asb-board"), "#!/bin/sh\nread -r line\n");
    write_program(path("programs/systemctl"), "#!/bin/sh\necho disabled\nexit 1\n");
    fs::create_dir_all(path("home/run")).unwrap();
    chmod(path("home/run"), 0o700);
    let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let launch = |args: &[&str]| {
        let mut command = Command::new(path("deb/usr/lib/asb/scripts/asb"));
        command.args(args).env_clear().current_dir(temporary.path()).stdin(std::process::Stdio::null());
        command.env("PATH", format!("{}:/usr/bin:/bin", path("programs"))).env("PORT", port.to_string());
        command.env("ASB_SYSTEM_INSTALL", "1").env("ASB_TRAY", "0").env("HOME", path("home"));
        for (name, folder) in [("RUNTIME_DIR", "run"), ("DATA_HOME", "data"), ("CONFIG_HOME", "config")] {
            command.env(format!("XDG_{name}"), path(&format!("home/{folder}")));
        }
        command.env("XDG_STATE_HOME", path("home/state")).env("XDG_CACHE_HOME", path("home/cache"));
        command.env("CLAUDE_CONFIG_DIR", path("home/claude")).env("CODEX_HOME", path("home/codex"));
        command.output().unwrap()
    };
    let (started, stopped) = (launch(&[]), launch(&["engine", "stop"]));
    let line = format!("ASB: http://127.0.0.1:{port}\n");
    assert!(started.status.success() && String::from_utf8_lossy(&started.stdout).contains(&line), "{started:?}");
    assert!(stopped.status.success() && !is_there(path("home/run/asb/service.json")), "{stopped:?}");
    assert!(!is_there(path("home/data/applications")));
}

/// "The RPM has the dependencies and the files of the plan"
fn check_rpms(factory: &Factory, packages: &[String]) {
    for (package, processor) in packages.iter().zip(PROCESSORS) {
        let query = |args: &[&str]| -> Vec<String> {
            let mut lines: Vec<_> =
                run("rpm", &[&["-qp"], args, &[package]].concat()).lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        // rpm adds its own rpmlib(...) requirements.
        let mut requires = query(&["--requires"]);
        requires.retain(|line| !line.starts_with("rpmlib("));
        assert_eq!(requires, RPM_REQUIRES);
        let mut recommends = RPM_RECOMMENDS;
        recommends.sort_unstable();
        assert_eq!(query(&["--recommends"]), recommends);
        let name = query(&["--qf", "%{NAME} %{VERSION} %{RELEASE} %{ARCH}\\n"]);
        assert_eq!(name, [format!("asb {} 1 {}", factory.version, processor.rpm)]);
        // The files and their modes are the ones of the payload.
        let list = query(&["--qf", "[%{FILENAMES} %{FILEMODES:octal}\\n]"]);
        let files = list.iter().filter_map(|line| line.split_once(" 100")).map(|(file, mode)| (&file[1..], mode));
        let mut wanted = tree(factory.path(&format!("{}/deb", processor.system)));
        let license = wanted.remove(DEBIAN_LICENSE).unwrap();
        wanted.insert(RPM_LICENSE.into(), license);
        let wanted = wanted.iter().map(|(file, value)| (&**file, value.split(' ').next().unwrap()));
        assert_eq!(files.collect::<BTreeMap<_, _>>(), wanted.collect::<BTreeMap<_, _>>());
    }
}

/// "The PKGBUILD has the version ..." and "bash accepts the PKGBUILD, and its package() makes the files of the Debian package".
fn check_recipe(factory: &Factory, artifacts: &[String]) {
    let version = &factory.version;
    let recipe_file = artifacts.last().unwrap();
    let recipe = fs::read_to_string(recipe_file).unwrap();
    let hashes = [hash(&artifacts[2]), hash(&artifacts[3])];
    assert_eq!(recipe, pkgbuild(version, &hashes));
    let source = |rpm: &str, system: &str| {
        format!(
            "source_{rpm}=(\"https://github.com/Jamir-boop/ASB/releases/download/v${{pkgver}}/asb-${{pkgver}}-{system}.tar.gz\")"
        )
    };
    let lines = [
        format!("pkgver={version}"),
        "arch=('x86_64' 'aarch64')".into(),
        "depends=('openssl' 'xdg-utils' 'gtk4' 'libadwaita')".into(),
        source("x86_64", "linux-x64"),
        format!("sha256sums_x86_64=('{}')", hashes[0]),
        source("aarch64", "linux-arm64"),
        format!("sha256sums_aarch64=('{}')", hashes[1]),
        "  install -d \"$pkgdir/usr/share/gnome-shell/extensions\"".into(),
        format!("  cp -a \"asb-$pkgver/gnome-shell\" \"$pkgdir/usr/share/gnome-shell/extensions/{PANEL_UUID}\""),
        "  install -Dm755 asb.sh \"$pkgdir/usr/bin/asb\"".into(),
    ];
    for line in lines {
        assert!(recipe.lines().any(|found| found == line), "{line}");
    }
    if !has("bash") {
        return;
    }
    run("bash", &["-n", recipe_file]);
    let folders = ["srcdir", "pkgdir"].map(|name| factory.path(name));
    fs::create_dir(&folders[0]).unwrap();
    run("tar", &["-xzf", &artifacts[2], "-C", &folders[0]]);
    let script = ". \"$1\"; cd \"$2\"; pkgdir=$3; package";
    run("bash", &["-euc", script, "bash", recipe_file, &folders[0], &folders[1]]);
    let mut wanted = tree(factory.path("linux-x64/deb"));
    let license = wanted.remove(DEBIAN_LICENSE).unwrap();
    wanted.insert(RPM_LICENSE.into(), license);
    assert_eq!(tree(&folders[1]), wanted);
}

/// A made-up rpmbuild records its calls and the payload, and makes the file that rpmbuild would make.
#[test]
fn the_build_runs_rpmbuild_with_the_reproducible_settings_on_a_payload_with_fixed_modes_and_times() {
    if !has("dpkg-deb") {
        return eprintln!("dpkg-deb is not installed.");
    }
    let mut factory = Factory::new();
    let (version, seen) = (factory.version.clone(), factory.path("seen"));
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = --version ]; then exit 0; fi
folder='{seen}'/$3
mkdir -p "$folder"
printf '%s\n' "$SOURCE_DATE_EPOCH" "$@" > "$folder/args"
top=${{5#_topdir }}
payload=${{13#payload }}
cp "${{14}}" "$folder/spec"
(cd "$payload" && find . -printf '%P|%y|%m|%T@\n') > "$folder/files"
mkdir -p "$top/RPMS/$3"
echo "fake rpm $3" > "$top/RPMS/$3/asb-{version}-1.$3.rpm"
"#
    );
    write_program(factory.path("programs/rpmbuild"), &script);
    factory.env.insert("SOURCE_DATE_EPOCH".into(), "1700000000".into());
    let artifacts = factory.build("dist");
    assert!(factory.warnings.take().is_empty());
    assert_eq!(base_names(&artifacts), factory.names(true));
    for (index, processor) in PROCESSORS.into_iter().enumerate() {
        let rpm = fs::read_to_string(&artifacts[4 + index]).unwrap();
        assert_eq!(rpm, format!("fake rpm {}\n", processor.rpm));
        let seen = |name: &str| fs::read_to_string(format!("{seen}/{}/{name}", processor.rpm)).unwrap();
        let args = seen("args");
        let args: Vec<_> = args.lines().collect();
        let (top, payload) = (args[5].strip_prefix("_topdir ").unwrap(), args[13].strip_prefix("payload ").unwrap());
        assert!(top.starts_with(&factory.path("tmp/asb-build-")) && top != payload);
        let wanted = [
            "1700000000",
            "-bb",
            "--target",
            processor.rpm,
            "--define",
            args[5],
            "--define",
            "_buildhost reproducible",
            "--define",
            "use_source_date_epoch_as_buildtime 1",
            "--define",
            "clamp_mtime_to_source_date_epoch 1",
            "--define",
            args[13],
            &format!("{top}/SPECS/asb.spec"),
        ];
        assert_eq!(args, wanted);
        assert_eq!(seen("spec"), rpm_spec(&version));
        let files = seen("files");
        let release = release_files(processor.system);
        assert!(files.lines().count() > release.len());
        for line in files.lines() {
            let parts: Vec<_> = line.split('|').collect();
            let (name, kind) = (parts[0], parts[1]);
            let runs = name.strip_prefix("usr/lib/asb/").map_or(name == "usr/bin/asb", executable);
            assert_eq!(parts[2], if kind == "d" || runs { "755" } else { "644" }, "{name}");
            assert_eq!(parts[3], "1700000000.0000000000", "{name}");
        }
        for file in release.iter().map(|file| format!("usr/lib/asb/{file}")).chain([RPM_LICENSE.to_owned()]) {
            assert!(files.lines().any(|line| line.split('|').next() == Some(&file)), "{file}");
        }
    }
    write_program(factory.path("programs/rpmbuild"), "#!/bin/sh\n[ \"$1\" = --version ] || { echo no >&2; exit 3; }\n");
    let error = factory.error();
    assert!(error.starts_with("Command failed: rpmbuild -bb --target x86_64 ") && error.ends_with("\nno\n"), "{error}");
}

/// A made-up dpkg-deb puts -Zzstd before the arguments of the build, as the default of Ubuntu does. A later -Z wins, so the build must ask for xz.
#[test]
fn the_build_makes_the_deb_members_with_xz_when_the_default_compression_of_dpkg_deb_is_zstd() {
    if !has("dpkg-deb") || !has("ar") {
        return eprintln!("dpkg-deb or ar is not installed.");
    }
    let factory = Factory::new();
    let real = run("sh", &["-c", "command -v dpkg-deb"]);
    let script = format!("#!/bin/sh\nexec {} -Zzstd \"$@\"\n", real.trim());
    write_program(factory.path("programs/dpkg-deb"), &script);
    let artifacts = factory.build("dist");
    for package in &artifacts[..2] {
        assert_eq!(run("ar", &["t", package]), "debian-binary\ncontrol.tar.xz\ndata.tar.xz\n");
    }
}

#[test]
fn the_build_refuses_a_missing_file_by_name() {
    let factory = Factory::new();
    fs::remove_file(factory.path("source/LICENSE")).unwrap();
    assert_eq!(factory.error(), "Missing runtime file: LICENSE");
    fs::remove_dir_all(factory.path("dist")).unwrap();
    write(factory.path("dist"), "User file.\n");
    let error = factory.try_build("dist").unwrap_err().to_string();
    assert_eq!(error, format!("EEXIST: file already exists, mkdir '{}'", factory.path("dist")));
}

/// An installed ASB can lack the archive of another system. A release cannot.
#[test]
fn the_build_refuses_a_missing_a_damaged_and_a_wrong_archive_of_each_system() {
    let factory = Factory::new();
    let list = factory.path("source/programs/sha256.json");
    let hashes: BTreeMap<String, String> = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    let write_hashes =
        |hashes: &BTreeMap<String, String>| fs::write(&list, serde_json::to_vec(hashes).unwrap()).unwrap();
    for system in SYSTEMS {
        let name = format!("programs/{system}.tar.gz");
        let file = factory.path(&format!("source/{name}"));
        let bytes = fs::read(&file).unwrap();
        let damaged = format!("This file of the package is damaged: {name}");
        fs::remove_file(&file).unwrap();
        assert_eq!(factory.error(), format!("Missing runtime file: {name}"));
        fs::write(&file, [&bytes[..], b"x"].concat()).unwrap();
        assert_eq!(factory.error(), damaged);
        fs::write(&file, &bytes).unwrap();
        let mut others = hashes.clone();
        others.remove(system);
        write_hashes(&others);
        assert_eq!(factory.error(), damaged);
        // The archive of another system, with its right hash.
        let other = if system == "win32-x64" { "linux-x64" } else { "win32-x64" };
        fs::copy(factory.path(&format!("source/programs/{other}.tar.gz")), &file).unwrap();
        others.insert(system.into(), hashes[other].clone());
        write_hashes(&others);
        let program = program_names(system)[0];
        assert_eq!(factory.error(), format!("This file of the package has no {program}: {name}"));
        fs::write(&file, &bytes).unwrap();
        write_hashes(&hashes);
    }
    // A checkout that is no release.
    fs::write(&list, "{}\n").unwrap();
    assert_eq!(factory.error(), "This file of the package is damaged: programs/linux-x64.tar.gz");
    fs::remove_file(&list).unwrap();
    assert_eq!(factory.error(), "Missing runtime file: programs/sha256.json");
}

/// The build of 1.26.0 puts the version only into texts, so there the list is no error as in an install. In a folder with no write permission it leaves an empty
/// temporary folder.
#[test]
fn the_build_takes_a_version_in_a_list_and_refuses_a_source_with_no_write_permission() {
    let factory = Factory { version: "1.2.3".into(), ..Factory::new() };
    write(factory.path("source/package.json"), "{\"version\":[\"1.2.3\"]}");
    write_program(factory.path("programs/dpkg-deb"), "#!/bin/sh\n: > \"$6\"\n");
    let artifacts = factory.build("dist");
    assert_eq!(base_names(&artifacts), factory.names(has("rpmbuild")));
    if rustix::process::geteuid().is_root() {
        return;
    }
    chmod(factory.path("source"), 0o555);
    let error = factory.try_build("source/dist").unwrap_err().to_string();
    chmod(factory.path("source"), 0o755);
    assert_eq!(error, format!("EACCES: permission denied, mkdir '{}'", factory.path("source/dist")));
    assert!(matches!(&names(factory.path("tmp"))[..], [left] if left.starts_with("asb-build-")));
}

/// SYN-348: a machine with ASB 1.x takes at most 32 MiB of JSON, with the files in Base64.
#[test]
fn the_build_refuses_a_package_of_more_than_30_mib_for_a_system() {
    let factory = Factory::new();
    // Bytes that gzip cannot make smaller.
    let mut state = 1_u64;
    let bytes = (0..23 << 20).map(|_| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 56) as u8
    });
    let programs = factory.path("large");
    write_programs(Path::new(&programs));
    fs::write(format!("{programs}/linux-arm64/asb-board"), bytes.collect::<Vec<_>>()).unwrap();
    for (name, bytes) in pack_programs(Path::new(&programs)) {
        write(factory.path(&format!("source/programs/{name}")), bytes);
    }
    let error = factory.error();
    assert!(error.starts_with("The package for linux-arm64 has 3"), "{error}");
    assert!(error.ends_with(" MiB. A machine of a group takes at most 30 MiB."), "{error}");
}

#[test]
fn the_build_takes_only_a_whole_number_of_seconds_as_its_time() {
    let mut factory = Factory::new();
    fs::remove_file(factory.path("source/programs/linux-x64.tar.gz")).unwrap();
    for epoch in ["-1", "1.5", "x", "9007199254740992", "Infinity", "1 2"] {
        factory.env.insert("SOURCE_DATE_EPOCH".into(), epoch.into());
        assert_eq!(factory.error(), "SOURCE_DATE_EPOCH must be a non-negative integer.", "{epoch}");
    }
    for epoch in ["", " ", "0", "0x10", "1e3", " 5\n", "9007199254740991"] {
        factory.env.insert("SOURCE_DATE_EPOCH".into(), epoch.into());
        assert!(factory.error().starts_with("Missing runtime file: programs/"), "{epoch}");
    }
}

#[test]
fn the_debian_control_file_has_the_processor_type_and_the_size() {
    let control = debian_control("2.0.0", "arm64", 1234);
    assert_eq!(values(&control, "Architecture"), ["arm64"]);
    assert_eq!(values(&control, "Installed-Size"), ["1234"]);
    assert!(control.ends_with("\nDescription: Local session switch board for Codex and Claude Desktop Code\n Native GTK4 session list with local read-only provider access.\n"));
}
