# ASB system overview

ASB (Agent Switch Board) lists the coding agent sessions of your PCs in one small window and opens them in their own apps. It reads the local files of Codex, Claude, OpenCode, Antigravity CLI (agy), Pi, and MiniMax Code, and does not change those session files. ASB makes no model calls, with one opt-in exception: the wake of a closed Claude Desktop session.

This document explains what each part does, why, and which mistakes cost real work. The details are in the code. See [README.md](README.md) for installation, [ASB.md](ASB.md) for the controls, and [Privacy](docs/PRIVACY.md) for data access.

## Programs and start

| Program | Job |
| --- | --- |
| `asb` | Engine, commands, agent hooks, and ASB Bridge processes |
| `asb-board` | Window (GTK 4 and Libadwaita) |
| `asb-tray` | Tray icon. On Windows, it also starts and watches the engine |

The engine reads the sessions, keeps the state, and serves a local HTTP API on `127.0.0.1`, port `4629`. The window, the tray, the top bar, and the hooks use this API. The engine also runs without a window, because phones and other machines need it.

`asb` with no command opens the board:

1. If a board is open, that board shows itself, and no second one opens.
2. Else `asb` finds or starts the engine. At the same time, it checks the GTK libraries and starts the window.
3. The window gets the engine address and token on its stdin. Do not put them in an argument, which other programs can read.

The engine writes its port, process ID, and token to `service.json` in a private runtime folder. Local clients find the engine through this file and do not scan ports.

**Quit ASB** and `asb engine stop` also close the board. After a restart, the board waits up to 20 seconds for an engine of the same version and package folder. It never starts an engine itself, because an update must be able to replace the programs.

### Command, npm package, and setup

An unknown command prints the usage and never starts an engine.

The npm package from GitHub has no programs. The install, or the first start by a person, downloads them from the release of the same version and checks their SHA-256. Hooks and Bridge processes never download, because an agent waits for them. Keep `--install-links` in the npm command: npm 10 and 11 need it.

Other installs are `install.sh` (per user), `.deb`, RPM, `PKGBUILD`, an archive, and a Nix flake. The macOS programs have no engine and no board.

The list of package files is explicit, because a checkout can contain private files. Each system gets the same files, because a Linux machine can update a Windows machine of its group.

`asb setup` checks the system, turns on the start at login, and asks which optional features to add. `asb features` turns them on and off. It reads the state from each app or settings file, so no second copy can be wrong.

Three features are on by default when ASB finds their app: phone answers and approvals, agy sessions, and Pi sessions. Setup, per-user installs, and npm updates add them, but not as root. `features.json` keeps your choice to turn one off. If this file is damaged, ASB adds none of them. Setup and updates never turn a feature off.

Setup and `asb doctor` print the commands for system packages and the firewall, but never run them.

The settings of other apps, the systemd unit, and the autostart entry contain ASB command lines, for example `asb agent claude-wait`, `asb service run`, and the path of `agy.js`. An update does not write all of them again, so never rename or remove these commands.

### Linux

The engine needs `openssl` (for its certificate) and `xdg-open` (for app links). The board needs GTK 4.14 and Libadwaita 1.5. On an older system, the engine runs without the board, and `asb` ends with exit code 3.

`asb-tray` checks the libraries, because it links only GLib and starts where the board cannot. The launcher saves only a good result, and deletes it when the board fails in its first 30 seconds.

A static `asb` is for systems that cannot start the normal one, for example NixOS.

`asb service install` selects the start at login: a systemd user service, else an XDG autostart entry. Without a desktop session, it changes nothing.

Do not undo these decisions:

- `asb.service` has no `PartOf=graphical-session.target`. With it, a failed remote desktop session stopped the engine and phone access for hours.
- Thus `asb-session.service` runs at each session start. It restarts the engine only if the display changed or the tray is missing.
- `KillMode=process` and separate systemd scopes keep the apps that ASB opened alive when the engine stops.
- The service skips its start when its launcher is gone, so an uninstall causes no error at login.
- ASB never turns on Linger. Without it, the engine stops when your last session ends.
- Three C library settings return the memory that a scan frees. They work only if they are set before the engine starts. The engine then removes them, so that the apps it opens do not get them.

The tray icon hides while the top-bar extension runs. If the desktop shows no tray icons, the tray ends after 60 seconds.

The top-bar extension supports GNOME Shell 45 to 49. An install does not turn it on. GNOME Shell loads a new or changed extension only at its next start. It has no light stylesheet on purpose, because some themes keep a dark panel in light mode. Set sizes only in CSS, because GNOME Shell does not scale the width and height of an actor on a high-resolution screen. Keep `!important` in the menu colors, because some themes use it too.

### Windows

The board uses GTK and Libadwaita of MSYS2 (UCRT64). Without them, only the engine runs.

`asb engine install` writes a Run value of the user and a Start menu link. The Run value starts the tray, and the tray starts the engine. The tray restarts a failed engine, but stops after more than 5 failures in 10 minutes. A clean engine stop also ends the tray.

Decisions and pitfalls:

- The engine must run in your desktop session, not as a Windows service. From another session, it cannot type into a console.
- GTK crashes in an SSH session. Run board checks in the desktop session.
- Windows uses process IDs again. An old `service.json` blocks a new engine only if the old engine answers.
- Windows has no POSIX file modes, so the engine protects its folders with `icacls`.
- The Start menu link and the board have the same app ID, so the taskbar shows them as one app.
- `cmd.exe` splits a join link at each `&`. Thus `asb group join` without a link asks for it.
- Windows code gets the platform and the environment as arguments, so its tests also run on Linux.

## Where the code is

`core`, `engine`, and `asb` are the `src` folders of `asb-core`, `asb-engine`, and `asb` in `rust/crates/`.

| Folder or file | What it does |
| --- | --- |
| core: `codex`, `claude`, `opencode`, `agy`, `mcode`, `pi.rs` | Reads the sessions of each app |
| core: `sources` | Profiles: the app folders that ASB reads |
| core: `chat` | Chat of one session |
| core: `activity` | Messages between sessions |
| core: `usage` | Token counts, prices, and ledger |
| core: `hook_install` | Hooks of the agents |
| core: `opener.rs`, `resume.rs`, `focus.rs` | Opens and focuses a session |
| core: `phone_files.rs` | Files from a phone |
| engine: `wiring` | Connects all parts. Start here |
| engine: `snapshot.rs`, `load.rs`, `watchers` | Scans and the current list |
| engine: `board`, `status.rs`, `pending.rs`, `sounds.rs` | Rows, states, attention, and sounds |
| engine: `server` | Local HTTP API |
| engine: `questions.rs` | Open questions and approvals |
| engine: `gateway` | Phone access |
| engine: `group`, `board_sync.rs`, `update.rs` | Machine group and machine updates |
| engine: `relay`, `coverage.rs`, `targets.rs`, `wake.rs` | ASB Bridge state, and the receiver of a message |
| engine: `connector` | MCP server for AI accounts |
| engine: `usage` | Usage reports and backups |
| engine: `instance.rs` | `service.json` and local requests |
| asb: `main.rs` | All commands |
| asb: `desktop.rs`, `follow.rs` | Opens the board, and follows an engine restart |
| asb: `engine.rs`, `service.rs` | Engine start and login start |
| asb: `setup.rs`, `features`, `doctor.rs` | Setup, features, and system checks |
| asb: `package.rs`, `updater.rs` | Installs and updates |
| asb: `agent`, `bridge_install`, `hook.rs` | Agent commands, Bridge installs, and hook clients |
| `rust/crates/asb-client`, `asb-board` | Board rules without GTK, and the window |
| `rust/crates/asb-tray` | Tray icon and library check |
| `rust/crates/asb-bridge` | Bridge processes |
| `bridge` | OpenCode plugin, Pi extension, and skills |
| `gnome-shell` | Top-bar extension |
| `android` | Phone app |
| `scripts`, `rust/release`, `nix` | Launchers and release tools |
| `test`, `demo` | JavaScript and package tests, and the public demo |

## Sources

A source is one session store of one app. ASB opens app stores read-only. A failed source does not remove other rows. Start in `rust/crates/asb-core/src/sources/`.

| App | What ASB reads | Which sessions |
| --- | --- | --- |
| Claude Desktop Code | Session files, app log, transcripts | At most 5000 |
| claude.ai | HTTP cache of the Claude app | What the app cached |
| Codex app and CLI | Thread database, session logs | At most 5000 |
| Claude Code CLI | Process records, transcripts | Live or 7 days, at most 500 |
| Antigravity CLI | Records of the ASB hook | 7 days or live, at most 500 |
| Pi | Session files, records of the ASB extension | 7 days, at most 500 |
| MiniMax Code | SQLite store | 7 days, at most 500 |
| OpenCode | OpenCode 2 database | At most 5000 |

`sources.json` keeps the profiles of Preferences > Profiles. A user can have eight Codex and Claude profiles. The other four apps are always there, have a fixed folder, and do not count. If the file is damaged, ASB keeps the last good profiles.

Each root session has one row. The ID of a row is the key of its pins, marks, board sync, and phone alerts. Never change the form of an ID, or the users lose them. Subagents count for their root. Codex reviews and the `/btw` side chats of the Claude app get no row.

**Opening a chat must not change the time of its row.** The row time is the time of the last turn. Do not use the database time (Codex, OpenCode), the session file time (Claude Desktop Code), the transcript file time (Claude Code CLI), or the update time (claude.ai). They also move with no turn, for example when a chat opens.

| App | Open a running session | Open a closed session |
| --- | --- | --- |
| Claude Desktop Code, Codex app | App link | App link |
| Claude Code CLI, Codex CLI | Not possible | New kitty window (Linux) |
| Antigravity CLI | Focus its kitty window | New kitty window (Linux) |
| Pi, MiniMax Code | Focus its kitty window, or the Windows Terminal window that ASB opened | New kitty or Windows Terminal window |
| OpenCode | Focus its kitty window, else OpenCode app | OpenCode app, else new kitty window (Linux) |

A focus needs kitty with remote control and a `listen_on` socket. The system can use a process ID again, so ASB also checks the start time. Windows Terminal cannot search for a tab, so ASB focuses only windows that it opened.

### Claude Desktop Code

The session file gives the title and the folder, and the transcript gives the state.

ASB takes claude.ai sessions only from replies that the app cached, and sends no request itself. So the list can be old or incomplete. A reply older than six hours gives Unknown. On Windows, ASB cannot read this cache. A session that is also a local row shows only once. ASB matches the two by an exact ID, never by title or time.

### Codex

- Codex compresses old session logs. ASB reads the compressed log when the plain one is gone.
- A stored title can hold a whole prompt, so ASB reads only its start.
- A column that a Codex update removed must not stop the scan.

### Claude Code CLI

Each Claude profile lists the CLI sessions of its transcript folder, also without the Claude app.

- A session that the Claude app owns stays an app row.
- A title comes from the session name, never from prompt text.
- A process that ends writes no event. ASB finds the end at a regular check.

### Antigravity CLI

An ASB hook runs inside agy. It writes one small record for each conversation: state, folder, process, and kitty window, but no text. The window title command of agy gives ASB the title. The phone chat reads the short transcript, because the full one has model and tool content.

- A failed hook makes agy deny a question. The hook line therefore always prints a neutral reply, also when `asb` is missing.
- agy sends no event for Esc or for its own end. After 30 quiet seconds, ASB looks for the interrupt line on the kitty screen. After 10 minutes with no news, the row shows Unknown.
- agy can show a question without its answer form, for example after a kitty restart. Then only the PC can answer.
- While a question is open, ASB refuses messages to the session, because agy would only queue them.
- On Windows, ASB shows only the state, the title, and the chat.

**ASB Bridge for agy** (Linux) is an MCP server that agy starts. It needs the hook record to find its conversation, so other agents see a new session only after its first turn. agy asks before each Bridge tool call, so an agy worker needs a person at the PC, unless the user always allows the tool.

If kitty has a file socket, ASB types the message there when the session is idle and the prompt is empty. Else the Stop hook gives the message to agy at the end of a turn.

The typing rules are the same for MiniMax Code in kitty:

- ASB types keys and does not paste, because agy adds the clipboard image to each paste.
- kitty gets the text on standard input, because kitty changes escapes in arguments.
- ASB presses Enter only after it finds the text in the prompt. Else the text stays as a draft, and the sender gets a receipt.
- A message from another agent that starts with `/`, `!`, or `?` gets the first line `Message:`, so that it starts no command.
- ASB never repeats a message that may have arrived. Its result is then unknown.

A message has at most 24,000 characters and 500 lines. It waits 60 minutes after the last work of the session, and at most 24 hours. The phone shows a note when agy did not get its message.

### Pi

Pi's own files do not show if Pi runs. A file alone therefore never gives Working, Done, Failed, or a sound. The ASB extension for Pi gives the live state and the messages. The install writes only its own folder.

- No error of the extension may reach Pi.
- Its helper process gets only a few environment variables, so it gets no model key.
- A phone message goes into the running turn. A message from another agent or an AI account waits for its end.
- ASB never starts a second Pi for a running session.

### MiniMax Code

After a kill, the store keeps old locks, questions, and tasks. ASB counts them only while their process lives. The hook and the Bridge are off until the user installs them. They give focus, messages, and phone answers.

- mcode runs no user hook without `"enabled": true` in its hooks file. The install sets it, so the user's other hooks also start.
- mcode sends no event for Esc. The Bridge then finds the end of the turn in the store.
- mcode closes its MCP server after 15 minutes without a call. One detached ASB process for each mcode keeps the session reachable.
- After `/resume` inside mcode, ASB does not know the new session before its first prompt, and can open a second window.
- On Windows, a message must be one line with no emoji.

### OpenCode

Another app can claim the link type `opencode`, so ASB checks that it belongs to the OpenCode app.

The OpenCode plugin starts one helper process for each registered session. The helper holds the ASB Bridge of the session and gets no model key. Only the plugin reads the password of the OpenCode server.

### Session messages

For the light between two cards, the engine gives only the two rows and the time, for two minutes and at most 50 messages. ASB counts a message at its receiver, so it counts once.

ASB knows receivers in Claude, Codex, and OpenCode. A message to another app shows no light. A session that is not on the board shows none either.

### Usage limits

When a usage limit stops a session, its card shows the time until the reset, if known, and then Stopped. This counts as a failed end. Other sessions of the profile do not show it.

| App | How ASB knows |
| --- | --- |
| Codex | The turn ended with the limit error. A full window alone is no stop, because an account with credits goes on. |
| Claude | The transcript has a limit error with a reset time. ASB does not read other limit texts. |
| OpenCode | The last answer has a quota error, with no reset time. |

Codex can stop before a window shows 100 percent, and a retry can fail with no window data. ASB therefore uses the newest data of all sessions in that Codex home, and only a window at 90 percent or more.

## Working, Done, and attention

The state of a row says what the session does. Attention says what the user did not see yet. ASB shows it as Pending.

| State | Meaning |
|---|---|
| Working | An open task has a recent signal. |
| Waiting | It needs an answer or a permission. |
| Idle | The last task ended. The card can say Failed or Stopped. |
| Unknown | ASB has no current signal. |

An open signal counts for six hours, because a crash can leave no end record.

Start in `status.rs` (state) and `pending.rs` (attention) in `rust/crates/asb-engine/src/`.

**Subagents.** A session and its linked subagents are one group. The row works while a subagent works, and the last end gives the result.

- Claude ends a subagent log before it tells the main session. ASB waits 10 seconds, or Done shows too early.
- The Claude app can give a chat a new session ID, but the subagent logs stay in the old folder.
- A Claude workflow log has no end record, so its file time is the sign of work.
- A move into a worktree leaves two copies of a Claude transcript. The newest one is current.

**Questions and permissions.** A Claude transcript does not show ordinary permission prompts. ASB finds them in the live registry of Claude Code and the log of the Claude app. A Claude update can break this, because neither is a published API. A prompt shows after 10 seconds, so a quick answer makes no sound.

- The Claude registry has one wait field. A question can hide a permission prompt, so ASB also checks its own open approvals.
- Codex files show no open approval. ASB knows one only from ASB Bridge or its Codex hook, and never guesses.
- OpenCode keeps requests only in memory. Without ASB Bridge, its rows never show Waiting.
- A next-step question of Claude stays open when a subagent or another session starts a turn. A message from the user closes it.

**Results.** ASB sets its own Done or Failed mark only when it saw the session work and then end. Old sessions thus get none at first start. A stop by the user gives no attention. A stop by a usage limit alerts as Failed. So does a Claude process that ends during a task, with the state Unknown.

Codex and OpenCode have their own read marks, and ASB reads them. Local Claude chats have no reliable one.

**What the user can do.** These marks belong to ASB and change nothing in the apps.

| Action | Effect |
|---|---|
| Read | Clears the attention. A waiting session stays Waiting, but is not Pending. |
| Unread | Sets a mark by hand. |
| Persistent unread | On by default: only Read clears a mark. When off, opening the session also clears it. |
| Drawer | Hides an unread or waiting session for 1 hour, 8 hours, 1 day, or always. |
| Mute | Hides attention for 30 minutes or the drawer times. |
| Mark read when done | A success of this task gives no mark. A failure does. An Idle row offers it for the next task. |

Keep these rules:

- **Mark read when done** scans before it sets the mark. Without this scan, a late click on an old list can hide the result of a task that already ended.
- A Working row is never unread. Its marks come back when the task ends. Only a question makes it Pending.
- A question or permission request that starts after a mute breaks through, because the session needs the user.
- An older request stays hidden. If it is still open when the mute ends, it alerts as new.
- A task that succeeds during a mute never gets a Done mark.
- A row leaves the drawer when it works, has a new result, asks something new, or its time ends.
- A question and a permission request keep separate times. Else Read or a mute can hide the wrong one.
- An offline group member keeps its marks: a lost connection is not an answer.

`pending.json` in the state folder has no titles or message text. ASB drops sessions that it did not see for 30 days, except with a mark or a pin.

### Background counts

ASB counts the shell commands and subagents that still run, with no command text. The counts never change state, order, Pending, or sounds.

| App | Commands | Agents | Limit |
|---|---|---|---|
| Claude Code | Yes | Yes | Only work that the live process started |
| Codex | No | Yes | Codex saves no end of a command |
| OpenCode | Yes | Yes | Only the last 24 hours |
| Antigravity CLI | No | Yes | Only subagents with a hook record |

An ended Claude process writes no end for its background work. ASB cannot see if OpenCode still runs, so its old commands can count for 24 hours.

Board and phone each have a **Background counts** switch, off by default.

### Multi-agent mode

A session can have a mode in which it plans work for many agents by itself. While such a session works, its Comfortable card has a thin line under the app icon, with a soft light that goes down. The tooltip and the accessible text say `Multi-agent mode is on.`

| App | Signal |
|---|---|
| Claude Desktop Code | `sessionSettings.ultracode` is `true` in the session file |
| Codex | The effort of the thread is `ultra` |

- The row field `multiAgentModeIsOn` is `true` or absent. It says that the mode is on, not that agents run now: the background counts say that.
- The effort `max` or `xhigh` alone is not this mode. The keyword `ultracode` in one prompt does not turn the mode on.
- A Claude Code CLI session shows no line. Only its transcript has the signal (`ultra_effort_enter` and `ultra_effort_exit`), and ASB does not read it.
- OpenCode, Pi, agy, and MiniMax Code have no such mode that ASB can read.

### Sounds

The engine plays a sound on the PC. One list update plays at most one: Needs input before Failed, and Failed before Done.

- Sounds play only while a board window is open. After a window crash, they can continue for 45 seconds.
- A new window plays only new events, because the engine follows changes while silent.
- The first list after a start, the first list of a group member, and marks from another machine play nothing.
- An open question plays once. It can play again after a mute or the drawer.
- Linux uses `pw-play`, `paplay`, or `aplay`. `asb doctor` finds a missing player. Keep the PC sounds as PCM WAV files, because `aplay` cannot play MP3. They are louder than the original files on purpose.
- On Windows, the board plays, because a separate player used too much memory.

**Sounds** in Preferences > Appearance turns them off at once. The phone has its own alerts, only for Needs input.

## The board

The board is the desktop window of ASB, a GTK 4 program for Linux and Windows. It reads no app files. The engine gives it the session list, and the board sends each action back to the engine.

Start in `rust/crates/asb-client/src/logic/` for the rules and texts, and in `rust/crates/asb-board/src/board/` for the main window. Put a rule that needs no widget in `asb-client`. Then a test can check it without a display.

The engine tells the board when the list changes, so the board does not poll while that connection works.

[DESIGN.md](DESIGN.md) has the look, sizes, and motion that the owner approved. Read it before you change them, and change it together with the code.

Two boards can run at the same time. Only the board that reported last to the engine plays sounds on Windows and opens a window for the tray. Else both boards do it.

### Layout, search, and filters

Cards fill a column from top to bottom, then the next column. The list scrolls sideways. All columns have one width, from 160 to 600 pixels.

The order is:

1. Pinned cards, in the order of the user.
2. Pending cards: questions first, then failures, then unread results.
3. Working cards, the newest task first.
4. Idle cards, and Waiting cards that the user read.
5. Unknown cards.

A Working card sorts by the start of its task. Its last activity changes all the time, so the card would jump.

The board shows the first 100 cards. Preferences can change this to 50, 200, 500, or all. A **More sessions** card shows the rest. Search and filters always look at all sessions.

- Search looks in the title, project name, folder path, app name, and profile name. A prefix such as `cl:`, `cx:`, `oc:`, `pi:`, or `mcode:` selects one app.
- The search field is a row in the window, not a popover. Thus one click opens a card while you search.
- Different kinds of filters must all match. The exception is Pending with only Working: it shows the sessions that work and the sessions that need you.
- The drawer view and the Pending filter exclude each other, because a card in the drawer is never Pending.

When the list changes while the pointer aims at a card, the board keeps the old order. It waits until the pointer rests for one second or leaves. Else the user clicks the wrong card. A filter, search, or size change applies at once.

### Cards

Compact is the default view and has one line for each session. Comfortable has the folder, two title lines, and a state line.

Each card shows at most one mark:

| Mark | Meaning |
| --- | --- |
| `?` | A question or a permission request. It is pale after the user read the request. |
| `!` | A failure that the user did not read |
| Dot | An unread result |
| Ring | The next result counts as read |
| Square | A stopped task |

A read card that needs nothing has quiet colors. Keep them readable: 4.5:1 contrast for text and 3:1 for marks. The dot of a profile shows only when the app has more than one profile. The tooltip and the search also have the profile name, because color must not be the only sign.

A Comfortable card has buttons for the drawer, mute, copy, read, and pin. The row panel has these actions in both views. A right click, a long touch, or the Menu key opens it.

A click on a card does one of these things:

- It opens the session in its own app, or in kitty for a terminal session.
- It opens the chat view for a session on another machine, if ASB can read that chat.
- It shows the reason when ASB cannot open the session. The card must not ignore the click.

A message between two sessions shows as a light between their cards, or as a pet if the user chose one. The board plays only messages of the last 30 seconds, and at most 6 at a time.

### Keys and zoom

| Keys | Action |
| --- | --- |
| Type text | Search |
| Esc | Clear the search and all filters |
| Ctrl+1 to Ctrl+9 | Open one of the first nine cards in view. Hold Ctrl to see the numbers. |
| Alt+N | Go to the next Pending card |
| Alt+R, D, M, P, C, W | Read, drawer, mute, pin, copy, mark read when done |
| Ctrl+M, Ctrl+U, Ctrl+comma | Messages, Usage, Preferences |
| Ctrl+wheel, Ctrl+plus, Ctrl+minus, Ctrl+0 | Zoom from 80% to 200% |

Ctrl+1 to Ctrl+9 skip the cards that open only the chat view. The zoom changes the cards, the row panel, and the card tooltip. The toolbar, the filters, and Preferences keep their size.

### Chat view

The chat view covers the whole board. It shows the turns, open questions, and open approvals of a session on another machine.

- It keeps at most 300 turns.
- A message can have 12,000 characters, or 4,000 for Antigravity CLI and MiniMax Code.
- Enter sends, Shift+Enter makes a new line, and Esc closes the chat.
- The buttons of an approval work one second after the card shows or moves. Else a click can hit a button that just came under the pointer.
- The text of a turn is not trusted. Only `http` and `https` links open, and images do not load.

The rules, limits, and texts also exist in Kotlin for the phone. Change both together. The comments in `chat_rules.rs` name the Kotlin files.

### Messages and Usage

Each window reads again when the session list changes, and every 15 seconds. Usage reads every 2 seconds while a scan runs.

**Messages** shows who wrote to whom. The round table has at most 12 sessions, one arc for each machine, and one line for each pair. Select a session, a line, or a count to read the messages. A thread shows at most the 600 newest messages of its period.

**Usage** shows cost or tokens by machine, app, provider, model, session, and time. The cost is the price of the tokens at API rates, not a bill. A model with no known price shows `Unpriced`, not zero.

Rules for both windows:

- Pointer movement never moves a label.
- A machine or app color that is too close to the accent changes only its lightness. Thus `Not sent` stays red with an orange accent.
- A refresh with the same data changes no widget, so the selection and the reading place stay.

### Preferences

| Section | Content |
| --- | --- |
| Sessions | Card limit, Persistent unread, and Quit ASB |
| Appearance | View, background counts, sounds, pets, column width, and colors |
| Profiles | App profiles and their ASB Bridge state |
| Phone | Phone access and paired phones |
| AI accounts | Connector accounts and the public address |
| Machines | The machine group and its updates |
| Usage | Backups, export, and import |
| Features | The optional parts of ASB |

Closing the board does not stop the engine. **Quit ASB** stops the engine and phone access.

If a profile changes outside its dialog during an edit, ASB keeps the edits and blocks Save. Default profiles can be off, but the user cannot remove them.

The board saves its options in `layout.json`, `theme.json`, and `activity-windows.json` in the ASB config folder. An older ASB refuses the whole `layout.json` if it has an unknown key, so the window sizes have their own file. GTK 4 cannot restore a window position.

ASB always uses dark colors. A custom theme changes all ASB windows and the phone, but no GNOME setting.

### GTK pitfalls

The code comments have the details.

- A popover with autohide takes the pointer and the keys from other apps on X11. The board popovers do not use it.
- A card that is two times in one column leaves an empty place, with no warning from GTK.
- GTK sends no enter or leave event when a card moves under a still pointer. ASB looks for that card after each layout.
- Action names on many card buttons make card moves slower over time. Use click handlers.
- GTK 4.18 does not recolor symbolic icons from the icon search path. ASB loads its icons as files.
- Some themes animate every property of a row. The card CSS limits this to colors, or the card height moves too.
- A row panel that opens while the right button is down loses its next click. It opens on the release.

## Local server

The engine serves the board, the top bar, the `asb` command, the hooks, and ASB Bridge over HTTP. It binds only the local address. There is no host setting, on purpose. Phones and other machines use the gateway (see Phone gateway). Start in `asb-engine/src/server/routes.rs`.

**Checks**

- The Host must be exactly `127.0.0.1:<port>`. The name `localhost` gets 403.
- A read accepts no Origin or the ASB origin. An action needs the ASB origin. This stops web pages.
- A local program can forge these headers, and a profile change can set the program that ASB starts. So such routes also need the engine token.
- The engine makes a new token at each start and writes it to its private file `service.json`. Never put it in a log or an error.
- Session actions accept no command, path, or URL.

| Routes | Use | Token |
| --- | --- | --- |
| `dashboard`, `events`, `panel` | Session list, change events, top-bar summary | No |
| `threads/<id>/…`, `files` | Open, marks, chat, message, answer, file upload | No |
| `activity/*`, `connector/inbox` | Messages and Usage windows, AI account counts | No |
| `sources`, `bridge` | App profiles, state of ASB Bridge | To change or install |
| `phone/*`, `group/*`, `palette` | Preferences, board colors for the phone | Yes |
| `usage/*`, `engine/*` | Usage export, import, backup; show a window; stop | Yes |
| `agent/*`, `relay/*` | Hooks, ASB Bridge, `asb agent`, message relay | Yes |

**Rules to keep**

- Question text and approval cards are only in `dashboard?text=1`, never in the plain list, the top-bar reply, or a log.
- An unchanged list gets 304. A field that changes at each scan breaks this.
- Other programs on this PC, for example the owner's Life Dashboard and the top-bar extension, read these routes too. You can add a field, but do not rename or remove a route or a row field before you read [Local clients](docs/LOCAL_CLIENTS.md).
- On Wayland, only a click can raise another window. The board and the top bar send the activation token of the click with the open. ASB does not save or log it. kitty takes no token when ASB focuses its window. On Wayland, only the top-bar extension can bring a kitty window to the front, with the `asb-raise` event of the engine.

**Session references**

A reference names one session in one app profile on one machine. The full form starts with `asb:1/`. The compact form is `asb:<4 characters>/<8 characters>`. ASB computes it from the full form and keeps no table. When two sessions have the same compact form, ASB selects none.

The full form has a tag of the profile folders. The tag changes with these folders or with the machine certificate. Old references then fail, so they cannot name a session of another store. The tag does not check the contents of a folder.

### Agent commands

These commands are for agents and scripts. They need a running engine and accept `--json`. Start in `asb/src/agent.rs`.

| Command | Use |
| --- | --- |
| `status` | The engine and the open boards |
| `peers` | Live Claude Code sessions and Codex tasks |
| `sources list`, `get`, `add`, `update`, `remove` | App profiles |
| `resolve-session <reference>` | Finds the session and its Send name |
| `open-session <reference> [--wait <seconds>]` | Opens or wakes it; waits at most 60 s for a Send name |

- A Send name is for the native SendMessage of Claude Code. ASB gives one only when exactly one live session has that name in the caller's profile. With no Send name, send nothing. Never build a name from the reference.
- `resolve-session` ends with code 0 also when it finds no session. Read `availability`.
- `open-session` ends with 0 for a live session, 3 for an opened one, and 4 for a refusal.
- If another program changed the profiles first, a profile change fails. Read them again, then repeat.

**Open in a terminal.** ASB can open a closed CLI session in a terminal window (see Sources). It does not open a session that runs already. The limit is 30 opens a minute. For the default Claude folder, ASB does not set `CLAUDE_CONFIG_DIR`, because Claude then reads another settings file and starts its first-run setup.

**Desktop wake** (`asb-engine/src/wake.rs`) is off by default and works only on Linux. It starts a closed local Claude Desktop Code session with no window, so that a message can reach it. Only here does ASB start a model turn outside the app.

- The owner turns it on with `wake.json` and `wake-key` in the ASB config folder.
- `wake.json` has the server address and an optional profile folder. Without the folder, the wake covers all profiles, and their history goes to that server. The address must use HTTPS, or HTTP to this PC.
- ASB gives the key only in the environment of the new process, never in an argument, a log, or a reply.
- The session keeps its permission mode and model. Nobody can answer a prompt there, so the process ends when Claude asks for an answer.
- The process ends after 3 min with no message, or when the app has the same session.
- The limits are 60 wakes an hour for a session and 200 for all.
- A send waits up to 20 s for the wake. An ASB Bridge send by reference waits only 5 s, so the first send can fail. Send again.
- For a session on another machine, `open-session` starts nothing. It adds a temporary name here, and the first message wakes the session there. The name ends after 30 min without use.

### Answers and approvals

A request of an agent shows as a card on the board, and on a paired phone when its switches permit it. A hook or ASB Bridge sends the request to the engine, which keeps it in memory only (`asb-engine/src/questions.rs`).

| App | Questions | Approvals | Always-allow | How the answer gets in | Main pitfall |
| --- | --- | --- | --- | --- | --- |
| Claude Code (Desktop, CLI) | Yes | Tools, plans | When Claude suggests a rule | The waiting hook prints it | An approved plan asks for bypass mode, so later tools can run with no card. |
| Codex, hook | No | Yes | No | The waiting hook prints it | Codex shows no dialog while the hook waits. Codex must trust the hook, and ASB cannot see if it does. |
| Codex, shared app server | Yes, not secret ones | Commands, file changes | The rule that Codex suggests, or the session | ASB Bridge replies | It needs a session that the Bridge serves. |
| OpenCode 2 | Choice forms | Yes | When OpenCode offers a pattern | The Bridge plugin replies | The saved pattern can match more than this command. |
| agy (Linux) | Yes | Commands, files | When the dialog has that row | Keys in kitty | The hook runs before agy decides, so the card waits until the dialog is on the screen. |
| MiniMax Code | Yes | Yes | A permanent rule | Keys in kitty or the Windows console | It has no one-time allow: **Allow** counts for the conversation. |
| Pi | No | No | No | None | Answer its text with a message. |

**Rules for all apps**

- The board always shows the cards of this PC. The switches limit only phones. But when you turn a switch off, ASB closes the open cards of that kind on the board too.
- A session has at most one open question and one open approval. A newer request replaces the older one of its kind, which stays on the PC.
- The first answer wins, on the PC or in ASB. Success means that ASB gave the answer to the hook or typed it, not that the app used it.
- A card closes when a scan sees that the PC answered, or when the waiting program is gone. An engine restart closes all cards. The prompt on the PC stays.
- A hook that fails gives no decision, and the app asks as usual.
- The hooks never send file contents or the values of an MCP call. A text over 16,000 characters is cut, and you can still allow it. More than 4 questions, or 8 options for one, stay on the PC.
- ASB adds no owner or phone label to an answer or a denial.
- A phone that may approve decides what an agent runs.

**Codex hook.** Its card closes after 28 s, because the hook ends at 30 s. Codex then decides by its own settings, and its automatic reviewer can allow the command. A card of the app server has no limit, because its dialog on the PC stays open.

**Keys in a terminal.** ASB types only when the screen shows the same request. Otherwise you answer on the PC. On Windows, ASB does not type a free text answer. When the MiniMax Code prompt stays after a key, ASB closes the card, because a second key could answer another prompt.

**Next-step cards.** Claude Desktop can end a turn with suggested replies. The answer goes in as a normal user message, so it can also wake the session. A real question comes first.

**Group members.** The machine of the session checks and gives the answer. If the conditions for a remote answer are not met there, the other boards show no card (see Machine group).

**Hook files.** `asb agent` has `install`, `remove`, and `status` for `claude-hook`, `codex-hook`, `agy-hook`, and `mcode-hook`. An install keeps other hooks and saves a backup. It refuses an invalid file, or one that changed in the meantime. Remove the hooks before you uninstall ASB, or their entries stay.

## Phone gateway

The phone gateway is a second server in the engine. It is off by default. Phones and other group machines connect to it. Start in `rust/crates/asb-engine/src/gateway/`.

**Addresses.** The gateway listens only on the private LAN, ZeroTier, or Tailscale addresses that the owner selects (default port 4630). It never uses public addresses or `0.0.0.0`. An address in the Tailscale range counts only on a Tailscale interface, because mobile networks also use this range.

ZeroTier often starts after ASB, so the gateway looks at the addresses every 30 seconds. A change restarts the listeners, which closes the phone connections and ends a pairing code.

**Identity.** All connections use TLS 1.3 with a self-signed certificate. Phones pin its fingerprint. The machine ID and the keys of session references also come from it. After an identity reset, phones must pair again.

**Pairing.** A QR code or link has the addresses, the fingerprint, and a code. The code works one time, for 10 minutes. The user compares the fingerprint. Each phone gets its own secret token, and the PC keeps only its hash. A PC takes 8 devices. AI accounts count too.

**AI accounts.** Each AI account is a paired device of `asb connector`, an MCP server for Claude, ChatGPT, and other apps. It can read the board, open sessions, and send messages, but it must never get the right to answer or approve. AGENTS.md has the other rules. An AI account can send at most 60 messages an hour to another one. Keep a limit, or two accounts can answer each other without end.

**Checks.** The gateway accepts only private callers and a fixed list of routes. Settings, source, group, engine, and agent routes must never be on it. The gateway sets the device ID itself, because the loopback server uses it to tell a phone from the board. It must never pass an ID from the phone.

**Switches and rights.** When the owner turns phone access on, all four switches are on.

| Action of the phone | Switches that it needs |
| --- | --- |
| Read a chat or a question | Text |
| Answer a question or a next-step card | Text, answers |
| Approve or deny | Text, answers, approvals |
| Send a message or a file | Messages |

The owner can also take a right (answer, approve, send) from one phone. This works only on the PC that paired the phone: on another machine of the group, the phone has all rights.

Switches and rights never limit the board on its own PC.

The phone API version stays at 1, because the app refuses any other number. Add a new feature as an optional field or route, so that an old app and an old engine still work together.

**Limits.**

- Messages: 120 in a minute for each device.
- Message length: 12,000 characters in the phone app (agy: 4,000), 32,000 in the engine (agy and MiniMax Code: 16,000).
- Files: 4 for each message, 10 MiB each, any extension of letters and digits.
- Life of a file on the PC: 60 minutes unsent, 7 days after the send. Total: 200 MiB.

A retry within 10 minutes does not send a message two times.

## Machine group

A group joins several ASB engines. Each engine shows the sessions of the others as remote cards. Start in `rust/crates/asb-engine/src/group/`.

**Join.** One machine makes an invite link, which works one time for 10 minutes. The user compares the fingerprint. After that, the machines know each other by their certificates. The limit is 32 machines and 64 phones.

The group uses the listeners of the gateway. With phone access off, ASB still listens for the group on the selected addresses.

**Member list.** Each machine keeps its own copy and merges the others into it. A removal always wins, so an old copy cannot bring a machine back. A machine that left or was removed needs an identity reset before it can join again.

**Phones.** A phone that is paired with one machine can use all of them. When its own PC does not answer, the app reads from another machine. It sends an action to one machine only, so that the action does not run two times.

**What the machines share.** Titles, folders, states, chat text, token usage, and message records. Archived sessions and credentials stay local. The group gets only the hash of each phone token. Only leaving the group stops the chat sharing with other boards.

**Rights on a remote session.**

| Action | Condition on the machine of the session |
| --- | --- |
| A board reads or sends text | None |
| A board sends a file | Message switch on, and a paired phone in the group |
| A board answers a question or an approval | Phone switches for it on, and a paired phone in the group |
| A phone does one of these | Phone switches on, also on the machine that the phone uses |

**Offline machines.** After 3 failed requests, the cards of a machine show Unknown for 10 minutes and then go away. They keep their Working mark, so a task that ended in a short outage still gives its Done mark and sound.

- The machine of a card comes from the pinned certificate, never from the text of a reply.
- Each machine tells the others its present addresses about once a minute. This repairs the group after a network change.
- A POST uses a new connection, and it tries the next address only when nothing went out. So no action runs two times.

The machines of a group can have different ASB versions. An older one drops the whole card when a field that it knows gets a new type or a new fixed value, for example a new state. Add a new field instead, because older machines ignore it.

### Update of other machines

A machine can get a newer ASB from another member, with no download from GitHub or the npm registry. An npm install still needs npm on that machine. There is no signature: membership is the trust. Each member can start an update on another one, so add only machines that you control.

Newer means a higher version, or the same version with a later build. The automatic update is off by default. It tries each build one time. It waits for an open question or approval, and for a hidden Desktop wake, because the engine restart would cut that turn.

A source folder or a system package cannot update in this way.

A separate updater does the work, because the install replaces the folder of the engine. It keeps a copy of the old ASB, installs the new one, and restarts the engine and the board. If the new engine does not answer in 60 seconds, it installs the old ASB again. An engine must run after each update, also after a failed one. Start in `rust/crates/asb/src/updater.rs`.

An installed ASB can lack the programs of other systems. The engine gets the missing ones from members with the same build, so it can update each type of machine.

Pitfalls:

- On Windows, npm cannot replace the working folder of a process. So the updater closes the board first.
- A crashing engine uses up the start limit of systemd. The updater resets it before it goes back.
- The systemd unit must keep `KillMode=process`, else a service restart ends the updater.

### Board sync

With **Sync pins and marks** (on by default, for each machine), all machines have the same pins, pin order, Read and Unread marks, mutes, and drawer. Discard, Keep, and **Persistent unread** stay local. Start in `rust/crates/asb-engine/src/board_sync.rs`.

- **The last action wins**, by the clock of the machine where the user acted. ASB cuts a time that is more than 5 minutes ahead, so a wrong clock cannot win for long.
- **The first sync is a union.** No machine loses a pin. Only a real action can unpin a card elsewhere.
- **A failed push is not sent again.** The next pull gets it within about a minute.
- **A synced Read never hides something new:** no open question or approval, and no result that came after the Read.
- **The start time of a mute goes with it.** So a later question gets through on each machine.

ASB keeps a change for 30 days. After a longer time offline, a machine can bring an old pin back.

## Message relay

The message relay lets agents on different machines send messages to each other. It also writes messages from the phone and the board into local sessions. It runs on Linux and Windows.

**How it works.** The relay is a part of the engine, with no port and no process of its own. It adds an entry for each remote session, a proxy row, to the session registry of the local Claude homes. Claude then sees it as a local session. Path: local relay, member engine, member relay, session. The relay never logs message text.

The relay runs while the group has another machine, or this PC has an app that takes phone messages. `asb group status` shows if it runs. After a fault, the check that comes every 30 s starts it again.

A time limit ends only the wait, never the write: a session must not get half a message. So a write into a session must never block, because it would stop the whole engine.

**The target.** An agent can name a session in two ways:

- **Session ID:** a local session with this ID comes first. If two other machines have the ID, ASB sends nothing.
- **Reference (`asb:...`):** only this one session on this one machine. It must never fall back to a session ID, another machine, or the older route, because the text could go to the wrong session.

**The result.**

- **Not sent:** ASB has proof that nothing went out. A new try is safe.
- **Submitted:** the target machine wrote the message. This does not prove that the agent read it.
- **Unknown:** the message can be there. Look at its status before you send again.

A timeout after the text went out is always "unknown", and ASB does not send again by itself. The time limits nest: each inner step ends before its caller stops waiting. They are in `bridge/PROTOCOL-COVERAGE.md`.

A handler of `/peer/v2/resolve-session` or `/peer/v2/deliver` must never answer 404. The sender reads 404 as proof that the member has no relay and that nothing went out.

**Receipts.** Only the target session makes a receipt ("delivered"). A receipt is lost when the sending task restarts, or after 30 minutes. So a missing receipt is no reason to send again.

**Limits.** A session takes a burst of 30 messages. Notices for an idle session do not work across machines. The relay calls each agent except Codex `claude`; this is only a label.

**Claude Remote Control.** When both sides use it, Claude already lists the remote session. So ASB adds no proxy row, unless the profile setting asks for it.

**Closed sessions.** A message by reference can wake a closed Claude Desktop session on a member with the wake set up.

## Speed

The engine watches the session files of the apps and scans after a change. It also scans with no window open, because phones and Done marks need it. Start in `rust/crates/asb-engine/src/snapshot.rs`.

| When | What the engine does |
| --- | --- |
| A session file changes | It reads only the changed files, at most every 2 seconds while a session works. |
| Every 30 seconds while a session works or waits | It checks the processes and the active logs. |
| Every 5 minutes | It reads everything again. |
| A time limit of a row ends, for example a mute | It scans. |
| A folder has no working watch | It reads everything every 2 seconds during work, else every 5 seconds. |

- File events can get lost. The 30-second check finds this for an active session. Any other session waits for the 5-minute scan. Do not remove either one.
- A missing folder of an optional app is no failure. Otherwise such a PC would never leave the slow mode.
- On Linux, ASB watches folders, because a recursive watch costs one watch for each file.
- A scan sends an event only when the list changed. Code that changes a row in memory must report it with `invalidate`, or all clients keep the old list.
- ASB reads a log that grew from the last position. It assumes that the apps only append.

**After a restart.** Two files make the first list fast. Neither has message text.

- The reader positions say which logs did not change. When you change the meaning of a saved field or the rule of a reader, raise the version of that section. Else old results stay.
- The saved list shows rows before the first scan ends. Only the board gets it, and it causes no sound.

**Board.** The board makes cards only for the columns near the view, one column for each frame. The engine and the board give free memory back to Linux, which otherwise stays with the process.

**X11.** The board can stay at about 60 Hz on a faster monitor. It turns off a frame signal of GTK there, because that signal can halve the frame rate. Long tests of drivers, renderers, and monitor modes found no safe fix. Test again only after a change of GTK, the desktop, or the driver.

### Usage counts and backups

The engine counts tokens from the files of Codex, Claude, Grok, Pi, OpenCode, MiniMax Code, and Antigravity. It reads only the newest 10,000 transcript files. Start in `rust/crates/asb-engine/src/usage/service.rs`.

The **scan cache** holds the counts of each file, and ASB can make it again. The **ledger** holds the counts of each hour, app, and model. ASB cannot make it again, because apps delete old transcripts. So it is in the config folder.

- A merge takes the larger value, never the sum. So you can import the same file two times.
- If a reader gives old records a new model name, their hours count two times. Add such an app to `is_renamed_app` in `usage/ledger.rs` of `asb-core`.
- Long requests and one-hour cache writes have their own prices. `usage-tiers.json` says from which hour ASB separates them. Without this start hour, old hours could count two times.
- ASB never overwrites a damaged ledger. It renames the file and starts an empty one. If it cannot read or rename the file, it saves no usage in that run.
- The ledger also keeps the counts of the other machines of the group, so an offline machine stays in the report.

A scan is slow on purpose: it uses at most about a third of one CPU core. The first one is due 10 minutes after the start, then one each hour. It waits up to an hour while a session works. During work, a report shows the last counts.

Only a report downloads prices, at most once a day after a good download. They come from the LiteLLM list on GitHub.

**Backups.** Each day at 03:00, the engine saves the counts of all known machines in one file. It keeps the 5 newest files. You can change the time, the number (1 to 30), and the folder.

- A PC that was off makes the backup later that day. The engine first waits 15 minutes after its start, so that the other machines can answer.
- ASB never makes a folder that you chose. If it is missing, the backup fails with a message.
- ASB deletes only old backups of its own machine.

## Files that ASB writes

These are the Linux folders. [PRIVACY.md](docs/PRIVACY.md) has each file and its content.

| Place | Content | Good to know |
| --- | --- | --- |
| `~/.config/asb/` | Settings, phones, machine group, AI accounts | Has secrets. |
| `~/.config/asb/phone-tls/` | Certificate and key | The identity of this machine for phones and the group. |
| `~/.config/asb/usage/` | Ledger and backups | An uninstall keeps it. |
| `~/.local/state/asb/` | Marks, pins, saved list, live records, connector inbox, update state, `engine.log` | With systemd, the log is in the journal. |
| `~/.local/state/asb/phone-files/` | Files from the phone | ASB deletes them after a time limit (see Phone gateway). |
| `~/.cache/asb/` | Reader positions, usage scan, prices | You can delete it. |
| `$XDG_RUNTIME_DIR/asb/` | Address and token of the running engine | Without this variable: `~/.local/state/asb/run/`. |
| `~/.local/share/asb/` | The installed ASB, and programs for other machines of the group | An uninstall keeps files that somebody changed. |
| `~/.local/share/asb-bridge/` | A private copy of `asb` for agy, MiniMax Code, OpenCode, and Pi | These apps save its path, and an update removes the package folder. |
| `~/.local/state/asb-bridge/` | Messages of ASB Bridge | Codex keeps them in its own home. |
| Desktop folders | Launcher, icon, start at login, top-bar extension | `asb service uninstall` removes the start at login. |
| Settings of other apps | Hooks, plugins, and extensions | Hook installs keep a copy with `.asb-backup`. |

On Windows, the config folder is `%APPDATA%\asb`. The folders `state`, `cache`, and `run` are in `%LOCALAPPDATA%\asb`. ASB also writes a Start menu link and a `Run` value in the registry.

When ASB cannot use `pending.json`, `sources.json`, `phone.json`, or `group.json`, it keeps the old file with `.bad` at the end.

## Checks and release

| Part | Folder | Commands |
| --- | --- | --- |
| Rust | `rust/` | `umask 022`, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` |
| JavaScript, packages, workflows | root | `npm test` |
| Plugins for OpenCode and Pi | `bridge/` | `bun run check`, `bun test`, `bun run build` |
| Android | `android/` | `./gradlew --no-daemon testDebugUnitTest lint assembleDebug assembleRelease` |

- Without `--workspace`, cargo leaves out the board and the tray.
- The widget tests need a display with no other use.
- Run one JavaScript test with `node test/run.mjs <file>`. It uses a temporary home, so the test cannot reach your real files.
- Commit the result of `bun run build`, because the packages take it from Git.
- Raise the version in `bridge/package.json` and `bridge/.codex-plugin/plugin.json` together. Codex keeps an installed plugin until its version changes.
- No test starts GNOME Shell. After a change of `gnome-shell/extension.js`, start the extension in a headless GNOME Shell with a temporary home and a made-up engine.
- Use made-up data in tests and pictures.

GitHub runs the checks only by hand and for a version tag. `distros.yml` installs ASB on 15 Linux systems. If only an openSUSE row fails because of its package mirror, run it again.

For a release, build the programs first, then commit their hashes, then make the tag. Never commit a program. [rust/README.md](rust/README.md) has all steps.

The `.deb` and the RPM only recommend GTK, so that an old Linux can still install the engine.

## Origin and credit

- ASB is based on [Agent Mission Control 0.6.0](https://github.com/forxidian/agent-mission-control/releases/tag/v0.6.0) by forxidian (MIT). Its dashboard is gone.
- ASB Bridge is based on claude-uds-bridge by Leon Kohli (MIT). See [bridge/LICENSE](bridge/LICENSE).
- The usage logic is a port of [T3 Code](https://github.com/pingdotgg/t3code) (MIT, T3 Tools Inc.). Each ported file keeps the notice. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- The sounds come from opencode (MIT).
