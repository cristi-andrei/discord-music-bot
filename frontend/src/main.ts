import { api, type BotStatus, hintFor } from "./api";
import { bindSeekSlider, renderDashboard } from "./views/dashboard";
import { bindQueueAdd, renderQueue } from "./views/queue";
import { renderSources, refreshTools, bindToolButtons } from "./views/sources";
import { loadSettings, bindSettings, currentConfig } from "./views/settings";
import { bindLogs, pollLogs, setLogsActive } from "./views/logs";
import { byId, errorText, showBanner } from "./ui";
import { applyTheme } from "./theme";
import { bindVoicePicker, focusVoicePicker, refreshVoicePicker } from "./views/voice";

type View = "dashboard" | "queue" | "sources" | "settings" | "logs";
let view: View = "dashboard";
let toolsAt = 0;
let documentVisible = document.visibilityState === "visible";
let nativeWindowVisible = true;
let uiVisible = documentVisible;

function syncVisibility(): void {
  const visible = documentVisible && nativeWindowVisible;
  if (visible === uiVisible) return;
  uiVisible = visible;
  setLogsActive(visible && view === "logs");
  if (visible) {
    void refreshStatus();
    void refreshVoicePicker(currentConfig());
    if (view === "logs") void pollLogs();
  }
}

function show(next: View): void {
  view = next;
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((b) =>
    b.classList.toggle("active", b.dataset.view === next),
  );
  document.querySelectorAll<HTMLElement>(".view").forEach((v) =>
    v.classList.toggle("active", v.id === `view-${next}`),
  );
  setLogsActive(uiVisible && next === "logs");
  if (next === "sources") void refreshTools();
  if (next === "logs" && uiVisible) void pollLogs();
}

function renderStatus(status: BotStatus): void {
  const err = status.error ?? status.snapshot?.last_error ?? null;
  showBanner(err, err ? hintFor(err) : "");
  renderDashboard(status);
  renderQueue(status, () => void refreshStatus());
  renderSources(status, currentConfig());
}

async function refreshStatus(): Promise<void> {
  try {
    renderStatus(await api.botStatus());
  } catch (e) {
    showBanner(errorText(e));
  }
}

async function tick(): Promise<void> {
  if (!uiVisible) return;
  if (view === "logs") await pollLogs();
  if (view === "sources" && Date.now() - toolsAt > 30000) {
    toolsAt = Date.now();
    await refreshTools();
  }
}

function bindPlayback(): void {
  const act = async (action: string, value?: number) => {
    try {
      await api.control(action, value);
      await refreshStatus();
    } catch (e) {
      showBanner(errorText(e), hintFor(errorText(e)));
    }
  };
  bindSeekSlider((positionMs) => {
    void (async () => {
      try {
        await api.seek(positionMs);
        await refreshStatus();
      } catch (e) {
        showBanner(errorText(e), hintFor(errorText(e)));
      }
    })();
  });
  byId("btn-toggle").addEventListener("click", async () => {
    try {
      await api.togglePause();
      await refreshStatus();
    } catch (e) {
      showBanner(errorText(e), hintFor(errorText(e)));
    }
  });
  const toggleCapture = async (input: HTMLInputElement) => {
    try {
      await api.setSpotifyCapture(input.checked);
      await refreshStatus();
    } catch (e) {
      input.checked = false;
      showBanner(errorText(e), hintFor(errorText(e)));
      await refreshStatus();
    }
  };
  byId<HTMLInputElement>("dash-spotify-capture").addEventListener("change", (event) => {
    void toggleCapture(event.currentTarget as HTMLInputElement);
  });
  byId<HTMLInputElement>("src-spotify-capture").addEventListener("change", (event) => {
    void toggleCapture(event.currentTarget as HTMLInputElement);
  });
  const focusPicker = () => {
    show("dashboard");
    focusVoicePicker();
  };
  byId("dash-join-shortcut").addEventListener("click", focusPicker);
  byId("src-join-shortcut").addEventListener("click", focusPicker);
  byId("btn-skip").addEventListener("click", () => act("skip"));
  byId("btn-stop").addEventListener("click", () => act("stop"));
  byId("btn-shuffle").addEventListener("click", () => act("shuffle"));
  byId("btn-clear").addEventListener("click", () => {
    if (window.confirm("Clear all upcoming tracks?")) void act("clear");
  });
  byId("loop-mode").addEventListener("change", async () => {
    try {
      await api.control("loop", undefined, undefined, byId<HTMLSelectElement>("loop-mode").value);
      await refreshStatus();
    } catch (e) {
      showBanner(errorText(e));
    }
  });
  const volume = byId<HTMLInputElement>("volume");
  volume.addEventListener("input", () => {
    byId("volume-val").textContent = `${volume.value}%`;
  });
  volume.addEventListener("change", () => void act("volume", Number(volume.value)));
}

async function boot(): Promise<void> {
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((b) =>
    b.addEventListener("click", () => show(b.dataset.view as View)),
  );
  bindPlayback();
  bindVoicePicker(() => currentConfig(), () => void refreshStatus());
  void bindQueueAdd(refreshStatus);
  bindToolButtons();
  bindLogs();
  bindSettings(() => void refreshStatus());
  try {
    await loadSettings();
    if (uiVisible) await refreshVoicePicker(currentConfig());
  } catch (e) {
    showBanner(errorText(e));
    applyTheme("dark");
  }
  try {
    await api.listenStateUpdated((status) => {
      if (uiVisible) renderStatus(status);
    });
  } catch (e) {
    showBanner(errorText(e));
  }
  try {
    await api.listenVoiceUpdated(() => {
      if (uiVisible) void refreshVoicePicker(currentConfig());
    });
  } catch (e) {
    showBanner(errorText(e));
  }
  try {
    await api.listenWindowVisibility((visible) => {
      nativeWindowVisible = visible;
      syncVisibility();
    });
  } catch (e) {
    showBanner(errorText(e));
  }
  document.addEventListener("visibilitychange", () => {
    documentVisible = document.visibilityState === "visible";
    syncVisibility();
  });
  window.addEventListener("focus", () => {
    documentVisible = document.visibilityState === "visible";
    syncVisibility();
  });
  show(view);
  if (uiVisible) await refreshStatus();
  window.setInterval(() => void tick(), 1500);
}

if (window.__TAURI__) {
  void boot();
} else {
  document.body.insertAdjacentHTML("afterbegin", "<p style='padding:16px'>Open this UI through the desktop app.</p>");
}
