// xterm.js writes its theme and cell sizes into `<style>` elements. The console's CSP has
// no 'unsafe-inline', so the browser refuses those; this copies their text into
// constructable style sheets, which CSP does not govern, and keeps the copies current.

/** Mirrors every `<style>` under `root` into `document.adoptedStyleSheets`. Returns a stop function. */
export function mirrorStyles(root: HTMLElement): () => void {
  const before = [...document.adoptedStyleSheets];
  const sheets = new Map<HTMLStyleElement, CSSStyleSheet>();
  const sync = () => {
    for (const [el] of sheets) if (!root.contains(el)) sheets.delete(el);
    for (const el of root.querySelectorAll("style")) {
      let sheet = sheets.get(el);
      if (!sheet) {
        sheet = new CSSStyleSheet();
        sheets.set(el, sheet);
      }
      sheet.replaceSync(el.textContent ?? "");
    }
    document.adoptedStyleSheets = [...before, ...sheets.values()];
  };
  const watch = new MutationObserver(sync);
  watch.observe(root, { subtree: true, childList: true, characterData: true });
  sync();
  return () => {
    watch.disconnect();
    document.adoptedStyleSheets = before;
  };
}
