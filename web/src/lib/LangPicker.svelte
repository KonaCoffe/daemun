<script lang="ts">
  // The console's language (DESIGN §26); shown only when the server offers more than one.
  import { i18n, setLang, t } from "../i18n/index.svelte";
</script>

{#if i18n.langs.length > 1}
  <label class="lang">
    <span class="sr-only">{t("언어")}</span>
    <select value={i18n.lang} onchange={(e) => void setLang(e.currentTarget.value)} aria-label={t("언어")}>
      {#each i18n.langs as l (l.lang)}
        <option value={l.lang} lang={l.lang}>{l.name}</option>
      {/each}
    </select>
  </label>
{/if}
