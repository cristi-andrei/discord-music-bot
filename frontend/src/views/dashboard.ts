import type { BotStatus, SpotifyRuntime } from "../api";
import { formatDuration, byId } from "../ui";

const SOURCE_LABEL: Record<string, string> = { none: "None", youtube: "YouTube", spotify: "Spotify" };
let seekEnabled = false;
let seekDurationMs = 0;
let seekPositionMs = 0;
let currentTrackId: string | null = null;
let dragging = false;
let dragPositionMs = 0;
let dragTrackId: string | null = null;
let lastRenderedProgressKey = "";

export function bindSeekSlider(onSeek: (positionMs: number) => void): void {
  const slider = byId("np-progress");
  const tooltip = byId("np-tooltip");
  let pointerId: number | null = null;
  const setDragPosition = (clientX: number) => {
    const rect = slider.getBoundingClientRect();
    if (!rect.width) return;
    const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    dragPositionMs = Math.round(ratio * seekDurationMs);
    slider.setAttribute("aria-valuenow", String(dragPositionMs));
    slider.setAttribute("aria-valuetext", formatDuration(Math.floor(dragPositionMs / 1000)));
    byId("np-fill").style.width = `${ratio * 100}%`;
    byId("np-thumb").style.left = `${ratio * 100}%`;
    tooltip.textContent = formatDuration(Math.floor(dragPositionMs / 1000));
    tooltip.style.left = `${Math.max(1, Math.min(99, ratio * 100))}%`;
  };
  const finishDrag = (clientX?: number) => {
    if (!dragging) return;
    if (clientX !== undefined) setDragPosition(clientX);
    dragging = false;
    slider.classList.remove("is-dragging");
    tooltip.classList.add("hidden");
    if (pointerId !== null && slider.hasPointerCapture(pointerId)) slider.releasePointerCapture(pointerId);
    pointerId = null;
    if (seekEnabled) onSeek(dragPositionMs);
  };

  slider.addEventListener("pointerdown", (event) => {
    if (!seekEnabled || event.button !== 0) return;
    dragging = true;
    dragTrackId = currentTrackId;
    pointerId = event.pointerId;
    slider.setPointerCapture(event.pointerId);
    slider.classList.add("is-dragging");
    tooltip.classList.remove("hidden");
    setDragPosition(event.clientX);
    event.preventDefault();
  });
  slider.addEventListener("pointermove", (event) => {
    if (dragging && event.pointerId === pointerId) setDragPosition(event.clientX);
  });
  slider.addEventListener("pointerup", (event) => {
    if (event.pointerId === pointerId) finishDrag(event.clientX);
  });
  slider.addEventListener("pointercancel", () => finishDrag());
  slider.addEventListener("keydown", (event) => {
    if (!seekEnabled) return;
    let target: number;
    switch (event.key) {
      case "ArrowLeft":
        target = Math.max(0, seekPositionMs - 5_000);
        break;
      case "ArrowRight":
        target = Math.min(seekDurationMs, seekPositionMs + 5_000);
        break;
      case "Home":
        target = 0;
        break;
      case "End":
        target = seekDurationMs;
        break;
      default:
        return;
    }
    event.preventDefault();
    onSeek(target);
  });
}

export function renderDashboard(status: BotStatus): void {
  const snap = status.snapshot;
  const statusText = !status.running
    ? "Stopped"
    : snap?.online
      ? `Online${snap.bot_user ? ` as ${snap.bot_user}` : ""}`
      : "Connecting…";
  byId("dash-status").textContent = statusText;
  byId("dash-voice").textContent = snap?.voice_channel_id
    ? `Connected to ${snap.voice_channel_name ?? snap.voice_channel_id}${snap.guild_name ? ` · ${snap.guild_name}` : ""}`
    : "Not connected";
  const channelBitrate = snap?.voice_channel_bitrate;
  byId("dash-bitrate").textContent = channelBitrate ? `${Math.round(channelBitrate / 1000)} kbps` : "—";
  byId("dash-bitrate-tip").classList.toggle("hidden", !channelBitrate || channelBitrate >= 96_000);
  byId("dash-source").textContent = spSourceLabel(snap?.source ?? "none", Boolean(snap?.spotify.capture_active));

  const sp = snap?.spotify;
  const captureToggle = byId<HTMLInputElement>("dash-spotify-capture");
  captureToggle.checked = Boolean(sp?.capture_enabled);
  captureToggle.disabled = !status.running || !snap?.voice_channel_id;
  captureToggle.title = captureToggle.disabled && status.running ? "Join a voice channel first." : "Stream Spotify audio to Discord.";
  byId("dash-spotify-status").textContent = captureStatusLabel(sp);
  byId<HTMLButtonElement>("dash-join-shortcut").disabled = false;
  byId("dash-sp-device").textContent = sp?.device_name ?? "—";
  byId("dash-sp-state").textContent = sp ? connectLabel(sp.connect) : "—";
  byId("dash-sp-active").textContent = sp?.active ? (sp.playing ? "Yes, playing" : "Yes, paused") : "No";

  const pill = byId("bot-pill");
  const dot = pill.querySelector(".dot") as HTMLElement;
  dot.className = "dot " + (status.error ? "bad" : snap?.online ? "ok" : status.running ? "warn" : "");
  byId("bot-pill-text").textContent = statusText;

  const np = snap?.now_playing ?? null;
  const toggle = byId<HTMLButtonElement>("btn-toggle");
  const loaded = Boolean(np || sp?.active || sp?.capture_active);
  toggle.disabled = !loaded || Boolean(np?.preparing);
  toggle.textContent = !loaded || snap?.paused ? "▶" : "⏸";
  toggle.title = np?.preparing ? "Preparing track…" : loaded && snap?.paused ? "Resume" : "Pause";
  toggle.setAttribute("aria-label", toggle.title);
  toggle.setAttribute("aria-pressed", String(Boolean(loaded && !snap?.paused)));
  byId("np-fill").classList.toggle("paused", Boolean(loaded && snap?.paused));
  byId<HTMLButtonElement>("btn-skip").disabled = Boolean(sp?.capture_active);
  byId<HTMLButtonElement>("btn-skip").title = sp?.capture_active ? "Live Spotify capture cannot be skipped." : "Skip";
  const progress = byId("np-progress");
  const tooltip = byId("np-tooltip");
  const times = byId("np-pos").parentElement;
  currentTrackId = np?.id ?? null;
  if (dragging && dragTrackId !== currentTrackId) {
    dragging = false;
    progress.classList.remove("is-dragging");
    tooltip.classList.add("hidden");
  }
  seekDurationMs = (np?.duration_secs ?? 0) * 1000;
  seekPositionMs = (np?.position_secs ?? 0) * 1000;
  seekEnabled = Boolean(
    status.running &&
      snap?.source === "youtube" &&
      np &&
      !np.preparing &&
      !sp?.capture_active &&
      seekDurationMs > 0,
  );
  progress.classList.toggle("disabled", !seekEnabled);
  progress.setAttribute("aria-disabled", String(!seekEnabled));
  progress.setAttribute("aria-valuemin", "0");
  progress.setAttribute("aria-valuemax", String(seekDurationMs));
  progress.title = seekEnabled
    ? "Seek: drag or click; use Left/Right for 5 seconds, Home/End for track bounds."
    : np?.preparing
      ? "Still downloading..."
      : sp?.capture_active || snap?.source === "spotify"
        ? "Seeking is unavailable for Spotify playback."
        : np && !seekDurationMs
          ? "Track duration is not available."
          : "Nothing to seek";
  times?.classList.toggle("hidden", Boolean(sp?.capture_active || !np || np.preparing));
  const eyebrow = byId("np-eyebrow");
  if (sp?.capture_active) {
    lastRenderedProgressKey = "";
    eyebrow.textContent = snap?.paused ? "Paused · Spotify live capture" : "Streaming · Spotify live capture";
    byId("np-title").textContent = "Spotify (live capture)";
    byId("np-channel").textContent = "Live audio from the Spotify desktop app.";
    byId("np-pos").textContent = "";
    byId("np-dur").textContent = "";
    if (!dragging) {
      byId("np-fill").style.width = "0%";
      byId("np-thumb").style.left = "0%";
    }
    setArt(null);
  } else if (np) {
    eyebrow.textContent = np.preparing ? "Preparing… · YouTube" : np.paused ? "Paused · YouTube" : "Now playing · YouTube";
    byId("np-title").textContent = np.title;
    byId("np-channel").textContent = np.channel ?? "";
    const pos = np.position_secs;
    const progressKey = `${np.id}:${pos}:${np.duration_secs ?? ""}`;
    if (progressKey !== lastRenderedProgressKey) {
      byId("np-pos").textContent = formatDuration(pos);
      byId("np-dur").textContent = formatDuration(np.duration_secs);
      const pct = np.duration_secs ? Math.min(100, (pos / np.duration_secs) * 100) : 0;
      if (!dragging) {
        byId("np-fill").style.width = `${pct}%`;
        byId("np-thumb").style.left = `${pct}%`;
        progress.setAttribute("aria-valuenow", String(seekPositionMs));
        progress.setAttribute("aria-valuetext", formatDuration(pos));
      }
      lastRenderedProgressKey = progressKey;
    }
    setArt(np.thumbnail);
  } else if (sp?.active) {
    lastRenderedProgressKey = "";
    eyebrow.textContent = sp.playing ? "Now playing · Spotify Connect" : "Paused · Spotify Connect";
    byId("np-title").textContent = sp.track ?? "Spotify";
    byId("np-channel").textContent = "Track details are shown in the Spotify app.";
    byId("np-pos").textContent = "";
    byId("np-dur").textContent = "";
    if (!dragging) {
      byId("np-fill").style.width = "0%";
      byId("np-thumb").style.left = "0%";
    }
    setArt(null);
  } else {
    lastRenderedProgressKey = "";
    eyebrow.textContent = "Nothing playing";
    byId("np-title").textContent = "—";
    byId("np-channel").textContent = "";
    byId("np-pos").textContent = "0:00";
    byId("np-dur").textContent = "0:00";
    if (!dragging) {
      byId("np-fill").style.width = "0%";
      byId("np-thumb").style.left = "0%";
    }
    setArt(null);
  }

  const volume = byId<HTMLInputElement>("volume");
  if (document.activeElement !== volume && snap) {
    volume.value = String(snap.volume_percent);
    byId("volume-val").textContent = `${snap.volume_percent}%`;
  }
}

export function captureStatusLabel(sp: SpotifyRuntime | null | undefined): string {
  if (!sp) return "Spotify not running";
  if (sp.capture_status === "streaming") return "Streaming to Discord";
  if (sp.capture_status === "ready") return "Ready";
  if (sp.capture_status === "error") return `Error: ${sp.capture_error ?? "Spotify capture is unavailable."}`;
  return "Spotify not running";
}

function spSourceLabel(source: string, captured: boolean): string {
  return captured ? "Spotify capture" : SOURCE_LABEL[source] ?? "None";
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
