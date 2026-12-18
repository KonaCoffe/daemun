<script lang="ts">
  import { usage } from "./format";

  let { used, quota }: { used: number | null; quota: string | number | null } = $props();
  const u = $derived(usage(used, quota));
</script>

{#if u}
  <div class="meter" class:full={u.ratio >= 0.95}>
    <span>{u.text}</span>
    <i><b style:width="{u.ratio * 100}%"></b></i>
  </div>
{:else}
  <span class="muted">제한 없음</span>
{/if}
