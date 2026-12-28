import type { AppConfig } from "../api";
import { api } from "../api";
import { applyTheme } from "../theme";
import { byId, errorText, setMessage } from "../ui";

let loaded: AppConfig | null = null;

export function currentConfig(): AppConfig | null {
  return loaded;
}

export async function loadSettings(): Promise<AppConfig> {
  const cfg = await api.getConfig();
  loaded = cfg;
  fill(cfg);
  applyTheme(cfg.theme);
  const token = await api.tokenStatus();
  byId("token-state").textContent = token.saved
    ? "✔ A token is saved."
    : "No token saved yet. The bot cannot start without one.";
  return cfg;
}

function fill(c: AppConfig): void {
  byId<HTMLInputElement>("device-name").value = c.spotify_device_name;
  byId<HTMLInputElement>("connect-enabled").checked = c.spotify_connect_enabled;
  byId<HTMLInputElement>("capture-auto-start").checked = c.spotify_capture_auto_start;
  byId<HTMLInputElement>("capture-auto-reconnect").checked = c.spotify_capture_auto_reconnect;
  byId<HTMLSelectElement>("bitrate").value = String(c.spotify_bitrate_kbps);
  byId<HTMLSelectElement>("source-policy").value = c.source_policy;
  byId<HTMLInputElement>("default-volume").value = String(c.default_volume_percent);
  byId<HTMLInputElement>("normalize-loudness").checked = c.normalize_loudness;
  byId<HTMLInputElement>("youtube-cache-max").value = String(c.youtube_cache_max_mb);
  byId<HTMLInputElement>("keep-youtube-cache").checked = c.keep_youtube_cache;
  byId<HTMLInputElement>("idle-timeout").value = String(c.idle_timeout_secs);
  byId<HTMLInputElement>("allowed-users").value = c.allowed_user_ids.join(", ");
  byId<HTMLInputElement>("allowed-guilds").value = c.allowed_guild_ids.join(", ");
  byId<HTMLInputElement>("discord-user-id").value = c.discord_user_id ?? "";
  byId<HTMLSelectElement>("cookies").value = c.cookies_from_browser ?? "";
  byId<HTMLSelectElement>("theme").value = c.theme;
  byId<HTMLInputElement>("start-with-windows").checked = c.start_with_windows;
  byId<HTMLInputElement>("minimize-to-tray").checked = c.minimize_to_tray;
}

function parseIds(text: string): string[] {
  return text
    .split(/[,\s]+/)
    .map((t) => t.trim())
    .filter((t) => t.length > 0)
    .map((t) => {
      if (!/^\d{5,20}$/.test(t)) throw new Error(`'${t}' is not a valid Discord ID (digits only)`);
      return t;
    });
}

function readForm(): AppConfig {
  const base = loaded ?? ({} as AppConfig);
  return {
    ...base,
    last_guild_id: byId<HTMLSelectElement>("voice-guild").value || base.last_guild_id,
    spotify_device_name: byId<HTMLInputElement>("device-name").value.trim(),
    spotify_bitrate_kbps: Number(byId<HTMLSelectElement>("bitrate").value),
    spotify_connect_enabled: byId<HTMLInputElement>("connect-enabled").checked,
    spotify_capture_auto_start: byId<HTMLInputElement>("capture-auto-start").checked,
    spotify_capture_auto_reconnect: byId<HTMLInputElement>("capture-auto-reconnect").checked,
    source_policy: byId<HTMLSelectElement>("source-policy").value as AppConfig["source_policy"],
    default_volume_percent: Number(byId<HTMLInputElement>("default-volume").value),
    normalize_loudness: byId<HTMLInputElement>("normalize-loudness").checked,
    youtube_cache_max_mb: Number(byId<HTMLInputElement>("youtube-cache-max").value),
    keep_youtube_cache: byId<HTMLInputElement>("keep-youtube-cache").checked,
    idle_timeout_secs: Number(byId<HTMLInputElement>("idle-timeout").value),
    allowed_user_ids: parseIds(byId<HTMLInputElement>("allowed-users").value),
    allowed_guild_ids: parseIds(byId<HTMLInputElement>("allowed-guilds").value),
    discord_user_id: optionalDiscordId(byId<HTMLInputElement>("discord-user-id").value),
    cookies_from_browser: byId<HTMLSelectElement>("cookies").value || null,
    theme: byId<HTMLSelectElement>("theme").value as AppConfig["theme"],
    start_with_windows: byId<HTMLInputElement>("start-with-windows").checked,
    minimize_to_tray: byId<HTMLInputElement>("minimize-to-tray").checked,
  };
}

function optionalDiscordId(value: string): string | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  if (!/^\d{5,20}$/.test(trimmed)) throw new Error("Your Discord user ID must contain 5-20 digits.");
  return trimmed;
}

export function bindSettings(onSaved: () => void): void {
  byId("settings-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    try {
      const cfg = readForm();
      const res = await api.saveConfig(cfg);
      loaded = cfg;
      applyTheme(cfg.theme);
      setMessage(
        "settings-msg",
        res.restart_required ? "Saved. Restart the bot to apply Spotify Connect, device name, bitrate or cookies." : "Saved.",
        6000,
      );
      onSaved();
    } catch (err) {
      setMessage("settings-msg", errorText(err), 10000);
    }
  });

  byId("theme").addEventListener("change", () => {
    applyTheme(byId<HTMLSelectElement>("theme").value as AppConfig["theme"]);
  });

  byId("btn-token-save").addEventListener("click", async () => {
    const input = byId<HTMLInputElement>("token");
    const token = input.value.trim();
    if (!token) {
      setMessage("settings-msg", "Paste the bot token first.");
      return;
    }
    try {
      await api.saveToken(token);
      input.value = "";
      setMessage("settings-msg", "Token saved and bot started.", 6000);
      await loadSettings();
      onSaved();
    } catch (err) {
      setMessage("settings-msg", errorText(err), 10000);
    }
  });

  byId("btn-token-clear").addEventListener("click", async () => {
    if (!window.confirm("Forget the saved Discord token and stop the bot?")) return;
    try {
      await api.clearToken();
      setMessage("settings-msg", "Token removed.", 6000);
      await loadSettings();
      onSaved();
    } catch (err) {
      setMessage("settings-msg", errorText(err), 10000);
    }
  });
}
