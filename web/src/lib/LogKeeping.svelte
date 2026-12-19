<script lang="ts">
  // Size and cleanup of one kind of daily log file (DESIGN §7.1). The daily cleanup follows
  // `[retention]` in config.toml; the button removes older days now.
  import { api, type LogKind, type LogUsage } from "../api";
  import { bytes } from "./format";
  import { say } from "./toast.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import Confirm from "./Confirm.svelte";
  import { t, parts } from "../i18n/index.svelte";

  let { kind }: { kind: LogKind } = $props();

  const folder = $derived(kind === "audit" ? "audit" : "logs");

  function rule(u: LogUsage): string {
    const limits = [];
    if (u.keep_days > 0) limits.push(t("최근 {n}일", { n: u.keep_days }));
    if (u.max_mb > 0)
      limits.push(t("모두 합쳐 {size}", { size: u.max_mb >= 1024 && u.max_mb % 1024 === 0 ? `${u.max_mb / 1024} GB` : `${u.max_mb} MB` }));
    return limits.length
      ? t("매시간, {limits}까지만 남김 (오래된 것부터, 쓰고 있는 파일은 남김)", { limits: limits.join("·") })
      : t("하지 않음 (계속 보관)");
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
      say(t("1일 이상을 입력하세요"));
      return;
    }
    const ok = await confirm.ask(
      kind === "audit" ? t("감사 기록 정리") : t("서버 로그 정리"),
      kind === "audit"
        ? t("오늘을 포함해 최근 {n}일만 남기고 그보다 오래된 감사 기록 파일을 지웁니다. 지운 파일은 되돌릴 수 없습니다. 정리했다는 사실은 감사 기록에 남습니다.", { n: days })
        : t("오늘을 포함해 최근 {n}일만 남기고 그보다 오래된 서버 로그 파일을 지웁니다. 지운 파일은 되돌릴 수 없습니다.", { n: days }),
      t("지우기"),
    );
    if (!ok) return;
    busy = true;
    error = null;
    try {
      const r = await api.pruneLogs(kind, days);
      say(r.files ? t("{n}개 파일({size})을 지웠습니다", { n: r.files, size: bytes(r.bytes) }) : t("지울 파일이 없습니다"));
      await load();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }
</script>

<section class="keeping">
  <h2>{t("보관")}</h2>
  <dl class="facts">
    <dt>{t("저장된 양")}</dt>
    <dd>{usage ? t("파일 {n}개, {size}", { n: usage.files, size: bytes(usage.bytes) }) : "…"}</dd>
    <dt>{t("가장 오래된 날")}</dt>
    <dd class="mono">{usage?.oldest ?? "-"}</dd>
    <dt>{t("자동 정리")}</dt>
    <dd>
      {usage ? rule(usage) : "…"}
    </dd>
  </dl>
  <p class="hint">
    {#each parts(kind === "server" ? "데이터 폴더의 {folder}에 날짜별로, 정한 크기를 넘으면 같은 날의 다음 파일로 나눠 쌓입니다." : "데이터 폴더의 {folder}에 하루 한 파일로 쌓입니다.") as p, i (i)}{#if p.slot === "folder"}<code>{folder}</code>{:else}{p.text}{/if}{/each}
    {#each parts("자동 정리 기준은 {link}에서 바로 바꿀 수 있습니다.") as p, i (i)}{#if p.slot === "link"}<a href="/settings">{t("설정 › 로그 보관")}</a>{:else}{p.text}{/if}{/each}
  </p>
  <form class="row-inline mt-m" onsubmit={prune}>
    <label for="keep-{kind}">{t("최근")}</label>
    <input id="keep-{kind}" class="days" type="number" min="1" inputmode="numeric" bind:value={keepDays} />
    <span>{t("일만 남기고")}</span>
    <button class="btn btn-quiet" disabled={busy}>{t("지금 정리")}</button>
  </form>
  <ErrorBox {error} />
</section>
<Confirm bind:this={confirm} />

<style>
  .keeping { margin-top: 44px; }
  .days { width: 90px; }
</style>
