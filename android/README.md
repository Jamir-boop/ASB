# ASB Android companion

The app provides the live session list, the desktop filters, chat, the session
inspector, and Open on PC through the ASB phone gateway. Select **Scan QR
code** in the app to scan the pairing QR code. The phone camera or any QR
scanner app also works: the `asb://pair` link opens ASB on the Check the PC
screen. A pasted pairing link works the same way. When
the app is already paired, the link changes nothing and a short message says
to unpair first.
The user checks the PC and certificate fingerprint before the app sends the
pairing request. Connection information shows the real server name and ASB version.
Settings shows the connection, Persistent unread, the theme source, the view,
notification switches, background check controls, and licenses.

With a saved PC address and an active pairing, the app opens the list without a
check screen. While the app process still has a list that is less than
2 minutes old, that list shows until the first read ends. If the first read
fails, the list shows `Offline`. Chat, Usage,
and Settings slide in and out. The list stays loaded under them, so Back shows
it at once at the same scroll position. The app decodes dashboard and chat JSON,
updates the saved notification marks, and makes the live notification text off
the main thread. It shares one TLS client per PC. The APK includes a baseline
profile.

The app requests notification permission once after verified pairing. Settings
can request permission again or open Android notification settings.

Background checks use WorkManager with a 15-minute period and a connected network.
Android and HyperOS can delay these checks. Foreground updates save the attention
baseline without notifications. Background updates post session notifications
with sound only for `Needs input`. Actions can include `Open on PC` and `Mark read`.
`Done` and `Failed` keep their card marks but post no notification and play no
sound on the phone. Settings no longer has those two switches. At startup the
app deletes the `asb_done` and `asb_failed` channels.

The title names the request and the machine (`Needs your answer · studio-pc`
or `Waiting for approval · studio-pc`). The text is the card title (or
`Untitled session`), and the subtext is the app. Two or more alerts share a
group summary, for example `3 alerts: 3 needs input`. The app also posts the
summary while open so that Android does not make its own group.
While the PC switch for message text is on, the PC sends the pending question
(`questionText`), and the Needs input notification shows it as expanded text.
When the switch goes off or the question is gone or muted, the next good read
posts any remaining Needs input notification without the question, with no
sound and at its old time.
Only the private version has the question. The public lock-screen version shows
`ASB` and `A session needs your answer`. The group summary and the Connection
notification keep `A session needs attention`. The `Needs input` switch in
Settings says `A session waits for your answer or approval.` It covers Questions
(`asb_question`, sound `opencode_staplebops_04`) and Approvals (`asb_input`,
sound `opencode_staplebops_02`). The Live
notification text has two groups, `Pending: ` with up to 3 pending titles (in the cards' order)
and `+N more`, then `Working: ` with the working titles and `+N more`; a group with no rows is left out. The title
leaves out a zero count (`13 pending`, `2 working`). Its public version keeps only the counts. On a locked phone, Android shows the version
without the question when the phone setting hides sensitive notification
content; otherwise the lock screen shows the question too. The app keeps the
question text in memory, never in the saved preferences or a log line, but
Android keeps a posted notification and can give it to notification history, to
apps with notification access, and to a paired watch.
**Check now** also shows these notifications while the app is open. An automatic
check while the app is open does not save the baseline. Unpair removes the
saved pairing and the app's notifications.

A background read (the live service or the check) cancels a session alert when
the row no longer needs input. Android keeps about 50 notifications for one app and
then drops new ones, so old notifications must go. The mark on the row decides,
not a change since the last read: when the user reads a session while the app is
open, its notification goes at the first read after the app goes to the
background. A session that is missing from the read and a first read with no
saved baseline keep their notifications.
A new question posts a Needs input alert even while an approval stays open,
and a new approval does the same while a question stays open. If both change
in one read, one alert names both and uses the Approvals channel. Closing a request alone does not alert.
During a timed mute, each request can alert only if the PC marks it as new
since the start of the mute.
A usage limit keeps the failure mark but gives no alert. A read from an engine
other than the paired PC also keeps the notifications of sessions of other machines,
because that engine starts the row of such a session with no mark. A read from
the paired PC cancels them like the notifications of local sessions. The
session screen cancels nothing.

Pairing uses TLS 1.3 and the SHA-256 of the full certificate. The app saves
only an AES-256-GCM encrypted token (`token_enc`) in its private preferences.
Android Keystore holds the key (`asb-token-v1`). Backup and device transfer
are disabled. The app migrates an old plain token after it verifies that the
new copy decrypts to the same token. If migration fails, the app keeps the
pairing and tries again at the next start. If the key is lost or the encrypted
token is damaged, the app removes the token and shows the pairing screen.
After a temporary Keystore error, the app keeps the saved token and tries
again on the next read. It keeps a decrypted token in memory until pairing
changes or the app process stops.

Network and response errors keep the saved pairing. HTTP 401 marks it revoked.
Unpair and revoke delete the token and its key. Unpair requires confirmation.
The app sends no bearer token on the pairing route and follows no redirects.
It cancels network calls when their coroutine is canceled. The app does not log
pairing links or tokens.

The PC can limit actions for each phone in Preferences > Phone. A question or
next-step answer needs the answer permission. An approval needs the answer
and approval permissions. A free message or file upload needs the message
permission. The PC's global switches still apply.

The pairing input, confirmation, and running request survive screen rotation.
Back cancels the request. Unpair resets the retained pairing flow before a new
pairing starts; an old response cannot save credentials into that new flow.
Each pairing gets its own session ViewModel and API. The session screen owns
the lifecycle polling loop. Foreground dashboard reads share a mutex with
baseline updates; only the current, resumed pairing can save that baseline.
An action or an answer does not wait for that mutex, also from a notification.
It uses the engine and the row order at the time of the tap. Its row stays busy
until the list read after it ends. Two answers of one row go out one after the
other. After a network change, an action waits until the running read finds an
address, because an action tries only one address.

## Live notification

The live notification is an ongoing, silent notification with the session
counts, for example `1 pending · 2 working`, with no count of all sessions.
Archived sessions are not counted. Expand it to see the titles of the pending
and working sessions. Tap it to open the app. Select Stop to turn
it off. When Android hides sensitive content on the lock screen, the lock screen
shows only the counts (and the offline status). When the PC does not answer, the
notification keeps the last counts and shows `Offline · last update 5m ago`.

On Android 16, the notification can use Live updates. HyperOS can show it
in its island. The chip has a small icon and a short text. For 8 seconds after a
session gets the Done mark, the chip shows a check mark in a ring and `Done`.
After that, it shows the number of pending sessions. The icon is a question mark
in a ring when a pending session needs input, and a filled disc when not. When
no session is pending, the chip shows the number of working sessions with an
open ring. After the Done time, when no session is pending or working, the
notification is not a Live update, and the status bar shows the ASB icon.
The same applies when the PC does not answer. A phone without Live updates or
an island has no chip. It shows the same notification and the same small icon.

A foreground service runs the notification. It is on by default after pairing.
Turn it on or off in Settings > Notifications > Live notification. The service
does not run while notifications are off for ASB. It starts again when the app
opens with notifications allowed. It also starts again after a phone restart
and after an app update. Unpair or a removed pairing stops it. While the app is
open, the app reads the list and updates the notification, and the service sends
no requests, also when the PC does not answer. During the first connection check
of the app, the service reads the dashboard but shows no alerts. When the app
opens, a read of the service that still runs ends, so the app tries at once. In
the background, while the phone is awake, the service reads the dashboard every
5 seconds while a session is working, and every 30 seconds when not. When the PC
does not answer, the service waits 30 seconds after each of the first three
tries, then 1 minute, then 2 minutes after each later try. For 60 seconds after a row gets a new open
question or approval (a new request ID), it reads every 5 seconds. A new
request on a row that already needs input posts the Needs input alert again.
The saved baseline holds the open request ID of each row (32 hex characters),
never request text. A row that left the board stays in it only while it has an
open mark. The service posts only `Needs input` alerts after the read
that finds them. When the screen is off, Android can put
the phone to sleep and delay these reads and alerts, sometimes by many minutes,
until the phone wakes again. When the service is off, the 15-minute background
check shows these alerts. When the service or the screen read the dashboard
less than one minute before, the 15-minute check does not read it again.

The service keeps the phone network in use and costs some battery. A 30-second
read with no change is small because the app sends the ETag. HyperOS can stop
the service or block its start after a restart. In app info, set Battery saver
to No restrictions and turn on Autostart.

## Away from home

The app can reach ASB on the home network (LAN) and through ZeroTier or
Tailscale. A pairing link can give one address for each kind. The pin and the
token are the same for all addresses. Pairing links from older PCs give one
home network address, and an existing pairing keeps its saved address. After
each successful hello, the app saves the address list that the PC sends.

A read (dashboard or hello) first uses the last address that answered. When
that address does not connect in 300 ms, the app also tries the next address, in
this order: home network, ZeroTier, Tailscale. The first address that connects
gets the request, and the other tries stop. A slow reply starts no second
request. Each address gets 3 seconds to connect. When the app uses ZeroTier or
Tailscale, it checks the home network address in the background once a minute.
When that address answers, the app uses it for the next request. An
action or a setting goes to one address only: the last one that answered on the
PC of that row, also when the app just went back to the paired PC. The app
never sends it again to another address, so an action cannot run two times. The
pairing request has no
token and tries the addresses of the pairing link in the same order, like a read.
The PC accepts a pairing code one time only, so a second address cannot add a
second phone: a used code gets the message `This pairing code is not valid. Make
a new one in ASB.` When Android changes the default network, the next request
starts again at the top of the order.

A network change (for example when you turn on ZeroTier on the phone) also
drops the idle connections of the old network, and the session screen and the
live notification read the dashboard at once. They do not wait for the offline
delay. When the PC does not answer yet (a new VPN can need a few seconds), the
next try comes after 3 seconds, then the normal delays. The session screen
waits 3, 5, 10, and then 30 seconds after the last good read; the live
notification waits 30 seconds three times, then 1 minute, then 2 minutes. When the PC restarts phone access and closes the
open connections, a read that fails on such a connection tries once more on a
new connection (never an action), so the app reconnects at once. A change of
only the PC message text switch does not restart phone access. A
change while the app is in the background also counts when the session screen
opens again. The first good read after a network change also reads hello, so
an address that you select later on the PC (for example ZeroTier) reaches the
phone without a new pairing. The app also reads hello at each start. The PC
starts to listen on a selected address within 30 seconds after it appears.

The connection text shows the path, for example `PC · Live · ZeroTier`. Tap
or hold the ASB disc in the top bar to see this text. Settings > Connection lists the addresses and marks the current one. When no address
answers and the pairing has a ZeroTier or Tailscale address, the error tells
you to turn on that app on the phone. Install and join ZeroTier or Tailscale on
the PC and on the phone to use ASB away from home.

## Several machines

In a machine group, the phone learns the other ASB engines of the group from
hello. When the paired PC does not answer, the app uses another engine of the
group, with the same token and the pinned certificate of that engine. While it
uses another engine, it checks the paired PC in the background once a minute and
goes back to it when it answers again, also while a chat or Usage is open. The list
does not wait for this check. An action goes only to the engine that showed the list.
Cards of sessions on another machine and of CLI sessions show the machine name or
`CLI` before the age. A tap opens the chat when the row offers it, else the
inspector. Settings > Connection lists the machines with Online or Offline and marks
the one in use.

## Usage and chat

Open **Usage** from the ⋮ main menu. It shows the cost and tokens by machine,
app, model, provider, and session, with prices in the top bar. It starts on
**All time** and keeps the chosen period after a rotation. The screen reads
`/phone/v1/activity/usage` every 10 seconds while it shows, every 60 seconds for
**All time**, or every 2 seconds while the scan runs or prices load. The app
keeps the last report of each machine and period in memory, so it shows at once
the next time, and a report with no change is not sent again. Unpair clears these
reports. While another period loads for the first time, the old page stays at
half opacity, and TalkBack reads `Loading usage, 7 days` instead of its rows. An
error of the new period replaces the old page. The row bars move to their new
share in 200 ms; the ring, the chart, and the numbers change at once. An older PC
can show `This PC runs an older ASB. Update ASB on the PC to see All time.`
The agent-to-agent **Messages** window is available on the PC board only.

Tap a session card to open its chat if message text is on (`sendText: true`)
and the row offers chat (`chat: true`, or a local Claude Desktop Code row on an
older PC). A PC that does not read the chat of an Antigravity CLI session
sends no `chat: true` for its row. With message text on, a tap on such a live card with
`canMessage: true` lets you send a message. In that case the screen makes no
`/chat` request and shows `Chat history is not read for Antigravity CLI sessions.
Messages are typed into the session on the PC.` For readable rows, the chat screen
loads `/phone/v1/threads/<id>/chat` (30 turns, with `tools=1` when `hello` sets
`chatTools`). It reads every 2 seconds while the session works or a sent message
has not yet appeared in the chat from the PC. Otherwise it reads every 5 seconds.
It stops when you leave the screen.
At the top of the list, `Show older turns` loads one page when the PC offers it.
The visible turn stays in place. The app keeps at most 300 text turns of a chat.
If a read has no turn in common with the read before it, turns between them can be
missing. The app then drops the older turns, and `Show older turns` loads them again.
If the page fails, tap `Cannot load older turns. Tap to retry.` to try again.
The app keeps the turns of the last 5 chats in memory only, so a chat that you open
again shows at once and then reads the changes. It opens at the end, or at its open
request, and the first read keeps it there. The turns go
away when the app stops, when the PC turns off message text or has no chat for the
session, and when the pairing is gone. After a rotation, the chat stays at the place
that you read. With an open request, it goes to the request. The
top bar shows the row title on up to 2 lines (`Chat` when it has none), the PC
name (with `CLI` when in a terminal or CLI) or member machine name and model label
when present, and a 1 dp divider at the bottom. For local rows the PC can open,
the `Open on PC` icon button (a monitor outline) shows the result in the chat. Touch and hold the
button or hover over it to show its label. TalkBack reads the top bar before
the messages.
Each turn uses 12 dp side insets, with no bubble: a label (`You`, also for a
phone send, `Peer · <name>`, or the session's app: `Claude`, `Codex`, `OpenCode`,
`Antigravity`, `Pi`, `MiniMax Code`, or `Assistant`) and the text as Markdown (headings, bold, italic,
strike, inline code and fenced code blocks with an 18 sp line height, lists, task
items, quotes, rules, and tables as a grid with a bold header, row dividers fainter than the turn divider,
column alignment, Markdown in cells, and horizontal scroll; an unclosed code block
runs to the end of the turn). Owner turns (`You`, also for a phone send) use
the accent color for their label and have a 2 dp accent rule along the leading
edge. Peer and assistant labels use the muted color. Chat prose uses monospace at 14 sp
with a 22 sp line height and no extra letter spacing. TalkBack can navigate to Markdown
headings. Code blocks over 24 lines show the first 10 and offer `Show all N
lines`. A wide block shows a scroll indicator below it. A wide table shows its
indicator above it. Link labels show as text and do not open. Images show as
their alt text, and HTML shows as text. The text can be selected and copied. A
turn that the PC cut ends with the muted line `The rest of this reply is on the PC.`,
which TalkBack reads with the turn.

Consecutive tool items collapse into one row (`N tool calls, M failed, K stopped`,
with zero counts omitted and only the failure count in the error color). Tap the
row to expand or collapse it. A collapsed row still shows its failed tool items under
it. A single tool item shows directly. A tool row is one
12 sp text with an 18 sp line height: the name in monospace, the status word, and the
description in the muted color. A running tool row shows an hourglass and `Running` in
the accent color. After a refresh failure, it shows `Last seen running` until a
successful refresh. A stopped tool shows `Stopped` in the muted color. The text shows up
to two lines at the full row width. If more text is available, tap the arrow at the end
of the row to expand or collapse it. This arrow and the arrow of a collapsed row are in
the same column. Sent attachments on a phone
turn show under `View these files on the PC.` with each file's name and size at 12 sp.

The text of the first read fades in. If the PC does not answer in 0.4 s, a loading sign
shows until the text or a request comes. An empty chat shows `No messages yet.` With `more: true` the top shows `Older
turns are not shown.` While you read older turns, a round down-arrow button
shows above the composer. TalkBack says `Jump to latest`. A new or changed
assistant or peer turn adds a small accent dot. TalkBack then says
`New reply · Jump to latest`. If you are at the end, new text scrolls into view in 200 ms.
A finger on the list stops this scroll. The list also stays at the end when the keyboard
opens or the composer grows. After `Sent.`, the list goes to the end so that the new
phone turn shows; a failed or refused send does not move it. A 404 `Route is not available.`
clears the turns and shows `Turn on Send message text to phones on the PC to see
the chat.`; a 404 `No chat for this session.` shows `This session has no chat to
show.`; another error on first load shows `Cannot load the chat. Retrying.`, and
from the first refresh failure after turns load it keeps the last turns and shows
`Showing the last loaded messages. Retrying. Check that ASB runs on the PC and
that the phone can reach it.` The composer shows `Cannot reach the PC. Sending may fail.`
You can still edit the draft.
A question with `kind: "next-step"` (a Claude Desktop Code next-step question) uses
the question card with its reply labels and Other (up to 4,000 characters), each
app action as a line `On the PC: <label>`, and the line
`The agent gets this as your reply. For risky steps it can still ask on the PC.`
With `live: false` the card shows only the question and its `unavailable` line
(default `Open the session on the PC to answer.`). A 409 or 429 reply shows the
PC's `error` text on the card.
While the PC sends `canMessage: true` for the row (hello `message`), the chat screen
has one rounded field at the bottom. It grows up to 6 lines. The empty field
shows `Write a message`, or `Write a message (not the answer)` while a question
is open. The round `Send` button on the right shows a send arrow. For `Retry`,
it shows a refresh icon. The keyboard stays open after `Send`. When the
screen shows the chat, the text shows at once as a phone turn and the field is empty, so
you can write the next message. `Send` waits until the PC answers. When the PC gives no
chat for the session, or message text is off, the text stays in the field until then. The turn from the PC
replaces the temporary turn when it arrives. If the send fails or the PC refuses
it, the temporary turn goes away and the text comes back to the field. If the
field already has a new text, both stay: the earlier message shows above the
field with its error, `Retry`, and a remove button. If the app changes to another
engine of the group while a chat is open, the text and the keyboard stay. `Send` and
`Retry` then go to the new engine, and the files upload there again. The send limit is
12,000 code points (4,000 for Antigravity CLI). At 90% of the limit, the field
shows a count, for example `10,800 / 12,000`. At the limit, the count adds
`· Limit reached` in the error color and TalkBack says `12,000 character limit reached`
once (with the applicable limit). Above the limit, the count uses the error color,
Send is disabled, and a notice shows the applicable limit, for example
`Shorten to 12,000 characters to send.` The field keeps
up to 20,000 code points. If an edit exceeds that limit, the composer shows
`Text was cut to 20,000 characters.` until the next edit. The count and the lines
under the field use 12 sp with an 18 sp line height (a failed or refused status
uses 13 sp). The send
status shows on its own line above the field:
Sending; `Sent.` (or `Sent. The session reads it while it works.` for a
working row, or `Sent. The session gets it when it is at its prompt.` for a
send-only Antigravity CLI row). A thin progress bar shows during the send. If the session has a chat, the app reads it again at once and after 2 s.

For a local agy session with Bridge `0.11.4` or later, a reported drop shows
`Not delivered` above the message field, with the time, reason, and a short preview. The screen
shows up to five notes for 24 hours, newest last. TalkBack reads each note as one item.

Failed and refused states show in the error color: `Delivery not confirmed. Retry
will not send a duplicate.` (or the PC's `error` text when the reply has one)
after a network error, a timeout, a 5xx, or a 409 `This message is being sent.`,
because the message can have arrived (Retry keeps the text and its message ID, so
the session gets it only once). The PC forgets a message ID after 10 minutes. Nine
minutes after the first attempt, the line changes to `Delivery not confirmed. Retry can
send it a second time.` The app sends no Retry before it shows this line. After a
not-confirmed reply the chat reads again at once and after 2 s. If a later chat read shows a phone turn with the same
text, from the time of the send or later, the composer shows `Sent.` and clears the
draft and its files without a new request; a not-live refusal (`Open the session on the PC to
send a message.`) shows `Not sent. Open the session on the PC, then tap Send
again.` If the PC can open the local row, `Open on PC` uses a solid accent fill
and `Send` uses an outline until the refusal clears. Another 400, 404, 409,
413, or 429 shows the PC's `error` text and keeps the draft. An edit makes a new
message ID. The send waits up to 35 s for the reply, above the PC's 25 s call to
another machine of the group. When the PC sets `files` in `hello` and the row has
`canAttach: true`, the `+` button inside the field on the left opens the `Attach`
menu. It shows `Up to 4 files, 10 MiB each` and the `Photo` and `File` pickers.
If the row starts to take files while the chat is open and `files` was not set, the app reads
`hello` once more. After a failed read it tries again when the chat reads start again.
A picked file uploads at once, one file at a time, and its chip shows the progress.
`Send` waits only for the files that are not complete. Remove a chip to stop its
upload. `Send` uploads a file again when its upload is more than 10 minutes old. The PC takes
files of any type. A picked file whose name has no extension gets the one of its type, if the phone knows it.

The field no longer shows a mention hint. Type `@` to open a list above the field
with a `Tap a session to insert · N matches` header and a
dismiss button. When more than 8 sessions match, the header reads, for example,
`Tap a session to insert · 8 of 12 matches, type more to narrow`. Back also closes it. The list shows 5 rows at a time (with the
keyboard open, 4 on a window at least 800 dp tall, else 3), with a scroll indicator
when more rows match (up to 8). The matching part of the title is semibold. Under
the title, each row shows the app, the member machine, and the row age as the session
cards show it (for example `Claude Desktop Code · 2h ago`). Scroll a row fully into view before you
can select it. Selecting a session inserts `@<title> (<reference>)` using
`compactReference` (`asb:<4 hex>/<8 base32>`) when present, else the full `reference`.

A row of another machine shows `Chat` (and the composer) only
when the PC sends `chat: true` for it. When `canMessage: false`, a local openable
`not-live` row shows `Open the session on the PC to send a message.` and an `Open
on PC` button. A non-openable `not-live` row shows `Read-only on the phone. Open
this session on <machine> to reply.` or uses `the PC` when the name is unknown.
`relay` shows `The ASB message relay is not running on the PC.` A turn with `fromPhone: true` shows on the user side as
`You`. Older records have an owner line first, which the app does not show.

The app keeps the message text and its files for each session when you go back or
turn the phone, until the message is sent. A send goes on when you leave the chat. If it
fails, the text, the error, and `Retry` show when you open the chat again. The
app keeps this in memory only. It is gone when the app stops, and when you
unpair the phone or the PC removes the pairing.

The Usage chart keeps 8 % headroom above the tallest bar on the round axis
steps. Its x labels are at even steps (24 hours: every 6 hours on the hour; 7
days: each day), and the axis labels get the room that their text needs. A tap
on a bar or its column shows the PC box above or beside the bar: the title,
Total, and the series from high to low. A horizontal drag over the plot moves the
box to the bar under the finger; a vertical drag scrolls the page. A current bucket that is still running has a lighter fill and says so far. TalkBack reads a summary
(`Usage over time, 24 hours. Highest: 14:00, $1.20.`) and reaches each bar
with its time and values, as the PC tooltip. The gateway also forwards the `mute` and
`unmute` row actions.

## Themes, views, and motion

The app is dark only and follows the PC theme. The dashboard `palette` field
gives the colors of the PC window: the Custom colors or the GNOME colors. The
app saves the last palette and uses it at start and while offline. Before the
first palette, it uses a dark fallback. Settings shows the theme source as
read-only text.

The app is fullscreen: the system bars hide, and a swipe from an edge shows
them for a moment. Settings > Appearance > **Use the camera area** is on by
default, so the app also draws under the camera hole. Turn it off to keep the
camera band clear.

The session cards use the desktop Compact and Comfortable views. Select the
view in Settings; the default is Comfortable. Compact rows are at least 48 dp
high for touch. At 100% zoom with normal text and phone font sizes, Comfortable
rows are 68 dp high. The provider, status marks, and corner badges scale with
the card text. In Comfortable, the
title takes 1 or 2 lines and the state line follows it, and a row with no title
shows `Untitled session`, as on the PC. The card corner shows the Read target,
the pin of a pinned row, the drawer glyph of a drawer row, and the armed **Mark
read when done** ring. A pinned Compact row with no mark shows a small pin in the
mark cell. Each corner control has a touch target of at least 48 dp, and
the folder and title lines end before the controls. The pin slot is at the end
and the Read slot left of it, so they keep their places. The marks are `?` for a
question or an approval, `!` for a failure, and a clock in the same disc for a
usage limit stop; TalkBack reads their meaning (`Needs your answer`, `Waiting for
approval`, `Failed`, `Usage limit`, `Done, unread`). Tap a corner control to use
it. The Read target shows a check mark at the tap; if the PC refuses, the old mark
comes back. The other controls are dim while an action of the row runs. Pin, Put in drawer, and **Mark read when done** are in the session
inspector.

A Working row has a small dot before `Working` that pulses (1.6 s) in the
Working color, and its working time updates each 30 s. The pulse runs only
while the list shows and the app is in view; with Android animations off, the
dot is still. TalkBack reads no change. While Offline, there is no dot and
`Working` has the caption color.

A Working row in multi-agent mode (ultracode in Claude Code, the effort `ultra` in
Codex) also has a thin line under its app icon, with a soft light that goes down in
the steps of the dot. Compact shows no line. TalkBack reads `Multi-agent mode is on`.

Settings > Appearance > **Pets** is Off by default. Select a pixel crab,
pigeon, or cat to carry each message from card to card, as on the PC. Pets and
message lights draw under the card text, so they never cover it. The stage
below the choices shows this motion. With animations off, an arrow
replaces each of the 2 app marks for 2 seconds.

Touch and hold a card to open the session inspector at that point. If the card
does not offer chat or messaging, a tap opens the same inspector. A card tap
never opens the session on the PC. The inspector shows
the provider, folder, title, and state, and an `Open on <machine>` button with
the app on a second line. Next are **Copy reference** and the controls for
**Unread**, **Mute**, **Pinned**, and **In the drawer**. A pinned row also shows
**Pin order** (**Earlier** and **Later**). A Working row also shows **Mark read
when done**. A control that the row does not
allow is dimmed, TalkBack says that it is disabled, and a line under it says
why (for example `ASB does not open CLI sessions.`). **Copy reference** copies `compactReference` (`asb:<4 hex>/<8 base32>`) when
present, else the full `asb:1/...` reference, and the button says `Copied` with a
check for a moment, as on the PC; when the PC has no reference for the row, the
button is dimmed with the reason.
The **Mute** row shows `Off`, `Until` with an end time, or `Always`. Tap it to
open the Mute page in the same popup. It offers `30 min`, `1 hour`, `8 hours`,
`1 day`, and `Always`. Timed choices show the end on a second line. **Unmute**
shows only while the row is muted. Select a time or **Unmute** to apply it and
return to the inspector. Back returns without a change. The card still shows
the muted bell and `Muted until 14:30` (or `Muted`) after the folder.
Turn on **In the drawer** to open **Put in drawer**. Select `1 hour`, `8 hours`,
`1 day`, or `Always`. Back returns without a change. The switch shows the end
time or `Always`. Turn it off to take the session out early. A Comfortable card
shows the time left beside a drawer mark. When the time ends, the PC returns
any attention that still applies. A request can then alert again.
The inspector stays open after a change. An action error shows as a caption
below the switches. Other messages show in the message pill over the panel.
On the main inspector page, Back or a tap outside closes the inspector.
Open or the row leaving the list also closes it.

After a good Open, `Opened on <PC>` shows in a small dark pill under the top
bar (and its band and chip row). All other messages and errors show in the same
pill; while the Offline band shows, the pill does not repeat its error, and while
the inspector is open, the pill shows over it. A tap closes it. The
inspector has a scrim behind it. It grows a little from the touch point as it
fades in (150 ms), and its buttons work at once. It fades out in 100 ms, and the
list takes a tap in that time.

The phone shows questions and approvals at the end of chat, above the message
field. Open the chat to see the current request. If a request arrives while
you read older turns, tap the down arrow to go to the request.
A tap on a Needs input notification opens the same chat from every screen of the app.
If that chat is open already, it goes to the request. An unsent message in another
chat stays. For rows that do not offer chat or messaging, the requests show in the
session inspector instead, and the tap opens it.

With **Send message text to phones** and **Answer questions from phones** on,
a question card shows each question, its options and their descriptions, and
an **Other** field when allowed. Some questions accept more than one choice.
**Send** on the card sends the answer. The separate **Message (not the answer)**
field sends a chat message. The answer button stays off until
all questions have an answer and the phone is online. Drafts of answers stay in memory,
including during refreshes, until a newer request replaces the card or you
close the chat.

In chat the answer result stays on the card, not in a list banner. A request
that clears stays closed with its result or closed line. A sent next-step card
goes away when its answer shows as a turn in the chat, or when the PC no longer has the
question. If the answer failed, the card stays. In the inspector,
`Answer sent`, `Answered on the PC`, or `Replaced by a newer request.` can show
in a list banner. `Answer sent` means the hook has the answer, not that Claude took it. A PC
answer at the same moment wins. The inspector card was checked on a real
phone (a test copy of the app) and with a desktop Code session. TalkBack has
not been checked on a device.

When the PC has an open Claude Code approval for the row (the PC switches
**Send message text to phones**, **Answer questions from phones**, and
**Approve requests from phones** on, and the hook from `asb agent claude-hook
install`), the phone shows an approval card. The card shows the title
(`Allow <tool>?`, or `Approve this plan?` for a plan) and the display lines that
the PC sends: for a tool the command, file, URL, or query, or for an MCP tool the
server name and the input key names; for a plan the plan text and `After
approval: Bypass permissions mode, if this session allows it`. The buttons: the
outlined deny button (`Deny`, or `Keep planning` for a plan) and the filled allow
button (`Allow once`, or `Approve plan`). When the app of the session can save the
approval, a third button allows always, with the label that the PC sends. The note field says `Note for the agent
(sent with Deny)` on a tool card and `Note for the agent (sent with Keep
planning)` on a plan card; the note goes only with a deny. The buttons arm one
second after the card comes into view. This wait starts again if the chat
scrolls to a request or the keyboard moves the card. A thin line above the buttons
fills during the wait (with animations off, there is no line). The phone gives one
short vibration when you allow, deny, or send an answer. After a decision, the
card shows `Sending`, then `Sent` or `Answered on the PC`.
`Approvals are off on the PC.` and `The PC did not take this answer.` stay on
the card. `Replaced by a newer request.` shows when a newer approval
replaced this one on the PC. The card and the decision stay in memory only.
After a decision from the inspector, the list can show `Allowed`, `Denied`,
`Plan approved`, or `Kept planning`.

A row with an open approval and an open question shows both cards, the approval
card first, and each posts its own answer (two answers of one row go out one
after the other, each once). The inspector closes after an answer only when the
row has no other live request; the notification title is `Waiting for approval`.
A row with one request keeps one card. While **Approve requests from phones** is
off, the PC sends no approval to the phone, and the question card stays
answerable.

The PC wins: when you answer on the PC, the card closes in place at the next
phone read with the line `This request is closed.` and the buttons off (at most
30 s). `Answered on the PC` shows only when you tap a button after the PC
answered (the engine then answers 409). If the engine stops during a wait, the
card shows `Offline` with the buttons off until the phone reaches the PC again,
then it closes with `This request is closed.` The alert and the `Waiting` state
come from the row's attention marks (`notify/Events.kt`), not the card data, so
the card can be in the row before the app shows Waiting and before it alerts. A
Claude Code permission dialog can cause an alert only after it stays open 10 s.
The phone alert was measured once: about 14 s after the dialog opened (the 10 s
rule plus one phone read), with the app in the background.
The app posts no alert while it is open on the screen. With no working row and
no new request in the last 60 s, the first card can be up to 30 s late.

Settings > Card marks explains each card mark.

The app turns with the phone. A window narrower than 600 dp shows one list. A
wider window, for example landscape, shows the desktop Column Flow: 240 dp
target columns, filled down and then across, with horizontal scrolling. After
a rotation, the first visible session stays in view. Filters, search, the view,
and open sheets stay the same.

The single list shows the first 50 rows. `Show more (50)` adds up to 50 more.
Column Flow shows all rows. Search checks every row the PC sends. While the
search has text, the list shows all matches without `Show more`. The PC omits
desktop-only fields and, by default, archived rows. The phone requests archived
rows (`?archived=1`) only when `Include archived` is on.

The top bar has a 1 dp line under it. In one list, it has two rows. The first
row is at least 48 dp high: the ASB disc, the connection text, Search, and
the ⋮ main menu. The second row has the Pending, Working, Drawer, and Filters pills,
so all four show in full on a 384 dp wide phone with two-digit counts. A pill
shows its count when it is 1 or more (`Pending 4`, spoken `Pending, 4
sessions`; at 0 it shows no number and is spoken `Pending, 0 sessions`): the rows that the pill shows when it is on with no other filter
on. The search and the other filters do not change the counts; only Include
archived does. TalkBack reads the Filters pill as `Filters, 2 on` while two
Filters sheet values are on. While Offline the counts are the last known ones, dimmed on the unselected pills; a selected pill keeps its count in the label color, as on the PC. A
filled dot on the disc shows Live (success color); a hollow ring shows Offline
(muted color). Tap or hold the disc to open a menu with the connection text,
`Last update 12m ago`, and Refresh (Retry while Offline). Pull the list down to refresh. Search
replaces the first row with a search field. The field stays open while it has
a query. In Column Flow, the top bar is one row, at least 48 dp high: the disc,
the connection text, a search field, the pills, and the main menu. With large text,
the rows, the pills, and the search field get taller. Pull to refresh does not
work in Column Flow, so use Refresh in the disc menu. The pills scroll sideways
and fade at the end when more pills are there.

When a filter is on, a chip row under the top bar shows one chip for each
Filters sheet value: each chosen state, the app, and Include archived. A value
that a pill sets (Pending, Working, Drawer) has no chip, because its pill shows it.
A chip is a button: a tap on `Remove filter: Idle` removes that filter; the last chip, `Clear filters`, removes all of them and keeps the
search. As Esc and × on the board, Close search clears the search and all
filters. Back with an open search or a filter on clears them first; the next
Back leaves the screen.

While the app is Offline, a band under the top bar says `Offline · last update
12m ago` (only `Offline` before the first good read) and `No alerts until the
PC answers.`, with a Retry button that does what Refresh does. The age moves
each minute. TalkBack reads `Offline. No alerts until the PC answers.` once
when the band shows, and does not read the age again when it changes. A session on a group
machine that is not reachable shows Unknown, and its card description and
inspector say why (`travel-laptop is not reachable.`), as the board tooltip
and row panel.

Over the Pending rows of the list (Comfortable and Compact), a small header
says `Pending`; the Pending pill has the count. While a search is set, a row that matches only by its
folder path shows that path (with `~` for a usual home folder, cut in the
middle when it is long) in place of the project name. An empty list says `No
sessions on studio-pc.` with a Refresh button (while Offline, no Refresh: the band's Retry is the action); no result says `No matching
sessions` with a `Clear search and filters` button. When
the PC removed the phone, the screen says `studio-pc removed this phone.`, how
to make a new pairing link on the PC, and `Pair again`.

When the order changes, the cards that keep their order slide to their new
places with a critically damped spring of about 350 ms. A card that moves
between them, or a new card, shows at its final place at once, and the sliding
cards go under it. Removed cards go at once. A press shows the palette
highlight. The first list, a view change, a new column layout, and a search or
filter change show at once, with no motion.
When Android animations are off, all motion is instant.

The app has its own QR scanner and uses no Google Play services. Scan QR code
asks for the camera permission the first time. The scanner shows the back
camera with CameraX and reads the code with ZXing on the phone. It uses the
same review as a pasted link, so the Check the PC screen opens next. If the user
denies the camera, or the camera cannot open (for example a device policy turns
it off), the screen says to paste the link. If another app uses the camera, the
scanner waits for it. The camera is used only while the scanner is open. Frames are not saved
or sent. The camera is not required to install the app. The
`asb://pair` intent filter lets the phone camera open the pairing link in ASB.
A small activity with no window takes the link and gives it to the open app,
like a notification tap does. A tap on the launcher icon keeps a permission
dialog or a settings page that is open over the app.

## Requirements

- JDK 21. The build uses Java and Kotlin target 17.
- Android command-line tools in `$HOME/Android/Sdk/cmdline-tools/latest`.
- Android SDK platform 37.1 and Build Tools 37.0.0.
- The existing `/usr/local/bin/adb` for device checks. Do not install another
  platform-tools package for this setup.

On Debian, the user installs the JDK:

```bash
sudo apt install openjdk-21-jdk-headless
```

For a new command-line tools installation, use the
[pinned Linux archive](https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip).
Keep any existing SDK installation. Run these commands only when the `latest`
folder and the temporary `cmdline-tools` folder do not exist:

```bash
mkdir -p ~/Android/Sdk/cmdline-tools /tmp/asb-android-dl
curl -fL -o /tmp/asb-android-dl/cmdline-tools.zip https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip
unzip -q /tmp/asb-android-dl/cmdline-tools.zip -d /tmp/asb-android-dl
mv /tmp/asb-android-dl/cmdline-tools ~/Android/Sdk/cmdline-tools/latest
```

The user must read and accept the SDK licenses:

```bash
~/Android/Sdk/cmdline-tools/latest/bin/sdkmanager --sdk_root="$HOME/Android/Sdk" --licenses
```

After license acceptance, install the two SDK packages:

```bash
~/Android/Sdk/cmdline-tools/latest/bin/sdkmanager --sdk_root="$HOME/Android/Sdk" "platforms;android-37.1" "build-tools;37.0.0"
```

Create `android/local.properties` with the local SDK path. This file is ignored:

```properties
sdk.dir=/home/<user>/Android/Sdk
```

## Build and device check

From `android/`:

```bash
./gradlew --no-daemon -Pandroid.builder.sdkDownload=false assembleDebug
./gradlew --no-daemon -Pandroid.builder.sdkDownload=false testDebugUnitTest
./gradlew --no-daemon -Pandroid.builder.sdkDownload=false lint
/usr/local/bin/adb -s <serial> install -r app/build/outputs/apk/debug/app-debug.apk
/usr/local/bin/adb -s <serial> shell am start -n io.github.jamir_boop.asb/local.asb.companion.MainActivity
```

Use the debug build for development. Install the release build on the phone
for daily use:

```bash
./gradlew --no-daemon -Pandroid.builder.sdkDownload=false assembleRelease
/usr/local/bin/adb -s <serial> install -r app/build/outputs/apk/release/app-release.apk
```

Open the app and use it (scroll the list) for about one minute. Then compile
the app with its profile:

```bash
/usr/local/bin/adb -s <serial> shell cmd package compile -m speed-profile -f io.github.jamir_boop.asb
```

The debug build is much slower. The measured 99th-percentile frame time was
125 ms for the debug build and 10 ms for the release build with the compiled
profile. The release build uses R8 without resource shrinking, because the
notification sounds are found by name.

Without `keystore.properties`, the release build is signed with the debug key
of the PC that builds it. Thus it installs over the debug build from the same
PC and keeps the pairing. An APK with a different key (another PC, the release
key, or F-Droid) does not install over it: uninstall the app and pair again.

The debug APK is `app/build/outputs/apk/debug/app-debug.apk`. The app ID is
`io.github.jamir_boop.asb`, version name is `0.1.0`, and version code is `1`.
The Kotlin package and the namespace stay `local.asb.companion`.
Before this ID, the app ID was `local.asb.companion`. The new ID installs as a
new app beside the old one. Pair the new app again, then uninstall the old one.

The build turns off the AGP dependency metadata (`dependenciesInfo`), so the
APK has no dependency block that only Google can read.

The minimum SDK is 29. The compile SDK is 37.1. The target SDK stays at 36.

AGP can print `WARNING: platform-tools package is not installed.` with this
setup. The APK build works without that package. Use the external `adb`
commands above for the device check.

## Release signing

The release key is a file that you make yourself, outside git. Make it once:

```bash
keytool -genkeypair -v -keystore ~/keys/asb-release.jks -alias asb \
  -keyalg RSA -keysize 4096 -validity 10000
```

Create `android/keystore.properties` (git ignores it). `storeFile` is
relative to `android/`, or an absolute path:

```properties
storeFile=/home/<user>/keys/asb-release.jks
storePassword=<store password>
keyAlias=asb
keyPassword=<key password>
```

When this file exists, `assembleRelease` signs with that key. Without it, the
debug key signs the release build. Back up the key and its passwords offline.
Without the key, you cannot publish updates of the app.

Check the signed APK. The DN must not be `CN=Android Debug`:

```bash
~/Android/Sdk/build-tools/37.0.0/apksigner verify --print-certs app/build/outputs/apk/release/app-release.apk
```

## Release

Android releases have their own tags, `android-v<versionName>` (for example
`android-v0.1.0`). The desktop tags stay `v<version>`.

Start the release APK once on a device (or install a `.look` test copy) before you install or publish it.
R8 shrinks only the release build, and the unit tests do not see what it removes.
The app keeps its own R8 rules in `app/proguard-rules.pro`.

`assembleRelease` runs `verifyReleaseConstructors`, which fails if R8 removes a constructor that Room, the manifest, or `androidx.startup` needs.

1. Increase `versionCode` and set `versionName` in `app/build.gradle.kts`.
   Keep them as literals: F-Droid reads them with a regular expression.
2. Add `app/fastlane/metadata/android/en-US/changelogs/<versionCode>.txt`
   (at most 500 characters).
3. Merge to `main`.
4. Tag that `main` commit `android-vX.Y.Z` and push the tag.
5. Build the signed release APK with `assembleRelease` and check it with
   `apksigner`.
6. Attach `app-release.apk` to the GitHub release of the tag.

The store text and the icon for F-Droid are in
`app/fastlane/metadata/android/en-US/`.

## F-Droid

This is the draft recipe for `metadata/io.github.jamir_boop.asb.yml` in
fdroiddata. F-Droid builds the APK from source and signs it with its own key.
It removes the `signingConfig` line of the release build first, so keep that
line in its one-token form. In `commit`, put the full hash of the
`android-v0.1.0` tag commit (`git rev-parse 'android-v0.1.0^{commit}'`).
The root `package.json` has no lock file, so the recipe tells the scanner to
ignore it.

```yaml
Categories:
  - Development
License: MIT
AuthorName: jamir-boop
SourceCode: https://github.com/Jamir-boop/ASB
IssueTracker: https://github.com/Jamir-boop/ASB/issues
Changelog: https://github.com/Jamir-boop/ASB/blob/HEAD/CHANGELOG.md

RepoType: git
Repo: https://github.com/Jamir-boop/ASB.git

Builds:
  - versionName: 0.1.0
    versionCode: 1
    commit: <full hash of the android-v0.1.0 tag commit>
    subdir: android/app
    gradle:
      - yes
    scanignore:
      - package.json

AutoUpdateMode: Version
UpdateCheckMode: Tags ^android-v.*$
CurrentVersion: 0.1.0
CurrentVersionCode: 1
```

## Build versions

| Component | Version |
| --- | --- |
| Gradle | 9.4.1 |
| Android Gradle plugin | 9.2.1 |
| Kotlin (AGP built-in Kotlin) and Kotlin plugins | 2.2.10 |
| Compose BOM | 2026.12.00 |
| Material 3 | 1.5.0 |
| Compile SDK | 37.1 |
| Activity Compose | 1.10.1 |
| SDK Build Tools | 37.0.0 |

The build requests Lifecycle 2.9.2 and WorkManager 2.10.2. The release build
resolves Lifecycle 2.10.0. The QR scanner uses
CameraX 1.6.2 (`camera-camera2`, `camera-lifecycle`, and `camera-view`) and
ZXing core 3.5.3. Both are Apache-2.0.
Networking and tests use OkHttp 4.12.0, kotlinx.serialization 1.9.0,
kotlinx.coroutines 1.10.2, and JUnit 4.13.2.

The JVM tests use a real pinned TLS connection to MockWebServer. They cover
certificate rejection, bearer handling, revocation, ETags, JSON defaults and
long timestamps, path encoding, error handling, and cancellation while a
response body is still arriving. Pairing parser tests reject duplicate,
unknown, incomplete, malformed, and ambiguous fields.
Endpoint tests use two MockWebServers with one certificate. They cover version
1 and 2 links, the kind order, the read fallback, the pairing fallback, no second
send of an action, the network change reset, and the hello address update.
Session tests check that a network change wakes the offline poll at once,
retries after 3 seconds, and reads hello after the next good dashboard.
Retained-flow tests cover ViewModelStore recreation, Back cancellation,
unpair/re-pair, responses from an old flow, and a new link while a request
runs. Link tests check that only a VIEW intent with an `asb://pair` URI starts
a review. Scanner tests decode a QR code made with ZXing, also with padded
rows, and check that the scanner state closes on a result, Back, and unpair.
Compose UI tests run on Robolectric 4.18.1 and render the real ChatScreen: the
composer's Send state and message body, an `@` mention pick, and an open tool run.

JDK 21 runs Gradle. The build does not request or download a JDK 17 toolchain.

The wrapper checks each new Gradle 9.4.1 download against the
[official SHA-256](https://services.gradle.org/distributions/gradle-9.4.1-bin.zip.sha256)
before execution. The checksum is in
`gradle/wrapper/gradle-wrapper.properties`:

```text
2ab2958f2a1e51120c326cad6f385153bb11ee93b3c216c5fccebfdfbb7ec6cb
```

## Assets

The launcher uses the approved Palatine disc from
`assets/icons/local.asb.AgentSwitchBoard.svg`. GdkPixbuf (with the installed
librsvg SVG loader) renders the unchanged source to the 432 × 432 RGBA file
`app/src/main/res/drawable-nodpi/ic_launcher_disc.png`. This keeps its masks,
gradients, and screen blending. The foreground XML adds a 21 dp inset to keep
the disc within the adaptive icon's safe area. The notification icon uses
monochrome geometry from the same approved source. The view-only card glyphs
`ic_machine.xml` and `ic_terminal.xml` use the paths of
`assets/icons/asb-machine-symbolic.svg` and `asb-terminal-symbolic.svg`, which
were drawn for ASB with no outside source. The app includes the
repository's MIT license in `app/src/main/assets/licenses/asb-LICENSE.txt`.

## Third-party assets

The Codex and Claude marks are the ASB desktop marks from `assets/icons/`
(Simple Icons, CC0). Brand rights remain with their owners.

Notification sounds use audio from opencode. `staplebops-02.mp3` (Approvals) is unchanged from
commit `fe87944b6ae85422db64c751b6d6ee488b0d7f1c` under
`packages/ui/src/assets/audio/`; `opencode_staplebops_04.mp3` (Questions) is
encoded from opencode `staplebops-04.wav` at original loudness.
The source is MIT, Copyright (c) 2025 opencode. The app includes the exact
license in `app/src/main/assets/licenses/opencode-LICENSE.txt`.
The user can change each channel's sound in Android notification settings.
