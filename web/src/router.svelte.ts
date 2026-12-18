// History-API routing: the server answers every non-API path with index.html.

export const route = $state({ path: normalize(location.pathname) });

function normalize(p: string): string {
  return p.length > 1 ? p.replace(/\/+$/, "") : "/";
}

export function navigate(path: string, replace = false) {
  const next = normalize(path);
  if (next === route.path) return;
  if (replace) history.replaceState(null, "", next);
  else history.pushState(null, "", next);
  route.path = next;
  window.scrollTo(0, 0);
}

addEventListener("popstate", () => {
  route.path = normalize(location.pathname);
});

/** Turns same-origin `<a href="/...">` clicks into client-side navigation. */
export function interceptLinks(e: MouseEvent) {
  if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
  const a = (e.target as Element | null)?.closest?.("a");
  if (!a || a.target || a.hasAttribute("download")) return;
  const href = a.getAttribute("href");
  if (!href || !href.startsWith("/") || href.startsWith("//")) return;
  e.preventDefault();
  navigate(href);
}
