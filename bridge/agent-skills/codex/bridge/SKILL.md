---
name: bridge
description: Use for asb: session references, messages to Claude Code or Codex sessions, and messages to Claude Duet or other connector accounts.
---

# ASB Bridge for Codex

1. Call `list_sessions` (use `nameContains` when you know part of the name), then `send_message`. If the user gives a session reference (`asb:<m>/<h>` or `asb:1/...`), use it as `reference`. Copy it as it is. Never take the UUID out of it.
2. Do not put a `uds:` socket path in the text. Put long text in a file, and send the path.
3. `socket-written`, `accepted`, `started`, and `steered` are transport steps, not answers. A missing receipt is not a failure. Do not send again because of it. After an `unknown` outcome, call `status`. Do not send again by name, by `sessionId`, or by another route, unless the user tells you to: it can arrive two times. A message to a `Phone` row gives `recorded` (the phone reads no frames).
4. If a peer is not in the list or is not live, it is not running or not open. With its reference, run `asb agent open-session <reference> --wait 20`; after a `live:` line, send to it. Else ask the user. Do not say that it ended.
5. Before two agents edit one repository, agree which agent owns which files. The bridge has no locks.
6. Never send a secret, a credential, or an `.env` value to another agent.
7. To message Claude Duet or another AI account that is paired with the ASB connector (not a session on this PC), run `asb connector send --name <label> --from "<your session name>" "<text>"`. `asb connector list` shows the labels; the first account is `default`. Give `-` as the text to read it from stdin. The account gets the message only when it calls its `inbox` tool: there is no receipt and no reply here. Do not send again.
