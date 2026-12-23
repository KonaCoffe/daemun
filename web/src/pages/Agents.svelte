<script lang="ts">
  // Agents on other servers (DESIGN §18): what `daemun agent` does.
  import { api, type AgentInfo, type AgentToken, type AgentUpdateResult } from "../api";
  import { app } from "../state.svelte";
  import { PERMS, clock, duration } from "../lib/format";
  import { say } from "../lib/toast.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import Confirm from "../lib/Confirm.svelte";
  import { t } from "../i18n/index.svelte";

  let agents = $state<AgentInfo[] | null>(null);
  let error: unknown = $state(null);
  let confirm: Confirm;

  async function load() {
    try {
      agents = await api.agents();
      error = null;
    } catch (e) {
      error = e;
    }
  }

  $effect(() => {
    void app.agentsVersion;
    void app.resync;
    void load();
  });

  function health(a: AgentInfo): { text: string; cls: string } {
    if (!a.enrolled) return { text: t("등록 대기"), cls: "warn" };
    return a.online ? { text: t("연결됨"), cls: "" } : { text: t("끊김"), cls: "bad" };
  }

  function seen(a: AgentInfo): string {
    if (a.online && a.connected_unix) return t("{duration}째 연결", { duration: duration(Date.now() / 1000 - a.connected_unix) });
    if (!a.enrolled && a.enroll_expires_unix) return t("토큰은 {time}까지", { time: clock(a.enroll_expires_unix) });
    return a.last_seen_unix ? clock(a.last_seen_unix) : "—";
  }

  const permText = (p: string) => PERMS.filter((x) => p.includes(x.key)).map((x) => x.label).join("·");

  // ---- add / new token ----
  let dialog: HTMLDialogElement;
  /** The agent getting a new token; null for a new agent. */
  let rekeying = $state<string | null>(null);
  let name = $state("");
  let address = $state("");
  let token = $state<AgentToken | null>(null);
  let formError: unknown = $state(null);
  let busy = $state(false);

  function open(old: string | null) {
    rekeying = old;
    name = old ?? "";
    // Reached over loopback, the page's own address means nothing to another server.
    address = /^(localhost|127\..*|\[::1\])$/.test(location.hostname) ? "" : location.hostname;
    token = null;
    formError = null;
    dialog.showModal();
  }

  async function issue(e: SubmitEvent) {
    e.preventDefault();
    if (token) {
      dialog.close();
      return;
    }
    busy = true;
    formError = null;
    try {
      const at = address.trim() || null;
      token = rekeying ? await api.rekeyAgent(rekeying, at) : await api.addAgent(name.trim(), at);
      void load();
    } catch (err) {
      formError = err;
    } finally {
      busy = false;
    }
  }

  async function copy() {
    if (!token) return;
    try {
      await navigator.clipboard.writeText(token.command);
      say(t("명령을 복사했습니다"));
    } catch {
      // Only over HTTPS or on this computer; the text can still be selected.
      say(t("복사하지 못했습니다. 글자를 직접 선택하세요"));
    }
  }

  async function remove(a: AgentInfo) {
    const ok = await confirm.ask(
      t("{name} 에이전트를 삭제할까요?", { name: a.name }),
      t("연결이 바로 끊기고 등록한 키가 무효가 됩니다. 이 에이전트를 쓰는 공유 폴더는 남지만 열리지 않습니다."),
      t("삭제"),
    );
    if (!ok) return;
    try {
      await api.removeAgent(a.name);
      say(t("{name} 에이전트를 삭제했습니다", { name: a.name }));
      void load();
    } catch (e) {
      error = e;
    }
  }

  // ---- update ----
  let updateDialog: HTMLDialogElement;
  let target = $state("");
  let exe = $state("");
  let sha256 = $state("");
  let downgrade = $state(false);
  let results = $state<AgentUpdateResult[] | null>(null);
  const enrolled = $derived((agents ?? []).filter((a) => a.enrolled));

  function openUpdate() {
    target = "";
    results = null;
    formError = null;
    updateDialog.showModal();
  }

  async function update(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    formError = null;
    results = null;
    try {
      results = await api.updateAgents({
        names: target ? [target] : [],
        exe: exe.trim(),
        sha256: sha256.trim() || null,
        allow_downgrade: downgrade,
      });
      void load();
    } catch (err) {
      formError = err;
    } finally {
      busy = false;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>{t("에이전트")}</h1>
    <p>{t("바깥에서 닿을 수 없는 서버에 설치해 두면, 그 서버가 먼저 연결해 폴더와 셸을 이 서버로 내어 줍니다.")}</p>
  </div>
  <div class="head-actions">
    {#if app.server && enrolled.length}<button type="button" class="btn btn-quiet" onclick={openUpdate}>{t("업데이트")}</button>{/if}
    <button type="button" class="btn btn-primary" onclick={() => open(null)}>{t("에이전트 추가")}</button>
  </div>
</div>
<ErrorBox {error} />
{#if agents === null}
  {#if !error}<p class="loading">{t("불러오는 중…")}</p>{/if}
{:else if agents.length === 0}
  <div class="empty">
    <h3>{t("등록한 에이전트가 없습니다")}</h3>
    <button type="button" class="btn btn-primary" onclick={() => open(null)}>{t("에이전트 추가")}</button>
  </div>
{:else}
  <div class="tbl-wrap">
    <table>
      <thead><tr><th>{t("이름")}</th><th>{t("상태")}</th><th>{t("버전")}</th><th>{t("내보낸 폴더")}</th><th><span class="sr-only">{t("동작")}</span></th></tr></thead>
      <tbody>
        {#each agents as a (a.name)}
          <tr>
            <td>{a.name}{#if a.shell} <span class="tag warn" title={t("이 에이전트는 셸을 허용합니다")}>{t("셸")}</span>{/if}</td>
            <td><span class="state {health(a).cls}">{health(a).text}</span><br /><small class="muted">{seen(a)}{a.online && a.peer ? ` · ${a.peer}` : ""}</small></td>
            <td class="mono">{a.version ?? "—"}</td>
            <td>{#each a.exports as x (x.name)}<div><span class="mono">{x.name}</span> <small class="muted">{permText(x.perm)}</small></div>{:else}<span class="muted">—</span>{/each}</td>
            <td class="act">
              <button type="button" class="btn btn-quiet btn-sm" onclick={() => open(a.name)}>{t("새 토큰")}</button>
              <button type="button" class="btn btn-danger btn-sm" onclick={() => remove(a)}>{t("삭제")}</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<dialog bind:this={dialog} onclose={() => (token = null)}>
  <form onsubmit={issue}>
    <h2>{rekeying ? t("{name} 에이전트의 새 토큰", { name: rekeying }) : t("에이전트 추가")}</h2>
    {#if token}
      <p>{t("에이전트를 둘 서버에서 관리자로 다음 두 명령을 실행하세요. <…> 부분은 내보낼 폴더로 바꾸고, 셸이 필요 없으면 [--shell]을 지우세요. 토큰은 한 번만 쓸 수 있고 다시 보여 주지 않습니다.")}</p>
      <pre class="command mono">{token.command}
daemun-agent service install</pre>
      <p class="hint">{t("{time}까지 쓸 수 있습니다.", { time: clock(token.expires_unix) })}</p>
      <div class="row mt-l">
        <button type="button" class="btn btn-quiet" onclick={copy}>{t("등록 명령 복사")}</button>
        <button class="btn btn-primary">{t("닫기")}</button>
      </div>
    {:else}
      {#if rekeying}
        <p>{t("서버를 바꿨거나 키를 잃어버렸을 때 다시 등록합니다. 새로 등록하면 전에 쓰던 키는 쓸 수 없습니다.")}</p>
      {:else}
        <div class="field">
          <label for="gn">{t("이름")}</label>
          <input id="gn" type="text" autocomplete="off" required maxlength="32" pattern="[A-Za-z0-9_.\-]+" placeholder="srv01" bind:value={name} />
        </div>
      {/if}
      <div class="field" class:mt-l={rekeying}>
        <label for="gd">{t("이 Daemun 서버의 주소")}</label>
        <input id="gd" type="text" class="mono" autocomplete="off" bind:value={address} />
        <p class="hint">{t("에이전트가 접속할 이름이나 IP입니다. 비워 두면 이 컴퓨터 이름을 씁니다.")}</p>
      </div>
      <ErrorBox error={formError} />
      <div class="row">
        <button type="button" class="btn btn-quiet" onclick={() => dialog.close()}>{t("취소")}</button>
        <button class="btn btn-primary" disabled={busy}>{t("토큰 만들기")}</button>
      </div>
    {/if}
  </form>
</dialog>

<dialog bind:this={updateDialog}>
  <form onsubmit={update}>
    <h2>{t("에이전트 업데이트")}</h2>
    <p>{t("새 daemun-agent.exe를 에이전트로 보내 바꿉니다. 새 버전이 연결되지 않으면 스스로 되돌아갑니다.")}</p>
    <div class="field mt-l">
      <label for="xt">{t("대상")}</label>
      <select id="xt" bind:value={target}>
        <option value="">{t("모든 에이전트")}</option>
        {#each enrolled as a (a.name)}<option value={a.name}>{a.name}</option>{/each}
      </select>
    </div>
    <div class="field">
      <label for="xe">{t("새 실행 파일")}</label>
      <input id="xe" type="text" class="mono" required spellcheck="false" autocomplete="off" placeholder="C:\daemun\daemun-agent.exe" bind:value={exe} />
      <p class="hint">{t("이 Daemun 서버에 있는 파일의 전체 경로를 적으세요.")}</p>
    </div>
    <div class="field">
      <label for="xh">{t("SHA-256 (선택)")}</label>
      <input id="xh" type="text" class="mono" spellcheck="false" autocomplete="off" pattern={"\\s*[0-9A-Fa-f]{64}\\s*"} bind:value={sha256} />
      <p class="hint">{t("적으면 파일이 이 값과 같을 때만 보냅니다.")}</p>
    </div>
    <div class="field">
      <label class="row-check"><input type="checkbox" bind:checked={downgrade} />{t("더 낮은 버전으로 바꾸는 것도 허용")}</label>
    </div>
    {#if busy}<p class="loading">{t("보내고 다시 연결되기를 기다리는 중…")}</p>{/if}
    {#if results}
      <ul class="steps">
        {#each results as r (r.name)}<li><span class="state" class:bad={!r.ok}>{r.name}</span><p class="hint">{r.message}</p></li>{/each}
      </ul>
    {/if}
    <ErrorBox error={formError} />
    <div class="row">
      <button type="button" class="btn btn-quiet" onclick={() => updateDialog.close()}>{t("닫기")}</button>
      <button class="btn btn-primary" disabled={busy}>{t("업데이트")}</button>
    </div>
  </form>
</dialog>

<Confirm bind:this={confirm} />

<style>
  .command { background: var(--plaster); border: 1px solid var(--line); border-radius: 6px; padding: 12px 14px; margin: 12px 0 0; white-space: pre-wrap; word-break: break-all; user-select: all; }
</style>
