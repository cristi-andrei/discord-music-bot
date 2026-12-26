import type { LogEntry } from "../api";
import { api } from "../api";
import { byId, el, errorText } from "../ui";

const MAX_LINES = 2000;
let lastSeq = 0;
let entries: LogEntry[] = [];

/** Pulls new log lines (incremental by sequence number) and re-renders the filtered view. */
export async function pollLogs(): Promise<void> {
  try {
    const fresh = await api.logsSince(lastSeq);
    if (fresh.length) {
      lastSeq = fresh[fresh.length - 1].seq;
      entries = entries.concat(fresh).slice(-MAX_LINES);
      render();
    }
  } catch (e) {
    byId("log-body").textContent = errorText(e);
  }
}

export function bindLogs(): void {
  const rerender = () => render();
  byId("log-level").addEventListener("change", rerender);
  byId("log-filter").addEventListener("input", rerender);
  byId("btn-log-clear").addEventListener("click", () => {
    entries = [];
    render();
  });
}

function render(): void {
  const level = byId<HTMLSelectElement>("log-level").value;
  const needle = byId<HTMLInputElement>("log-filter").value.trim().toLowerCase();
  const order = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];
  const minIndex = level ? order.indexOf(level) : 0;
  const shown = entries.filter((e) => {
    if (order.indexOf(e.level) < minIndex) return false;
    if (!needle) return true;
    return `${e.target} ${e.message}`.toLowerCase().includes(needle);
  });
  const body = byId("log-body");
  body.replaceChildren(
    ...shown.map((e) =>
      el("div", {}, [
        `${e.time} `,
        el("span", { class: `lvl lvl-${e.level}` }, [e.level]),
        ` ${e.target}: ${e.message}`,
      ]),
    ),
  );
  if (byId<HTMLInputElement>("log-follow").checked) {
    body.scrollTop = body.scrollHeight;
  }
}
