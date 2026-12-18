// Vite plugin: after a build, writes build-info/npm-packages.json, the npm packages whose code
// ended up in the bundle (name, version, folder). scripts/third-party.mjs turns that list into
// the license notice, so a new runtime dependency is picked up without editing anything.
// Build tools (vite, typescript, svelte-check...) are not in the bundle and so not in the list,
// except for the small helpers Vite injects itself, which are reported as `vite`.

import { readFileSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { join, dirname, sep } from "node:path";
import { fileURLToPath } from "node:url";

const web = join(dirname(fileURLToPath(import.meta.url)), "..");
const out = join(web, "build-info", "npm-packages.json");

// Folder of the package that holds `file`: the part after the last node_modules/,
// one segment (or two for @scope/name).
function packageDir(file) {
  const parts = file.split(/[\\/]/);
  const i = parts.lastIndexOf("node_modules");
  if (i < 0) return null;
  const n = parts[i + 1]?.startsWith("@") ? 2 : 1;
  return parts.slice(0, i + 1 + n).join(sep);
}

export default function bundledPackages() {
  return {
    name: "daemun-bundled-packages",
    apply: "build",
    generateBundle(_options, bundle) {
      const dirs = new Set();
      for (const chunk of Object.values(bundle)) {
        if (chunk.type !== "chunk") continue;
        for (const id of Object.keys(chunk.modules)) {
          const clean = id.replace(/^\0/, "").split("?")[0];
          if (clean.startsWith("vite/")) {
            dirs.add(join(web, "node_modules", "vite"));
          } else {
            const dir = packageDir(clean);
            if (dir) dirs.add(dir);
          }
        }
      }
      const packages = [...dirs]
        .filter((dir) => existsSync(join(dir, "package.json")))
        .map((dir) => {
          const pkg = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
          return { name: pkg.name, version: pkg.version, dir };
        })
        .sort((a, b) => a.name.localeCompare(b.name));
      mkdirSync(dirname(out), { recursive: true });
      writeFileSync(out, JSON.stringify(packages, null, 2) + "\n");
    },
  };
}
