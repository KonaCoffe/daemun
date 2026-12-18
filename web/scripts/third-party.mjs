// Prints the license notice (Markdown) for what the web console ships: every npm package in
// build-info/npm-packages.json (written by the build, see bundled-packages.mjs) and every file
// vendored under src/ with a LICENSE-<name>.txt next to it (the subset fonts). Exits with 1 if a
// license is not on the allow-list of docs/DESIGN.md §4 (plus OFL-1.1 for fonts).
//
//   npm run build && node scripts/third-party.mjs > ../target/THIRDPARTY-web.md

import { readFileSync, readdirSync, statSync, existsSync } from "node:fs";
import { join, dirname, relative } from "node:path";
import { fileURLToPath } from "node:url";

const web = join(dirname(fileURLToPath(import.meta.url)), "..");
const listFile = join(web, "build-info", "npm-packages.json");

const ALLOWED = new Set([
  "MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unicode-3.0",
  "OFL-1.1", // fonts only: embedded as files, not linked code
]);

// True when an SPDX expression is satisfied by ALLOWED: `A OR B` needs one side, `A AND B`
// both. Parentheses are dropped, which is enough for the flat expressions npm packages use.
function allowed(expr) {
  const flat = expr.replace(/[()]/g, " ").trim();
  return flat.split(/\s+OR\s+/).some((alt) => alt.split(/\s+AND\s+/).every((id) => ALLOWED.has(id.trim())));
}

function licenseOf(pkg) {
  const l = pkg.license ?? pkg.licenses;
  if (typeof l === "string") return l;
  if (Array.isArray(l)) return l.map((x) => x.type ?? x).join(" OR ");
  if (l && typeof l === "object") return l.type ?? "UNKNOWN";
  return "UNKNOWN";
}

function licenseText(dir) {
  const file = readdirSync(dir).find((f) => /^(licen[sc]e|copying)(\.(md|txt))?$/i.test(f));
  if (!file) return null;
  // Some tools (vite) append the licenses of what *they* bundle; none of that is in the console.
  return readFileSync(join(dir, file), "utf8").split(/^#+ Licenses of bundled dependencies/im)[0].trim();
}

function walk(dir) {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

if (!existsSync(listFile)) {
  console.error(`${relative(process.cwd(), listFile)} is missing: run \`npm run build\` first`);
  process.exit(2);
}

const entries = [];
const bad = [];

for (const { name, version, dir } of JSON.parse(readFileSync(listFile, "utf8"))) {
  const pkg = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  const license = licenseOf(pkg);
  const text = licenseText(dir);
  if (!allowed(license)) bad.push(`${name}@${version}: ${license}`);
  if (!text) bad.push(`${name}@${version}: no license file in the package`);
  entries.push({ title: `${name} ${version}`, license, source: pkg.homepage ?? `https://www.npmjs.com/package/${name}`, text });
}

// Vendored files: src/**/LICENSE-<name>.txt. The license id comes from the npm package the
// files were made from (<name> or @fontsource/<name>) when it is installed.
for (const file of walk(join(web, "src")).filter((f) => /[\\/]LICENSE-[^\\/]+\.txt$/.test(f))) {
  const name = file.match(/LICENSE-([^\\/]+)\.txt$/)[1];
  const from = [name, `@fontsource/${name}`].map((n) => join(web, "node_modules", n, "package.json")).find(existsSync);
  const pkg = from ? JSON.parse(readFileSync(from, "utf8")) : null;
  const license = pkg ? licenseOf(pkg) : "UNKNOWN";
  if (!allowed(license)) bad.push(`${relative(web, file)}: ${license}`);
  entries.push({
    title: `${pkg?.name ?? name}${pkg ? " " + pkg.version : ""} (subset in web/${relative(web, dirname(file)).replaceAll("\\", "/")})`,
    license,
    source: pkg?.homepage ?? "",
    text: readFileSync(file, "utf8").trim(),
  });
}

if (bad.length) {
  console.error("web console: licenses not on the allow-list:\n  " + bad.join("\n  "));
  process.exit(1);
}

let md = "## Web console (npm packages and fonts)\n\n";
md += "Code and files built into the web console that `daemun.exe` serves.\n\n";
for (const e of entries) md += `- ${e.title}: ${e.license}\n`;
for (const e of entries) {
  md += `\n### ${e.title}\n\n${e.license}${e.source ? ` · <${e.source}>` : ""}\n\n\`\`\`text\n${e.text}\n\`\`\`\n`;
}
process.stdout.write(md);
