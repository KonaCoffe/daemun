<script lang="ts">
  // Size and cleanup of one kind of daily log file (DESIGN §7.1). The daily cleanup follows
  // `[retention]` in config.toml; the button removes older days now.
  import { api, type LogKind, type LogUsage } from "../api";
  import { bytes } from "./format";
  import { say } from "./toast.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import Confirm from "./Confirm.svelte";

  let { kind }: { kind: LogKind } = $props();

  const what = $derived(kind === "audit" ? "감사 기록" : "서버 로그");
  const folder = $derived(kind === "audit" ? "audit" : "logs");

  function rule(u: LogUsage): string {
    const parts = [];
    if (u.keep_days > 0) parts.push(`최근 ${u.keep_days}일`);
    if (u.max_mb > 0) parts.push(`모두 합쳐 ${u.max_mb >= 1024 && u.max_mb % 1024 === 0 ? `${u.max_mb / 1024} GB` : `${u.max_mb} MB`}`);
    return parts.length ? `매시간, ${parts.join("·")}까지만 남김 (오래된 것부터, 쓰고 있는 파일은 남김)` : "하지 않음 (계속 보관)";
  }

  let usage = $state<LogUsage | null>(null);
  let keepDays = $state(30);
  let busy = $state(false);
  let error: unknown = $state(null);
  let confirm: Confirm;

  async function load() {
    try {
      const s = await api.logStorage();
      usage = s[kind];
    } catch (e) {
      error = e;
    }
  }
  $effect(() => {
    void kind;
    load();
  });

  async function prune(e: SubmitEvent) {
    e.preventDefault();
    const days = Number(keepDays);
    if (!Number.isInteger(days) || days < 1) {
      say("1일 이상을 입력하세요");
      return;
    }
    const ok = await confirm.ask(
      `${what} 정리`,
      `오늘을 포함해 최근 ${days}일만 남기고 그보다 오래된 ${what} 파일을 지웁니다. 지운 파일은 되돌릴 수 없습니다.` +
        (kind === "audit" ? " 정리했다는 사실은 감사 기록에 남습니다." : ""),
      "지우기",
    );
    if (!ok) return;
    busy = true;
    error = null;
    try {
      const r = await api.pruneLogs(kind, days);
      say(r.files ? `${r.files}개 파일(${bytes(r.bytes)})을 지웠습니다` : "지울 파일이 없습니다");
      await load();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }
</script>

<section class="keeping">
  <h2>보관</h2>
  <dl class="facts">
    <dt>저장된 양</dt>
    <dd>{usage ? `파일 ${usage.files}개, ${bytes(usage.bytes)}` : "…"}</dd>
    <dt>가장 오래된 날</dt>
    <dd class="mono">{usage?.oldest ?? "-"}</dd>
    <dt>자동 정리</dt>
    <dd>
      {usage ? rule(usage) : "…"}
    </dd>
  </dl>
  <p class="hint">
    데이터 폴더의 <code>{folder}</code>에 {kind === "server" ? "날짜별로, 정한 크기를 넘으면 같은 날의 다음 파일로 나눠" : "하루 한 파일로"} 쌓입니다.
    자동 정리 기준은 <a href="/settings">설정 › 로그 보관</a>에서 바로 바꿀 수 있습니다.
  </p>
  <form class="row-inline mt-m" onsubmit={prune}>
    <label for="keep-{kind}">최근</label>
    <input id="keep-{kind}" class="days" type="number" min="1" inputmode="numeric" bind:value={keepDays} />
    <span>일만 남기고</span>
    <button class="btn btn-quiet" disabled={busy}>지금 정리</button>
  </form>
  <ErrorBox {error} />
</section>
<Confirm bind:this={confirm} />

<style>
  .keeping { margin-top: 44px; }
  .days { width: 90px; }
</style>
