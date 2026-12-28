# Discord Music Bot + Windows Control App

A personal, locally hosted Discord music bot with a Windows desktop control app (Rust + Tauri 2).

- **Spotify desktop capture.** Copies audio from the local Spotify app to Discord using Windows process loopback. Spotify keeps playing through your normal speakers/headphones. This is the default Spotify path.
- **Experimental Spotify Connect receiver.** Disabled by default; enable it in Settings only if you want to test librespot Connect.
- **YouTube player.** Links, search text and playlists, with a queue, seek slider, and voice-channel-matched Opus bitrate, via yt-dlp and ffmpeg.
- **Slash commands:** `/join /leave /play /playlist /pause /resume /skip /stop /queue /nowplaying /seek /volume /shuffle /loop /remove /move /clear /spotify on /spotify off`.
- **Desktop UI:** Dashboard voice picker and playback controls, Queue management, Spotify capture toggles on Dashboard and Sources, Settings, Logs. Dark, light, or follow-system theme. Tray icon.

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
│       ├── audio/             # PCM bridge, local-file ffmpeg playback, Windows Spotify loopback capture
│       ├── spotify/           # librespot Sink (PcmHub), Spirc connect service
│       ├── tools/             # locate / download / version-check yt-dlp and ffmpeg
│       └── discord/           # serenity + poise + songbird: state, commands, embeds
├── src-tauri/                 # Tauri 2 desktop shell (separate workspace; needs WebView2)
│   ├── tauri.conf.json
│   ├── src/{main.rs, shell.rs, commands.rs, tray.rs}
│   └── icons/
├── frontend/                  # plain TypeScript + CSS (no framework; esbuild bundle)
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

## 2. Spotify desktop capture

1. Use Windows 11 or Windows 10 build 20348 or later. Process-loopback capture depends on the Windows Application Loopback API; older Windows 10 builds may report capture as unsupported.
2. Open the Spotify desktop app and start playback. No virtual audio cable or Windows output-device change is needed.
3. Join a Discord voice channel using the Dashboard Voice panel or run `/join` in Discord.
4. Turn on **Stream Spotify to Discord** on Dashboard or Sources, or run `/spotify on`. Turn it off with the same toggle or `/spotify off`.
5. Control track selection and playback in the Spotify desktop app. The bot does not appear as a Spotify Connect device in capture mode, and capture cannot isolate individual Spotify streams from one another.

The capture toggle's **Auto reconnect** option retries after Spotify closes or restarts. The separate Spotify Connect receiver is experimental and defaults off; enabling it may open a browser for librespot OAuth.

To avoid hearing the music twice in Discord, right-click the bot in the voice channel and choose **Mute** to silence it only for you.

---

## 3. Build and first run

### Requirements (Windows)

| Tool | Why | How |
|---|---|---|
| Visual Studio 2022 Build Tools | MSVC linker and C++ compiler for `opus` and `ring` | Install "Desktop development with C++" (<https://visualstudio.microsoft.com/visual-cpp-build-tools/>) |
| Rust (stable, 1.92+) | Tauri 2.13 and dependencies | `winget install Rustlang.Rustup`, then `rustup default stable` |
| Node.js 20 LTS | Builds the TypeScript UI | `winget install OpenJS.NodeJS.LTS` |
| Windows 11 or Windows 10 build 20348+ | Spotify process-loopback capture | Windows 11 recommended |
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
3. (Optional) Set Spotify capture reconnect/auto-start options, the Spotify Connect receiver setting, source policy, idle timeout, allowed user/server IDs, and your Discord user ID for **Join my channel**.
4. Go to **Sources → Tools**. Click **Download ffmpeg (Windows)** if ffmpeg is missing, and **Update yt-dlp**. Both are stored in `%APPDATA%\DiscordMusicBot\tools\`. Anything on `PATH` is used as a fallback.
5. In Discord: `/join`, then `/play never gonna give you up` or `/play https://youtu.be/...`. Or `/playlist <playlist URL>`. The Queue screen can also add URLs, playlists, and search terms; if the bot is not in voice yet, it keeps the tracks queued until `/join`.
6. Spotify capture: open the Spotify desktop app, play something, join a voice channel from the Dashboard or `/join`, then enable **Stream Spotify to Discord** or run `/spotify on`.
7. Use the Dashboard progress slider to click or drag to a position in the current downloaded YouTube track. Keyboard users can focus it and use Left/Right to seek by five seconds, or Home/End to seek to the beginning/end. In Discord, `/seek time` accepts seconds, `mm:ss`, or `h:mm:ss` (for example, `/seek 1:23`).

The bot matches its Opus encoder bitrate to the connected voice channel and reapplies it when the channel or its bitrate changes. The Dashboard shows the channel bitrate; for better sound at less than 96 kbps, raise it in Discord under **Edit Channel > Bitrate**. Seeking is unavailable during Spotify playback and until a YouTube download has completed.

### Configuration files

| Path | Contents |
|---|---|
| `%APPDATA%\DiscordMusicBot\config.toml` | All settings except the token |
| Windows Credential Manager → `discord-music-bot` | Discord bot token |
| `%APPDATA%\DiscordMusicBot\spotify-cache\` | librespot login cache, only when experimental Connect is enabled (keep private) |
| `%APPDATA%\DiscordMusicBot\tools\` | yt-dlp and ffmpeg binaries |

In **Settings → Playback**, **Normalize loudness** is off by default. You can set the YouTube cache limit (default **500 MB**) and enable **Keep YouTube cache**; when keep-cache is off, cached downloads are removed when the app exits. The cache is also bounded by the configured size.

---

## 4. Troubleshooting

| Symptom | Fix |
|---|---|
| Banner: **"The Discord bot token was rejected"** | Settings → Discord bot token → paste a fresh token (Developer Portal → Bot → Reset Token). |
| Banner: **"No Discord bot token is configured"** | Save the token in Settings. |
| `/play` says **"yt-dlp was not found"** or **"ffmpeg was not found"** | Sources → Tools → download, or install and add to `PATH`. |
| **"Age-restricted video"** or **"YouTube is blocking requests"** | Settings → Access → *YouTube cookies from browser*: pick the browser you are logged in to. Restart the bot. Then Sources → Update yt-dlp. |
| Spotify capture says **"Spotify not running"** | Open the Spotify desktop app. Confirm this Windows build supports process loopback. |
| Spotify capture reports an error | Check Logs for the raw WASAPI error. Join a voice channel first; on unsupported Windows builds update Windows or use the experimental Connect receiver. |
| Spotify Connect receiver is not listed | It is off by default. Enable it in Settings and restart the bot. If login fails, clear `spotify-cache\` and retry; keep port 8898 free for OAuth. |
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

- **Spotify capture:** requires supported Windows process-loopback APIs. Tracks are controlled in the Spotify desktop app; the bot is not a Connect device, and process capture cannot separate Spotify's individual audio streams. Pause mutes only the bot's Discord output; it does not pause Spotify. Skip is disabled for live capture. Use the bot's per-user Discord mute to avoid hearing duplicate audio.
- **Spotify Connect:** experimental librespot receiver, disabled by default. Some accounts are refused decryption keys; after repeated key errors, the bot stops Connect playback and recommends desktop capture. Connect needs its own Spotify account/plan requirements.
- **YouTube:** yt-dlp downloads audio to a temporary file before playback, preferring Opus; ffmpeg reads the completed file. The next queued tracks are prepared in the background. Downloads are cached up to the configured limit and removed after playback or at shutdown unless **Keep YouTube cache** is enabled. Some videos (live streams, certain formats) may fail and are skipped with a message. Age-restricted and bot-checked videos need browser cookies.
- **Single active source:** the policy (pause, stop, or allow both) is configured in Settings. The default pauses the other source.
- **Reconnects:** Spotify capture can retry after Spotify restarts when Auto reconnect is enabled. If the bot is removed from voice, capture is stopped and the queue is retained.
- **Global slash commands:** they take time to propagate. Guild-scoped commands are not implemented.
- **Windows-only features:** Spotify process-loopback capture, start-with-Windows, Credential Manager storage, and the ffmpeg auto-download. The non-Windows capture stub returns an explicit unsupported error.
- **Verification status:** see the next section. The Windows WASAPI capture itself requires manual testing with the Spotify desktop app and a live Discord voice channel.

---

## 7. Verification

| Check | Result |
|---|---|
| `cargo check` | Passes on Windows |
| `cargo test --workspace` | Passes, including queue, voice sorting/default, and PCM conversion tests |
| `cargo check --manifest-path src-tauri\Cargo.toml` | Passes |
| `npm --prefix frontend run build` | Passes (`tsc`, esbuild, static assets) |
| Live WASAPI capture / Discord audio routing | Not verified in this environment; test manually with Spotify open and the bot joined to voice |

---

## Legal notes

This project is for **personal use** on your own PC, with your own accounts.

- **Spotify.** librespot is an unofficial, reverse-engineered client. Spotify's Terms of Service restrict the use of unofficial clients and the streaming of its content outside its official apps. Streaming Spotify audio into Discord, even privately, may violate those terms, and Spotify may restrict or revoke your account. Do not share the stream publicly. Do not record or redistribute the audio.
- **YouTube.** YouTube's Terms of Service prohibit downloading content except where YouTube itself offers a download feature. This app temporarily downloads audio through yt-dlp for playback, then removes the cached file. Even temporary downloading may breach the terms. Do not use it for commercial purposes or to distribute copyrighted content. The YouTube Premium "API" does not exist for bots, and this project does not use it.
- **Discord.** Follow Discord's Developer Policy and Terms of Service. Do not operate public bots that play copyrighted content.
- **Copyright.** You are responsible for what you play. Music in servers you do not own may still be copyrighted.
- **Credentials.** The bot token and Spotify login cache are secrets. Do not share your `%APPDATA%\DiscordMusicBot` folder or screenshots that show the token.
- **Third-party software.** ffmpeg is LGPL/GPL (depending on build), yt-dlp is Unlicense, and the Rust crates are under their own licenses. Review them if you redistribute binaries.
- **No warranty.** This software is provided as-is, without any warranty.
