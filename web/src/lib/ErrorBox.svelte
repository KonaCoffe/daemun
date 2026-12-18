<script lang="ts">
  import { describeError } from "../api";
  let { error }: { error: unknown } = $props();
</script>

{#if error}<p class="error-box" role="alert">{describeError(error)}</p>{/if}
