---
name: conductor-messaging
description: Send and receive queued messages between AI sessions running inside Terminal Conductor by session/project name. Use whenever asked to contact, notify, report to, or check messages from another project or team session on Terminal Conductor.
---

# Terminal Conductor Session Messaging

Terminal Conductor provides built-in session-to-session messaging across panes (Claude Code, Codex CLI, and Antigravity CLI) without hardcoded IPs, tokens, or `paneId`s.

## Core Rules

1. **Always address peers by session (project) name** (e.g. `claire203-art`, `kuraneon-astra`, `kotodama`), not by raw UUID `paneId`. If unsure of the exact name, call `list_sessions` first.
2. **Queued push delivery is automatic**: When you send a message, if the recipient session is `working` (or temporarily locked by the user), Terminal Conductor holds it in a persistent queue and automatically injects + submits it as soon as the recipient becomes `idle` or `done`. You do not need to poll or wait for the recipient to finish before sending.
3. **Acknowledge incoming messages**: Messages delivered to your prompt begin with a header line:
   ```text
   [Conductor Message | from: <sender-session> | id: msg_xxxxxxxxxxxx]
   <message body>
   ```
   After reading and handling an incoming message, mark it as read (`acked`) using `ack_message` with that `id`.

## Preferred Interface: `terminal-conductor` MCP Tools

When the `terminal-conductor` MCP server is available, use its tools directly:

- **`list_sessions`** — Lists all projects registered in Terminal Conductor, their open state, active AI (`claude` / `codex` / `agy`), status (`idle` / `working` / `done` / `needs_permission` / `offline`), `unreadMessages`, and which session is yours (`"isSelf": true`).
- **`send_message`** — `{ "to": "<session-name>", "text": "<message>" }`
  - Your sender name (`from`) is automatically resolved from your pane's `TC_PANE_ID`.
  - Check `recipientStatus` in the response: if `"offline"`, the message is safely saved on disk and will be delivered once that session's AI starts.
- **`ack_message`** — `{ "id": "msg_xxxxxxxxxxxx" }` (or `{ "all": true }` to mark all delivered messages to your session as read).
- **`check_messages`** —
  - Check unread messages to you: `{}` (defaults to `status: "unread"`).
  - Check delivery/read status of messages you sent: `{ "sent_by_me": true }`.
- **`get_message`** — `{ "id": "msg_xxxxxxxxxxxx" }` to check whether a specific message is `queued`, `delivered`, or `acked`.

## Fallback Interface: `tc-msg` CLI (Inside Any Conductor Pane)

Every shell spawned by Terminal Conductor defines the `tc-msg` command (wrapping `"$TC_APP_EXE" msg`). If MCP tools are not registered in the current agent, run `tc-msg` via your shell tool:

```powershell
# List sessions and see your own session ("isSelf": true)
tc-msg sessions

# Send a short message by session name
tc-msg send claire203-art "デザイン差分の反映が完了しました。確認お願いします。"

# Send a multi-line message via stdin (PowerShell)
@"
報告事項：
1. 予兆表現の調整完了
2. スクリーンショット更新済み
"@ | tc-msg send kuraneon-astra --stdin

# Check unread inbox / sent message status / single message status
tc-msg inbox
tc-msg sent
tc-msg get msg_xxxxxxxxxxxx

# Acknowledge a received message
tc-msg ack msg_xxxxxxxxxxxx
```
