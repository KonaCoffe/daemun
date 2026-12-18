# Daemun web console (SPA)

Svelte 5 + Vite + TypeScript. `daemun-web` embeds `web/dist` into `daemun.exe` at build time.

```
npm ci
npm run build      # -> web/dist, then `cargo build` embeds it
npm run dev        # Vite on :5173, proxies /api to a running `daemun run` on 127.0.0.1:8022
npm run check      # svelte-check
npm run fonts      # regenerate src/fonts after adding UI text with new Korean characters
```

- Without `web/dist`, debug builds embed a placeholder page (`crates/daemun-web/placeholder`)
  and print a cargo warning; release builds fail unless `DAEMUN_ALLOW_NO_WEB=1`.
  Debug builds read `web/dist` from disk at runtime, so `npm run build` needs no cargo rebuild.
- CSP is `default-src 'self'`: no inline `style="..."`, no Svelte transitions, no CDN, no
  `data:` URIs (`assetsInlineLimit: 0`).
- Fonts (Gowun Batang, IBM Plex Sans KR, IBM Plex Mono; SIL OFL 1.1) are subsets of the
  `@fontsource` slices with only the characters the UI uses; other text falls back to system fonts.
- `src/api.ts` mirrors `crates/daemun-core/src/api.rs` field for field.
