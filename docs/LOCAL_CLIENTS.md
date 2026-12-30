# Local clients on this PC

Loopback only. The phone gateway never forwards these routes, and this list must not grow the gateway allowlist.

This rule applies to incoming `/api/` paths. The gateway maps some separate `/phone/v1/` paths to the same engine handlers.

This list is not a versioned API. It covers the Life Dashboard (`life-assistant` file `dashboard/serve.py`) and the GNOME extension.
Additions are free. A removal or a rename needs a CHANGELOG line and a change of its tests (see [Tests](#tests)).
Tell the client owner before you remove or rename an item.
Send routes (`/api/agent/send-member`, `/api/threads/<id>/message`) are not in this list.

## Connection

Read `port` and `sourceToken` from `service.json` in `$XDG_RUNTIME_DIR/asb` (without this variable, `$XDG_STATE_HOME/asb/run`, by default `~/.local/state/asb/run`; on Windows, `%LOCALAPPDATA%\asb\run`).
Use `http://127.0.0.1:<port>`. All processes of the same user can read this file. A separate token for each client gives no extra protection.
Keep the token in the client server process. Never put it in a browser page, a log, or an error message.

## Life Dashboard

Use GET without a token or an Origin header:

- `/api/dashboard`
- `/api/connector/inbox`
- `/api/events` (server-sent events)
- `/api/activity/usage?period=91d`
- `/api/activity/messages?period=30d&text=0`

Keep one `/api/events` connection without `?ui=`. Ignore the events `sound` and `show-window`: they are for the board window in `clientId`.
Read `/api/dashboard` again after an event. Also poll at long intervals as a backup.
After an engine restart, read `service.json` again. The port and token can change. Increase the delay between connection attempts.

The client reads these row fields from `/api/dashboard`:
`id`, `title`, `projectName`, `machineName`, `providerLabel`, `provider`, `surface`, `state`, `updatedAtMs`, `workingSinceMs`, `limitResetsAtMs`, `pinned`, `pinIndex`, `muted`, `mutedAtMs`, `mutedUntilMs`, `unread`, `pending`, `alert`, `archived`, `drawer`, `drawerUntilMs`, `remote`, `canOpen`, `canResume`, `openChoice`, `discardResult`, `lastOutcome`, `questionPending`, `questionAttention`, `actionRequired`, and `actionAttention`.

`drawerUntilMs` is the end time in milliseconds. It is 0 for Always or a row outside the drawer.

`GET /api/connector/inbox` gives `accounts[]` in label order. Each item has `label`, `app`, `appName`, `title`, `waiting`, `oldestAtMs`, `newestAtMs`, and `from`.
`waiting` is the message count. Both times are null at zero. `from` gives up to five distinct sender names, newest first. The reply has no message text or secrets.

The client tile is a manual copy of the board design at `831c7f7`. Board design changes do not update the tile.

## Actions

For each POST, set `X-ASB-Source-Token` to `sourceToken` and set `Origin: http://127.0.0.1:<port>`.
The board uses the same checks. The Origin check prevents requests from other browser origins (CSRF). Do not relax this check.

Use `/api/threads/<id>/<action>` with these actions:

- `open` with `{}`, `{"via":"resume"}`, or `{"via":"cli"}`
- `mark-read`, `mark-unread`, `pin`, `unpin`
- `move-pin` with `targetId` and `placement`
- `mute` with `durationMs`, or `unmute`
- `drawer-in` with `{}` for Always or `{"durationMs":N}` for 3600000, 28800000, or 86400000 ms
- `drawer-out`, `keep-result`
- `discard-result` with `{}` or `{"next":true}`

Use `POST /api/engine/show-window` with `window` set to `board`, `messages`, `usage`, or `search`.
For `board` and `search`, the engine also asks the GNOME extension to raise the board if the reply is `shown: true`.

## GNOME extension

The extension reads `GET /api/panel` and listens to `GET /api/events`. It uses the `panel` tag in a `dashboard` event to detect panel changes.
It uses `POST /api/threads/<id>/open`, `POST /api/engine/show-window`, and `POST /api/engine/stop`.

## Tests

The tests are in `rust/crates/asb-engine/tests/baseline/part_server/`. `dashboard.rs` checks the routes, row fields, and events, and `actions.rs` checks the Origin.
`panel.rs` checks the panel keys in `the_texts_of_a_row_have_fallbacks_and_the_reply_has_exactly_its_keys_in_order`.
