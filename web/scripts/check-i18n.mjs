// Checks that the console can be fully translated (docs/DESIGN.md §26):
// - every Korean string in web/src is a double-quoted literal (a key for t()), not bare markup
//   text, an attribute value, a template literal or a single-quoted string;
// - the English pack (crates/daemun-web/i18n/en.*.json) has every such key, with the same
//   {placeholders} in each form;
// - the English pack has no key the console no longer uses.
// tx("context", "…") keys are "context|…" in the pack.
// A line that holds `i18n-ignore` is skipped (e.g. a language's own name). Exits with 1 on a miss.

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, dirname, relative } from "node:path";
import { fileURLToPath } from "node:url";

const web = join(dirname(fileURLToPath(import.meta.url)), "..");
const src = join(web, "src");
const packDir = join(web, "..", "crates", "daemun-web", "i18n");
const HANGUL = /[\u3131-\u318e\uac00-\ud7a3]/;

function walk(dir) {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) return name === "fonts" ? [] : walk(p);
    return /\.(svelte|ts)$/.test(name) ? [p] : [];
  });
}

/** Blanks comments, keeping line breaks so line numbers stay right. */
function stripComments(text, svelte) {
  let out = "";
  let i = 0;
  let quote = null;
  while (i < text.length) {
    const c = text[i];
    if (quote) {
      out += c;
      if (c === "\\") out += text[++i] ?? "";
      else if (c === quote || (c === "\n" && quote !== "`")) quote = null;
      i++;
      continue;
    }
    if (svelte && text.startsWith("<!--", i)) {
      const end = text.indexOf("-->", i);
      const stop = end < 0 ? text.length : end + 3;
      out += text.slice(i, stop).replace(/[^\n]/g, " ");
      i = stop;
    } else if (text.startsWith("/*", i)) {
      const end = text.indexOf("*/", i);
      const stop = end < 0 ? text.length : end + 2;
      out += text.slice(i, stop).replace(/[^\n]/g, " ");
      i = stop;
    } else if (text.startsWith("//", i) && !/[:\\]$/.test(out)) {
      while (i < text.length && text[i] !== "\n") i++;
    } else {
      if (c === '"' || c === "`" || (c === "'" && /[\s(,=:[{?!&|+]$/.test(out))) quote = c;
      out += c;
      i++;
    }
  }
  return out;
}

const holes = (s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(",");
const forms = (v) => (typeof v === "string" ? [v] : Object.values(v));

const used = new Map(); // key -> first place
const problems = [];

for (const file of walk(src)) {
  const name = relative(web, file);
  const svelte = file.endsWith(".svelte");
  const text = readFileSync(file, "utf8");
  const original = text.split("\n");
  const lines = stripComments(text, svelte).split("\n");
  let inScript = !svelte;
  lines.forEach((line, n) => {
    const at = `${name}:${n + 1}`;
    if (svelte && /<script[\s>]/.test(line)) inScript = true;
    const markup = svelte && !inScript;
    if (svelte && /<\/script>/.test(line)) inScript = false;
    if (original[n].includes("i18n-ignore") || !HANGUL.test(line)) return;
    let rest = line;
    for (const m of line.matchAll(/\btx\(\s*"([\w-]+)",\s*"((?:[^"\\]|\\.)*)"/g)) {
      const key = `${m[1]}|${JSON.parse(`"${m[2]}"`)}`;
      if (!used.has(key)) used.set(key, at);
      rest = rest.replace(m[0], "");
    }
    const scan = rest;
    for (const m of scan.matchAll(/"((?:[^"\\]|\\.)*)"/g)) {
      if (!HANGUL.test(m[1])) continue;
      if (markup && /=\s*$/.test(scan.slice(0, m.index))) {
        problems.push(`${at}: Korean attribute value; use attr={t("…")}: "${m[1]}"`);
      } else {
        const key = JSON.parse(`"${m[1]}"`);
        if (!used.has(key)) used.set(key, at);
      }
      rest = rest.replace(m[0], "");
    }
    if (HANGUL.test(rest)) problems.push(`${at}: Korean outside a "…" literal (wrap it in t("…")): ${line.trim()}`);
  });
}

const pack = {};
for (const f of readdirSync(packDir).filter((f) => /^en\..*json$/.test(f)).sort()) {
  Object.assign(pack, JSON.parse(readFileSync(join(packDir, f), "utf8")).messages);
}
for (const [key, at] of used) {
  const v = pack[key];
  if (v === undefined) problems.push(`${at}: the English pack has no message for "${key}"`);
  else if (forms(v).some((f) => holes(f) !== holes(key.replace(/^[\w-]+\|/, ""))))
    problems.push(`${at}: English message for "${key}" has other {placeholders}`);
}
for (const key of Object.keys(pack)) {
  if (!used.has(key)) problems.push(`en.*.json: "${key}" is not used by the console`);
}

if (problems.length) {
  for (const p of problems) console.error(p);
  console.error(`${problems.length} i18n problem(s)`);
  process.exit(1);
}
console.log(`i18n: ${used.size} messages, all in the English pack`);
