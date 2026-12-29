// Typed wrappers around the Tauri commands in src-tauri/src/commands.rs.
// Discord IDs arrive as strings (JavaScript cannot represent 64-bit snowflakes exactly).

declare global {
  interface Window {
    __TAURI__?: {
      core: { invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> };
      event: {
        listen: <T>(event: string, handler: (event: { payload: T }) => void) => Promise<() => void>;
      };
    };
  }
}

export type Theme = "dark" | "light" | "system";
export type SourcePolicy = "pause" | "stop" | "allowboth";

export interface AppConfig {
  spotify_device_name: string;
  spotify_bitrate_kbps: number;
  spotify_connect_enabled: boolean;
  spotify_capture_auto_reconnect: boolean;
  spotify_capture_auto_start: boolean;
  idle_timeout_secs: number;
  default_volume_percent: number;
  normalize_loudness: boolean;
  youtube_cache_max_mb: number;
  keep_youtube_cache: boolean;
  source_policy: SourcePolicy;
  allowed_user_ids: string[];
  allowed_guild_ids: string[];
  last_guild_id: string | null;
  discord_user_id: string | null;
  cookies_from_browser: string | null;
  theme: Theme;
  start_with_windows: boolean;
  minimize_to_tray: boolean;
}

export interface TrackItem {
  id: string;
  title: string;
  url: string;
  duration_secs: number | null;
  thumbnail: string | null;
  channel: string | null;
  requested_by: string | null;
  metadata_pending: boolean;
  download_progress: string | null;
}

export interface EnqueueUrlResult {
  added: TrackItem[];
  errors: { input: string; message: string }[];
  needs_join: boolean;
}

export interface QueueSnapshot {
  current: TrackItem | null;
  upcoming: TrackItem[];
  loop_mode: "off" | "track" | "queue";
}

export interface NowPlaying {
  id: string;
  title: string;
  url: string;
  thumbnail: string | null;
  channel: string | null;
  duration_secs: number | null;
  position_secs: number;
  paused: boolean;
  preparing: boolean;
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
  capture_active: boolean;
  capture_enabled: boolean;
  capture_status: "not-running" | "ready" | "streaming" | "error";
  capture_error: string | null;
  connect_receiver_enabled: boolean;
}

export interface BotSnapshot {
  online: boolean;
  bot_user: string | null;
  guild_id: string | null;
  guild_name: string | null;
  voice_channel_id: string | null;
  voice_channel_name: string | null;
  voice_channel_bitrate: number | null;
  source: "none" | "youtube" | "spotify";
  paused: boolean;
  now_playing: NowPlaying | null;
  preparing_track_id: string | null;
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

export interface GuildView {
  id: string;
  name: string;
}

export interface VoiceChannelView {
  id: string;
  guild_id: string;
  name: string;
  channel_type: "voice" | "stage";
  category_id: string | null;
  category_name: string | null;
  position: number;
  member_count: number;
  members: string[];
}

export interface VoiceStatus {
  guild_id: string | null;
  guild_name: string | null;
  channel_id: string | null;
  channel_name: string | null;
  connected: boolean;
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
  togglePause: () => invoke<void>("toggle_pause"),
  seek: (positionMs: number) => invoke<number>("seek", { positionMs }),
  setSpotifyCapture: (enabled: boolean) => invoke<void>("set_spotify_capture", { enabled }),
  listGuilds: () => invoke<GuildView[]>("list_guilds"),
  listVoiceChannels: (guildId: string) => invoke<VoiceChannelView[]>("list_voice_channels", { guildId }),
  rememberGuild: (guildId: string) => invoke<void>("remember_guild", { guildId }),
  joinVoiceChannel: (guildId: string, channelId: string) =>
    invoke<void>("join_voice_channel", { guildId, channelId }),
  leaveVoiceChannel: () => invoke<void>("leave_voice_channel"),
  getVoiceStatus: () => invoke<VoiceStatus>("get_voice_status"),
  joinMyChannel: () => invoke<void>("join_my_channel"),
  enqueueUrl: (input: string) => invoke<EnqueueUrlResult>("enqueue_url", { input }),
  queueMove: (fromIndex: number, toIndex: number, fromId: string, toId: string) =>
    invoke<void>("queue_move", { fromIndex, toIndex, fromId, toId }),
  queueRemove: (index: number, trackId: string) => invoke<void>("queue_remove", { index, trackId }),
  queuePlayNow: (index: number, trackId: string) => invoke<void>("queue_play_now", { index, trackId }),
  queueClear: () => invoke<void>("queue_clear"),
  listenStateUpdated: (handler: (status: BotStatus) => void) => {
    const tauri = window.__TAURI__;
    if (!tauri) return Promise.reject(new Error("Not running inside the desktop app."));
    return tauri.event.listen<BotStatus>("state-updated", (event) => handler(event.payload));
  },
  listenVoiceUpdated: (handler: () => void) => {
    const tauri = window.__TAURI__;
    if (!tauri) return Promise.reject(new Error("Not running inside the desktop app."));
    return tauri.event.listen("voice-updated", handler);
  },
  listenWindowVisibility: (handler: (visible: boolean) => void) => {
    const tauri = window.__TAURI__;
    if (!tauri) return Promise.reject(new Error("Not running inside the desktop app."));
    return tauri.event.listen<boolean>("window-visibility", (event) => handler(event.payload));
  },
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
