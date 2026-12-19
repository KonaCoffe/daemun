<script lang="ts">
  import { runModeText } from "../lib/platform";
  import { api, type LastUpdate } from "../api";
  import { app, refreshStatus } from "../state.svelte";
  import { bytes, duration, ago, clock } from "../lib/format";
  import { firewallText } from "../lib/firewall";
  import { say } from "../lib/toast.svelte";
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
      say(open ? "대문을 열었습니다" : "대문을 닫았습니다. 접속 중인 세션은 유지됩니다");
    } catch (e) {
      gateError = e;
    } finally {
      busy = false;
    }
  }

  function sessionLine(started: number, sent: number, received: number): string {
    const parts = [`${duration(now - started)}째`];
    if (sent) parts.push(`${bytes(sent)} 받음`);
    if (received) parts.push(`${bytes(received)} 보냄`);
    if (!sent && !received) parts.push("대기 중");
    return parts.join(", ");
  }

  function updateText(u: LastUpdate | null | undefined): { text: string; cls: string } | null {
    if (!u) return null;
    const what = `${u.kind === "rollback" ? "되돌리기" : "업데이트"} ${u.from} → ${u.to}`;
    const when = u.finished_unix ? ` (${clock(u.finished_unix)})` : "";
    switch (u.phase) {
      case "verified":
        return { text: `${what}: 완료${when}`, cls: "" };
      case "rolled-back":
        return { text: `${what}: 되돌림${u.error ? `. ${u.error}` : ""}${when}`, cls: "warn" };
      case "failed":
        return { text: `${what}: 실패, 직접 복구해야 합니다${u.error ? `. ${u.error}` : ""}${when}`, cls: "bad" };
      default:
        return { text: `${what}: 진행 중`, cls: "off" };
    }
  }

  $effect(() => {
    void app.resync;
    void refreshStatus();
  });
</script>

{#if !s}
  <p class="loading">불러오는 중…</p>
{:else}
  <div class="gatehouse">
    <div class="gate" data-open={String(s.gate_open)}>
      <img class="g-open" src={gateOpen} alt="" /><img class="g-closed" src={gateClosed} alt="" />
    </div>
    <div class="gate-copy">
      <p class="label">SSH/SFTP 포트</p>
      <div class="plaque" class:flip>
        {#key s.port}<span>{s.port}</span>{/key}
      </div>
      <p class="status">
        {#if s.gate_open}
          <strong>열려 있습니다.</strong>
          {s.sessions > 0 ? `지금 ${s.sessions}명이 접속해 있습니다.` : "지금 접속한 사람은 없습니다."}
        {:else}
          <strong class="closed">닫혀 있습니다.</strong> 새 접속을 받지 않습니다.
          {s.sessions > 0 ? `접속 중인 ${s.sessions}명은 그대로입니다.` : ""}
        {/if}
      </p>
      <div class="actions">
        <a class="btn btn-quiet" href="/port">포트 바꾸기</a>
        <button type="button" class="btn {s.gate_open ? 'btn-danger' : 'btn-primary'}" disabled={busy} onclick={toggleGate}>
          {s.gate_open ? "대문 닫기" : "대문 열기"}
        </button>
      </div>
      <ErrorBox error={gateError} />
    </div>
  </div>

  <section class="split top">
    <div>
      <h2>지금 접속 중</h2>
      {#if app.sessions.length === 0}
        <p class="muted">접속한 사람이 없습니다.</p>
      {:else}
        <ul class="list-plain">
          {#each app.sessions.slice(0, 6) as x (x.id)}
            <li>
              <span>{x.user} <span class="muted mono">{x.peer}</span></span>
              <span class="muted">{sessionLine(x.started_unix, x.bytes_sent, x.bytes_received)}</span>
            </li>
          {/each}
        </ul>
        {#if app.sessions.length > 6}<p class="hint mt-s"><a href="/sessions">모두 보기</a></p>{/if}
      {/if}
    </div>
    <div>
      <h2>거부된 로그인</h2>
      {#if app.loginFailures.length === 0}
        <p class="muted">이 화면을 연 뒤로 거부된 로그인이 없습니다.</p>
      {:else}
        <ul class="list-plain">
          {#each app.loginFailures as f (f.peer + f.user)}
            <li><span class="mono">{f.peer}</span><span class="muted">{f.user}, {f.count}번, {ago(f.at)}</span></li>
          {/each}
        </ul>
      {/if}
      <p class="hint mt-s"><a href="/audit">감사 기록 전체 보기</a></p>
    </div>
  </section>

  <section>
    <h2>서버</h2>
    <dl class="facts">
      <dt>호스트 키 지문</dt><dd class="mono break">{s.host_key_fingerprint}</dd>
      <dt>방화벽 규칙</dt><dd><span class="state {fw.cls}">{fw.text}</span></dd>
      <dt>SFTP 주소</dt><dd class="mono">{s.listen_addr}:{s.port}</dd>
      <dt>웹 관리 주소</dt><dd class="mono">{location.origin}</dd>
      <dt>실행 중</dt><dd>{runModeText(s.run_mode)}, {duration(s.uptime_secs)}째</dd>
      {#if upd}<dt>마지막 업데이트</dt><dd><span class="state {upd.cls}">{upd.text}</span></dd>{/if}
    </dl>
  </section>
{/if}
