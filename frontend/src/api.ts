// Typed wrappers around the Tauri commands in src-tauri/src/commands.rs.
// Discord IDs arrive as strings (JavaScript cannot represent 64-bit snowflakes exactly).

declare global {
  interface Window {
    __TAURI__?: { core: { invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> } };
  }
}

export type Theme = "dark" | "light" | "system";
export type SourcePolicy = "pause" | "stop" | "allowboth";

export interface AppConfig {
  spotify_device_name: string;
  spotify_bitrate_kbps: number;
  idle_timeout_secs: number;
  default_volume_percent: number;
  source_policy: SourcePolicy;
  allowed_user_ids: string[];
  allowed_guild_ids: string[];
  cookies_from_browser: string | null;
  theme: Theme;
  start_with_windows: boolean;
  minimize_to_tray: boolean;
}

export interface TrackItem {
  title: string;
  url: string;
  duration_secs: number | null;
  thumbnail: string | null;
  channel: string | null;
  requested_by: string | null;
}

export interface QueueSnapshot {
  current: TrackItem | null;
  upcoming: TrackItem[];
  loop_mode: "off" | "track" | "queue";
}

export interface NowPlaying {
  title: string;
  url: string;
  thumbnail: string | null;
  channel: string | null;
  duration_secs: number | null;
  position_secs: number;
  paused: boolean;
}

export type ConnectState =
  | { state: "off" }
  | { state: "starting" }
  | { state: "ready" }
  | { state: "error"; message: string };

export interface SpotifyRuntime {
  connect: ConnectState;
  device_name: string;
  active: boolean;
  playing: boolean;
  track: string | null;
}

export interface BotSnapshot {
  online: boolean;
  bot_user: string | null;
  guild_id: string | null;
  voice_channel_id: string | null;
  source: "none" | "youtube" | "spotify";
  now_playing: NowPlaying | null;
  queue: QueueSnapshot;
  volume_percent: number;
  spotify: SpotifyRuntime;
  last_error: string | null;
}

export interface BotStatus {
  running: boolean;
  error: string | null;
  snapshot: BotSnapshot | null;
}

export interface ToolStatus {
  name: string;
  path: string | null;
  version: string | null;
  source: "app" | "path" | "missing";
}

export interface LogEntry {
  seq: number;
  time: string;
  level: string;
  target: string;
  message: string;
}

export interface SaveResult {
  restart_required: boolean;
}

function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const tauri = window.__TAURI__;
  if (!tauri) {
    return Promise.reject(new Error("Not running inside the desktop app."));
  }
  return tauri.core.invoke<T>(cmd, args);
}

export const api = {
  getConfig: () => invoke<AppConfig>("get_config"),
  saveConfig: (config: AppConfig) => invoke<SaveResult>("save_config", { config }),
  tokenStatus: () => invoke<{ saved: boolean }>("token_status"),
  saveToken: (token: string) => invoke<void>("save_token", { token }),
  clearToken: () => invoke<void>("clear_token"),
  startBot: () => invoke<void>("start_bot"),
  stopBot: () => invoke<void>("stop_bot"),
  restartBot: () => invoke<void>("restart_bot"),
  botStatus: () => invoke<BotStatus>("bot_status"),
  control: (action: string, value?: number, to?: number, mode?: string) =>
    invoke<void>("control", { action, value: value ?? null, to: to ?? null, mode: mode ?? null }),
  toolsStatus: () => invoke<ToolStatus[]>("tools_status"),
  updateYtdlp: () => invoke<{ version: string; previous: string | null }>("update_ytdlp"),
  installFfmpeg: () => invoke<string>("install_ffmpeg"),
  logsSince: (after: number) => invoke<LogEntry[]>("logs_since", { after }),
  dataDir: () => invoke<string>("data_dir"),
};

/** Maps a backend error string to a short hint for the banner. */
export function hintFor(message: string): string {
  const m = message.toLowerCase();
  if (m.includes("token")) return "Check the Discord token in Settings.";
  if (m.includes("ffmpeg") || m.includes("yt-dlp")) return "Install the missing tool from Sources → Tools.";
  if (m.includes("spotify")) return "Open Sources to see Spotify status.";
  return "";
}
