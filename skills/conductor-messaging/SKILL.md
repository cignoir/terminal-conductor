---
name: conductor-messaging
description: Send and receive queued messages between AI sessions running inside Terminal Conductor by session/project name. Use whenever asked to contact, notify, report to, or check messages from another project or team session on Terminal Conductor.
---

# Terminal Conductor Session Messaging

Terminal Conductor provides built-in session-to-session messaging across panes (Claude Code, Codex CLI, and Antigravity CLI) without hardcoded IPs, tokens, or `paneId`s.

## Core Rules

1. **Always address peers by session (project) name** (e.g. `claire203-art`, `kuraneon-astra`, `kotodama`, `koromo`), not by raw UUID `paneId`. If unsure of the exact name, call `list_sessions` first.
2. **Pass `from` when your own session is not auto-detected**: If `list_sessions` shows `"self": null` (which can happen when an agent runs its MCP server inside a shared background host), pass `"from": "<your-project-name>"` explicitly in `send_message`.
3. **Check `deliveryState` when sending**:
   - `"delivering"` — Recipient is `idle`/`done` and free; the message is being injected immediately.
   - `"queued_busy"` — Recipient is currently `working` or locked; the message is queued and will be injected automatically as soon as the turn finishes.
   - `"queued_no_session"` — **Recipient project currently has NO running AI session (`recipientStatus: "offline"`).** The message is safely stored in that project's persistent inbox and will be delivered automatically when a session starts, **but no immediate reply will arrive.** Do NOT block waiting for a reply; proceed with provisional work or inform the supervisor/monitor if a session needs to be started urgently.
4. **Acknowledge incoming messages**: Messages delivered to your prompt begin with a header line:
   ```text
   [Conductor Message | from: <sender-session> | id: msg_xxxxxxxxxxxx]
   <message body>
   ```
   After reading and handling an incoming message, mark it as read (`acked`) using `ack_message` with that `id`.

## Queueing, Retention & Delivery Specification

- **Project-level persistent inbox**: Every project registered in Terminal Conductor has an inbox stored in `messages.json` (survives Conductor restarts and project recreation under the same name).
- **Startup & idle FIFO auto-delivery**: When the target project's AI session starts (or finishes a turn) and reaches `idle` or `done` with its input lock free, queued messages are automatically injected + submitted in FIFO order, **one message per turn**.
- **Duplicate-injection skip on `ack`**: If multiple messages are queued and you inspect & `ack_message` an still-`queued` message via `check_messages` during your turn, its status transitions directly `queued -> acked` and Terminal Conductor skips auto-typing it again on the next turn.
- **Retention period (7-day TTL) & queue cap (50 per project)**:
  - Undelivered (`queued`) messages remain eligible for automatic push delivery for **7 days**.
  - `queued` messages older than 7 days transition to **`expired`**: automatic prompt injection is stopped (preventing stale instructions from auto-executing weeks later), while their full text remains readable via `check_messages` (`status: "expired"` or `"all"`).
  - Up to **50** undelivered (`queued`) messages are held per target project; exceeding 50 returns `"error": "queue_full"` without dropping existing queued messages.

## Preferred Interface: `terminal-conductor` MCP Tools

- **`list_sessions`** — Lists all registered projects, `open` state, active `ai` (`claude` / `codex` / `agy`), `status` (`idle` / `working` / `done` / `needs_permission` / `offline`), `queuedMessages`, `unreadMessages`, and `"isSelf": true`.
- **`send_message`** — `{ "to": "<session-name>", "text": "<message>", "from": "<optional-your-name>" }`
  - Returns `message`, `deliveryState` (`delivering` | `queued_busy` | `queued_no_session`), `notice`, `recipientStatus`, and `queuedCount`.
- **`ack_message`** — `{ "id": "msg_xxxxxxxxxxxx" }` (or `{ "all": true }` to mark all `delivered` messages to your session as read).
- **`check_messages`** —
  - Check unread messages to you: `{}` (defaults to `status: "unread"`).
  - Filter by `status`: `"unread"` | `"queued"` | `"delivered"` | `"acked"` | `"expired"` | `"all"`.
  - Check delivery/read/expired status of messages you sent: `{ "sent_by_me": true }`.
- **`get_message`** — `{ "id": "msg_xxxxxxxxxxxx" }` to check whether a specific message is `queued`, `delivered`, `acked`, or `expired`.

## Fallback Interface: `tc-msg` CLI (Inside Any Conductor Pane)

Every shell spawned by Terminal Conductor defines `tc-msg`:

```powershell
tc-msg sessions
tc-msg send koromo "照会事項です。確認お願いします。" --from runar2
@"
複数行の本文
"@ | tc-msg send kuraneon-astra --stdin
tc-msg inbox
tc-msg inbox --status expired
tc-msg sent
tc-msg get msg_xxxxxxxxxxxx
tc-msg ack msg_xxxxxxxxxxxx
```
