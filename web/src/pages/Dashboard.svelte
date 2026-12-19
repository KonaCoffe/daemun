<script lang="ts">
  import { runModeText } from "../lib/platform";
  import { api, type LastUpdate } from "../api";
  import { app, refreshStatus } from "../state.svelte";
  import { bytes, duration, ago, clock } from "../lib/format";
  import { firewallText } from "../lib/firewall";
  import { say } from "../lib/toast.svelte";
  import { t } from "../i18n/index.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import gateOpen from "../assets/gate-open.webp";
  import gateClosed from "../assets/gate-closed.webp";

  const s = $derived(app.status);
  const fw = $derived(firewallText(s?.firewall, s?.port));
  const upd = $derived(updateText(s?.last_update));
  let now = $state(Math.floor(Date.now() / 1000));
  $effect(() => {
    const t = setInterval(() => (now = Math.floor(Date.now() / 1000)), 15_000);
    return () => clearInterval(t);
  });
  let gateError: unknown = $state(null);
  let busy = $state(false);

  // The plaque number flips when the port changes, not on first paint.
  let shownPort: number | undefined = $state();
  let flip = $state(false);
  $effect(() => {
    const p = s?.port;
    if (p === undefined) return;
    if (shownPort !== undefined && shownPort !== p) flip = true;
    shownPort = p;
  });

  async function toggleGate() {
    if (!s) return;
    gateError = null;
    busy = true;
    try {
      const open = !s.gate_open;
      app.status = await api.setGate(open);
      say(open ? t("대문을 열었습니다") : t("대문을 닫았습니다. 접속 중인 세션은 유지됩니다"));
    } catch (e) {
      gateError = e;
    } finally {
      busy = false;
    }
  }

  function sessionLine(started: number, sent: number, received: number): string {
    const parts = [t("{time}째", { time: duration(now - started) })];
    if (sent) parts.push(t("{size} 받음", { size: bytes(sent) }));
    if (received) parts.push(t("{size} 보냄", { size: bytes(received) }));
    if (!sent && !received) parts.push(t("대기 중"));
    return parts.join(", ");
  }

  function updateText(u: LastUpdate | null | undefined): { text: string; cls: string } | null {
    if (!u) return null;
    const what = t(u.kind === "rollback" ? "되돌리기 {from} → {to}" : "업데이트 {from} → {to}", { from: u.from, to: u.to });
    const when = u.finished_unix ? ` (${clock(u.finished_unix)})` : "";
    switch (u.phase) {
      case "verified":
        return { text: `${what}: ${t("완료")}${when}`, cls: "" };
      case "rolled-back":
        return { text: `${what}: ${t("되돌림")}${u.error ? `. ${u.error}` : ""}${when}`, cls: "warn" };
      case "failed":
        return { text: `${what}: ${t("실패, 직접 복구해야 합니다")}${u.error ? `. ${u.error}` : ""}${when}`, cls: "bad" };
      default:
        return { text: `${what}: ${t("진행 중")}`, cls: "off" };
    }
  }

  $effect(() => {
    void app.resync;
    void refreshStatus();
  });
</script>

{#if !s}
  <p class="loading">{t("불러오는 중…")}</p>
{:else}
  <div class="gatehouse">
    <div class="gate" data-open={String(s.gate_open)}>
      <img class="g-open" src={gateOpen} alt="" /><img class="g-closed" src={gateClosed} alt="" />
    </div>
    <div class="gate-copy">
      <p class="label">{t("SSH/SFTP 포트")}</p>
      <div class="plaque" class:flip>
        {#key s.port}<span>{s.port}</span>{/key}
      </div>
      <p class="status">
        {#if s.gate_open}
          <strong>{t("열려 있습니다.")}</strong>
          {s.sessions > 0 ? t("지금 {n}명이 접속해 있습니다.", { n: s.sessions }) : t("지금 접속한 사람은 없습니다.")}
        {:else}
          <strong class="closed">{t("닫혀 있습니다.")}</strong> {t("새 접속을 받지 않습니다.")}
          {s.sessions > 0 ? t("접속 중인 {n}명은 그대로입니다.", { n: s.sessions }) : ""}
        {/if}
      </p>
      <div class="actions">
        <a class="btn btn-quiet" href="/port">{t("포트 바꾸기")}</a>
        <button type="button" class="btn {s.gate_open ? 'btn-danger' : 'btn-primary'}" disabled={busy} onclick={toggleGate}>
          {s.gate_open ? t("대문 닫기") : t("대문 열기")}
        </button>
      </div>
      <ErrorBox error={gateError} />
    </div>
  </div>

  <section class="split top">
    <div>
      <h2>{t("지금 접속 중")}</h2>
      {#if app.sessions.length === 0}
        <p class="muted">{t("접속한 사람이 없습니다.")}</p>
      {:else}
        <ul class="list-plain">
          {#each app.sessions.slice(0, 6) as x (x.id)}
            <li>
              <span>{x.user} <span class="muted mono">{x.peer}</span></span>
              <span class="muted">{sessionLine(x.started_unix, x.bytes_sent, x.bytes_received)}</span>
            </li>
          {/each}
        </ul>
        {#if app.sessions.length > 6}<p class="hint mt-s"><a href="/sessions">{t("모두 보기")}</a></p>{/if}
      {/if}
    </div>
    <div>
      <h2>{t("거부된 로그인")}</h2>
      {#if app.loginFailures.length === 0}
        <p class="muted">{t("이 화면을 연 뒤로 거부된 로그인이 없습니다.")}</p>
      {:else}
        <ul class="list-plain">
          {#each app.loginFailures as f (f.peer + f.user)}
            <li><span class="mono">{f.peer}</span><span class="muted">{f.user}, {t("{n}번", { n: f.count })}, {ago(f.at)}</span></li>
          {/each}
        </ul>
      {/if}
      <p class="hint mt-s"><a href="/audit">{t("감사 기록 전체 보기")}</a></p>
    </div>
  </section>

  <section>
    <h2>{t("서버")}</h2>
    <dl class="facts">
      <dt>{t("호스트 키 지문")}</dt><dd class="mono break">{s.host_key_fingerprint}</dd>
      <dt>{t("방화벽 규칙")}</dt><dd><span class="state {fw.cls}">{fw.text}</span></dd>
      <dt>{t("SFTP 주소")}</dt><dd class="mono">{s.listen_addr}:{s.port}</dd>
      <dt>{t("웹 관리 주소")}</dt><dd class="mono">{location.origin}</dd>
      <dt>{t("실행 중")}</dt><dd>{runModeText(s.run_mode)}, {t("{time}째", { time: duration(s.uptime_secs) })}</dd>
      {#if upd}<dt>{t("마지막 업데이트")}</dt><dd><span class="state {upd.cls}">{upd.text}</span></dd>{/if}
    </dl>
  </section>
{/if}
