// Copies index.html and styles.css into dist/ (no bundler needed).
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
mkdirSync(join(root, "dist"), { recursive: true });
for (const file of ["index.html", "styles.css"]) {
  copyFileSync(join(root, file), join(root, "dist", file));
}
console.log("static files copied to dist/");
