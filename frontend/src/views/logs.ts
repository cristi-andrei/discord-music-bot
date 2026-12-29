import type { LogEntry } from "../api";
import { api } from "../api";
import { byId, el, errorText } from "../ui";

const MAX_LINES = 2000;
const ROW_HEIGHT = 20;
const OVERSCAN_ROWS = 8;
let lastSeq = 0;
let entries: LogEntry[] = [];
let shown: LogEntry[] = [];
let active = false;
let renderedStart = -1;
let renderedEnd = -1;
let renderedCount = -1;

/** Pulls new log lines (incremental by sequence number) and re-renders the filtered view. */
export async function pollLogs(): Promise<void> {
  if (!active) return;
  try {
    const fresh = await api.logsSince(lastSeq);
    if (!active) return;
    if (fresh.length) {
      lastSeq = fresh[fresh.length - 1].seq;
      entries = entries.concat(fresh).slice(-MAX_LINES);
      render();
    }
  } catch (e) {
    if (active) byId("log-body").textContent = errorText(e);
  }
}

export function setLogsActive(value: boolean): void {
  active = value;
}

export function bindLogs(): void {
  const rerender = () => render();
  byId("log-level").addEventListener("change", rerender);
  byId("log-filter").addEventListener("input", rerender);
  byId("log-body").addEventListener("scroll", renderVisible);
  byId("btn-log-clear").addEventListener("click", () => {
    entries = [];
    render();
  });
}

function render(): void {
  if (!active) return;
  const level = byId<HTMLSelectElement>("log-level").value;
  const needle = byId<HTMLInputElement>("log-filter").value.trim().toLowerCase();
  const order = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];
  const minIndex = level ? order.indexOf(level) : 0;
  shown = entries.filter((e) => {
    if (order.indexOf(e.level) < minIndex) return false;
    if (!needle) return true;
    return `${e.target} ${e.message}`.toLowerCase().includes(needle);
  });
  renderedStart = -1;
  renderedEnd = -1;
  renderedCount = -1;
  const body = byId("log-body");
  const follow = byId<HTMLInputElement>("log-follow").checked;
  if (!follow) {
    body.scrollTop = 0;
  }
  renderVisible();
  if (follow) {
    body.scrollTop = body.scrollHeight;
    renderVisible();
  }
}

function renderVisible(): void {
  if (!active) return;
  const body = byId("log-body");
  const visibleRows = Math.ceil(body.clientHeight / ROW_HEIGHT);
  const maxStart = Math.max(0, shown.length - visibleRows);
  const start = Math.min(maxStart, Math.max(0, Math.floor(body.scrollTop / ROW_HEIGHT) - OVERSCAN_ROWS));
  const end = Math.min(shown.length, start + visibleRows + OVERSCAN_ROWS * 2);
  if (start === renderedStart && end === renderedEnd && shown.length === renderedCount) return;
  renderedStart = start;
  renderedEnd = end;
  renderedCount = shown.length;
  const top = el("div", { class: "log-spacer", style: `height:${start * ROW_HEIGHT}px` });
  const bottom = el("div", { class: "log-spacer", style: `height:${(shown.length - end) * ROW_HEIGHT}px` });
  const rows = shown.slice(start, end).map((entry) =>
    el("div", { class: "log-line", title: `${entry.time} ${entry.level} ${entry.target}: ${entry.message}` }, [
      `${entry.time} `,
      el("span", { class: `lvl lvl-${entry.level}` }, [entry.level]),
      ` ${entry.target}: ${entry.message}`,
    ]),
  );
  body.replaceChildren(top, ...rows, bottom);
}
