import type { BotStatus, ToolStatus, AppConfig } from "../api";
import { api } from "../api";
import { byId, el, errorText, setMessage } from "../ui";
import { captureStatusLabel, connectLabel } from "./dashboard";

const POLICY_LABEL: Record<string, string> = {
  pause: "Other source is paused",
  stop: "Other source is stopped",
  allowboth: "Both may play",
};

export function renderSources(status: BotStatus, config: AppConfig | null): void {
  const sp = status.snapshot?.spotify;
  const captureToggle = byId<HTMLInputElement>("src-spotify-capture");
  captureToggle.checked = Boolean(sp?.capture_enabled);
  captureToggle.disabled = !status.running || !status.snapshot?.voice_channel_id;
  captureToggle.title = captureToggle.disabled && status.running ? "Join a voice channel first." : "Stream Spotify audio to Discord.";
  byId("src-spotify-status").textContent = captureStatusLabel(sp);
  byId<HTMLButtonElement>("src-join-shortcut").disabled = false;
  byId("src-sp-device").textContent = sp?.device_name ?? config?.spotify_device_name ?? "—";
  byId("src-sp-state").textContent = sp ? connectLabel(sp.connect) : "—";
  byId("src-sp-active").textContent = sp?.active ? "Yes" : "No";
  byId("src-sp-track").textContent = sp?.track ?? "—";
  if (config) {
    byId("src-policy").textContent = POLICY_LABEL[config.source_policy] ?? config.source_policy;
    byId("src-cookies").textContent = config.cookies_from_browser ?? "Not set";
  }
}

export async function refreshTools(): Promise<void> {
  try {
    const tools = await api.toolsStatus();
    byId("tools-body").replaceChildren(...tools.map(toolRow));
  } catch (e) {
    setMessage("tools-msg", errorText(e), 6000);
  }
}

function toolRow(t: ToolStatus): HTMLTableRowElement {
  const missing = t.source === "missing";
  return el("tr", {}, [
    el("td", {}, [t.name]),
    el("td", {}, [missing ? "Not found: install or update below" : t.version ?? "unknown"]),
    el("td", { class: "path" }, [t.path ?? "—", " ", el("span", { class: "muted" }, [`(${t.source})`])]),
    el("td", {}, [
      el("span", { class: `dot ${missing ? "bad" : "ok"}` }),
    ]),
  ]);
}

export function bindToolButtons(): void {
  byId("btn-ytdlp-update").addEventListener("click", async () => {
    const btn = byId<HTMLButtonElement>("btn-ytdlp-update");
    btn.disabled = true;
    setMessage("tools-msg", "Downloading latest yt-dlp…", 0);
    try {
      const res = await api.updateYtdlp();
      setMessage("tools-msg", res.previous && res.previous !== res.version
        ? `Updated yt-dlp ${res.previous} → ${res.version}`
        : `yt-dlp ${res.version} is up to date`, 6000);
      await refreshTools();
    } catch (e) {
      setMessage("tools-msg", `Update failed: ${errorText(e)}`, 10000);
    } finally {
      btn.disabled = false;
    }
  });

  byId("btn-ffmpeg-install").addEventListener("click", async () => {
    const btn = byId<HTMLButtonElement>("btn-ffmpeg-install");
    btn.disabled = true;
    setMessage("tools-msg", "Downloading ffmpeg (about 100 MB)…", 0);
    try {
      const version = await api.installFfmpeg();
      setMessage("tools-msg", `Installed ${version.split("\n")[0]}`, 8000);
      await refreshTools();
    } catch (e) {
      setMessage("tools-msg", `ffmpeg: ${errorText(e)}`, 12000);
    } finally {
      btn.disabled = false;
    }
  });
}
