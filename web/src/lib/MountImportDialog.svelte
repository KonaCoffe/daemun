<script lang="ts">
  // CSV of account mounts: pick a file, see what it would change, then apply (DESIGN §23).
  import { api, type ImportMode, type ImportReport, type Mount } from "../api";
  import ErrorBox from "./ErrorBox.svelte";
  import { t, parts } from "../i18n/index.svelte";

  let { onsaved }: { onsaved: (message: string) => void } = $props();

  let dialog: HTMLDialogElement;
  let input: HTMLInputElement;
  let file = $state<File | null>(null);
  let mode = $state<ImportMode>("merge");
  let report = $state<ImportReport | null>(null);
  let error: unknown = $state(null);
  let busy = $state(false);

  export function open() {
    file = null;
    mode = "merge";
    report = null;
    error = null;
    if (input) input.value = "";
    dialog.showModal();
  }

  /** Checks the file again whenever it or the mode changes. */
  async function check() {
    report = null;
    error = null;
    if (!file) return;
    busy = true;
    try {
      report = await api.importMounts(file, mode, true);
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  function picked() {
    file = input.files?.[0] ?? null;
    void check();
  }

  async function apply(e: SubmitEvent) {
    e.preventDefault();
    if (!file || !report || report.errors.length || !report.changes.length) return;
    busy = true;
    error = null;
    try {
      const done = await api.importMounts(file, mode, false);
      dialog.close();
      onsaved(t("계정 {n}개의 공유 폴더 연결을 바꿨습니다", { n: done.changes.length }));
    } catch (err) {
      error = err;
    } finally {
      busy = false;
    }
  }

  const show = (m: Mount) => `${m.path} → ${m.share}${m.sub ? " " + m.sub : ""} (${m.perm})`;
  const ready = $derived(!!report && report.errors.length === 0 && report.changes.length > 0);
</script>

<dialog bind:this={dialog} class="wide">
  <form onsubmit={apply}>
    <h2>{t("CSV로 공유 폴더 연결 가져오기")}</h2>
    <p class="hint">
      {#each parts("첫 줄은 {header}입니다.") as p, i (i)}{#if p.slot === "header"}<code>user,path,share,sub,perm</code>{:else}{p.text}{/if}{/each}
      {t("Excel에서 저장한 CSV(UTF-8 또는 CP949)를 그대로 쓸 수 있습니다.")}
      <a href={api.exportMountsUrl()} download>{t("지금 목록을 CSV로 받기")}</a>
    </p>
    <div class="field">
      <label for="csvf">{t("파일")}</label>
      <input id="csvf" type="file" accept=".csv,text/csv" bind:this={input} onchange={picked} />
    </div>
    <fieldset class="kinds">
      <legend class="group-label">{t("방식")}</legend>
      <label><input type="radio" value="merge" bind:group={mode} onchange={check} />{t("합치기: 파일에 있는 연결만 추가하거나 바꿉니다")}</label>
      <label><input type="radio" value="replace" bind:group={mode} onchange={check} />{t("바꾸기: 파일에 나온 계정은 파일 내용만 남깁니다")}</label>
    </fieldset>

    {#if busy && !report}<p class="loading">{t("확인 중…")}</p>{/if}
    {#if report}
      <p class="hint">{t("{n}행, {encoding}로 읽음", { n: report.rows, encoding: report.encoding })}</p>
      {#if report.errors.length}
        <div class="import-errors" role="alert">
          <p><strong>{t("{n}개 행이 잘못되어 아무것도 바꾸지 않습니다.", { n: report.errors.length })}</strong></p>
          <table>
            <thead><tr><th>{t("줄")}</th><th>{t("문제")}</th></tr></thead>
            <tbody>
              {#each report.errors as e (e.line + e.message)}
                <tr><td class="mono">{e.line}</td><td>{e.message}</td></tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if report.changes.length === 0}
        <p>{t("바뀌는 것이 없습니다.")}</p>
      {:else}
        <ul class="import-changes">
          {#each report.changes as c (c.user)}
            <li>
              <strong>{c.user}</strong>
              <ul>
                {#each c.added as m (m.path)}<li class="add mono">+ {show(m)}</li>{/each}
                {#each c.changed as m (m.path)}<li class="change mono">~ {show(m)}</li>{/each}
                {#each c.removed as m (m.path)}<li class="remove mono">− {show(m)}</li>{/each}
              </ul>
            </li>
          {/each}
        </ul>
        <p class="hint">{t("적용하면 접속 중인 세션에도 바로 반영됩니다.")}</p>
      {/if}
    {/if}
    <ErrorBox {error} />
    <div class="row">
      <button type="button" class="btn btn-quiet" onclick={() => dialog.close()}>{t("닫기")}</button>
      <button class="btn btn-primary" disabled={!ready || busy}>
        {ready ? t("계정 {n}개에 적용", { n: report?.changes.length ?? 0 }) : t("적용")}
      </button>
    </div>
  </form>
</dialog>
