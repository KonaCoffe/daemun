export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

/** "3일 4시간", "14분", "40초". */
export function duration(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return h > 0 ? `${d}일 ${h}시간` : `${d}일`;
  if (h > 0) return m > 0 ? `${h}시간 ${m}분` : `${h}시간`;
  if (m > 0) return `${m}분`;
  return `${Math.max(0, Math.floor(secs))}초`;
}

const pad = (n: number) => String(n).padStart(2, "0");

/** HH:MM:SS today, otherwise MM-DD HH:MM. */
export function clock(unix: number): string {
  const t = new Date(unix * 1000);
  const now = new Date();
  const hm = `${pad(t.getHours())}:${pad(t.getMinutes())}`;
  if (t.toDateString() === now.toDateString()) return `${hm}:${pad(t.getSeconds())}`;
  return `${pad(t.getMonth() + 1)}-${pad(t.getDate())} ${hm}`;
}

export function ago(ms: number): string {
  const s = Math.round((Date.now() - ms) / 1000);
  return s < 60 ? "방금" : `${duration(s)} 전`;
}

export const PERMS = [
  { key: "r", label: "읽기", long: "읽기" },
  { key: "w", label: "쓰기", long: "쓰기" },
  { key: "d", label: "삭제", long: "삭제·이름 변경" },
  { key: "m", label: "폴더", long: "폴더 만들기" },
] as const;

/** "10GB" style limit as the server prints it, made readable. */
export function limit(q: string | number | null | undefined): string {
  if (q === null || q === undefined) return "";
  if (typeof q === "number") return bytes(q);
  return q.replace(/^(\d+)([KMGT]?B)$/, "$1 $2");
}

/** "3.1 GB / 10 GB" with the fraction used (0-1), or null when there is no limit. */
export function usage(used: number | null, q: string | number | null): { text: string; ratio: number } | null {
  if (q === null) return null;
  const total = typeof q === "number" ? q : parseSize(q);
  const u = used ?? 0;
  return { text: `${used === null ? "계산 중" : bytes(u)} / ${limit(q)}`, ratio: total > 0 ? Math.min(1, u / total) : 0 };
}

export function parseSize(s: string): number {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([KMGT]?)(?:I?B)?\s*$/i.exec(s);
  if (!m) return NaN;
  const pow = { "": 0, K: 1, M: 2, G: 3, T: 4 }[m[2].toUpperCase() as "" | "K" | "M" | "G" | "T"];
  return Math.round(parseFloat(m[1]) * 1024 ** pow);
}
