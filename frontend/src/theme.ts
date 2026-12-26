import type { Theme } from "./api";

const media = window.matchMedia("(prefers-color-scheme: light)");
let current: Theme = "dark";

/** Applies dark/light; "system" follows the OS and updates live. */
export function applyTheme(theme: Theme): void {
  current = theme;
  resolve();
}

function resolve(): void {
  const effective = current === "system" ? (media.matches ? "light" : "dark") : current;
  document.documentElement.setAttribute("data-theme", effective);
}

media.addEventListener("change", () => {
  if (current === "system") resolve();
});
