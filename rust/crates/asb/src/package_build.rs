//! `asb --package build`: the release packages (port of the build in `scripts/asb-package.mjs`). Two runs with the same files give the same bytes.
//! It builds no program: `rust/release/build-programs.sh` and `hash-programs.sh` wrote the folder `programs` before.

use std::fs;
use std::io;

use asb_core::folder::read_dir_entries;
use asb_core::js::{self, number_text};
use asb_core::machine_update::{PROGRAM_HASHES, PROGRAM_SYSTEMS, program_archive, sha256_hex, unpack_program};
use asb_core::package_files::{RUNTIME_FILES, bridge_program, panel_files, program_names};
use asb_core::path::posix::{basename, dirname, join};
use asb_core::platform::{Env, env_text};
use asb_core::process::{ErrorForm, RunError, RunOptions, RunOutput, Runner};
use asb_core::program::{self, Stream};
use asb_core::runtime_text::{SystemCall as _, read_file, uninterrupted};
use asb_core::safe_file::{contents, create_dir, mode, remove_all, set_file_time, set_mode, write_file};

use crate::icon::ASB_APP_ID;
use crate::package::{
    PackageSource, checked_archive, copy_runtime, make_temporary_folder, missing, tree_files, version,
};
use crate::panel::PANEL_UUID;

/// An engine takes a package of at most 32 MiB of JSON from another machine (`asb_engine::group::version::MAX_PACKAGE_BYTES`). The rest is a reserve.
const MAX_PACKAGE_BYTES: u64 = 30 * 1024 * 1024;

pub const DEBIAN_DEPENDS: &str = "xdg-utils, openssl";
/// The board libraries are weak dependencies, so that a release with an old GTK still installs the engine.
pub const DEBIAN_RECOMMENDS: &str =
    "libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.5), pipewire-bin | pulseaudio-utils | alsa-utils";

/// The .deb and the RPM install this command. The tray, the user service, and the autostart entry start it again.
const SYSTEM_WRAPPER: &str = "#!/bin/sh\nexport ASB_SYSTEM_INSTALL=1\nexport ASB_INSTALLED_LAUNCHER=/usr/bin/asb\nexec /usr/lib/asb/scripts/asb \"$@\"\n";
const DESKTOP_ENTRY: &str = "[Desktop Entry]\nType=Application\nName=ASB\nGenericName=Agent Switch Board\nExec=/usr/bin/asb\nIcon=/usr/share/icons/hicolor/scalable/apps/local.asb.AgentSwitchBoard.svg\nTerminal=false\nStartupWMClass=local.asb.AgentSwitchBoard\nCategories=Development;\n";

pub const DEBIAN_LICENSE: &str = "usr/share/doc/asb/copyright";
pub const RPM_LICENSE: &str = "usr/share/licenses/asb/LICENSE";

/// The name of a processor type for ASB, `dpkg`, and `rpm`. Each one has its own packages, because they hold programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Processor {
    pub system: &'static str,
    pub debian: &'static str,
    pub rpm: &'static str,
}

pub const PROCESSORS: [Processor; 2] = [
    Processor { system: "linux-x64", debian: "amd64", rpm: "x86_64" },
    Processor { system: "linux-arm64", debian: "arm64", rpm: "aarch64" },
];

pub struct BuildOptions<'a> {
    pub source_root: &'a str,
    pub output_dir: &'a str,
    pub env: &'a Env,
    pub run: Runner<'a>,
    pub warn: &'a dyn Fn(&str),
}

/// `copyFile(from, to)`: the copy has the mode of the source.
fn copy_file(from: &str, to: &str) -> io::Result<()> {
    let info = uninterrupted(|| fs::metadata(from)).with_paths("copyfile", from, to)?;
    write_file(to, &read_file(from)?, mode(&info))?;
    set_mode(to, mode(&info))
}

fn normalize_tree(root: &str, epoch_ms: i64) -> io::Result<()> {
    set_mode(root, 0o755)?;
    for entry in read_dir_entries(root)? {
        let target = join(&[root, &entry.name]);
        if entry.file_type.is_dir() {
            normalize_tree(&target, epoch_ms)?;
        } else if entry.file_type.is_file() {
            let info = uninterrupted(|| fs::symlink_metadata(&target)).with_path("lstat", &target)?;
            set_mode(&target, if mode(&info) & 0o111 != 0 { 0o755 } else { 0o644 })?;
            set_file_time(&target, epoch_ms)?;
        }
    }
    set_file_time(root, epoch_ms)
}

/// The .deb and the RPM have the same files. Only the license path differs.
pub fn write_payload(root: &str, source: PackageSource, license: &str, run: Runner) -> io::Result<()> {
    copy_runtime(source, &join(&[root, "usr/lib/asb"]), run, &|| Ok(()))?;
    let icon = format!("{ASB_APP_ID}.svg");
    let icons = join(&[root, "usr/share/icons/hicolor/scalable/apps"]);
    for folder in ["usr/bin", "usr/share/applications", dirname(license)] {
        create_dir(join(&[root, folder]), 0o777)?;
    }
    create_dir(&icons, 0o777)?;
    write_file(&join(&[root, "usr/bin/asb"]), SYSTEM_WRAPPER.as_bytes(), 0o755)?;
    copy_file(&join(&[source.root, "assets/icons", &icon]), &join(&[&icons, &icon]))?;
    for name in panel_files() {
        let target = join(&[root, "usr/share/gnome-shell/extensions", PANEL_UUID, name]);
        create_dir(dirname(&target), 0o777)?;
        copy_file(&join(&[source.root, "gnome-shell", name]), &target)?;
    }
    copy_file(&join(&[source.root, "LICENSE"]), &join(&[root, license]))?;
    let desktop = join(&[root, "usr/share/applications", &format!("{ASB_APP_ID}.desktop")]);
    write_file(&desktop, DESKTOP_ENTRY.as_bytes(), 0o666)
}

pub fn debian_control(release: &str, architecture: &str, installed_size: u64) -> String {
    format!(
        "Package: asb\nVersion: {release}\nSection: utils\nPriority: optional\nArchitecture: {architecture}\nMaintainer: ASB contributors <noreply@github.com>\nInstalled-Size: {installed_size}\nDepends: {DEBIAN_DEPENDS}\nRecommends: {DEBIAN_RECOMMENDS}\nHomepage: https://github.com/Jamir-boop/ASB\nDescription: Local session switch board for Codex and Claude Desktop Code\n Native GTK4 session list with local read-only provider access.\n"
    )
}

/// `%{payload}` is the folder that `write_payload` made, and the processor type comes from `--target`. `AutoReqProv` stops rpmbuild from adding the
/// libraries of the board as hard dependencies.
/// The three %global lines stop the scripts that change the programs or add build IDs, so that two builds have the same bytes.
pub fn rpm_spec(release: &str) -> String {
    format!(
        "%global debug_package %{{nil}}
%global __os_install_post %{{nil}}
%global _build_id_links none
Name:           asb
Version:        {release}
Release:        1
Summary:        Local session switch board for Codex and Claude Desktop Code
License:        MIT
URL:            https://github.com/Jamir-boop/ASB
AutoReqProv:    no
Requires:       openssl
Requires:       xdg-utils
Recommends:     (gtk4 >= 4.14 or libgtk-4-1 >= 4.14)
Recommends:     (libglvnd-gles if gtk4)
Recommends:     (libadwaita >= 1.5 or libadwaita-1-0 >= 1.5)
Recommends:     (pipewire-utils or pipewire-tools or pulseaudio-utils or alsa-utils)

%description
Native GTK 4 session list with local read-only provider access.

%install
cp -a %{{payload}}/. %{{buildroot}}/

%files
/usr/lib/asb
/usr/bin/asb
/usr/share/applications/{ASB_APP_ID}.desktop
/usr/share/icons/hicolor/scalable/apps/{ASB_APP_ID}.svg
/usr/share/gnome-shell/extensions/{PANEL_UUID}
%license /{RPM_LICENSE}
"
    )
}

/// The PKGBUILD downloads the release archive of the processor type, and makepkg checks its SHA-256. `sha256` has the order of `PROCESSORS`.
/// Without the options, makepkg would change the programs.
pub fn pkgbuild(release: &str, sha256: &[String]) -> String {
    let types = PROCESSORS.map(|processor| format!("'{}'", processor.rpm)).join(" ");
    let sources = PROCESSORS.iter().zip(sha256).map(|(Processor { system, rpm, .. }, sha256)| {
        format!(
            "source_{rpm}=(\"https://github.com/Jamir-boop/ASB/releases/download/v${{pkgver}}/asb-${{pkgver}}-{system}.tar.gz\")\nsha256sums_{rpm}=('{sha256}')\n"
        )
    });
    let sources: String = sources.collect();
    format!(
        "pkgname=asb
pkgver={release}
pkgrel=1
pkgdesc='Local session switch board for Codex and Claude Desktop Code'
arch=({types})
url='https://github.com/Jamir-boop/ASB'
license=('MIT')
depends=('openssl' 'xdg-utils' 'gtk4' 'libadwaita')
optdepends=('pipewire-audio: sounds')
options=('!strip' '!debug')
{sources}
package() {{
  install -d \"$pkgdir/usr/lib/asb\"
  cp -a \"asb-$pkgver/.\" \"$pkgdir/usr/lib/asb/\"
  printf '%s\\n' '#!/bin/sh' 'export ASB_SYSTEM_INSTALL=1' 'export ASB_INSTALLED_LAUNCHER=/usr/bin/asb' 'exec /usr/lib/asb/scripts/asb \"$@\"' > asb.sh
  install -Dm755 asb.sh \"$pkgdir/usr/bin/asb\"
  install -Dm644 \"asb-$pkgver/assets/icons/{ASB_APP_ID}.svg\" \\
    \"$pkgdir/usr/share/icons/hicolor/scalable/apps/{ASB_APP_ID}.svg\"
  install -d \"$pkgdir/usr/share/gnome-shell/extensions\"
  cp -a \"asb-$pkgver/gnome-shell\" \"$pkgdir/usr/share/gnome-shell/extensions/{PANEL_UUID}\"
  install -Dm644 /dev/stdin \"$pkgdir/usr/share/applications/{ASB_APP_ID}.desktop\" <<'EOF'
{DESKTOP_ENTRY}EOF
  install -Dm644 \"asb-$pkgver/LICENSE\" \"$pkgdir/usr/share/licenses/asb/LICENSE\"
}}
"
    )
}

/// `os.tmpdir()`
fn temporary_dir(env: &Env) -> &str {
    let folder =
        ["TMPDIR", "TMP", "TEMP"].into_iter().map(|name| env_text(env, name)).find(|folder| !folder.is_empty());
    let folder = folder.unwrap_or("/tmp");
    folder.strip_suffix('/').filter(|folder| !folder.is_empty()).unwrap_or(folder)
}

/// Refuses a package that is too large for another machine of the group.
fn check_package_size(system: &str, files: &[(&str, u64)]) -> io::Result<()> {
    // Each file is `{"path":"<path>","data":"<base64>"},`.
    let size: u64 = files.iter().map(|(path, size)| path.len() as u64 + size.div_ceil(3) * 4 + 22).sum();
    if size <= MAX_PACKAGE_BYTES {
        return Ok(());
    }
    let size = size as f64 / f64::from(1024 * 1024);
    Err(io::Error::other(format!(
        "The package for {system} has {size:.1} MiB. A machine of a group takes at most 30 MiB."
    )))
}

fn size_of(file: &str) -> io::Result<u64> {
    Ok(uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?.len())
}

struct Build<'a> {
    options: &'a BuildOptions<'a>,
    release: String,
    epoch: f64,
    temporary: String,
    /// The environment of the programs with `SOURCE_DATE_EPOCH`.
    env: Env,
}

impl Build<'_> {
    /// `execFileSync(program, args, { env, stdio: 'pipe' })`
    fn run(&self, program: &str, args: &[&str]) -> Result<RunOutput, RunError> {
        let options = RunOptions { env: Some(&self.env), errors: ErrorForm::ExecFileSync, ..RunOptions::default() };
        (self.options.run)(program, args, &options)
    }

    /// Packs these names of a folder, with fixed times and owners. The errors of `tar` also go to stderr at once, as in 1.26.0.
    fn tar(&self, options: &[&str], archive: &str, folder: &str, names: &[&str]) -> io::Result<()> {
        let time = format!("--mtime=@{}", number_text(self.epoch));
        let fixed = ["--sort=name", &time, "--owner=0", "--group=0", "--numeric-owner"];
        let args = [options, &fixed, &["-cf", archive, "-C", folder], names].concat();
        let result = self.run("tar", &args);
        let stderr = match &result {
            Ok(output) => &output.stderr,
            Err(error) => &error.stderr,
        };
        if !stderr.is_empty() {
            program::write(Stream::Stderr, stderr);
        }
        result.map(drop).map_err(io::Error::other)
    }

    fn time_ms(&self) -> i64 {
        (self.epoch * 1000.0) as i64
    }

    /// `copy_runtime` takes a package that lacks the archives of other systems. A release has each one, whole and not too large for a machine of a group.
    fn check_programs(&self) -> io::Result<()> {
        let root = self.options.source_root;
        let hashes = contents(&join(&[root, PROGRAM_HASHES]))?.ok_or_else(|| missing(PROGRAM_HASHES))?;
        // The copy names a missing file.
        let sizes: Vec<_> =
            RUNTIME_FILES.iter().map(|file| (*file, size_of(&join(&[root, file])).unwrap_or(0))).collect();
        for system in PROGRAM_SYSTEMS {
            let file = program_archive(system);
            let archive = checked_archive(contents(&join(&[root, &file]))?, &hashes, system)?;
            for name in program_names(system) {
                unpack_program(&archive, name)
                    .map_err(|_| io::Error::other(format!("This file of the package has no {name}: {file}")))?;
            }
            let programs = [(file.as_str(), archive.len() as u64), (PROGRAM_HASHES, hashes.len() as u64)];
            check_package_size(system, &[&sizes[..], &programs].concat())?;
        }
        Ok(())
    }

    fn output(&self, name: &str) -> String {
        join(&[self.options.output_dir, name])
    }

    fn archive(&self, source: PackageSource) -> io::Result<String> {
        let folder = join(&[&self.temporary, source.system]);
        let name = format!("asb-{}", self.release);
        let portable = join(&[&folder, &name]);
        copy_runtime(source, &portable, self.options.run, &|| Ok(()))?;
        normalize_tree(&portable, self.time_ms())?;
        let archive = self.output(&format!("asb-{}-{}.tar.gz", self.release, source.system));
        self.tar(&["--format=gnu", "--gzip"], &archive, &folder, &[&name])?;
        remove_all(&folder)?;
        Ok(archive)
    }

    fn debian_package(&self, source: PackageSource, architecture: &str) -> io::Result<String> {
        let root = join(&[&self.temporary, "deb"]);
        write_payload(&root, source, DEBIAN_LICENSE, self.options.run)?;
        create_dir(join(&[&root, "DEBIAN"]), 0o777)?;
        let usr = join(&[&root, "usr"]);
        // The second name of the program needs no space.
        let files = tree_files(&usr)?.into_iter().filter(|file| !file.ends_with(bridge_program(source.system)));
        let bytes = files.map(|file| size_of(&join(&[&usr, &file]))).sum::<io::Result<u64>>()?;
        let control = debian_control(&self.release, architecture, bytes.div_ceil(1024));
        write_file(&join(&[&root, "DEBIAN/control"]), control.as_bytes(), 0o666)?;
        normalize_tree(&root, self.time_ms())?;
        let package = self.output(&format!("asb_{}_{architecture}.deb", self.release));
        // Ubuntu's dpkg-deb makes zstd members by default. Debian makes xz, and a zstd .deb needs dpkg 1.21.18 or later.
        self.run("dpkg-deb", &["--root-owner-group", "--threads-max=1", "-Zxz", "--build", &root, &package])
            .map_err(io::Error::other)?;
        remove_all(&root)?;
        Ok(package)
    }

    fn rpm(&self, source: PackageSource, processor: &str) -> io::Result<String> {
        let payload = join(&[&self.temporary, "rpm-payload"]);
        write_payload(&payload, source, RPM_LICENSE, self.options.run)?;
        normalize_tree(&payload, self.time_ms())?;
        let top = join(&[&self.temporary, "rpm"]);
        for folder in ["BUILD", "RPMS", "SOURCES", "SPECS", "SRPMS"] {
            create_dir(join(&[&top, folder]), 0o777)?;
        }
        let spec = join(&[&top, "SPECS", "asb.spec"]);
        write_file(&spec, rpm_spec(&self.release).as_bytes(), 0o666)?;
        let (top_define, payload_define) = (format!("_topdir {top}"), format!("payload {payload}"));
        let args = [
            "-bb",
            "--target",
            processor,
            "--define",
            &top_define,
            "--define",
            "_buildhost reproducible",
            "--define",
            "use_source_date_epoch_as_buildtime 1",
            "--define",
            "clamp_mtime_to_source_date_epoch 1",
            "--define",
            &payload_define,
            &spec,
        ];
        self.run("rpmbuild", &args).map_err(io::Error::other)?;
        let name = format!("asb-{}-1.{processor}.rpm", self.release);
        let package = self.output(&name);
        copy_file(&join(&[&top, "RPMS", processor, &name]), &package)?;
        remove_all(&payload)?;
        remove_all(&top)?;
        Ok(package)
    }

    fn write_packages(&self) -> io::Result<Vec<String>> {
        self.check_programs()?;
        let source = |processor: Processor| PackageSource { root: self.options.source_root, system: processor.system };
        let mut archives = Vec::new();
        let mut packages = Vec::new();
        for processor in PROCESSORS {
            archives.push(self.archive(source(processor))?);
            packages.push(self.debian_package(source(processor), processor.debian)?);
        }
        let digest = |file: &String| read_file(file).map(|bytes| sha256_hex(&bytes));
        let recipe_text = pkgbuild(&self.release, &archives.iter().map(digest).collect::<io::Result<Vec<_>>>()?);
        let mut artifacts = [packages, archives].concat();
        if self.run("rpmbuild", &["--version"]).is_ok() {
            for processor in PROCESSORS {
                artifacts.push(self.rpm(source(processor), processor.rpm)?);
            }
        } else {
            (self.options.warn)("ASB build: rpmbuild is not installed, so the build makes no RPM.");
        }
        let recipe = self.output("PKGBUILD");
        write_file(&recipe, recipe_text.as_bytes(), 0o666)?;
        artifacts.push(recipe);
        let sums = artifacts.iter().map(|file| Ok(format!("{}  {}\n", digest(file)?, basename(file))));
        write_file(&self.output("SHA256SUMS"), sums.collect::<io::Result<String>>()?.as_bytes(), 0o666)?;
        Ok(artifacts)
    }
}

/// Writes the packages for each processor type to the output folder. The result is their paths, without `SHA256SUMS`.
pub fn build(options: &BuildOptions) -> io::Result<Vec<String>> {
    let release = version(options.source_root)?;
    let epoch = match env_text(options.env, "SOURCE_DATE_EPOCH") {
        "" => 0.0,
        epoch => js::parse_number(epoch),
    };
    // `Number.isSafeInteger`
    if epoch.fract() != 0.0 || !(0.0..=9_007_199_254_740_991.0).contains(&epoch) {
        return Err(io::Error::other("SOURCE_DATE_EPOCH must be a non-negative integer."));
    }
    let temporary = make_temporary_folder(&join(&[temporary_dir(options.env), "asb-build-"]))?;
    // A fault of 1.26.0 that stays: when this folder cannot be made, the temporary one is not deleted.
    create_dir(options.output_dir, 0o777)?;
    let mut env = options.env.clone();
    env.insert("SOURCE_DATE_EPOCH".into(), number_text(epoch));
    let build = Build { options, release, epoch, temporary, env };
    let packages = build.write_packages();
    remove_all(&build.temporary)?;
    packages
}
