<script lang="ts">
  // Asks for the administrator's own password before a change a stolen session must not be
  // enough for (DESIGN §12.4). Stays open, with the reason, until `run` succeeds.
  import type { Snippet } from "svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import { t } from "../i18n/index.svelte";

  let { children }: { children?: Snippet } = $props();

  let dialog: HTMLDialogElement;
  let title = $state("");
  let body = $state("");
  let action = $state("");
  let password = $state("");
  let error: unknown = $state(null);
  let busy = $state(false);
  let run: (password: string) => Promise<void> = async () => {};

  export function ask(heading: string, text: string, button: string, fn: (password: string) => Promise<void>) {
    title = heading;
    body = text;
    action = button;
    run = fn;
    password = "";
    error = null;
    dialog.showModal();
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    busy = true;
    try {
      await run(password);
      dialog.close();
    } catch (err) {
      error = err;
    } finally {
      password = "";
      busy = false;
    }
  }
</script>

<dialog bind:this={dialog}>
  <form onsubmit={submit}>
    <h2>{title}</h2>
    {#if body}<p>{body}</p>{/if}
    {@render children?.()}
    <div class="field mt-l">
      <label for="own-pw">{t("내 비밀번호")}</label>
      <input id="own-pw" type="password" autocomplete="current-password" required bind:value={password} />
      <p class="hint">{t("본인인지 다시 확인합니다.")}</p>
    </div>
    <ErrorBox {error} />
    <div class="row">
      <button type="button" class="btn btn-quiet" onclick={() => dialog.close()}>{t("취소")}</button>
      <button class="btn btn-primary" disabled={busy}>{action}</button>
    </div>
  </form>
</dialog>
