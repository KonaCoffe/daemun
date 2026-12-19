<script lang="ts">
  import { usage } from "./format";
  import { t } from "../i18n/index.svelte";

  let { used, quota }: { used: number | null; quota: string | number | null } = $props();
  const u = $derived(usage(used, quota));
</script>

{#if u}
  <div class="meter" class:full={u.ratio >= 0.95}>
    <span>{u.text}</span>
    <i><b style:width="{u.ratio * 100}%"></b></i>
  </div>
{:else}
  <span class="muted">{t("제한 없음")}</span>
{/if}
