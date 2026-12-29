<p align="center"><img src="assets/logo.svg" width="96" alt=""></p>

# floating-ai-usage

A tiny Windows widget that keeps the **remaining usage** of Claude Code, Codex CLI and Antigravity CLI on screen —
5-hour and weekly limits (plus Claude's per-model weekly caps such as Fable), time until reset, and whether your current pace will run out before then.
It also shows the PC's CPU, memory, GPU, video memory and network use.

- Pure Rust + Win32 + Direct2D. No webview, no runtime
- ~500 KB executable, ~10 MB private memory, ~0% CPU when idle
- Floats on top without stealing focus, over a blurred Acrylic background — or sits inside the taskbar

## Screenshots

| List view | Menu |
|---|---|
| ![List view](screenshots/list.png) | ![Menu](screenshots/menu.png) |

One-line view: each agent shows its 5-hour gauge on top and its weekly gauge below (Gemini for Antigravity), or only the one with less left. Hover a segment to see all its limits.

![One-line view with details](screenshots/line-detail.png)

In the taskbar, next to the tray:

![Taskbar mode](screenshots/taskbar.png)

- Numbers show **% remaining** by default; switch to **% used** from the menu. Orange at 20% left or less, red at 5%
- The tick on each bar is the **pace**: if the filled part is shorter than the tick, you'll run out before the reset
- If a fetch fails, the last value stays with an "n min ago" note

## Requirements

- Windows 11 (Windows 10 works, but the background may not blur)
- At least one of these CLIs, installed and logged in. Agents that aren't installed are hidden and show up within 30 s once installed
  - [Claude Code](https://docs.claude.com/en/docs/claude-code) (`claude`)
  - [Codex CLI](https://github.com/openai/codex) (`codex`)
  - Antigravity CLI (`agy` 1.5.22+)

## Install

Download `floating-ai-usage.exe` from [Releases](https://github.com/k22pr/floating-ai-usage/releases) and run it. It isn't code-signed, so SmartScreen may warn on first run.

Or build it with [Rust](https://rustup.rs/) 1.85+ and the MSVC build tools:

```powershell
cargo build --release
```

## Usage

| Action | How |
|---|---|
| Move | Drag the widget |
| List ↔ one-line view | Button at the bottom right (on hover), or the menu |
| Open an agent's desktop app | Click its icon or gauges (Claude, Codex, Antigravity) |
| Menu | Right-click the widget or the tray icon |
| Show / hide | Left-click the tray icon |
| Click-through lock | `Ctrl+Alt+U` or the menu |

The menu also lets you:

- Show or hide each item (Claude, Codex, Antigravity, CPU, memory, GPU, VRAM, network; GPU, VRAM and network start off, and an agent that is not installed can still be turned off). Hidden agents aren't polled. GPU is the busiest engine of the GPU with the most video memory, as in Task Manager. VRAM is its dedicated video memory. Network is download and upload per second over the physical adapters
- Switch between % used and % remaining
- Show only the tightest limit in the one-line / taskbar view
- Pick the language: 한국어, English, 日本語, 中文 (defaults to the Windows display language)
- Start with Windows, and hide the widget from screen sharing and captures
- **Show in taskbar**: puts a compact one-line view inside the taskbar, left of the tray, or at the taskbar's left end when its icons are centred
- **Auto-update** (on by default): once a day it checks this repo's latest release; a newer exe is downloaded, checked, swapped in and restarted
- Click the version line (`v… · Check for updates`) to check right away, auto-update on or off

> [!NOTE]
> Taskbar mode attaches a child window to the Windows taskbar, which is undocumented and may break with a Windows update.
> It only uses the primary monitor's taskbar, and dragging, lock and hide-from-sharing don't apply there.

Settings live in `%APPDATA%\ai-usage\settings.json` (menu → Open settings file); edits take effect after a restart. `interval_min` sets the poll interval in minutes for Claude, Codex and Antigravity (default `[15, 5, 5]`, minimum `[2, 2, 2]`, `0` = manual refresh only).

If the widget is gone, `%APPDATA%\ai-usage\exit.log` says why: one line per start and per exit (menu, update, a program closing it, Windows shutdown). A start with no exit line before it means the process was killed.

## How usage is read

| Agent | Source | Default interval |
|---|---|---|
| Claude | `GET https://api.anthropic.com/api/oauth/usage` with the token in `~/.claude/.credentials.json`. The plan name comes from `/api/oauth/profile` once a day | 15 min |
| Codex | `codex app-server` (read-only), one `account/rateLimits/read` call | 5 min |
| Antigravity | `agy usage --json` | 5 min |

> [!WARNING]
> Claude's usage endpoint is **not a public API** and may change or be blocked without notice.
> The app calls it the way Claude Code does (same User-Agent format). Whether that is allowed under Anthropic's terms is unclear, and account action can't be ruled out. Use it at your own discretion.

## Security and privacy

- Network requests go to `api.anthropic.com` (usage) and GitHub (`api.github.com` and its release-download hosts, for auto-update), HTTPS only. No telemetry
- Auto-update installs only releases signed with ECDSA P-256
- The Claude token is **read only**, never refreshed, so your Claude Code login is left alone. It's wiped from memory after each request and never logged or saved
- From the profile response only the plan name is kept
- CLIs are run by absolute path with fixed arguments, inside a Job Object so they exit with the app

## License

[MIT](LICENSE)

Claude, Codex and Antigravity names and icons are trademarks of Anthropic, OpenAI and Google. This is an unofficial tool, not affiliated with them. Icons from [@lobehub/icons](https://github.com/lobehub/lobe-icons) (MIT).
