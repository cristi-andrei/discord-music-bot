import type { BotStatus } from "../api";
import { formatDuration, byId } from "../ui";

const SOURCE_LABEL: Record<string, string> = { none: "None", youtube: "YouTube", spotify: "Spotify" };

export function renderDashboard(status: BotStatus): void {
  const snap = status.snapshot;
  const statusText = !status.running
    ? "Stopped"
    : snap?.online
      ? `Online${snap.bot_user ? ` as ${snap.bot_user}` : ""}`
      : "Connecting…";
  byId("dash-status").textContent = statusText;
  byId("dash-voice").textContent = snap?.voice_channel_id ? `Channel ${snap.voice_channel_id}` : "Not connected";
  byId("dash-source").textContent = SOURCE_LABEL[snap?.source ?? "none"];

  const sp = snap?.spotify;
  byId("dash-sp-device").textContent = sp?.device_name ?? "—";
  byId("dash-sp-state").textContent = sp ? connectLabel(sp.connect) : "—";
  byId("dash-sp-active").textContent = sp?.active ? (sp.playing ? "Yes, playing" : "Yes, paused") : "No";

  const pill = byId("bot-pill");
  const dot = pill.querySelector(".dot") as HTMLElement;
  dot.className = "dot " + (status.error ? "bad" : snap?.online ? "ok" : status.running ? "warn" : "");
  byId("bot-pill-text").textContent = statusText;

  const np = snap?.now_playing ?? null;
  const eyebrow = byId("np-eyebrow");
  if (np) {
    eyebrow.textContent = np.paused ? "Paused · YouTube" : "Now playing · YouTube";
    byId("np-title").textContent = np.title;
    byId("np-channel").textContent = np.channel ?? "";
    const pos = np.position_secs;
    byId("np-pos").textContent = formatDuration(pos);
    byId("np-dur").textContent = formatDuration(np.duration_secs);
    const pct = np.duration_secs ? Math.min(100, (pos / np.duration_secs) * 100) : 0;
    byId("np-fill").style.width = `${pct}%`;
    setArt(np.thumbnail);
  } else if (sp?.active) {
    eyebrow.textContent = sp.playing ? "Now playing · Spotify Connect" : "Paused · Spotify Connect";
    byId("np-title").textContent = sp.track ?? "Spotify";
    byId("np-channel").textContent = "Track details are shown in the Spotify app.";
    byId("np-pos").textContent = "";
    byId("np-dur").textContent = "";
    byId("np-fill").style.width = "0%";
    setArt(null);
  } else {
    eyebrow.textContent = "Nothing playing";
    byId("np-title").textContent = "—";
    byId("np-channel").textContent = "";
    byId("np-pos").textContent = "0:00";
    byId("np-dur").textContent = "0:00";
    byId("np-fill").style.width = "0%";
    setArt(null);
  }

  const volume = byId<HTMLInputElement>("volume");
  if (document.activeElement !== volume && snap) {
    volume.value = String(snap.volume_percent);
    byId("volume-val").textContent = `${snap.volume_percent}%`;
  }
}

let artKey = "";
function setArt(url: string | null): void {
  const key = url ?? "";
  if (key === artKey) return;
  artKey = key;
  const art = byId("np-art");
  art.replaceChildren();
  if (url && url.startsWith("https://")) {
    const img = document.createElement("img");
    img.alt = "";
    img.referrerPolicy = "no-referrer";
    img.src = url;
    art.append(img);
  } else {
    const glyph = document.createElement("span");
    glyph.textContent = "♪";
    art.append(glyph);
  }
}

export function connectLabel(c: { state: string; message?: string }): string {
  switch (c.state) {
    case "ready":
      return "Ready (visible in Spotify)";
    case "starting":
      return "Starting… (log in if a browser opened)";
    case "error":
      return `Error: ${c.message ?? "unknown"}`;
    default:
      return "Off";
  }
}
