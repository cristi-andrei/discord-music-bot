# Discord Music Bot + Windows Control App

A personal, locally hosted Discord music bot with a Windows desktop control app (Rust + Tauri 2).

- **Spotify Connect receiver.** The PC appears in the Spotify app's device list (default name `Discord Bot`). Audio from Spotify is decoded by librespot and streamed into your Discord voice channel.
- **YouTube player.** Links, search text and playlists, with a queue, via yt-dlp and ffmpeg.
- **Slash commands:** `/join /leave /play /playlist /pause /resume /skip /stop /queue /nowplaying /volume /shuffle /loop /remove /clear /spotify`.
- **Desktop UI:** Dashboard, Queue (drag to reorder), Sources, Settings, Logs. Dark, light, or follow-system theme. Tray icon.

> **Personal use only.** See [Legal notes](#legal-notes) before using this with anyone else's content or accounts.

---

## Project layout

```
discord-music-bot/
├── Cargo.toml                 # workspace (bot-core) + release profile (LTO, opt-level 3, strip, codegen-units 1)
├── Cargo.lock                 # committed; pins every dependency (see "Build pins")
├── crates/bot-core/           # host-buildable core library (no GUI dependencies)
│   └── src/
│       ├── lib.rs
│       ├── error.rs           # BotError (thiserror) with user-facing messages
│       ├── config.rs          # AppConfig (TOML in %APPDATA%), AppPaths, TokenStore (Credential Manager)
│       ├── service.rs         # BotService facade: start/stop, snapshot, controls
│       ├── logs.rs            # tracing layer -> in-memory ring buffer for the Logs screen
│       ├── queue/             # Queue: FIFO, loop modes, remove/clear/shuffle/move  [unit tested]
│       ├── youtube/           # classify input, yt-dlp wrapper, playlist parsing  [unit tested]
│       ├── audio/             # PCM bridge into songbird; yt-dlp | ffmpeg pipeline
│       ├── spotify/           # librespot Sink (PcmHub), Spirc connect service
│       ├── tools/             # locate / download / version-check yt-dlp and ffmpeg
│       └── discord/           # serenity + poise + songbird: state, commands, embeds
├── src-tauri/                 # Tauri 2 desktop shell (separate workspace; needs WebView2)
│   ├── tauri.conf.json
│   ├── src/{main.rs, shell.rs, commands.rs, tray.rs}
│   └── icons/
├── frontend/                  # plain TypeScript + CSS (no framework, no bundler)
│   ├── index.html, styles.css
│   └── src/{api.ts, ui.ts, theme.ts, main.ts, views/*.ts}
├── .github/workflows/windows.yml   # CI: core tests + Windows installer/exe artifact
└── README.md
```

---

## 1. Create the Discord application and bot

1. Go to <https://discord.com/developers/applications> and click **New Application**.
2. Open **Bot** (left menu). Click **Reset Token**, then **Copy**. Keep this token private. You will paste it into the app's Settings, and it is stored in Windows Credential Manager.
3. Under **Bot → Privileged Gateway Intents**, leave everything **off**. The bot needs only non-privileged intents (guilds, voice states, messages for slash commands).
4. Note the **Application ID** on the General Information page. You need it for the invite link.

### Invite URL

Replace `YOUR_APPLICATION_ID`:

```
https://discord.com/oauth2/authorize?client_id=YOUR_APPLICATION_ID&permissions=36719616&scope=bot%20applications.commands
```

Permissions in that number (Discord's permission bit values):

| Permission | Bit value |
|---|---|
| View Channels | 1024 |
| Send Messages | 2048 |
| Embed Links | 16384 |
| Connect | 1048576 |
| Speak | 2097152 |
| Use Voice Activity | 33554432 |
| **Total** | **36719616** |

Open the link, pick your server, and authorize. Slash commands are registered globally on startup. Discord can take up to about an hour to show new global commands. Restarting the app after the first start makes them appear sooner in most cases.

---

## 2. Spotify setup

1. You need a **Spotify Premium** account. Spotify Connect playback through third-party receivers requires Premium.
2. Install the Spotify app on any device that is signed in to the same account.
3. Start the bot app once. A browser window opens on first login (librespot OAuth). Approve it. Credentials are cached in `%APPDATA%\DiscordMusicBot\spotify-cache\` and never written to the source tree.
4. In Spotify, open **Devices** (speaker icon), and select the device named in Settings → Spotify → **Device name** (default `Discord Bot`).
5. Join a voice channel and run `/join` in Discord first. Spotify audio goes to the channel of the most recent `/join`.

The login callback uses `http://127.0.0.1:8898/login`. Keep that port free during login.

---

## 3. Build and first run

### Requirements (Windows)

| Tool | Why | How |
|---|---|---|
| Visual Studio 2022 Build Tools | MSVC linker and C++ compiler for `opus` and `ring` | Install "Desktop development with C++" (<https://visualstudio.microsoft.com/visual-cpp-build-tools/>) |
| Rust (stable, 1.92+) | Tauri 2.13 and dependencies | `winget install Rustlang.Rustup`, then `rustup default stable` |
| Node.js 20 LTS | Builds the TypeScript UI | `winget install OpenJS.NodeJS.LTS` |
| WebView2 Runtime | Window renderer | Preinstalled on Windows 11. Otherwise: <https://developer.microsoft.com/microsoft-edge/webview2/> |
| Tauri CLI 2 | `cargo tauri build` | `cargo install tauri-cli --version "^2" --locked` |
| CMake (optional) | Only if the Opus build asks for it | `winget install Kitware.CMake` |

### Commands (PowerShell)

```powershell
git clone <your-repo-url> discord-music-bot
cd discord-music-bot

# Core tests (host-independent logic)
cargo test -p bot-core

# UI dependencies
npm --prefix frontend ci

# Development run (opens the app window)
cd src-tauri
cargo tauri dev

# Release build: installer (NSIS) and standalone exe
cargo tauri build
```

Outputs:

- Standalone exe: `src-tauri\target\release\discord-music-bot-app.exe`
- Installer: `src-tauri\target\release\bundle\nsis\Discord Music Bot_0.1.0_x64-setup.exe`

The exe is portable apart from its settings and tools, which live in `%APPDATA%\DiscordMusicBot`. Copy the exe to another PC, or run the installer.

GitHub Actions (`.github/workflows/windows.yml`) runs the same steps on `windows-latest` and uploads the exe and installer as artifacts.

### First run

1. Launch the app. Go to **Settings**.
2. Paste the bot token under **Discord bot token**, then click **Save token**. The bot starts.
3. (Optional) Set the Spotify device name, bitrate, source policy, idle timeout, and allowed user/server IDs.
4. Go to **Sources → Tools**. Click **Download ffmpeg (Windows)** if ffmpeg is missing, and **Update yt-dlp**. Both are stored in `%APPDATA%\DiscordMusicBot\tools\`. Anything on `PATH` is used as a fallback.
5. In Discord: `/join`, then `/play never gonna give you up` or `/play https://youtu.be/...`. Or `/playlist <playlist URL>`.
6. Spotify: select the device in the Spotify app. The bot joins your last `/join` channel and plays.

### Configuration files

| Path | Contents |
|---|---|
| `%APPDATA%\DiscordMusicBot\config.toml` | All settings except the token |
| Windows Credential Manager → `discord-music-bot` | Discord bot token |
| `%APPDATA%\DiscordMusicBot\spotify-cache\` | librespot login cache (keep private) |
| `%APPDATA%\DiscordMusicBot\tools\` | yt-dlp and ffmpeg binaries |

---

## 4. Troubleshooting

| Symptom | Fix |
|---|---|
| Banner: **"The Discord bot token was rejected"** | Settings → Discord bot token → paste a fresh token (Developer Portal → Bot → Reset Token). |
| Banner: **"No Discord bot token is configured"** | Save the token in Settings. |
| `/play` says **"yt-dlp was not found"** or **"ffmpeg was not found"** | Sources → Tools → download, or install and add to `PATH`. |
| **"Age-restricted video"** or **"YouTube is blocking requests"** | Settings → Access → *YouTube cookies from browser*: pick the browser you are logged in to. Restart the bot. Then Sources → Update yt-dlp. |
| Spotify device not listed | Check Sources → Spotify state. Login failed: delete `spotify-cache\` and restart to log in again. Make sure the port 8898 is free. |
| **"Spotify is playing, but the bot is not in a voice channel"** | Run `/join` in a voice channel first. |
| Slash commands missing | Wait up to an hour for Discord global command propagation. Make sure the invite used `applications.commands`. |
| Bot leaves after a while | Auto-leave after the idle timeout (Settings → Playback). Raise the value if needed. |
| Playlist stops early | Some entries are private/deleted and are skipped. The playlist is capped at 2000 items. |
| Build fails in `librespot-core` build script | Use the committed `Cargo.lock`. Do not run `cargo update` without the vergen pin (see below). |

Logs are in the **Logs** screen (live, filterable). Run with `RUST_LOG=bot_core=trace` for more detail.

---

## 5. Build pins and dependencies

Pinned versions (crates.io, checked 2026-12-26):

| Area | Crate | Version |
|---|---|---|
| Discord | serenity / poise / songbird | 0.12.5 / 0.7.1 / 0.6.1 |
| Spotify | librespot-core / -playback / -connect / -oauth | 0.8.0 |
| Desktop | tauri / tauri-build / tauri-plugin-autostart | 2.13.1 / 2.8.1 / 2.7.0 |
| Secrets | keyring | 4.2.0 |
| Config | toml / dirs | 1.2.3 / 6.0.0 |
| Errors/logs | thiserror / anyhow / tracing | 2.0.24 / 1.0.105 / 0.1.45 |

**Build pin:** `librespot-core 0.8.0`'s build script fails when Cargo resolves `vergen 9.1.0` with `vergen-gitcl 1.0.8`. The committed `Cargo.lock` pins `vergen 9.0.4`. If you regenerate the lockfile, run `cargo update -p vergen --precise 9.0.4`.

**Toolchain:** Rust stable 1.92 or newer (Tauri 2.13 and tauri-plugin-autostart 2.7 require it). Built in the development sandbox with rustc 1.101.0.

---

## 6. Limitations

- **Spotify:** needs a Premium account. Audio is 44.1 kHz from librespot, then resampled by songbird to 48 kHz. Bitrate is 96, 160 or 320 kbps. Tracks are controlled in the Spotify app; `/skip` only skips YouTube tracks. `/pause` and `/resume` act on Spotify too.
- **YouTube:** yt-dlp prefers WebM/Opus streams piped into ffmpeg. Some videos (live streams, certain formats) may fail and are skipped with a message. Age-restricted and bot-checked videos need browser cookies.
- **Single active source:** the policy (pause, stop, or allow both) is configured in Settings. The default pauses the other source.
- **Reconnects:** songbird and serenity reconnect to Discord automatically. If the bot is removed from voice, its player state is cleaned up. Playback does not resume automatically after a network drop.
- **Global slash commands:** they take time to propagate. Guild-scoped commands are not implemented.
- **Windows-only features:** the start-with-Windows toggle, Credential Manager storage, and the ffmpeg auto-download. Non-Windows builds should work with ffmpeg on `PATH`, but this has not been tested.
- **Verification status:** see the next section. In particular, the desktop shell and frontend could not be compiled or run in the build sandbox.

---

## 7. Verification

| Check | Result |
|---|---|
| `cargo check -p bot-core` (host, Linux x86_64) | Passes, no warnings |
| `cargo test -p bot-core` | Passes: 31 unit tests (queue logic incl. drop-on-failure, playlist parsing, YouTube classification and args, PCM bridge, formatting helpers). |
| `cargo tauri build` (Windows exe + installer) | Not run here (no Windows toolchain or WebKitGTK in the sandbox). Run it on Windows (section 3) or via the GitHub Actions workflow. |
| Frontend `tsc` build | Passes (`npm --prefix frontend run build`, strict TypeScript, output in `frontend/dist`). The UI is not run against a live Tauri window here. |
| End-to-end Discord + Spotify + YouTube playback | Not run here (no Discord bot token, Spotify Premium account, or audio device in the sandbox). Test it as described in section 3. |

---

## Legal notes

This project is for **personal use** on your own PC, with your own accounts.

- **Spotify.** librespot is an unofficial, reverse-engineered client. Spotify's Terms of Service restrict the use of unofficial clients and the streaming of its content outside its official apps. Streaming Spotify audio into Discord, even privately, may violate those terms, and Spotify may restrict or revoke your account. Do not share the stream publicly. Do not record or redistribute the audio.
- **YouTube.** YouTube's Terms of Service prohibit downloading content except where YouTube itself offers a download feature. This app streams audio through yt-dlp for playback and does not save files. Even so, using yt-dlp against YouTube may breach the terms. Do not use it for commercial purposes or to distribute copyrighted content. The YouTube Premium "API" does not exist for bots, and this project does not use it.
- **Discord.** Follow Discord's Developer Policy and Terms of Service. Do not operate public bots that play copyrighted content.
- **Copyright.** You are responsible for what you play. Music in servers you do not own may still be copyrighted.
- **Credentials.** The bot token and Spotify login cache are secrets. Do not share your `%APPDATA%\DiscordMusicBot` folder or screenshots that show the token.
- **Third-party software.** ffmpeg is LGPL/GPL (depending on build), yt-dlp is Unlicense, and the Rust crates are under their own licenses. Review them if you redistribute binaries.
- **No warranty.** This software is provided as-is, without any warranty.
