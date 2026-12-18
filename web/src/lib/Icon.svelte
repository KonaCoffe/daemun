<script lang="ts" module>
  // Inner markup of ../assets/icons/icon-*.svg, stroked with currentColor.
  const files = import.meta.glob("../assets/icons/icon-*.svg", { query: "?raw", import: "default", eager: true }) as Record<string, string>;
  const icons: Record<string, string> = {};
  for (const [path, text] of Object.entries(files)) {
    const name = path.replace(/^.*icon-|\.svg$/g, "");
    icons[name] = text.replace(/^[\s\S]*?<svg[^>]*>|<\/svg>\s*$/g, "").trim();
  }
</script>

<script lang="ts">
  let { name }: { name: string } = $props();
</script>

<svg class="i" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{@html icons[name] ?? ""}</svg>
