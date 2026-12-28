import type { BotStatus, TrackItem } from "../api";
import { api } from "../api";
import { byId, el, errorText, formatDuration } from "../ui";

let dragFrom: number | null = null;
let lastKey = "";

/** Re-renders only when queue IDs change, keeping drag state stable during status polls. */
export function renderQueue(status: BotStatus, onChange: () => void): void {
  const snap = status.snapshot?.queue;
  const liveCapture = Boolean(status.snapshot?.spotify.capture_active);
  const current = snap?.current ?? null;
  const preparing = Boolean(status.snapshot?.now_playing?.preparing);
  const preparingId = status.snapshot?.preparing_track_id ?? null;
  const displayCurrent = liveCapture ? "Spotify (live capture)" : current?.title ?? "Nothing";
  byId("q-current").textContent = displayCurrent;
  const loop = byId<HTMLSelectElement>("loop-mode");
  if (snap && document.activeElement !== loop) loop.value = snap.loop_mode;

  const upcoming = snap?.upcoming ?? [];
  byId("q-voice-hint").classList.toggle(
    "hidden",
    !status.snapshot || Boolean(status.snapshot.voice_channel_id) || upcoming.length === 0,
  );
  const key = JSON.stringify([
    liveCapture,
    current && [current.id, current.title, current.metadata_pending, current.download_progress],
    preparing,
    preparingId,
    upcoming.map((track) => [track.id, track.title, track.duration_secs, track.thumbnail, track.metadata_pending, track.download_progress]),
  ]);
  if (key === lastKey) return;
  lastKey = key;

  const list = byId("q-list");
  list.replaceChildren(
    ...(liveCapture ? [liveCaptureRow()] : current ? [currentRow(current, preparing)] : []),
    ...upcoming.map((item, index) => row(item, index, upcoming, onChange, item.id === preparingId)),
  );
  byId("q-empty").classList.toggle("hidden", upcoming.length > 0 || Boolean(current) || liveCapture);
}

function liveCaptureRow(): HTMLLIElement {
  const li = el("li", { class: "q-item q-current-item", "aria-current": "true" });
  li.append(
    el("span", { class: "q-art q-art-empty", "aria-hidden": "true" }, ["♪"]),
    el("span", { class: "q-pos", title: "Live source" }, ["●"]),
    el("span", { class: "q-title" }, ["Spotify (live capture)"]),
    el("span", { class: "q-source", title: "Spotify desktop audio" }, ["Spotify · Live"]),
    el("span", { class: "q-dur" }, ["LIVE"]),
  );
  return li;
}

function currentRow(item: TrackItem, preparing: boolean): HTMLLIElement {
  const li = el("li", { class: `q-item q-current-item${preparing ? " q-preparing" : ""}`, "aria-current": "true" });
  li.append(
    artwork(item),
    el("span", { class: "q-pos", title: "Now playing" }, ["▶"]),
    el("span", { class: "q-title", title: item.metadata_pending ? "Resolving YouTube metadata" : item.title }, [
      item.metadata_pending ? "Loading metadata…" : item.title,
    ]),
    el("span", { class: "q-source", title: preparing ? "Preparing before playback" : "YouTube" }, [
      item.metadata_pending ? "Resolving…" : item.download_progress ?? (preparing ? "Preparing…" : "▶ YouTube"),
    ]),
    el("span", { class: "q-dur" }, [formatDuration(item.duration_secs)]),
  );
  return li;
}

function row(item: TrackItem, index: number, upcoming: TrackItem[], onChange: () => void, preparing: boolean): HTMLLIElement {
  const li = el("li", { class: `q-item${preparing ? " q-preparing" : ""}`, draggable: true });
  li.dataset.index = String(index);
  li.dataset.trackId = item.id;
  li.append(
    artwork(item),
    el("span", { class: "q-pos" }, [String(index + 1)]),
    el("span", { class: "q-title", title: item.metadata_pending ? "Resolving YouTube metadata" : item.title }, [
      item.metadata_pending ? "Loading metadata…" : item.title,
    ]),
    el("span", { class: "q-source", title: preparing ? "Preparing next track" : "YouTube" }, [
      item.metadata_pending ? "Resolving…" : item.download_progress ?? (preparing ? "Preparing next…" : "▶ YouTube"),
    ]),
    el("span", { class: "q-dur" }, [formatDuration(item.duration_secs)]),
    el("div", { class: "q-actions" }, [
      actionButton("Play now", `Play ${item.title} now`, "▶", async () => {
        await run(() => api.queuePlayNow(index + 1, item.id), onChange);
      }),
      actionButton("Move up", `Move ${item.title} up`, "↑", async () => {
        if (index === 0) return;
        await moveTo(index, index, upcoming, onChange);
      }, index === 0),
      actionButton("Move down", `Move ${item.title} down`, "↓", async () => {
        if (index >= upcoming.length - 1) return;
        await moveTo(index, index + 2, upcoming, onChange);
      }, index >= upcoming.length - 1),
      actionButton("Remove", `Remove ${item.title}`, "✕", async () => {
        await run(() => api.queueRemove(index + 1, item.id), onChange);
      }),
    ]),
  );

  li.addEventListener("dragstart", (event) => {
    dragFrom = index;
    li.classList.add("dragging");
    event.dataTransfer?.setData("text/plain", item.id);
  });
  li.addEventListener("dragend", () => {
    dragFrom = null;
    li.classList.remove("dragging");
    clearDropIndicators();
  });
  li.addEventListener("dragover", (event) => {
    event.preventDefault();
    li.classList.remove("drop-before", "drop-after");
    li.classList.add(event.clientY < li.getBoundingClientRect().top + li.offsetHeight / 2 ? "drop-before" : "drop-after");
  });
  li.addEventListener("dragleave", () => li.classList.remove("drop-before", "drop-after"));
  li.addEventListener("drop", async (event) => {
    event.preventDefault();
    const from = dragFrom;
    const after = li.classList.contains("drop-after");
    clearDropIndicators();
    if (from === null) return;

    let targetIndex = index + (after ? 1 : 0);
    if (from < targetIndex) targetIndex -= 1;
    if (targetIndex === from || targetIndex < 0 || targetIndex >= upcoming.length) return;
    await moveTo(from, targetIndex + 1, upcoming, onChange);
  });
  return li;
}

function artwork(item: TrackItem): HTMLElement {
  if (item.thumbnail?.startsWith("https://")) {
    return el("img", { class: "q-art", src: item.thumbnail, alt: "" });
  }
  return el("span", { class: "q-art q-art-empty", "aria-hidden": "true" }, ["♪"]);
}

function actionButton(
  title: string,
  label: string,
  glyph: string,
  action: () => void | Promise<void>,
  disabled = false,
): HTMLButtonElement {
  return el("button", {
    type: "button",
    class: "q-action",
    title,
    "aria-label": label,
    disabled,
    onclick: () => void action(),
  }, [glyph]);
}

async function moveTo(fromIndex: number, toIndex: number, upcoming: TrackItem[], onChange: () => void): Promise<void> {
  const destination = upcoming[toIndex - 1];
  if (!destination) return;
  const source = upcoming[fromIndex];
  await run(
    () => api.queueMove(fromIndex + 1, toIndex, source.id, destination.id),
    onChange,
  );
}

async function run(action: () => Promise<void>, onChange: () => void): Promise<void> {
  try {
    await action();
  } catch (error) {
    alert(errorText(error));
  } finally {
    onChange();
  }
}

function clearDropIndicators(): void {
  document.querySelectorAll(".drop-before, .drop-after").forEach((node) =>
    node.classList.remove("drop-before", "drop-after"),
  );
}

export async function bindQueueAdd(onChange: () => Promise<void>): Promise<void> {
  const form = byId<HTMLFormElement>("queue-add-form");
  const input = byId<HTMLTextAreaElement>("queue-add-input");
  const message = byId("queue-add-message");
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = byId<HTMLButtonElement>("queue-add-button");
    button.disabled = true;
    message.textContent = "Resolving links…";
    message.classList.remove("error-text");
    try {
      const result = await api.enqueueUrl(input.value);
      const lines: string[] = [];
      if (result.added.length) lines.push(`Added ${result.added.length} track${result.added.length === 1 ? "" : "s"}.`);
      if (result.needs_join && result.added.length) lines.push("Use /join to start playback.");
      for (const error of result.errors) lines.push(`${error.input}: ${error.message}`);
      message.textContent = lines.join(" ");
      message.classList.toggle("error-text", result.errors.length > 0);
      if (result.added.length) input.value = "";
      await onChange();
    } catch (error) {
      message.textContent = errorText(error);
      message.classList.add("error-text");
    } finally {
      button.disabled = false;
    }
  });
}
