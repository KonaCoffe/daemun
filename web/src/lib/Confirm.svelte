<script lang="ts">
  // A modal yes/no in the console's style; `ask` resolves true on confirm.
  import { t } from "../i18n/index.svelte";
  let dialog: HTMLDialogElement;
  let title = $state("");
  let body = $state("");
  let action = $state("");
  let resolve: (ok: boolean) => void = () => {};

  export function ask(t: string, b: string, a: string): Promise<boolean> {
    title = t;
    body = b;
    action = a;
    dialog.showModal();
    return new Promise((r) => (resolve = r));
  }

  function done(ok: boolean) {
    dialog.close();
    resolve(ok);
  }
</script>

<dialog bind:this={dialog} onclose={() => resolve(false)}>
  <form onsubmit={(e) => { e.preventDefault(); done(true); }}>
    <h2>{title}</h2>
    <p>{body}</p>
    <div class="row mt-l">
      <button type="button" class="btn btn-quiet" onclick={() => done(false)}>{t("취소")}</button>
      <button class="btn btn-danger">{action}</button>
    </div>
  </form>
</dialog>
