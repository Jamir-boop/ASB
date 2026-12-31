# Install and run ASB

## Install on Linux

[Download v2.0.0](https://github.com/Jamir-boop/ASB/releases/tag/v2.0.0) · [Release notes](../docs/releases/v2.0.0.md) · [Checksums](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/SHA256SUMS)

ASB needs `openssl` (for the phone certificate) and `xdg-open` (package `xdg-utils`). The window also needs GTK `>=4.14` and Libadwaita `>=1.5`. A system without them, or with older ones, runs ASB with [only the engine](#engine-only). ASB needs no Node.js, Bun, Python, or SQLite. Only [the npm route](#install-with-npm) needs Node.js.

ASB has programs for two processor types: x64 (`uname -m` prints `x86_64`) and ARM64 (`uname -m` prints `aarch64`). The oldest system that CI tests with the window is Ubuntu 24.04 (GTK 4.14.5 and Libadwaita 1.5.0). The engine also runs on older systems (glibc 2.28 or later, or musl).

Do you have ASB 1.x? See [Update from ASB 1.x](#update-from-asb-1x).

Install Codex and Claude Desktop first, with working `codex:` and `claude:` URL handlers.

On X11, the window uses the Cairo renderer, which uses less memory; to use another renderer, set `GSK_RENDERER` (for example to `gl`) or `GDK_DISABLE`.

<a id="nodejs"></a>

### Install with npm

ASB installs as an npm package. This route needs Node.js 20 or later, and the same packages as the other routes. [Windows](#install-on-windows) uses the same commands.

```bash
npm install -g --install-links "github:Jamir-boop/ASB#semver:^2"
asb setup
```

Keep `--install-links`: without it, npm 10 and 11 do not install a package from GitHub correctly.

The source on GitHub has no programs. So this command downloads the programs for your system one time from the ASB release on `github.com` (about 22 MB) and checks their SHA-256. If npm runs no install scripts, the first `asb` command downloads them. If the download cannot work (a proxy, a company certificate, no write rights, or no network later), install the npm file of the release. It has all programs and downloads nothing more:

```bash
npm install -g https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/agent-switch-board-2.0.0.tgz
```

`asb setup` sets up the core. It checks the system as `asb doctor` does, and stops when the engine cannot run. Then it makes the engine start when you sign in and waits for it. If ASB finds `~/.gemini`, `asb setup` (including `--yes`) adds the agy hook by default. On Linux it also registers ASB Bridge for agy. Per-user installs and updates do the same. Global npm installs and updates do this when npm runs install scripts. To keep it off, run `asb features remove agy-sessions` or turn off **Antigravity CLI sessions** in Preferences > Features. ASB keeps this choice until you turn the feature on again. In the same way, if ASB finds `pi` on `PATH`, setup, per-user installs and updates, and global npm installs add the [ASB Pi extension](../README.md#asb-pi-extension) (`pi-sessions`). It writes only `<Pi agent folder>/extensions/asb-bridge/`. An update that adds it prints one line with the folder and the command to turn it off. To keep it off, run `asb features remove pi-sessions` or turn off **Pi sessions** in Preferences > Features. If ASB finds Claude Code or Codex, these steps also add the hooks for phone answers and approvals. To keep them off, run `asb features remove phone-answers`. An empty answer or `--yes` adds no other features. `asb setup --add bridge,phone` also adds these two features with no question. `--address <address>` adds phone access for that address. Phone access asks which network addresses to turn on, and prints the firewall rule when firewalld or ufw is active. ASB never runs that rule itself. [ASB Bridge](#asb-bridge-optional) is installed for each app that does not have it yet; a bridge that is already installed does not change. Setup never turns a feature off. `asb setup --only board` (the core and phone access) and `asb setup --only bridge` work as before.

`asb features list` shows each feature and its state. `asb features add <id>...` and `asb features remove <id>...` turn features on and off; `--json` gives one JSON object. Preferences > Features shows the same list. Removing a feature keeps your data: `remove phone` keeps the paired phones, and `remove panel` keeps the extension files.

| Id | Feature | On and off |
| --- | --- | --- |
| `bridge` | ASB Bridge for Codex, Claude Code, and OpenCode | `asb bridge install` and `uninstall` for the apps that ASB finds |
| `phone` | Phone access for paired phones and other machines | `asb network enable` and `disable` |
| `phone-answers` | Answers and approvals from the phone (on by default when ASB finds Claude Code or Codex) | `asb agent claude-hook` and `codex-hook` `install` and `remove` |
| `agy-sessions` | Antigravity CLI sessions (on by default when found) | The agy hook and, on Linux only, `asb bridge install --agy` and `uninstall --agy` |
| `pi-sessions` | Pi sessions (on by default when `pi` is found) | `asb bridge install --pi` and `uninstall --pi` (the ASB Pi extension) |
| `panel` | The GNOME top bar (GNOME Shell 45 or later) | Turns the extension on or off; with npm, `add` first links it |
| `group` | The machine group | Prints the `asb group join` and `asb group leave` commands |
| `connector` | AI accounts | Prints the `asb connector pair` and `unpair` commands |

### Check the system

Run `asb doctor` to check the system. It prints one line for each check: `openssl`, `xdg-open`, GTK, Libadwaita, the sound player, the tray host, the autostart, and the runtime folder. It also checks the handlers of `codex:` and `claude:` links. When `pi` is on `PATH` or the ASB Pi extension is installed, one Pi line shows the extension state. Then `asb doctor` prints one command for the missing packages and one command for the optional packages. The commands use the package manager of your distribution. ASB never runs them.

`asb doctor` exits with code 0 when the engine can run, else with code 1. `asb doctor --json` prints the same data for a script.

ASB finds `xdg-open`, `openssl`, and the sound players on `PATH`. `ASB_NODE` and `ASB_PYTHON` do not choose what runs ASB.

The window start keeps the last good result of the check of GTK and Libadwaita in `board-check.json` in the ASB cache folder (`~/.cache/asb`; `%LOCALAPPDATA%\asb\cache` on Windows), so that most starts skip the check. ASB checks again after an update or when the window ends with an error. Delete the file to check again. `asb doctor` always runs the full check. When no engine runs, the window starts while the engine starts and gets its address when the engine is ready, so that both start together.

### Packages for each distribution

Each block has the commands that `asb doctor` prints on a system with nothing installed. The first command installs what ASB needs. The second command installs the optional package: a sound player. Use `doas` in place of `sudo` when your system has `doas` and no `sudo`.

For each release (a version tag), CI installs ASB and starts its engine on Debian 13 and 12, Ubuntu 26.04, 24.04, and 22.04, Fedora 43 and 44, AlmaLinux 10, openSUSE Tumbleweed and Leap 16.0, Arch Linux, Alpine 3.24, and Void. It also builds the Nix flake. Gentoo, Solus, and the image-based systems get the same checks and commands, but CI does not run them.

**Debian, Ubuntu, and their derivatives** (family `debian`)

```bash
# Required
sudo apt install openssl xdg-utils libgtk-4-1 libadwaita-1-0
# Optional
sudo apt install pipewire-bin
```

Debian 12 and Ubuntu 22.04 have a GTK older than 4.14, so ASB runs [only the engine](#engine-only) there.

**Fedora, RHEL, AlmaLinux, Rocky Linux, CentOS Stream, and Oracle Linux** (family `fedora`)

```bash
# Required
sudo dnf install openssl xdg-utils gtk4 libglvnd-gles libadwaita
# Optional
sudo dnf install pipewire-utils
```

The GTK 4.12 and Libadwaita 1.4 of RHEL 9 and its rebuilds are too old for the window, so ASB runs [only the engine](#engine-only) there. The `gtk4` package does not require `libglvnd-gles`, but GTK 4.20 stops without it.

**openSUSE Tumbleweed and Leap** (family `opensuse`)

```bash
# Required
sudo zypper install openssl xdg-utils libgtk-4-1 libadwaita-1-0
# Optional
sudo zypper install pipewire-tools
```

**Arch Linux, Manjaro, EndeavourOS, and Artix** (family `arch`)

```bash
# Required
sudo pacman -S --needed openssl xdg-utils gtk4 libadwaita
# Optional
sudo pacman -S --needed pipewire-audio
```

**Alpine Linux** (family `alpine`)

```bash
# Required
sudo apk add openssl xdg-utils gtk4.0 libadwaita
# Optional
sudo apk add pipewire-tools
```

**Void Linux** (family `void`)

```bash
# Required
sudo xbps-install -S openssl xdg-utils gtk4 libadwaita
# Optional
sudo xbps-install -S pipewire
```

**Gentoo** (family `gentoo`)

```bash
# Required
sudo emerge --ask --noreplace dev-libs/openssl x11-misc/xdg-utils gui-libs/gtk gui-libs/libadwaita
# Optional
sudo emerge --ask --noreplace media-video/pipewire
```

Build `media-video/pipewire` with `USE=extra` (for `pw-play`).

**Solus** (family `solus`)

```bash
# Required
sudo eopkg install openssl xdg-utils libgtk-4 libadwaita
# Optional
sudo eopkg install pipewire
```

**NixOS** (family `nixos`)

```bash
nix profile install github:Jamir-boop/ASB
```

The flake brings every package. See [Release packages](#release-packages).

Image-based systems use the names of the Fedora or openSUSE block. Fedora Atomic (Silverblue, Kinoite, Bazzite, Bluefin, and Aurora) uses `rpm-ostree install`. openSUSE Aeon, MicroOS, and Kalpa use `transactional-update pkg install`. Restart the computer to use the new packages. `asb doctor` prints the right command. SteamOS has a read-only system, so `asb doctor` prints no install command there. It lists the needs in words. The window runs only when the image has the libraries.

### Release packages

Take the file for your processor type. `uname -m` prints it.

| System | `x86_64` | `aarch64` |
| --- | --- | --- |
| Debian, Ubuntu | [asb_2.0.0_amd64.deb](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb_2.0.0_amd64.deb) | [asb_2.0.0_arm64.deb](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb_2.0.0_arm64.deb) |
| Fedora, RHEL, openSUSE | [asb-2.0.0-1.x86_64.rpm](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb-2.0.0-1.x86_64.rpm) | [asb-2.0.0-1.aarch64.rpm](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb-2.0.0-1.aarch64.rpm) |
| Portable (each Linux) | [asb-2.0.0-linux-x64.tar.gz](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb-2.0.0-linux-x64.tar.gz) | [asb-2.0.0-linux-arm64.tar.gz](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/asb-2.0.0-linux-arm64.tar.gz) |

The next commands use the x64 names.

**Debian and Ubuntu:**

```bash
sudo apt install ./asb_2.0.0_amd64.deb
asb
```

**Fedora, RHEL, and their derivatives:**

```bash
sudo dnf install ./asb-2.0.0-1.x86_64.rpm
```

**openSUSE:** the RPM has no signature.

```bash
sudo zypper install --allow-unsigned-rpm ./asb-2.0.0-1.x86_64.rpm
```

**Arch Linux:** [PKGBUILD](https://github.com/Jamir-boop/ASB/releases/download/v2.0.0/PKGBUILD). Put it in an empty folder, and run this there. `makepkg` needs the `base-devel` package. The `PKGBUILD` works for both processor types, downloads the archive of this release, and checks its SHA-256.

```bash
makepkg -si
```

**Portable (per-user):**

```bash
tar -xzf asb-2.0.0-linux-x64.tar.gz
cd asb-2.0.0
./install.sh
~/.local/bin/asb
```

These files have all programs and download nothing. The `.deb` and the RPM list the board libraries as weak dependencies (Recommends), so a system with an old GTK still installs ASB and runs only the engine.

**Nix:** the repository has a flake (`flake.nix`) for `x86_64-linux` and `aarch64-linux`. It builds ASB from the source and brings GTK, Libadwaita, and the other packages. Turn on the `nix-command` and `flakes` features of Nix first.

```bash
nix profile install github:Jamir-boop/ASB
asb
```

`nix run github:Jamir-boop/ASB` runs ASB without an install. `asb service install` writes store paths into the unit or the autostart entry, so run it again after each update of the flake.

Two more things are different with the Nix package:

- ASB Bridge uses the programs of the Nix store. After each update of the flake, run the `asb bridge install` commands again that you use, for example `asb bridge install --all`. Else a garbage collection of Nix can delete these programs, and then the agent apps cannot start ASB Bridge. A Codex with ASB Bridge cannot start a task then. Before you remove ASB, run `asb bridge uninstall` with the same options.
- A machine with the Nix package cannot give an update to the other machines of its group. They can get it from a member that has another package. If there is no such member, install the new version on one of them from a file.

### Update from ASB 1.x

Your settings, pins, marks, profiles, paired phones, and machine group stay. Stop ASB first: select **Quit ASB** in Preferences > Sessions or in the tray icon menu, or run `asb engine stop`. Then:

- **`.deb` or RPM:** ASB 1.x had one package for all processor types (`all`, `noarch`). ASB 2 has one for each type. Install the file for your type with the command above. It replaces the old package, because the package name `asb` is the same.
- **Arch Linux and portable:** use the new files with the same commands as before.
- **npm:** run the npm command of this page. The older command `npm install -g --install-links github:Jamir-boop/ASB` can stop with a text that ASB has no programs for that version.
- **Machine group:** ASB 1.26.0 and older cannot get ASB 2 from another machine. Install it one time by hand on each machine. Later versions come from the group again.
- **Git clone:** `git pull` cannot update a clone of 1.x, because ASB 2 has a new Git history. Clone the repository again.

Then start `asb`. If you use ASB Bridge, run `asb bridge install --all`, and `asb bridge install --agy`, `--mcode`, or `--pi` for each of these apps that you use. In Codex, trust the two hooks of ASB Bridge again (see [ASB Bridge](#asb-bridge-optional)). ASB does not use Node.js (except on the npm route), `sqlite3`, Python, or PyGObject any more; you can remove them if no other program needs them. Remove Bun only after the Bridge install: until it replaces the ASB Bridge plugin of 1.x, Codex starts that plugin with Bun and cannot start a task without it.

### Engine only

The window needs GTK 4.14 and Libadwaita 1.5. If they are missing or older, `asb` starts the engine, prints the reason, and exits with code 3. The engine keeps running, and the phone and your other machines still show the sessions of this machine. The tray menu has only **Quit ASB**. The per-user install and `asb setup` succeed with a warning. `asb doctor` names the missing or old part. It prints no package for an old GTK or Libadwaita: update the distribution or use the engine only.

### Start at login without systemd

`asb service install` picks the way to start the engine at login:

- With a systemd user manager and an active graphical session, it installs the `asb.service` user service.
- Without them, in a desktop session (for example Xfce, MATE, LXQt, Cinnamon, or a system with OpenRC, runit, or no systemd), it writes the XDG autostart entry `~/.config/autostart/asb-engine.desktop` and starts the engine. A window manager without XDG autostart must run `asb engine start` after each login. The entry has `TryExec=<launcher>`, so the desktop skips it when the launcher is gone.
- With no desktop session (for example a server without a desktop), it changes nothing, prints the command `<launcher> engine start`, and exits with code 1.

An open board stays open when you install, remove, or switch the start-at-login mode. If you remove the mode with a board open, ASB starts an engine for that board. It does not start that engine at the next login.

`asb service status` shows the mode. Without `XDG_RUNTIME_DIR`, the engine keeps its runtime file in `~/.local/state/asb/run`.

### Top-bar extension (GNOME)

On GNOME Shell 45 to 49, the ASB extension (`asb@jamir-boop.github.io`) shows in the top bar how many sessions need you and how many work, on all your machines. See [Top bar (GNOME)](../ASB.md#top-bar-gnome).

- The per-user install (`./install.sh`) adds it when GNOME Shell 45 or later is installed, but does not turn it on. To turn it on, run `asb features add panel` or use Preferences > Features. An update replaces it and does not change whether it is on. An extension with this name that ASB did not install, or a link in its place, stays as it is. `./uninstall.sh` removes the files that the install wrote.
- The .deb, RPM, and Arch packages install it in `/usr/share/gnome-shell/extensions`, and the Nix package in the `share/gnome-shell/extensions` folder of the profile. Turn it on in the Extensions app, or with `gnome-extensions enable asb@jamir-boop.github.io`.
- With npm, `asb features add panel` links it and turns it on. Or link it one time, then turn it on as above:

```bash
mkdir -p ~/.local/share/gnome-shell/extensions
ln -s "$(npm root -g)/agent-switch-board/gnome-shell" ~/.local/share/gnome-shell/extensions/asb@jamir-boop.github.io
```

GNOME Shell loads a new extension only when it starts: on X11, press Alt+F2, type `r`, and press Enter; on Wayland, log out and log in again.

### Firewall

The main ASB server listens only on `127.0.0.1` and needs no rule. Phone access and machine links use TCP port `4630` (the default) on the addresses that you select. Fedora and openSUSE turn firewalld on by default. Ubuntu has `ufw`, turned off by default. When firewalld or ufw is active, `asb setup` and `asb doctor` print the exact rule for each selected address. ASB never runs it. `asb doctor` prints the rule only while the engine runs with phone access on.

[User guide](../ASB.md) · [Privacy](../docs/PRIVACY.md) · [Source setup](../ASB.md#start-and-stop) · [Contributing](../CONTRIBUTING.md)

## Install on Windows

Windows uses the npm route, so it needs Node.js 20 or later. Use the commands of [Install with npm](#install-with-npm). ASB has programs for x64; Windows on ARM runs them too.

The engine runs without other packages. The ASB window needs GTK `>=4.14` and Libadwaita `>=1.5` from MSYS2; without them, only the engine runs. To get the window, install MSYS2 and these packages. `asb doctor` prints these commands (the first only when MSYS2 is missing) and never runs them:

```powershell
winget install --id MSYS2.MSYS2 -e
C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-ucrt-x86_64-gtk4 mingw-w64-ucrt-x86_64-libadwaita
```

If MSYS2 is in another folder, set `ASB_PYTHON` to the full path of a file in its `ucrt64\bin` folder (for example `D:\msys64\ucrt64\bin\python.exe`); ASB uses only the folder of this path, and starts no Python.

Then run `asb`, select **Open ASB** in the tray icon, or select ASB in the Start menu (`asb setup` adds it). The window needs a signed-in desktop session. The window uses the Cairo renderer, unless you set `GSK_RENDERER` or put `dcomp` in `GDK_DEBUG`. ASB Bridge and messages between machines also work on Windows. See [Windows](../ASB.md#windows).

### Windows Firewall

With phone access or a machine group, Windows can ask one time if `asb.exe` can use the network. Allow it for private networks. In ASB 1.x this rule was for `node.exe`, so after an update the phone and the other machines cannot reach the PC until you allow `asb.exe`. If no question comes, an administrator must add the rule. `asb setup` prints it with your port, your addresses, and the path of `asb.exe`. ASB never changes the firewall.

## Android companion (optional)

The ASB Android app shows your sessions on your phone over your local network, or away from home through ZeroTier or Tailscale. It can open a chat on the PC, use the row actions, and change Persistent unread. It shows Done, Failed, and Needs input notifications. In a machine group, the app uses another machine of the group when the paired PC does not answer.

The [live notification](../android/README.md#live-notification) shows session counts with Pending first and can be an Android 16 Live update, so HyperOS can show it in its island. In-app messages show in a small dark pill over the toolbar.

Phone access is off by default. In ASB, open Preferences > Phone, select **Allow phone access**, select one or more addresses (Home network, ZeroTier, or Tailscale), and select **Apply** (or run `asb network enable <address>...`). Select the ZeroTier or Tailscale address too, so that the phone and the other machines reach the PC away from home; they try the last address that worked, then the home network, ZeroTier, and Tailscale. Then select **Pair a phone** and scan the QR code with **Scan QR code** in the ASB app or with the phone camera, or paste the pairing link in the app. Compare the certificate fingerprint on the PC and the phone. See the [Android guide](../android/README.md) to build and install the app.

## Run without the window (optional)

The ASB engine (the server and phone access) runs without the window. `asb` starts the engine when none runs, then opens the window. When the system cannot run the window (for example GTK older than 4.14), `asb` keeps the engine running, prints the reason, and exits with code 3; the phone and your other machines still show this machine's sessions. Closing the window keeps the engine and phone access running. To stop them, select **Quit ASB** in Preferences > Sessions or in the tray icon menu. `asb engine start`, `asb engine stop`, and `asb engine status` do the same from a terminal.

On Linux, the engine shows a tray icon. Its menu has **Open ASB**, **Messages**, **Usage**, a separator, and **Quit ASB** (only **Quit ASB** when the window cannot run). **Open ASB** and a left click bring the open board to the front, or start the board when no board is open. **Messages** and **Usage** open that window on the open board, or start the board with that window when no board is open. The icon shows only when the desktop has a tray host, for example the GNOME AppIndicator extension. Without a tray host, the engine runs with no icon. While the [top-bar extension](#top-bar-extension-gnome) runs, the icon hides itself.

`asb service install` installs and starts the `asb.service` systemd user service, so the engine also starts with your session. Without a systemd graphical session, it uses an XDG autostart entry instead, or it changes nothing when there is no desktop session. See [Start at login without systemd](#start-at-login-without-systemd). `asb service status` shows the service or entry state. `asb service uninstall` stops and removes it. The service does not stop when the desktop session ends, so the phone and your other machines still reach the PC; desktop apps close with the session, so only CLI sessions and the saved rows stay current. Without Linger, systemd stops all your user services when your last session ends: run `loginctl enable-linger $USER` once to keep ASB running. After a restart, ASB still starts only after you log in. At each login, `asb-session.service` restarts the engine only when the display variables changed or the tray is not running, so the engine can open apps again. Run `asb service install` again after an update from ASB `1.20.0` or older. When the service is installed, `asb` starts the engine through it. An ASB `1.8.1` or older window cannot attach and reports a port conflict.

The packages include the user service. The Android companion is a separate app: the Linux packages do not include it.

ASB can also join ASB on several of your computers in one machine group: each machine then shows the sessions of the others as cards. See [Machines](../ASB.md#machines).

In a machine group, Claude and Codex sessions on one machine can message sessions on the other machines (Linux and Windows). The other sessions appear in `/list-agents` (Claude) and `list_sessions` (Codex) with the machine name first. A message to a machine that is offline is refused at once; ASB keeps no queue. `asb group status` shows if the message relay runs. See [Messages between machines](../ASB.md#messages-between-machines-linux-and-windows).

## OpenCode sessions

ASB also lists OpenCode 2 sessions from the local OpenCode database. OpenCode cards show state, the last result, and unread. On Linux, ASB can open a session in the OpenCode app (Rune as a fallback) or in kitty. The optional ASB Bridge also lets an OpenCode session send and receive messages. See [OpenCode](../ASB.md#opencode).

## CLI sessions

On Linux, ASB can resume local Claude Code CLI, Codex CLI, agy, Pi, and MiniMax Code sessions in kitty. See [CLI sessions](../ASB.md#cli-sessions). On Windows, ASB opens Pi and MiniMax Code sessions in a new tab of Windows Terminal with PowerShell 7. See [Pi](../README.md#pi) and [MiniMax Code](../README.md#minimax-code).

## Local agent commands

ASB has `asb agent status` and `asb agent sources` commands to list, get, add, update, or remove a source, with `--json` output and JSON files for edits. Commands use the running desktop or service and report saved, backend, and recent UI state separately. Profiles refreshes after external changes and keeps unsaved edits. See [commands and conflict handling](../ASB.md#local-agent-commands).

## ASB Bridge (optional)

ASB Bridge lets local Claude Code sessions, Codex tasks, OpenCode 2 sessions, agy sessions (on Linux, `asb bridge install --agy`), and Pi sessions (`asb bridge install --pi`) message each other. When ASB Bridge is installed, a message that one agent sends starts a turn in the receiving app.

ASB Bridge is part of ASB and needs no other program. Run `asb bridge install --all`. It also supports the opt-in MiniMax Code Bridge (`asb bridge install --mcode`, after `asb agent mcode-hook install`; `--all` does not add it). `asb setup --add bridge` also installs it for the apps that do not have it (`asb setup --only bridge` installs only the bridge), and Preferences > Profiles shows its state for each profile, with **Install** or **Update**. Then open Plugins > ASB Bridge in Codex, trust both hooks, and restart Codex. `asb bridge install --opencode` adds the OpenCode plugin; `--all` adds it when the OpenCode config folder exists. Without a target flag, `asb bridge install` shows usage and changes nothing. See the [bridge guide](../bridge/README.md) for explicit targets and the usage skills.

Codex tasks and OpenCode sessions can send by session reference (`asb:<m>/<h>` or `asb:1/...`). Claude Code sessions first run `asb agent resolve-session <reference>`, which prints the `SendMessage` name on the `Send name:` line. If it prints `Send name: none`, send nothing. `asb bridge status` says when an installed bridge skill is out of date and which `asb bridge install` target updates it.

Separate Claude profiles can opt in to shared peer discovery with `asb bridge link-claude <profile-home> <shared-home>`. This shares only peer metadata and IPC authentication keys. App data and provider credentials stay separate. Read the [setup and backup limits](../bridge/README.md#link-claude-profiles) first.

After an update from ASB 1.x, Codex asks one time to trust the new hooks of ASB Bridge.

## Uninstall

To remove the per-user install, run these commands in the unpacked folder (for example `asb-2.0.0`):

```bash
./scripts/asb service uninstall
./scripts/asb bridge uninstall --all
./uninstall.sh
```

The first command removes the start at login. The second removes ASB Bridge from Codex, Claude Code, and OpenCode. To also remove ASB Bridge from agy and the ASB Pi extension, run `./scripts/asb bridge uninstall --agy` and `./scripts/asb bridge uninstall --pi` before `./uninstall.sh`. `./uninstall.sh` removes the files that the install wrote. ASB settings, pins, and unread state stay.
