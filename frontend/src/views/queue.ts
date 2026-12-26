import type { BotStatus, TrackItem } from "../api";
import { api } from "../api";
import { byId, el, errorText, formatDuration } from "../ui";

let dragFrom: number | null = null;
let lastKey = "";

/** Renders the queue. Re-renders only when the content changes, to keep the drag state stable. */
export function renderQueue(status: BotStatus, onChange: () => void): void {
  const snap = status.snapshot?.queue;
  const current = snap?.current ?? null;
  byId("q-current").textContent = current ? current.title : "Nothing";
  const loop = byId<HTMLSelectElement>("loop-mode");
  if (snap && document.activeElement !== loop) loop.value = snap.loop_mode;

  const upcoming = snap?.upcoming ?? [];
  const key = JSON.stringify([current?.url, upcoming.map((t) => t.url + t.title)]);
  if (key === lastKey) return;
  lastKey = key;

  const list = byId("q-list");
  list.replaceChildren(...upcoming.map((item, i) => row(item, i, onChange)));
  byId("q-empty").classList.toggle("hidden", upcoming.length > 0);
}

function row(item: TrackItem, index: number, onChange: () => void): HTMLLIElement {
  const li = el("li", { class: "q-item", draggable: true });
  li.dataset.index = String(index);
  li.append(
    el("span", { class: "q-pos" }, [String(index + 1)]),
    el("span", { class: "q-title", title: item.title }, [item.title]),
    el("span", { class: "q-dur" }, [formatDuration(item.duration_secs)]),
    el("button", {
      class: "q-remove",
      title: "Remove",
      "aria-label": `Remove ${item.title}`,
      onclick: async () => {
        try {
          await api.control("remove", index + 1);
          onChange();
        } catch (e) {
          alert(errorText(e));
        }
      },
    }, ["✕"]),
  );

  li.addEventListener("dragstart", (e) => {
    dragFrom = index;
    li.classList.add("dragging");
    e.dataTransfer?.setData("text/plain", String(index));
  });
  li.addEventListener("dragend", () => {
    dragFrom = null;
    li.classList.remove("dragging");
    document.querySelectorAll(".drop-target").forEach((n) => n.classList.remove("drop-target"));
  });
  li.addEventListener("dragover", (e) => {
    e.preventDefault();
    li.classList.add("drop-target");
  });
  li.addEventListener("dragleave", () => li.classList.remove("drop-target"));
  li.addEventListener("drop", async (e) => {
    e.preventDefault();
    li.classList.remove("drop-target");
    if (dragFrom === null || dragFrom === index) return;
    const from = dragFrom + 1;
    const to = index + 1;
    dragFrom = null;
    try {
      await api.control("move", from, to);
      onChange();
    } catch (err) {
      alert(errorText(err));
    }
  });
  return li;
}
