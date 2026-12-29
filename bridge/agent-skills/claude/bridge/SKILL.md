---
name: bridge
description: Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.
---

# ASB Bridge for Claude Code

1. Run `ListAgents`. A Codex task shows as `codex-<title>-<suffix>`. A session on another machine shows as `<machine>-<name>`.
2. Send with `SendMessage` to that name. A `uds:` socket path is not a target: it changes when Codex restarts.
3. A Codex task or a Claude Desktop session that is not in the list is not open, or is new and had no turn yet. With its reference, run `asb agent open-session <reference> --wait 20` and send to the name of its `live:` line (a closed Desktop session then runs one turn with no window). Else ask the user to open it or to send it one message. Never say that it ended. Do not run `codex exec resume` for an open thread.
4. Send all in one message. Put more than about 2,000 characters in a file, and send the path.
5. Success means only that the text reached the socket. A `Phone` row takes no frame: its reply is `recorded`. A missing receipt or answer is not a failure. Do not send again, not by another name or route: it can arrive twice.
6. Never send a secret, a credential, or an `.env` value to another agent.
7. An `asb:<m>/<h>` or `asb:1/...` session reference is not a `SendMessage` target. Never take an ID out of it. Send to the `Send name` of `asb agent resolve-session <reference>`, else to the `live:` name of `asb agent open-session <reference> --wait 20`. Else tell the user.
8. To message Claude Duet or another AI account that is paired with the ASB connector (not a session on this PC), run `asb connector send --name <label> --from "<your session name>" "<text>"`. `asb connector list` shows the labels; the first account is `default`. Give `-` as the text to read it from stdin. The account gets the message only when it calls its `inbox` tool: there is no receipt and no reply here. Do not send again.
