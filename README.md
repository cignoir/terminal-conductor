# Terminal Conductor

<img src="src-tauri/icons/128x128@2x.png" width="96" align="right" alt="">

English | [日本語](README.ja.md)

A Windows terminal app for people who run [Claude Code](https://code.claude.com/docs/en/overview) in dozens of projects at once.

## Features

- **Two panes per project**: one for your AI CLI on top, one for commands below (cmd or PowerShell). Both are plain shells; nothing starts an AI on its own unless you turn that on. The bottom pane can start in a different folder from the project's, set in the project's edit dialog.
- **Everything comes back after a restart**: open projects and split sizes are remembered. If a pane had a Claude Code conversation, it offers a **Resume** button that runs `claude --resume <session id>` (or turn on automatic start in Settings to resume without the click).
- **Status at a glance**: the sidebar shows whether the AI in each project is working, needs permission, is done, or hit an error — for Claude Code, Codex CLI and Antigravity CLI. Background projects that need you also raise a Windows notification.
- **Never wonder "what was this project again?"**: each project shows a one-line description, tags, Claude's last reply, the git branch and pending changes, and when it was last active. Claude can write a summary from the README and git log. Press Ctrl+K to search.
- **Bring your current conversations along**: a new project offers to continue the folder's latest Claude Code conversation with `claude --continue` (exit Claude in your other terminal first).
- **Find where a conversation happened**: Ctrl+Shift+F searches your past conversations with Claude Code, Codex CLI and Antigravity CLI (`agy`) by words, file names, errors or folder, then opens that folder and resumes the conversation. Off until you turn it on; see [Conversation search](#conversation-search).
- **See the media Claude mentions**: when Claude's reply in the top pane names an image, video, audio or HTML file (a screenshot it took, a chart it drew, a sound it rendered, a report page), it appears in a panel on the right. Click it to zoom, to play a video or audio, or to open an HTML file in the browser. The panel is closed until you open it (Ctrl+Shift+I); see [Media](#media).
- **Notes per project**: the same panel has a Notes tab (Ctrl+Shift+M) for jotting down what's going on and what's next in each project. Notes are saved as you type, in `notes.json` next to the other settings.
- **Remote control over Tailscale** (off by default): another program on your tailnet can type into the AI in the panes you allow, read its screen and wait for its reply, while you can take a pane back at any time; see [Remote control](#remote-control).
- **English and Japanese UI**: follows the Windows display language by default; switch in Settings.
- **Automatic updates** from GitHub Releases. Download from Settings; the update is installed the next time you quit the app (or restart and update right away).
- **Close button asks first**: the window's × asks whether to quit or minimize to the notification area, where every pane keeps running; click the tray icon to bring the window back. Settings can make it always minimize or always quit.

## Install

Download `terminal-conductor_<version>_x64-setup.exe` from [Releases](https://github.com/cignoir/terminal-conductor/releases/latest) and run it. It installs for the current user and needs no administrator rights.

- The installer is not Authenticode-signed, so SmartScreen may warn on first run. Choose "More info" → "Run anyway".
- Updates are signed with the Tauri updater key, and the app only applies updates whose signature verifies.

### Requirements

- Windows 10 1809 or later (for ConPTY). Tested on Windows 11.
- [Claude Code](https://code.claude.com/docs/en/overview) with `claude` on your PATH. Tested with Claude Code 2.1.322.

## How it works with Claude Code

- Status comes from Claude Code [hooks](https://code.claude.com/docs/en/hooks). The app passes its hook settings each time it starts Claude, with `claude --settings <app data folder>\tc-hooks.json`. **Your `~/.claude/settings.json` is never modified**, and your own hooks keep working.
- Each pane's shell gets a `claude` alias that adds `--settings` (a doskey macro in cmd, a function in PowerShell), so typing `claude` yourself is tracked in either pane.
- **Codex CLI and Antigravity CLI** report their state to the terminal with OSC 7501 (`ESC ] 7501 ; state=working:app=codex BEL`); the app reads it from the pane's output without modifying `~/.codex/config.toml` or Antigravity's settings. If you register local LLM endpoints in Settings, Terminal Conductor writes separate Codex profile files (`~/.codex/<id>.config.toml`) only for those ids, and refuses to overwrite any file it did not create. Panes set `AGY_CLI_OSC7501=on` because Antigravity CLI only sends it to terminals it recognizes. The Resume bar supports Claude Code, Codex CLI (including local endpoints) and Antigravity CLI.
- Hooks report the event name, session id, Claude's last reply and similar fields. They reach the app through a named pipe that only your user can write to, and are stored only in the app's data folder. Nothing is sent anywhere.
- The only network traffic is the update check (GitHub) and, when you press the button, summary generation via `claude -p` (Claude Code's own traffic).

## Conversation search

Press Ctrl+Shift+F (or "Conversations" in the sidebar) to search past AI conversations across tools and jump back into them.

| Tool | Reads | Searches | Resumes with |
|---|---|---|---|
| Claude Code | `~/.claude/projects/*/*.jsonl` | Your messages and Claude's replies | `claude --resume <id>` |
| Codex CLI | `~/.codex/sessions/**/rollout-*.jsonl[.zst]` | Your messages and Codex's replies | `codex resume <id>` |
| Antigravity CLI | `~/.gemini/antigravity-cli/conversation_summaries.db` | Title and preview | `agy --conversation <id>` |

Privacy and security:

- It is **off by default**. The first time you open it, it explains what it does and asks before building anything.
- To search quickly it keeps an index with a **copy of the conversation text** (not tool output). Anything you pasted into a conversation, such as keys or passwords, is in that copy too.
- The index is `%LOCALAPPDATA%\io.github.cignoir.terminal-conductor\history.db`, in the local (non-roaming) profile so it doesn't follow roaming profiles to a server. It is never sent anywhere. Deleted conversations are removed from it with SQLite `secure_delete`.
- Settings has **Delete index**, which removes the file. Your original conversation files are never modified; the Antigravity database is opened read-only.
- The resume command is typed into the top pane only when the conversation id is a plain id (letters, digits, `-`, `_`). If the pane was already running something, the app asks first and otherwise copies the command instead.

## Media

Press Ctrl+Shift+I (or the images button in the project header) to open the panel on the right. It lists the image, video, audio and HTML files that Claude mentioned in the top pane, newest first; the button shows a count while the panel is closed. Files that another CLI (for example agy) links in either pane are listed too.

- Only Claude's own output counts: the text of its replies and the file paths it passes to tools. Your messages and tool output (for example a directory listing) are ignored. The app reads the current session's transcript under `~/.claude/projects` for this, whether or not conversation search is on.
- For other CLIs, the panel picks up the `file://` links they put on the files they mention. A CLI that prints a path without a link isn't covered. A file you removed from the list stays removed even if the CLI shows its link again.
- Absolute paths (spaces are fine), paths relative to the folder Claude is working in, `~\…`, `/c/…` and `file:///C:/…` are recognized. Network paths (`\\server\share\…`) and files on network drives are never opened.
- Images: png, jpg, gif, webp, bmp, ico, avif and svg, up to 50 MB. Videos: mp4, m4v, webm, mov, mkv and ogv; what plays depends on the codecs the system's WebView2 supports (H.264 and VP9 do). Audio: mp3, wav, flac, ogg, oga, opus, m4a and aac. HTML: html and htm, shown with an icon and opened in your default browser when clicked (never displayed inside the app).
- Point at a thumbnail to outline where its file name appears in the visible part of the top pane.
- Click a thumbnail to view it. Scroll to zoom, drag to pan, double-click or press 0 / 1 to switch between fit and 100%, ← / → for the previous and next. Click the image or the background (without dragging), the × button at the top right, or press Esc to close. Right-click for open in the default app, show in Explorer, copy path, copy image and remove from the list.
- The files are read where they are and never copied. The list is kept in memory; after a restart it is rebuilt from the pane's last session when you open the panel.

## Remote control

Another program on your Tailscale network (for example an assistant running on another PC) can type into the AI in a pane, read its screen and wait for its reply. It is off until you turn it on in Settings, and only reaches panes you allow.

1. Install Tailscale on this PC and sign in.
2. In Settings → Remote control, press **Make a token** and copy it to the client. It is shown once; only a hash is kept.
3. Turn on **Accept remote control over Tailscale**. The app listens on this PC's Tailscale address only (`tailscale ip -4`), port 47821 by default. If Windows asks whether to allow the app through the firewall, allow it for private networks.
4. In the Remote tab of the side panel, check the panes the client may operate.

What the client can and can't do:

- Every request needs `Authorization: Bearer <token>` and must come from a Tailscale address (100.64.0.0/10 or fd7a:115c:a1e0::/48), or from one of the machines listed in Settings. Requests with an `Origin` header (from a web page) are refused.
- A pane can be operated only while Claude Code or agy runs in it. When the AI exits, the client's hold ends, so it never types into the plain shell.
- Before typing, the client takes the pane's lock (`POST /sessions/{id}/lock`) and gets a lease for 60 seconds, renewed by heartbeat or input. While the client holds a pane, an overlay covers it and your keys and clicks don't reach it; press **Take over** on the overlay to get it at once. After that the client can't take it again until you press **Done — free the pane**. When either side lets go (the client releases its lock or the lease runs out, or you press Done), the pane is free again: you can type, and the client can take it. Moving the mouse over the pane never counts as typing (programs that track the mouse get a report for every move). Having typed in the last 30 seconds also keeps the client out, and so does text left unsent in the prompt, for up to 2 minutes after your last key (Esc, Ctrl+C or Ctrl+U ends that at once).
- Text and keys are accepted while the AI waits for a prompt and while it works; Claude Code and agy queue what arrives during work and send it next, and Esc interrupts. While it asks for permission, nothing, unless you allow answering permission prompts in Settings. Lines starting with `/` or `!`, a leading `#`, and control characters are refused; keys are limited to Esc, Enter, Tab and the arrows.

| Request | Does |
|---|---|
| `GET /sessions` | Panes and their locks (for allowed panes also the AI, status, last reply, `queuedMessages` and `unreadMessages`), plus `queuedInboxes` for projects (including closed/offline ones) with undelivered messages |
| `POST /sessions/{id}/lock` | Take the lock; returns `lease` and `expiresAt` |
| `POST /sessions/{id}/lock/heartbeat` | Renew (`{"lease": …}`) |
| `DELETE /sessions/{id}/lock` | Release (`{"lease": …}` or `?lease=`) |
| `POST /sessions/{id}/input` | `{"lease", "text", "enter"}` or `{"lease", "keys": ["esc", "enter", "tab", "up", …]}` |
| `GET /sessions/{id}/screen` | The visible screen as text (allowed panes, while an AI runs) |
| `GET /sessions/{id}/media` | The project's media panel: `id`, `kind` (image, video, audio, html), `name`, `path`, `size`, `modified`, `foundAt` (allowed panes, while an AI runs) |
| `GET /sessions/{id}/media/{mediaId}` | An image from that list, as is; `?size=thumb` for a thumbnail. Other kinds are refused (415) |
| `GET /sessions/{id}/output?since=n` | Raw output from byte `n` (base64, with `start`, `end`, `truncated`; allowed panes, while an AI runs). It may include what the pane showed before the AI started |
| `POST /sessions/{idOrName}/messages` | Queue a message `{"text": "…", "from": "…"}`; returns `deliveryState` (`delivering` / `queued_busy` / `queued_no_session`) and `notice` |
| `GET /sessions/{idOrName}/messages` | List messages (`?unread=1` or `?status=unread\|queued\|delivered\|acked\|expired\|all`) and `unreadCount` |
| `POST /sessions/{idOrName}/messages/{msgId}/ack` | Mark a message as `acked` (or `POST /sessions/{idOrName}/messages/ack` with `{"all": true}`) |
| `GET /messages/{msgId}` | Delivery / ack / expired status of a queued message |

`{id}` / `{idOrName}` accepts either a `paneId` (`<uuid>:claude`) or a project name. Messages to closed/offline registered projects are held in `messages.json` (up to 50 queued per project, shown as an `✉ count` badge in the sidebar) and auto-delivered in FIFO order (one per turn) within a 7-day TTL once a session starts; older undelivered messages transition to `expired` (auto-injection stops, text remains readable), and acknowledging a still-`queued` message skips duplicate injection. Local panes on the same PC can also talk to each other directly without Tailscale using the built-in stdio MCP server (`terminal-conductor.exe mcp`) or the `tc-msg` shell command (install the shared skill and register MCP in one click from **Settings → Messaging**; see [`skills/conductor-messaging/SKILL.md`](skills/conductor-messaging/SKILL.md)).

Every lock, release and input, and every refused request (wrong token included), is written to `remote-log.jsonl` next to the settings. **Stop everything** in the Remote tab ends all holds and stops listening.

## Keyboard

| Keys | Action |
|---|---|
| Ctrl+K | Search and open a project |
| Ctrl+Tab / Ctrl+Shift+Tab | Cycle through open projects |
| Ctrl+1–9 | Go to the nth project |
| Alt+↑ / Alt+↓ | Move between the Claude and shell panes |
| Ctrl+C (with a selection) / Ctrl+Shift+C | Copy |
| Ctrl+V / right-click | Paste (right-click with a selection copies). When the program in the pane reads the mouse, as Claude Code does, a right-click goes to it and it pastes on its own; Shift+right-click uses the app's paste and copy |
| Shift+Enter | New line in Claude's prompt |
| Ctrl+Shift+F | Search past AI conversations |
| Ctrl+Shift+I | Show or hide the media panel |
| Ctrl+Shift+M | Show or hide the project notes |
| Ctrl+Shift+R | Redraw the focused pane, if its text ends up out of place |
| Ctrl+, | Settings |
| Right-click a project | Open in Explorer, open, edit, close |

Toolbar buttons are icons; hover or focus one to see what it does and its shortcut.

## Data

Stored in `%APPDATA%\io.github.cignoir.terminal-conductor\`:

| File | Contents |
|---|---|
| `projects.json` | The project list |
| `workspace.json` | Open projects and their order |
| `settings.json` | Settings |
| `sessions.json` | Each pane's Claude session id and last reply |
| `remote.json` | Remote control settings (the token is kept as a hash) |
| `messages.json` | Persistent session-to-session message queue and unread state |
| `remote-log.jsonl` | Every remote control request |
| `tc-hooks.json` | Hook settings passed with `claude --settings` (rewritten at every start) |
| `shell/` | Shell init files that define the `claude` alias (rewritten at every start) |

Uninstalling leaves this folder in place; delete it by hand if you no longer need it.

## Development

Requires Rust (stable) and Node.js 20.19 or later.

```sh
npm install
npm run tauri dev        # run in development
npm test                 # tc-core tests (cargo test -p tc-core)
npx tsc --noEmit         # type-check the frontend
npm run build:local      # unsigned release build (no updater artifacts)
```

`npm run tauri build` signs the updater artifacts and needs `TAURI_SIGNING_PRIVATE_KEY`; use `npm run build:local` without the key.

| Environment variable | Effect |
|---|---|
| `TC_DEBUG_INPUT=1` | Log input sent to the PTYs to stderr (development builds only) |
| `TC_UPDATE_ENDPOINT=<url>` | Override the update endpoint, to try the update flow locally (signatures are still verified) |
| `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333` | Allow connecting to WebView2 over the DevTools protocol |

### Layout

```
crates/tc-core/   PTYs, hook receiver, status, launch settings, persistence (no Tauri types)
src-tauri/        Tauri commands and the updater; `<exe> hook` runs the hook client
src/              React frontend (xterm.js); UI strings live in src/i18n.ts
docs/             Design notes and the release procedure
```

### Translations

UI strings are in `src/i18n.ts`. English is the source; each other language must define every key, which the type checker enforces. To add a language, add a catalog there and an entry to `LANGUAGES`.

See [docs/RELEASING.md](docs/RELEASING.md) for releases and [docs/design.md](docs/design.md) (Japanese) for the design notes.

## License

[MIT](LICENSE)

The installer includes `conpty.dll` and `OpenConsole.exe` from [Windows Terminal](https://github.com/microsoft/terminal) (MIT; see [src-tauri/conpty](src-tauri/conpty)). Windows' built-in pseudoconsole measures emoji joined with ZWJ (such as 🙇‍♀️) differently from the CLIs that draw them, which garbles the screen.
