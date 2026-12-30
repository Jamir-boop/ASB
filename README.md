# ASB

**Agent Switch Board** is a native switch board with GTK 4 and Libadwaita, for GNOME on Linux and for Windows. It lists your Codex chats and Claude Desktop Code sessions and opens each one in its own app. It also shows your OpenCode 2, Claude Code CLI, Codex CLI, and Pi sessions. On Linux, an OpenCode 2 card first focuses a kitty window that runs the session, either a TUI started with `--session <id>`, or a TUI in the session folder whose window title shows the session title. Else it opens a new kitty window with `opencode --session`. Two sessions with the same title in the same folder can match the wrong one. On Linux, the board and `asb agent open-session` can resume Claude Code CLI, Codex CLI, agy, and Pi sessions in a new kitty window. On Windows, ASB opens Pi sessions in Windows Terminal. ASB reads app stores in read-only mode. It reads no credentials and makes no model calls by default. To answer an OpenCode question form from the phone, ASB Bridge reads OpenCode's password and uses it only for the reply to the loopback server.

![ASB banner](docs/media/asb-banner.png)

![ASB board with made-up sessions: prompts in Claude Code, the Codex tab of ChatGPT, and OpenCode make their cards Working, the sessions of two other machines join, a card copies its name and then its absolute reference, lights fly between sessions, and a click opens a chat in ChatGPT](docs/media/asb-hero.svg)

## What it does

- **One board:** all your sessions in one window, with Pending attention, unread marks, pins, a drawer, and Done, Needs input, and Failed sounds.
- **All your machines:** an optional machine group adds the sessions of your other computers. Pins, read marks, mutes, and the drawer are the same on all of them (Preferences > Machines > **Sync pins and marks**, on by default; `asb group sync off` keeps the board of one machine local). Preferences > Machines shows the ASB version of each machine and can install the newest version on the others (**Update**, `asb group update <name>`). **Update ASB automatically** (off by default, `asb group auto-update on`) does it without a click. Every group member can install its newer ASB version on the other machines, so add only your own machines. Away from home, the machines use ZeroTier or Tailscale when the home network does not answer. On Linux, turn on Linger (`loginctl enable-linger <user>`) so that ASB keeps running after your desktop session ends; after a restart, ASB starts only after a login.
- **Chat on another machine:** Click a card with chat to open the chat over the whole board window. Press Enter to send, Shift+Enter for a new line, or Esc to go back. The boards of all group machines can read and send chat text for supported sessions on each member. No phone switch is necessary. Phones and AI accounts still need the applicable phone switches on both machines. The chat also shows the session's open questions and approvals, and you can answer them there.
- **Your phone:** an optional Android app shows your sessions and notifications.
- **Messages:** the Messages window shows the messages that your agents send each other on all machines, with their text. The optional ASB Bridge lets Codex, Claude Code, OpenCode, Antigravity CLI, and Pi sessions send messages to each other.
- **Usage:** the Usage window shows the tokens and the API price of your Codex, Claude Code, OpenCode, Antigravity, Grok, and Pi agents on all machines, and the sessions that cost the most. ASB keeps this history with daily backups, also after the apps delete old transcripts. For the prices, the window downloads the LiteLLM price list (prices only) while you use it. A free variant of a model (`:free` or `-free`) has the API price of the paid model, and a model that only resellers sell, at different prices, has the median reseller price.
- **GNOME top bar:** an optional extension shows how many sessions need you and how many work, with no count of all sessions.

When a session sends a message to another session, a light flies from its card to the other card:

![ASB board: a light flies from one session card to three other cards and back from each, then a crab, a pigeon, and a cat each carry a message](docs/media/board-message-light.svg)

Preferences > Appearance > **Pets** sends a pixel crab, pigeon, or cat with each message instead. The Android app has the same setting.

To mute a session for a time, rest the pointer on the bell button of its card, turn the wheel to choose 30 min, 1 hour, 8 hours, 1 day, or Always, and click. The card shows the time left (only hours above one hour, minutes in the last hour), and the mute ends by itself:

![ASB board: the pointer rests on the bell button of a card, the wheel changes the time from 30 min to 1 hour, a click mutes the session, and the card shows a muted bell and 1h](docs/media/board-mute-wheel.svg)

The Messages window shows the messages between your sessions on all machines:

![ASB Messages window: three messages arrive, a light flies along each chord, and the counts update](docs/media/messages-window.svg)

The Usage window shows the cost and the tokens by machine, app, and day:

![ASB Usage window: the view switches from cost to tokens, and a pointer reads the daily chart and the round chart](docs/media/usage-window.svg)

The GNOME top bar and the Android app show the same counts, and Read on the phone clears the mark on the PC:

![GNOME top bar and ASB Android app with made-up sessions: a line goes from each count of the top bar to the phone part that shows it; a session finishes and another asks a question, the phone shows each change at its next read, and Read on the phone makes the Needs you count go down on the PC](docs/media/top-bar-phone.svg)

## Words

ASB calls each row on the board a **session**. The apps have their own words for the same thing:

- **Session:** Claude Code (CLI, Desktop Code, and on the web), OpenCode, and Pi.
- **Chat:** the Codex app and Codex CLI. The Codex app-server API calls the same object a thread.
- **Conversation:** Antigravity CLI (agy).

## Set permissions for a phone

In Preferences > Phone, use the three switches below a paired phone to limit what it can do. Each switch starts on. An action needs permission from the global switch and from the phone's switch. A question or next-step answer needs **Answer questions from phones**. An approval also needs **Approve requests from phones**. A free message or file upload needs **Send messages from phones**. For a group session that the paired PC serves, it checks the phone permissions before it forwards the request. If the phone connects directly to a different group PC, that PC applies its global switches. The paired PC's phone switches do not travel with the phone.

## Answer questions from the phone

The Android app can answer questions from the Codex app, Codex CLI, Claude Desktop Code, Claude Code CLI, Antigravity CLI (agy), and OpenCode 2 on the paired PC or on another machine in its group. Antigravity CLI phone answers need Linux and kitty remote control. Not tested end to end on Windows.

1. In Preferences > Phone, turn on **Send message text to phones**, then **Answer questions from phones** (allowed for new installs; existing files with the switch absent keep it off). Phone access must be on. Pair a phone with this PC or another machine in its group.
2. Run `asb agent claude-hook install` for Claude, `asb agent agy-hook install` for agy, or `asb bridge install --opencode` for OpenCode 2. The Claude install adds one hook to the Claude settings of each Claude profile that ASB reads, and keeps the old file as `settings.json.asb-backup`. `asb agent claude-hook status` shows the state, and `asb agent claude-hook remove` takes the hook out.
3. Update the phone app. Questions and approvals show at the end of the session chat, above the message field. When the session offers no chat or messaging, they show in the session inspector. A Needs input notification opens the same view as a tap on the session card.

A Claude Desktop Code session can also end its turn with a next-step question (the question and buttons under its last message). The phone shows it as a card with the reply buttons and an Other field, and sends your reply into the live session as your own input. The steps that the app itself does (for example Commit) show as `On the PC: <label>` lines. The session must be open on the PC. The ASB message relay sends the reply.

The card stays on the PC too, and the first answer wins. For agy sessions in a kitty with remote control, ASB verifies the agy question form on the kitty screen and types the phone answer into it; if the form changed or is gone, the phone shows an error and you answer on the PC. For OpenCode 2, choice forms (1 to 4 single-choice or multi-select fields, 1 to 8 options each) get a phone card; forms with a free-text field or other field kinds stay on the PC (not tested end to end on a phone with a real OpenCode session). A long wait works (checked with an answer after 4,000 s). Only phones with permission to answer can answer for your agents. Remove a lost phone in Preferences > Phone.

For the Codex app and CLI, use ASB Bridge with a session on the shared Codex app-server. Codex shows `request_user_input` in Plan mode. In Default mode it shows these questions only with the `default_mode_request_user_input` feature on. Secret questions and questions without options stay on the PC only. After you update the phone app, it hides **Other** when the question does not allow it. Checked end to end on 2026-11-23 with the Codex CLI 0.171.0 on the shared app-server in Plan mode, through the phone answer route (the answer reached the model); the Codex app was not checked.

- An engine restart ends the phone path of an open question: answer it on the PC.
- Run `asb agent claude-hook remove` before `asb uninstall`.
- For group sessions, update both engines and turn on phone access, message text, and phone answers on both PCs. To allow or deny requests, also turn on **Approve requests from phones** on both PCs. Install the applicable hook or Bridge on the PC that runs the session. Checked end to end on 2026-11-23 between a Linux PC (the phone PC) and a Windows member: a Codex question held on the member reached the phone list in 6 s, the answer reached the member client, and a second answer got 409; approvals between machines are not checked.

## Approve Claude Code requests from the phone

On Linux and Windows, a paired phone can allow or deny the tool requests and approve the plans of Claude Code sessions. In Preferences > Phone, turn on **Approve requests from phones** (allowed for new installs, under **Answer questions from phones**; existing files with the switch absent keep it off). It needs phone access on, **Send message text to phones** on, **Answer questions from phones** on, and a paired phone on this PC or another machine in its group. Run `asb agent claude-hook install` again: it now writes one `PermissionRequest` entry with matcher `*` (it replaces the older `AskUserQuestion` entry), and keeps `settings.json.asb-backup`. Until you run it again, `asb agent claude-hook status`, the Phone page, and `asb doctor` say `questions only`.

The card shows the tool name and a few display lines (for Bash the command and its description, for Write or Edit the file, for an MCP tool the server name and only the input key names, never the values, and for each other tool its input key names). A plan card shows the plan text and `After approval: Bypass permissions mode, if this session allows it`. The note field says `Note for the agent (sent with Deny)` on a tool card and `Note for the agent (sent with Keep planning)` on a plan card. Allow runs the tool and closes the PC dialog. Deny does not run the tool, closes the PC dialog, and sends `Denied from the phone.` or `Denied from the phone: <note>`. `Approve plan` allows the plan and asks Claude Code to set bypassPermissions mode for the session; `Keep planning` sends `Keep planning.` or `Keep planning: <note>` and stays in plan mode.

After `Approve plan` from a phone, a session that allows bypass mode runs its next tools with no dialog and no card, so a paired phone can start work that nobody approves step by step; this is the main risk of the feature.

Limits:
- A card comes only when Claude Code itself shows a permission dialog. In auto, dontAsk, and bypassPermissions mode no dialog shows, so no card.
- `Approve plan` sets bypass mode only if the session was started with bypass mode available; else the session stays in Manual mode and each next tool asks again. A plan over 16,000 characters ends in `…` on the card. A plan request from a subagent gets no card. A session started in bypass mode can end plan mode with no `ExitPlanMode`, so with no card.
- The card shows up to 16,000 characters of a command or path, and up to 2,000 of a URL. A longer text ends in `…`, and you can still allow it. The card leaves out control and hidden characters (a tab and a newline stay). A tool name with such a character gets no card, so the request stays on the PC.
- The PC wins. When you answer on the PC, the open phone card closes in place at the next phone read (`This request is closed.`, both buttons off; at most 30 s). `Answered on the PC` shows only if you tap a button after the PC answered. A phone answer after a PC answer changes nothing for the tool.
- If the engine stops during a wait, the hook ends with no output and the PC dialog stays and works. The phone shows `Offline` with the buttons off until it reaches the PC again, then the card closes.
- One question card and one approval card for each session: a newer request replaces the older one of its kind on the phone (its answer gets `Replaced by a newer request.`); the older one stays on the PC only. A session that waits for both shows both cards, the approval first.
- The alert and the `Waiting` state come from the row's attention marks, not the card data. The card can appear before Waiting and before a phone alert. A permission dialog shows Waiting and can cause a Needs input sound and a phone alert only after it stays open 10 s. A request you answer at once does not alert. The phone alert was measured once: about 14 s after the dialog opened (the 10 s rule plus one phone read), with the app in the background. The app posts no alert while it is open on the screen. With no working row and no new request in the last 60 s, the phone reads the PC each 30 s, so the first card can be up to 30 s late; the time with the screen off is not proven.
- Checked with Claude Code 2.1.330 on Linux: a CLI session end to end with a real Android phone (2026-11-23), and a desktop Code tab session for one tool allow and one tool deny (2026-11-22). The desktop Code tab is not checked for plans.
- An older ASB build reads the `*` entry as `other launcher`. For Antigravity CLI (agy) tool approvals on Linux (default mode only, kitty with remote control, with **Approve requests from phones** on), ASB verifies the agy permission dialog on the kitty screen and types `1` (allow once), an always-allow digit when the command screen offers one, or the deny digit; a deny stops the agy turn, as on the PC. File dialogs have no numbered always-allow choice, so only **Allow once** appears for them. Not tested end to end on Windows. For agy: Checked end to end on 2026-11-23 with agy 1.5.15 in kitty through the phone answer route (allow, deny, and an answer on the PC first, which closes the phone card); not yet tapped on a phone.
- Each permission dialog waits about 70 ms for the hook, also with the switch off.
- Claude Code sessions that already run keep the old hook entry until they start again (by the Claude Code docs; not tested).

## Approve OpenCode requests from the phone

Use ASB Bridge `0.11.0` or later with OpenCode 2 on Linux or Windows. Under an OpenCode dev build (for example the server that OpenCode Rune starts, version `0.0.0-dev-<n>`) it needs `0.11.1`.

1. Run `asb bridge install --opencode`. OpenCode loads the plugin by itself. In one observation (OpenCode 2.4.0) a session that ran took the new plugin with no restart. If a session shows no card, start OpenCode again.
2. In Preferences > Phone, turn on **Allow phone access**, **Send message text to phones**, **Answer questions from phones**, and **Approve requests from phones**. Pair a phone with this PC or another machine in its group.

- A shell permission request can show `Command` and `Folder`. A `write` or `edit` permission request for one file can show `File` (the resolved path) and `Size` (the content length or the old and new text lengths). A subagent request shows `for a subagent` in the title on the root session's card.
- Each other type of permission request shows its `Target`. OpenCode question forms use the question card (see Answer questions from the phone). A command, folder, or path over 16,000 characters ends in `…` on the card, and the card leaves out control and hidden characters (tabs and newlines stay).
- `Allow once` lets OpenCode run the tool once. Where the permission protocol offers it, **Always allow** uses OpenCode's `always` reply. OpenCode then saves its own pattern for the project, for example `git status *`, which can match more than this one command. The button shows only when the request has such a pattern. `Deny` rejects the request and sends `Denied from the phone.` or `Denied from the phone: <note>` to OpenCode.
- The plugin checks the local ASB engine before it reads the OpenCode session context. With no paired phone, a switch off, or the engine down, the plugin does not read the context. Use the PC dialog. If you answer there first, the plugin stops its phone wait. Only one card can be open on the phone for each session. A newer request replaces the older card.
- A card comes only when OpenCode itself asks for permission. A rule that allows the tool (for example a global `allow` for all) gives no dialog and no card.
- For group sessions, use the same switches on both PCs. Not tested end to end on Windows or on a phone with a real OpenCode session.

## Approve Codex commands from the phone

On Linux and Windows, run `asb agent codex-hook install` to add the optional hook for the Codex CLI and the Codex app's app-server. It is not installed by default. In the CLI, at `Hooks need review`, use `Review hooks` to find the ASB `PermissionRequest` hook. Select `Trust all and continue` only if you trust all the hooks shown. If you select `Continue without trusting`, Codex skips the hook and uses its normal approval path. The hook runs for each Codex request for approval. Run `asb agent codex-hook remove` to remove it. Run `asb agent codex-hook status` to check each enabled Codex home. ASB cannot see if Codex trusts the hook: the state `installed` does not mean that Codex runs it.

Each Codex request for approval goes to the board, and with **Approve requests from phones** on also to the phone, before the Codex reviewer. ASB does not check if a phone is near. If you allow the command on the phone, Codex skips the reviewer. If you deny the command, Codex blocks it. Codex sends the denial and any note to the model in the tool result. The card of the hook stays open for 28 s (`CODEX_FIRST_MS` in `rust/crates/asb-core/src/requests.rs`). During that time the PC shows `Running hook` with no approval buttons (the hook client stops waiting at 30 s). If the phone does not answer, Codex decides with its own settings: with `approvals_reviewer = "auto_review"`, the Codex automatic reviewer decides and can allow the command with no dialog on the PC; else Codex shows its PC dialog. For a session on the shared Codex app-server, ASB Bridge also sends the approval to the board and the phone. The PC dialog is open at the same time, the first answer wins, and the card has no time limit. Codex 0.171 asks for approval only for an escalation request (for example with `-a on-request`). A command that fails in the sandbox gives no request and no card. Each held command plays the Needs input sound on the PC and can alert on the phone, even if the automatic reviewer would allow it.

The first command of a new session can get no card. The first command after a time with no working session can reach the phone up to 30 s late, or not at all. Unlisted threads and subagent threads get no card. If two requests from one session overlap, only the newer one stays on the phone. The older one goes to the normal approval path. The phone app (since ASB 1.17.0) alerts again for a new request while the row still waits. The time with the screen off is not proven. The hook adds about 190 ms per Bash approval when it does not hold the command. The card shows up to 16,000 characters of a command, and a longer one ends in `…`. Codex app: the hook ran in the app's own build (`0.171.0-alpha.13`) with a loopback model fixture. The live app UI was not tested. Not tested end to end on Windows.

## Send a message from the phone

In Preferences > Phone, turn on **Send messages from phones**. It is off by default. You do not need **Send message text to phones** to send a message or a file. You still need it to read chat or answer questions. Tap a live session on the phone and use its message field. Install ASB Bridge for Codex, OpenCode, and agy, and the [ASB Pi extension](#pi) for Pi.

A phone message arrives as input from you:

- Codex Desktop and CLI get a user turn. OpenCode gets a user prompt.
- ASB types the text into Antigravity CLI (agy).
- Pi gets a user message from the ASB Pi extension. During a turn, the message steers the turn, as typing in Pi does.
- On Linux, Claude Desktop Code gets a user turn through its `stream-json` input with a human origin. This needs `kernel.yama.ptrace_scope` set to `0`. ASB types into Claude Code CLI in kitty or tmux. In another terminal, ASB types through the terminal's side of the session's pty. This also needs `kernel.yama.ptrace_scope` set to `0`, and it works only while the session is the foreground job of its terminal.

If ASB cannot type into a Claude session (always on macOS and Windows), the session gets an unlabeled peer message from `user` (or from the AI account, which keeps its own attribution) instead.

A message can have up to 12,000 code points (4,000 for agy). Each phone can send up to 20 messages and upload up to 80 files in any 60-second period. The message limit includes messages that the paired PC forwards to other machines. You can attach up to 4 files per message (10 MiB each).

If the session is not live, open it on the PC before you send. Type `@` in the message field to mention a session by its short reference. If delivery is not confirmed, the phone shows `Delivery not confirmed. Retry will not send a duplicate.` Retry uses the same message ID.

With ASB Bridge `0.11.4` or later, the phone shows `Not delivered` above the message field when a local agy session reports a drop. The note shows the reason and a short preview. It is not a notification and does not apply to sessions on other PCs.

## Claude connector (optional)

`asb connector` lets Claude (claude.ai and the Claude apps) see your board and message your sessions, as a custom connector. It is off until you pair it, and it has six tools:

- `board`: the sessions on the board with their app, machine, state, and what they need from you, and the other paired AI accounts (label, title, and app).
- `send_message`: a message to one live session. It uses the route of [Send a message from the phone](#send-a-message-from-the-phone), so the session gets it the way it gets a phone message (as input from you where the app has native input), with the same limits and the same switch in Preferences > Phone.
- `open_session`: opens one session on your PC, as `Open on PC` on the phone does. A closed CLI session starts in a new terminal window (at most 6 an hour for each account). Then the account calls `board` until the session can get a message. It does not wake a closed Claude Desktop session. With the Linux Desktop wake config, `send_message` wakes it. Without it, Claude Desktop starts a session only when you send a message in it in the app. A Claude Code CLI session in a folder that Claude does not trust yet stops at Claude's trust question.
- `message_account`: a message to the inbox of another paired AI account. That account reads it with `inbox` at its next turn. One account can send at most 10 messages an hour to each other account.
- `inbox`: a PC session can leave a message with `asb connector send --name work "Tests passed"`. The account with that label gets the text when it calls `inbox`. Reading does not remove messages. ASB does not push messages.
- `ack_inbox`: set `through` to the highest ID you read. This removes that message and all earlier messages.

When a message waits for an AI account, the board shows an inbox count in the accent color, and the phone app shows an inbox icon with the count in its top bar. Select it to see the accounts, sender names, and age of the oldest message. Select **Copy prompt** and paste `Check your ASB inbox.` in the account's chat. The count drops when the account confirms receipt with `ack_inbox`. Preferences > AI accounts also shows the count and age for each account. Neither the board nor the phone shows inbox text or the old Claude Duet lists.

The connector is a paired device of phone access with the name **Claude connector**. It cannot answer questions, approve requests, or read chats.

To use it from more than one Claude account, pair each account under its own label: `asb connector pair --name work` adds the device **Claude connector (work)** with its own URL. Each label has its own secret, its own rate limit, and its own removal in Preferences > AI accounts. One `asb connector run` serves all labels on the same port and picks up a new pairing without a restart. A label has 1 to 32 characters: `a` to `z`, `0` to `9`, and `-`. Without `--name` and without `--title`, the label is `default`, and a file from an earlier ASB keeps its URL under that label.

Use `--app` (`claude-duet`, `chatgpt`, or `other`) and `--title` with `pair` or `rename` to identify each account. For example, `asb connector rename --name duet-2 --app claude-duet --title "Duet 2"` makes AI accounts show **Claude Duet · Duet 2**. With `pair`, a `--title` and no `--name` make the label from the title: `--title "GPT Personal"` gives `gpt-personal`. ASB drops characters other than `a` to `z`, `0` to `9`, and `-`, cuts the label to 32 characters, and adds `-2`, `-3`, and so on when the label exists.

1. Turn on phone access (Preferences > Phone, or `asb network enable <address>`).
2. Run `asb connector pair`. The command prints the connector URL, which ends in a secret.
3. Run `asb connector run` and keep it running. It listens only on `127.0.0.1` (port `4631`, or `--port <port>` at the pairing).
4. Give that local port a public HTTPS address, for example with Tailscale Funnel. Claude connects from the internet and cannot reach a private address.
5. In Claude, add a custom connector with the printed URL at your public address, and with no sign-in.

On Linux, ASB installs Tailscale if necessary and starts Funnel only when you select **Set up public address** in Preferences > AI accounts or run `asb connector tunnel setup`. Use `asb connector tunnel plan` to see the exact commands. Each `setup` runs one step. Repeat it until the address is on. The system password prompt comes from `pkexec`, not ASB.

ASB uses the Tailscale package from your system repository if available. Otherwise, on Debian, Ubuntu, and Fedora, it adds Tailscale's package repository and its signing key from `pkgs.tailscale.com`. For a new connection, open the sign-in link from Tailscale. This PC joins your Tailscale network without accepting its DNS settings or routes. ASB can give your user account control of Tailscale. Funnel gives only the connector port a public address. It uses the first free HTTPS port of 443, 8443, and 10000.

**Stop public address** removes only the connector mapping. Tailscale stays installed, enabled at system start, and signed in. The command `asb connector tunnel stop` does the same. It keeps the repository.

The secret in the URL is the only protection of the public address: anyone who has the URL can use the tools. That includes reading and removing inbox messages even with the phone message switch off. While **Send messages from phones** is on in Preferences > Phone, that person can give instructions to your agent sessions. The account itself can too: each AI account can send messages, and a message from an account makes a session on this PC act, so pair only an account that you trust with that. Such a message ends with a line that names the account as an AI account, not you, and asks for a response in that account's ASB inbox. The `inbox` tool gives the account the text that PC sessions leave for it. Keep the URL private. To stop all messages, turn off **Send messages from phones** (it works at once). `asb connector list` shows each label, its app and title, whether it can send messages, and its device ID (never a secret). `asb connector url --name <label>` prints the URL of one label again (the path alone when no public address is known). `asb connector unpair --name <label>` removes one label, so its URL stops working, and `asb connector unpair --all` removes them all. ASB does not add the connector to your AI account. See [Privacy](docs/PRIVACY.md#optional-claude-connector).

`asb connector public-url https://<host>` saves the public HTTPS address of the connector. The address is an origin: no path, no query, no user information. `public-url --clear` removes it. `public-url` alone prints the address in use. When no address is saved, ASB runs `tailscale funnel status --json` and looks for the HTTPS address that maps to the connector port. This command only reads. ASB never saves a detected address. When an address is known, `pair`, `url`, and `rotate` print the full URL, and `check` uses it.

`asb connector check [--name <label>]` tests each label in four steps. First, the service on this PC answers `tools/list`. Second, the same request works at the public address (a TLS error shows its reason). Third, the device is still in ASB. Fourth, whether the account can send messages (on or off). No step shows the URL. `asb connector rotate --name <label>` gives a label a new secret. The old URL stops at once. The device, token, app, and title stay. Run it after a URL leaks.

While it runs, `asb connector run` counts the requests of each label. It saves the time of the last request, the number of requests, and the client name of the last `initialize`. The file is `connector-usage.json`. It has no secret and no path. ASB saves it at most once every 5 s. The requests of `check` do not count. A label with no request while another label works can mean that two accounts share one URL. `list --json` sets `clientMismatch` when a Claude Duet label has an OpenAI client, or a ChatGPT label has a Claude client.

An AI account that supports MCP Events (for example ChatGPT) can subscribe to the event `inbox.message`. Then `asb connector run` sends a signed event to the callback of that account at `connectors.api.openai.com` when a message comes into its inbox. The event has only the sender name and the number of waiting messages, never the text. ASB sends at most one event for each account in 60 s. A `rotate` or `unpair` ends the subscription.

`inbox` and `ack_inbox` use local files. Both ask ASB first. If you revoke a device with `asb phone remove --id <id>`, both tools stop for that label after at most 10 s. They also stop while ASB cannot answer: ASB is not running, or phone access is off.

Add `--json` to `list`, `pair`, `url`, `rotate`, `rename`, `unpair`, `check`, or `public-url` to get one line of JSON for another program, such as the ASB board. On an error, these commands print nothing on stdout and one line on stderr.

## See a Claude Desktop Code chat on the phone

Turn on **Send message text to phones** in Preferences > Phone (off by default).
Tap a session card on the phone to open its chat. This works for Claude Desktop
Code, Claude Code CLI, Codex, OpenCode, Antigravity CLI (agy), and Pi when the PC
has their chat data. For
a group session, that PC must also send message text. If a card does not offer
chat or messaging, a tap opens its session menu. Touch and hold any card for
that menu, where `Open on <machine>` can open the session on the PC.

The chat opens at the newest 30 turns: your prompts, assistant replies, and
messages from other sessions, each cut at 2,000 characters. The app reads the
chat again every 5 seconds while it is open. Tool calls fold into a summary.
Thinking, system reminders, images, and subagent turns are left out.

At the top of the chat, tap **Show older turns** when it is available. The app keeps up to 300 text turns for each chat, and the last 5 chats, in memory only. Older group members and Codex compressed logs above 8 MiB after decompression do not offer older turns.

## Antigravity CLI

ASB lists Antigravity CLI (agy) sessions from the records of an agy hook and shows their state. A live row in a kitty with remote control opens by focusing its kitty window. A live row with the ASB Bridge also takes a message from a Codex, OpenCode, or agy peer and from the phone. With **Send message text to phones** on, the phone can also read the chat of an agy session on demand from the conversation's `transcript.jsonl` (ASB keeps no text). ASB counts each agy subagent on the card of the session that started it and does not show a separate card. agy hooks do not give the parent session, so ASB uses this rule: a new conversation that starts in the agy process of one working session is a subagent of that session.

If ASB finds `~/.gemini`, `asb setup` (including `--yes`) adds the agy hook by default. On Linux it also registers ASB Bridge for agy. Per-user installs and updates do the same. Global npm installs and updates do this when npm runs install scripts. To keep it off, run `asb features remove agy-sessions` or turn off **Antigravity CLI sessions** in Preferences > Features. ASB keeps this choice until you turn the feature on again. Run `asb features add agy-sessions` to turn it on again.

The hook installer (`asb agent agy-hook install`) writes one `asb` key into `~/.gemini/config/hooks.json`, keeps the old file as `hooks.json.asb-backup`, and leaves other hooks as they are. `asb agent agy-hook status` shows the state, and `asb agent agy-hook remove` takes the hook out. On Windows, the hook gives cards and status; focus, phone answers, and ASB Bridge need Linux.

`asb agent agy-hook install` also sets agy's window title command (`title` in `~/.gemini/antigravity-cli/settings.json`) to `asb agent agy-title`, unless you have your own `title` setting. After you name a conversation with `/rename`, the board shows that name as the row title, and the kitty window title shows it too (`agy · <folder>` before a rename). `remove` takes the setting out.

Focus needs kitty remote control in your `kitty.conf`. Use these two lines (`asb doctor` prints them):

```
allow_remote_control socket-only
listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}
```

This is a file socket in your runtime folder, so only your user can connect to it. Do not use an abstract socket (`unix:@name`): each local process of each user can connect to it and control kitty (checked with kitty 0.41.1). ASB uses `focus-window` to open a live row.

Limits:
- Checked with agy 1.5.14 and kitty 0.41.1 on X11; Wayland is not checked.
- agy has no hook event for a command approval, so ASB cannot show Waiting for it.
- Esc or a denied tool request can end a turn without a Stop hook. After 30 quiet seconds, ASB can use the kitty screen to show Idle when it finds the interrupt above an empty prompt. With no match, the row keeps Working until the 10-minute Unknown rule. Questions and work that agy marks as background keep their state.
- Without Stop, the hook record stays `working`. The Bridge does not type into kitty, and the sender gets a drop receipt when the deadline passes.
- `/exit` and a crash fire no hook event; ASB sees the end from the agy process. A crash during a task shows Unknown, with no Failed sound.
- Each agy hook call adds about 80 ms, and agy waits for it.
- Phone approvals work in agy's default mode only (in a kitty with remote control and **Approve requests from phones** on). Run `asb agent agy-hook install` again if you installed the hook earlier (`asb agent agy-hook status` shows `changed` until you do). For agy, an always-allow choice appears only when the shell-command dialog has a matching numbered option. File approvals keep only **Allow once**. (For MiniMax Code, a phone allow is "Always allow matching actions", by the owner's choice; see MiniMax Code.) A deny on the phone stops the agy turn, as on the PC. Checked end to end on 2026-11-23 with agy 1.5.15 in kitty through the phone answer route (allow, deny, and an answer on the PC first, which closes the phone card); not yet tapped on a phone.
- Not yet: the Antigravity app and IDE. On Windows, only cards and status.
- Checked on 2026-11-25 on Windows 10 with a stand-in `agy.exe` (a copy of `cmd.exe`) that ran the installed hook lines as agy 1.5.17 does: install, replies in about 140 ms, the agy PID in the record after 0.8 s, Waiting while it ran, and an ended process after it closed. Then checked with the real agy 1.5.17 on the same PC: a session wrote its record with the agy PID, and its card showed Done. agy reads the title command only when it starts: restart agy after `asb agent agy-hook install` to see session names. If the process lookup fails, ASB shows the state from hook events. A quiet Working row shows Unknown after 10 minutes.

### ASB Bridge for agy

On Linux, ASB needs agy on `PATH` to register the Bridge. If this step fails, fix `PATH` and run `asb features add agy-sessions`. To install only the Bridge after the hook, run `asb bridge install --agy`. Start a new agy session. It shows to other agents after its first turn. `asb bridge status` checks the installation. `asb bridge uninstall --agy` removes it.

Use the `asb-bridge` MCP tools to list peers and send to one peer by its session ID or reference. agy shows "Allow calling this tool?" for each Bridge tool call unless you allow that tool always. To reply with `send_message`, allow this tool each time agy asks. A deny interrupts the turn. A worker needs you there unless you choose an "always" option in agy. The MCP allow prompt with `--dangerously-skip-permissions` is not tested. Another agent can send to agy by session ID. When kitty typing cannot deliver a message, the message can arrive through the `Stop` hook at the end of a turn. If agy stays idle and kitty typing cannot deliver it, the message waits. ASB does not need kitty for the Stop path. The Stop path delivers every input kind, including idle notices, and each one starts a model turn on your agy account, as in Codex and OpenCode. In a session started with `--dangerously-skip-permissions`, a message delivered through Stop can run tools with no agy permission prompt.

Claude Code 2.1.330 holds a peer message for your review when the receiving Claude session runs in bypass mode and the sender does not state the same permission mode. An agy sender states no mode, so a Bridge message from agy to a Claude session in bypass mode waits in that Claude session until you approve it. The same applies to a phone message that ASB cannot type into the session: the phone shows it as sent. ASB Bridge gets no notice of the hold: the row of the sent message stays `socket-written`. To deliver the messages of all your sessions in all modes, set `"crossSessionInbound": "accept"` in the Claude `settings.json` (`/config`: "Messages from your other sessions"). Then messages from any sender reach Claude with no review, also in a session that runs commands without asking.

A subagent does not replace the active root receiver. A message that still waits when the receiver closes can resume on the next receiver before its last saved deadline. ASB does not retry a message that may already have reached agy.

Checked live once with agy 1.5.15 (2026-11-23): `list_sessions` through MCP, and one message delivered at Stop. Tests use fakes for message expiry, `unknown` outcomes, two receivers, and release from hold.

Kitty typing is on after `asb bridge install --agy` for agy sessions in a kitty with remote control on a file socket. ASB reads the prompt screen in memory only and types into that kitty window. Every message to such a session (a peer message or a phone message) is typed as itself, as keys (not a bracketed paste: agy attaches the clipboard image to every paste), then one Enter, up to 6000 characters and 60 lines; a tab becomes four spaces. Before typing ASB checks the idle hook record and that the prompt is empty. It waits until the prompt stops changing (up to 30 s; 6000 characters take about 19 s). ASB checks for the same empty prompt and output twice before typing. After typing, ASB needs two equal reads if it recognizes the text and the last lines above the prompt have not changed. Otherwise it needs three equal reads of the prompt with the end of the message visible, or a folded paste whose counts fit the message. It checks that the session is still idle before Enter. An open `@` file list gets one space first, so Enter does not pick a file. It sends the text on kitty's stdin (`--stdin`), never as an argument, so a character that looks like a kitty escape stays plain text, and it removes every control character except tab and newline (including ESC and the paste end marker) before typing. If the prompt check fails, it does not press Return: the text stays in the agy prompt as a draft, unsent, and the receiver records the message as dropped with the reason `paste-unverified` and the text `The text is in the session's prompt box on the PC, not sent. Clear or send it there.` ASB drops a waiting message to agy or MiniMax Code if the session does not work for 60 minutes. The message cannot wait more than 24 hours from the time it was sent. If there is no empty idle prompt by then, the reason is `agy-not-at-stop`; a receiver that closes first gives `receiver-closed`. A session with no kitty file socket gets the message through the Stop mailbox; if the message expires there, the reason is `expired-in-mailbox`. In a session started with `--dangerously-skip-permissions`, a message typed this way can run tools with no agy permission prompt. `asb bridge uninstall --agy` turns off kitty typing. Checked live once with agy 1.5.15 (2026-11-23): ASB typed and submitted one message through kitty. A typed draft kept a second message out of the prompt. The prompt check refused while the "Allow calling this tool?" dialog showed. Tests use fakes for other kitty cases.

## Pi

ASB lists the sessions of the Pi coding agent (`@earendil-works/pi-coding-agent`) from Pi's session files of the last 7 days: `<Pi agent folder>/sessions`, or `PI_CODING_AGENT_SESSION_DIR`. The Pi agent folder is `PI_CODING_AGENT_DIR`, else `~/.pi/agent`. The row title is the Pi session name, else `Pi session <8 characters>`. ASB never uses prompt text as a title. With **Send message text to phones** on, the phone can read the chat of a Pi session. The search filter `pi:` selects Pi.

On Linux, ASB opens a Pi session in a new kitty window with `pi --session <file>`. On Windows, it opens the session in a new tab of a Windows Terminal window with the name `asb-pi-<8 characters>`, with PowerShell 7. A live Pi in a kitty with remote control gets the focus instead (see [Antigravity CLI](#antigravity-cli) for the `kitty.conf` lines). Pi on Windows was checked on one Windows 10 PC.

### ASB Pi extension

If ASB finds `pi` on `PATH`, `asb setup` (including `--yes`) adds the ASB Pi extension by default. Per-user installs and updates do the same. Global npm installs and updates do this when npm runs install scripts. An update that adds the extension prints one line with its folder and the command to turn it off. To keep it off, run `asb features remove pi-sessions` or turn off **Pi sessions** in Preferences > Features. ASB keeps this choice until you turn the feature on again. To install only the extension, run `asb bridge install --pi`. `asb bridge uninstall --pi` removes it. Start new Pi sessions after an install. After a removal, running Pi sessions keep the extension until they end. `asb bridge status` shows the extension state.

The extension writes only `<Pi agent folder>/extensions/asb-bridge/`. ASB never changes other Pi files: settings, sessions, other extensions, or logins. The uninstall deletes only that folder.

For each running Pi session, the extension writes a live record. ASB uses a record only while its Pi process runs with the same start time. With a valid record, the row shows Working, Done, and Failed, and plays the sounds. Without the extension, a Pi row is never Working and gives no Done, Failed, or sound: a finished last turn is Idle, and an open last turn is Unknown.

The extension also starts a helper process (a private copy of `asb`) that holds an ASB Bridge receiver. Then the Pi session takes messages from the phone (**Send messages from phones**) and from other agent sessions. A phone message steers a running turn, as typing in Pi does. A message from another agent waits for the end of the turn. Pi gets the tools `list_sessions`, `send_message`, and `status`. Without the helper, the live state works, but the session takes no messages. `asb doctor` shows one Pi line with the extension state, and tells you when the helper is missing.

Limits:
- Pi has no question tool and no approval gate, so ASB has no questions, approvals, or phone answers for Pi. When Pi asks a question in plain text, the turn ends. Answer it from the phone with a message.
- ASB cannot rename or archive Pi sessions.
- On Windows, ASB focuses a live Pi session only in the Windows Terminal window that ASB opened for it. A Pi that you started in Windows Terminal yourself cannot be focused, and ASB never starts a second Pi for a live session.

## MiniMax Code

ASB lists MiniMax Code (mcode) sessions of the last 7 days from its read-only v2 SQLite store. The data folder is MINIMAX_DATA_DIR, else MAVIS_DATA_DIR, else ~/.minimax-<MINIMAX_PROFILE> for a non-default profile, else ~/.minimax. Rows use the stored session title, else MiniMax Code session <8 hex>; ASB never uses message text as a title. A live turn lease shows Working, a started session without one shows Unknown, and a pending ask_user request shows Waiting. With Send message text to phones on, the phone can read messages.jsonl chat. Usage reads local_runtime_token_usage. The search filter mcode: selects MiniMax Code. A session of a live mcode shows its background shells and background subagents as background counts, and its subagent sessions as subagents.

On Linux, ASB opens a session in kitty with mcode --session <id>. A profile-style ~/.minimax-<name> source adds --profile <name>. ASB does not open a second window when the session is open in a live mcode: its command line has --session <id>, or the newest hook record of that mcode is for the session. With /resume or --continue and no prompt yet, ASB cannot see the open session. On Windows, ASB opens a session in a new tab of a named Windows Terminal window (`asb-mcode-<8 hex>`) with PowerShell 7 (`wt`, `pwsh`, and `mcode` must be on `PATH`). It finds an open session from the command lines of the mcode processes (one process scan per check) and from the hook record. It focuses a live session only in the Windows Terminal window that ASB opened for it. On Linux, with the opt-in hook, a click on a live session focuses its kitty window when that kitty has remote control. mcode runs user hooks only when `hooks.json` has a top-level `"enabled": true`, so the hook install sets it.

ASB does not write the mcode store, rename or archive sessions, answer questions or approvals, or send messages without the separate opt-in hook and Bridge. The optional hook and Bridge (Linux and Windows) install only explicit ASB-owned hook and MCP entries, with backups. They are off by default. The hook install also sets the top-level `"enabled": true` in `hooks.json`, because mcode 0.8.9 runs no user hook without it; this turns on all user hooks in that file. An update installs an older ASB mcode hook again only when the file has no `enabled` key; with `"enabled": false` it changes nothing and prints how to turn the hook on.

With the opt-in hook and the phone switches on, the phone shows an mcode question (`ask_user`) and an mcode approval. On Linux, ASB types the phone answer as keys into a live mcode in kitty with remote control. Before each key, ASB reads the kitty screen and continues only when the screen shows that question or that approval. For an approval, the screen must also show the whole command or file of the card (only when mcode cuts a long text, its start). It types the option number, the toggles and Enter for a multiple choice, and `o` and the text for Other. mcode has no one-time allow, so an allow is `2` Always allow matching actions (then Enter when mcode asks to save the rule). mcode then saves a permanent permission rule, not ASB. When the dialog has no Always allow row, ASB does not allow. Deny is Esc, and mcode then saves a deny rule for the session. ASB never types `1`. When the screen does not match, or the session has no kitty remote control, ASB types nothing and the phone gets `Answer on the PC`. When the prompt stays after the key, ASB does not try again and closes the request. ASB does not type a phone or peer message while the question panel or the approval dialog is on screen. A subagent's approval stays on the PC.

On Windows, ASB types into the console of the live mcode with a small helper (`scripts/asb-console-input.ps1`, PowerShell 7, else Windows PowerShell 5.1). Each answer or message is one helper run. The helper first checks the start time of the mcode process from the hook record. Then it reads only the visible console window and types only when that window shows that question, that approval, or the empty mcode prompt. A change of the window size before the keys stops it. It never returns, stores, or logs the screen text. Single and multiple choice answers, allow, and deny work. An Other text answer stays on the PC. A message must be one line without emoji, so a message from another agent (it has a header line) does not go to mcode on Windows. A message waits while the session works. The engine must run in your desktop session: an engine in session 0, for example `asb service`, answers `Answer on the PC`.

## Support by app

| App | Cards | Status | Questions | Approvals | Phone answers | Open | Messages | Background | Usage | Rename | Archive | Windows |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Codex app | ✓ | ✓ | ✓ | ✓ with ASB Bridge | ✓ with ASB Bridge and the shared Codex app-server | ✓ | ✓ | ✓ subagents only | ✓ | ✗ ASB work | ✗ ASB work | ✓ |
| Codex CLI | ✓ | ✓ | ✓ | ✓ with ASB Bridge, daemon tasks only | ✓ with ASB Bridge and the shared Codex app-server | ✗ ASB work: terminal tab | ✓ daemon tasks only | ✓ subagents only | ✓ | ✗ ASB work | ✗ ASB work | ✓ |
| Claude Desktop Code | ✓ | ✓ | ✓ | ✓ | ✓ with the hook | ✓ | ✓ | ✓ | ✓ | ✗ Anthropic: no entry point | ✗ Anthropic: no entry point | ✓ |
| Claude Code CLI | ✓ | ✓ | ✓ | ✓ | ✓ with the hook | ✗ ASB work: terminal tab | ✓ | ✓ | ✓ | ✗ ASB work | ✗ Anthropic: no archive | ✓ |
| OpenCode 2 | ✓ | ✓ | ✓ with ASB Bridge | ✓ with ASB Bridge | ✓ with ASB Bridge | ✓ Linux, opens in kitty | ✓ no reference sends to it | ✓ | ✓ | ✗ ASB work | ✗ ASB work | ✓ |
| Antigravity CLI | ✓ with the hook | ✓ with the hook | ✓ with the hook | ✓ Linux, with the hook and kitty remote control | ✓ Linux, with the hook and kitty remote control | ✓ live kitty sessions, with remote control | ✓ ASB Bridge; idle kitty with a file socket or at Stop | ✓ subagents only | ✓ | ✗ Not checked | ✗ Not checked | ✓ cards and status, with the hook |
| Pi | ✓ | ✓ with the ASB Pi extension | ✗ Pi: no question tool | ✗ Pi: no approval gate | ✗ Pi: no question tool | ✓ Linux kitty, Windows Terminal | ✓ with the ASB Pi extension | ✗ Not checked | ✓ | ✗ Not planned | ✗ Not planned | ✓ no kitty focus |
| MiniMax Code | ✓ | ✓ SQLite and turn leases | ✓ with the hook | ✓ with the hook: Linux kitty remote control, Windows console | ✓ with the hook: Linux kitty remote control, Windows console | ✓ Linux kitty, Windows Terminal | ✓ with the opt-in hook and ASB Bridge; on Windows one line, phone only | ✓ live mcode only | ✓ | ✗ Not planned | ✗ Not planned | ✓ no Other text answers |
| Claude Code on the web | ✓ Claude app cache | ✓ fresh cache only | ✓ one signal | ✓ one signal | ✗ Not planned: login | ✓ | ✗ Anthropic: cloud only | ✗ Anthropic: cloud only | ✗ Anthropic: cloud only | ✗ Not planned: login | ✗ Not planned: login | ✗ ASB work: cache format |

✓ works. ✗ not yet: the note says what it waits on. "ASB work" means only ASB code is missing. Rename and Archive mean from the board.
Background counts the commands and subagents that a session runs in the background now. It is an option in Preferences > Appearance and in Android Settings, off by default.
Usage is the tokens and the API price of the session in the Usage window.
All apps also have Read and Unread, pins, the drawer (1 hour, 8 hours, 1 day, or Always), Mute for a time (30 min to Always), Discard, Copy (Absolute or Name), sounds, the GNOME top bar, and the phone. Cards of other machines do not open and have no Discard. All cards have the same two copy choices. For an agent, use Absolute (the compact `asb:<m>/<h>` reference when available). Name copies the session title.

## Install on Linux

ASB needs GTK `>=4.14`, Libadwaita `>=1.5`, `xdg-utils`, and `openssl`. It needs no Bun or Python, and Node.js 20 or later only when you install it with npm. A system with an older GTK runs [the engine without the window](docs/INSTALL.md#engine-only).

The oldest system that CI tests with the window is Ubuntu 24.04 (GTK 4.14.5 and Libadwaita 1.5.0).
Install Codex and Claude Desktop first, with working `codex:` and `claude:` URL handlers.

### Install with npm

```bash
npm install -g --install-links "github:Jamir-boop/ASB#semver:^2"
asb setup
```

Keep `--install-links`: npm 10 and 11 need it. The install downloads the ASB programs for your system one time from the release on GitHub. `asb setup` sets up the core: the board lists and opens your sessions, and the engine starts when you sign in. It selects [Antigravity CLI sessions](#antigravity-cli) by default when it finds agy, and [Pi sessions](#pi) when it finds `pi`, unless you turned them off. This also applies to `--yes`. It asks which other features to add: ASB Bridge for Codex, Claude Code and OpenCode, phone access, phone answers and approvals, the GNOME top bar, the machine group, and AI accounts. To add one later, run `asb features add <id>` or open Preferences > Features. `asb features list` shows each feature and its state.
The [full install guide](docs/INSTALL.md) has the system checks, the distribution and release packages, and engine-only use.

### Search shortcut

In GNOME, go to **Settings > Keyboard > Custom Shortcuts**. Add a shortcut named **Search ASB**. Set the command to `env ASB_OPEN_WINDOW=search asb` and select a key combination, for example **Super+Alt+Space**. Press the shortcut, type a session name, and press **Enter**. On Wayland, enable the ASB top-bar extension to raise an open board.

## Install on Windows

Use the same npm commands with Node.js 20 or later. The board window needs GTK `>=4.14` and Libadwaita `>=1.5` from MSYS2. See [Windows setup](docs/INSTALL.md#install-on-windows).

For phone answers or approvals, run `asb.cmd agent claude-hook install` or `asb.cmd agent codex-hook install` in a terminal under the same Windows account as the ASB engine. The Codex hook is for command approvals. Codex questions and OpenCode 2 forms use ASB Bridge. The installers use `%APPDATA%\npm\asb.cmd` or find `asb.cmd` on `PATH`. Start new Claude Code sessions after installing the hook. Use the Phone switches in Preferences as on Linux. Run the corresponding `remove` commands before uninstalling ASB. Not tested end to end on Windows.

## Optional parts

- [Android app](android/README.md): your sessions, notifications, message counts, and usage on your phone. Phone access is off by default.
- [ASB Bridge](bridge/README.md): messages between Codex, Claude Code, OpenCode, agy, Pi, and MiniMax Code sessions. This checkout has ASB Bridge `0.16.0`. It includes the opt-in MiniMax Code Bridge (`asb bridge install --mcode`). See [setup and recovery](docs/INSTALL.md#asb-bridge-optional).
- [Claude connector](#claude-connector-optional): Claude sees the board and messages your sessions through a custom connector. Off until you pair it.

[User guide](ASB.md) · [Privacy](docs/PRIVACY.md) · [Source setup](ASB.md#start-and-stop) · [Contributing](CONTRIBUTING.md) · [Install guide](docs/INSTALL.md)

## Credits

- Based on [Agent Mission Control 0.6.0](https://github.com/forxidian/agent-mission-control/releases/tag/v0.6.0) by **forxidian**.
- ASB Bridge is based on claude-uds-bridge by Leon Kohli (MIT). See [bridge/LICENSE](bridge/LICENSE).
- The sounds are audio from opencode, commit `fe87944b6ae85422db64c751b6d6ee488b0d7f1c` (MIT, Copyright (c) 2025 opencode). The PC copies in `assets/sounds/` are louder than the originals; the Android app uses the original files. See [assets/sounds/opencode-LICENSE.txt](assets/sounds/opencode-LICENSE.txt).

[MIT license](LICENSE).
