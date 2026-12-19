// Console languages (docs/DESIGN.md §26). The console is written in Korean and looks its text
// up by that Korean source string (gettext style):
//   t("계정")                       the message
//   t("파일 {n}개", { n: 3 })        fills {name} placeholders; a plural-forms message is
//                                    chosen by n (Intl.PluralRules)
//   parts("…{cmd}…")                 splits around placeholders that are not in params, so a
//                                    template can put markup (<code>, a link) there without {@html}
//   tx("column", "계정")             the same Korean where another language needs other words:
//                                    the pack key is "column|계정"; without it, as t("계정")
// The server sends the packs: GET /i18n/langs.json and /i18n/<lang>.json, built in or from
// <data folder>/i18n/*.json. Korean needs no pack. A message missing from a pack shows in
// English, and failing that in the Korean source.
//
// The choice lives in localStorage ("daemun.lang"); with none, the console is in Korean.
// Every t() call reads `i18n.lang`, so templates redraw when it changes.

export interface Lang {
  lang: string;
  name: string;
}

type Message = string | Partial<Record<Intl.LDMLPluralRule, string>>;
type Messages = Record<string, Message>;
export type Params = Record<string, string | number>;

const SOURCE = "ko";
const FALLBACK = "en";
const KEY = "daemun.lang";

export const i18n = $state({
  lang: SOURCE,
  langs: [{ lang: SOURCE, name: "한국어" }] as Lang[], // i18n-ignore: its own name
});

let dict: Messages = {};
let fallback: Messages = {};

async function fetchJson<T>(path: string): Promise<T | null> {
  try {
    const r = await fetch(path, { credentials: "same-origin" });
    return r.ok ? ((await r.json()) as T) : null;
  } catch {
    return null;
  }
}

function saved(): string | null {
  try {
    return localStorage.getItem(KEY);
  } catch {
    return null;
  }
}

/** Loads the language list and the chosen language; called once before the first draw. */
export async function initI18n() {
  const langs = await fetchJson<Lang[]>("/i18n/langs.json");
  if (langs?.length) i18n.langs = langs;
  const want = saved();
  if (want && want !== SOURCE && i18n.langs.some((l) => l.lang === want)) await setLang(want, false);
  else document.documentElement.lang = SOURCE;
}

/** Switches the console to `lang`; unknown or unreachable packs leave it as it was. */
export async function setLang(lang: string, remember = true) {
  if (lang === SOURCE) {
    dict = {};
    fallback = {};
  } else {
    const [d, f] = await Promise.all([
      fetchJson<Messages>(`/i18n/${encodeURIComponent(lang)}.json`),
      lang === FALLBACK ? Promise.resolve({}) : fetchJson<Messages>(`/i18n/${FALLBACK}.json`),
    ]);
    if (!d) return;
    dict = d;
    fallback = f ?? {};
  }
  if (remember) {
    try {
      localStorage.setItem(KEY, lang);
    } catch {
      // private mode: the choice lasts for this page only
    }
  }
  document.documentElement.lang = lang;
  i18n.lang = lang;
}

function pick(m: Message | undefined, params: Params | undefined, lang: string): string | undefined {
  if (m === undefined || typeof m === "string") return m;
  const n = typeof params?.n === "number" ? params.n : NaN;
  const form = Number.isNaN(n) ? "other" : new Intl.PluralRules(lang).select(n);
  return m[form] ?? m.other;
}

function raw(source: string, params?: Params, context?: string): string {
  const lang = i18n.lang; // read first: makes every caller reactive to the language
  if (lang === SOURCE) return source;
  const keys = context ? [`${context}|${source}`, source] : [source];
  for (const k of keys) {
    const hit = pick(dict[k], params, lang) ?? pick(fallback[k], params, FALLBACK);
    if (hit !== undefined) return hit;
  }
  return source;
}

function fill(s: string, params?: Params): string {
  if (!params) return s;
  return s.replace(/\{(\w+)\}/g, (m, name: string) => (name in params ? String(params[name]) : m));
}

/** `source` (the Korean text) in the current language, placeholders filled. */
export function t(source: string, params?: Params): string {
  return fill(raw(source, params), params);
}

/** `source` as used in `context` (a short ASCII word such as "column"), placeholders filled. */
export function tx(context: string, source: string, params?: Params): string {
  return fill(raw(source, params, context), params);
}

export type Part = { text: string; slot?: undefined } | { slot: string; text?: undefined };

/** `source` in the current language, split around the placeholders that are not in `params`. */
export function parts(source: string, params?: Params): Part[] {
  const s = raw(source, params);
  const out: Part[] = [];
  let last = 0;
  for (const m of s.matchAll(/\{(\w+)\}/g)) {
    if (params && m[1] in params) continue;
    if (m.index > last) out.push({ text: fill(s.slice(last, m.index), params) });
    out.push({ slot: m[1] });
    last = m.index + m[0].length;
  }
  if (last < s.length) out.push({ text: fill(s.slice(last), params) });
  return out;
}
