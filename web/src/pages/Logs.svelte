<script lang="ts">
  // The server's log as it is written (DESIGN §21): to see why a remote share drops, which
  // login was refused, what an FTP server answered.
  import { api, type LogLevelInfo, type LogLine, type ShareInfo, type UserInfo } from "../api";
  import { say } from "../lib/toast.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import LogKeeping from "../lib/LogKeeping.svelte";

  const KEEP = 5000;

  let level = $state("info");
  let share = $state("");
  let user = $state("");
  let text = $state("");
  /** The search box, applied a moment after typing stops. */
  let typed = $state("");

  let lines = $state<LogLine[]>([]);
  let skipped = $state(0);
  let paused = $state(false);
  /** Lines that arrived while paused, shown when it resumes. */
  let held: LogLine[] = [];
  let live = $state(false);
  let error: unknown = $state(null);

  let shares = $state<ShareInfo[]>([]);
  let users = $state<UserInfo[]>([]);
  $effect(() => {
    api.shares().then((s) => (shares = s.filter((x) => x.kind !== "local")), () => {});
    api.users().then((u) => (users = u), () => {});
  });

  $effect(() => {
    const t = setTimeout(() => (text = typed.trim()), 300);
    return () => clearTimeout(t);
  });

  let box: HTMLDivElement;
  /** Follow new lines only while the view is at the bottom. */
  let atBottom = true;

  function add(batch: LogLine[]) {
    const next = lines.concat(batch);
    lines = next.length > KEEP ? next.slice(next.length - KEEP) : next;
    if (atBottom) queueMicrotask(() => box && (box.scrollTop = box.scrollHeight));
  }

  // One stream per filter; the server sends what it kept, then each new line.
  $effect(() => {
    const url = api.logStreamUrl({ level, share, user, text });
    lines = [];
    held = [];
    skipped = 0;
    atBottom = true;
    const es = new EventSource(url);
    let pending: LogLine[] = [];
    let flush = 0;
    es.onopen = () => (live = true);
    es.onmessage = (m) => {
      pending.push(JSON.parse(m.data) as LogLine);
      // Batched per frame: the backlog arrives as thousands of messages at once.
      flush ||= requestAnimationFrame(() => {
        flush = 0;
        const batch = pending;
        pending = [];
        if (paused) held.push(...batch);
        else add(batch);
      });
    };
    es.addEventListener("skipped", (m) => (skipped += Number((m as MessageEvent).data) || 0));
    es.onerror = () => (live = es.readyState === EventSource.OPEN);
    return () => {
      es.close();
      cancelAnimationFrame(flush);
      live = false;
    };
  });

  function togglePause() {
    paused = !paused;
    if (!paused && held.length) {
      const batch = held;
      held = [];
      add(batch);
    }
  }

  function scrolled() {
    atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 24;
  }

  function time(ms: number): string {
    const d = new Date(ms);
    const p = (n: number, w = 2) => String(n).padStart(w, "0");
    return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
  }

  /** Fields worth showing after the message; `share` and `user` come first. */
  function extras(l: LogLine): [string, string][] {
    const order = (k: string) => (k === "share" ? 0 : k === "user" ? 1 : 2);
    return Object.entries(l.fields).sort((a, b) => order(a[0]) - order(b[0]));
  }

  function download() {
    const body = lines
      .map((l) => `${new Date(l.time_ms).toISOString()} ${l.level} ${l.target}: ${l.message}${extras(l).map(([k, v]) => ` ${k}=${v}`).join("")}`)
      .join("\r\n");
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([body + "\r\n"], { type: "text/plain;charset=utf-8" }));
    a.download = `daemun-log-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, "")}.txt`;
    a.click();
    URL.revokeObjectURL(a.href);
  }

  // ---- log level ----
  const PRESETS = [
    { spec: "remote=debug", label: "원격 공유 폴더 자세히" },
    { spec: "ftp=trace", label: "FTP 명령과 응답까지" },
    { spec: "sftp=debug,russh=debug", label: "SFTP·SSH 연결 과정" },
    { spec: "ssh=debug", label: "이 서버의 SSH 접속" },
    { spec: "debug", label: "전부 자세히 (많음)" },
  ];
  let levelInfo = $state<LogLevelInfo | null>(null);
  let preset = $state(PRESETS[0].spec);
  let minutes = $state(30);
  let now = $state(Date.now() / 1000);
  $effect(() => {
    const t = setInterval(() => (now = Date.now() / 1000), 1000);
    return () => clearInterval(t);
  });
  $effect(() => {
    api.logLevel().then((i) => (levelInfo = i), (e) => (error = e));
  });
  const raised = $derived(!!levelInfo && levelInfo.spec !== levelInfo.base);

  async function setLevel(spec: string | null) {
    try {
      levelInfo = await api.setLogLevel(spec, spec ? minutes : null);
      say(spec ? `${minutes}분 동안 자세한 로그를 남깁니다` : "로그 수준을 원래대로 돌렸습니다");
      if (spec) level = spec.includes("trace") ? "trace" : level === "trace" ? "trace" : "debug";
    } catch (e) {
      error = e;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>서버 로그</h1>
    <p>서버가 지금 하는 일을 실시간으로 봅니다. 원격 공유 폴더가 끊긴 이유, 거부된 로그인, 원격 서버의 응답 같은 문제 확인용입니다. 누가 무엇을 했는지는 <a href="/audit">감사 기록</a>에서 찾으세요.</p>
  </div>
</div>

<section class="log-level">
  {#if levelInfo}
    {#if raised}
      <p>
        <span class="state warn">자세한 로그 중</span>
        <code>{levelInfo.spec}</code>
        {#if levelInfo.until_unix}· {Math.max(0, Math.ceil((levelInfo.until_unix - now) / 60))}분 뒤 원래대로{/if}
        <button type="button" class="btn btn-quiet btn-sm" onclick={() => setLevel(null)}>지금 원래대로</button>
      </p>
    {:else}
      <div class="row-inline">
        <label for="lvPreset">자세히 남기기</label>
        <select id="lvPreset" bind:value={preset} disabled={!levelInfo.changeable}>
          {#each PRESETS as p (p.spec)}<option value={p.spec}>{p.label}</option>{/each}
        </select>
        <select aria-label="기간" bind:value={minutes} disabled={!levelInfo.changeable}>
          <option value={10}>10분</option>
          <option value={30}>30분</option>
          <option value={60}>1시간</option>
          <option value={240}>4시간</option>
        </select>
        <button type="button" class="btn btn-quiet btn-sm" disabled={!levelInfo.changeable} onclick={() => setLevel(preset)}>켜기</button>
        <span class="hint">평소 수준: <code>{levelInfo.base}</code>. FTP 비밀번호는 자세한 로그에서도 가립니다.</span>
      </div>
    {/if}
  {/if}
</section>

<div class="filters">
  <div class="field">
    <label for="lgLevel">수준</label>
    <select id="lgLevel" bind:value={level}>
      <option value="error">오류만</option>
      <option value="warn">경고 이상</option>
      <option value="info">정보 이상</option>
      <option value="debug">자세히</option>
      <option value="trace">전부</option>
    </select>
  </div>
  <div class="field">
    <label for="lgShare">공유 폴더</label>
    <select id="lgShare" bind:value={share}>
      <option value="">모두</option>
      {#each shares as s (s.name)}<option value={s.name}>{s.name}</option>{/each}
    </select>
  </div>
  <div class="field">
    <label for="lgUser">계정</label>
    <select id="lgUser" bind:value={user}>
      <option value="">모두</option>
      {#each users as u (u.name)}<option value={u.name}>{u.name}</option>{/each}
    </select>
  </div>
  <div class="field grow">
    <label for="lgText">찾기</label>
    <input id="lgText" type="search" placeholder="예: timed out, 530" bind:value={typed} />
  </div>
</div>

<ErrorBox {error} />
<div class="log-bar">
  <span class="state" class:off={!live}>{live ? (paused ? "일시정지" : "실시간") : "연결 끊김"}</span>
  <span class="muted">{lines.length}줄{#if skipped} · 너무 빨라 {skipped}줄을 건너뜀{/if}</span>
  <span class="spacer"></span>
  <button type="button" class="btn btn-quiet btn-sm" onclick={togglePause}>{paused ? "계속" : "일시정지"}</button>
  <button type="button" class="btn btn-quiet btn-sm" onclick={() => (lines = [])}>화면 지우기</button>
  <button type="button" class="btn btn-quiet btn-sm" disabled={!lines.length} onclick={download}>내려받기</button>
</div>
<div class="log-view" bind:this={box} onscroll={scrolled} role="log" aria-live="off">
  {#if lines.length === 0}
    <p class="muted log-empty">{live ? "조건에 맞는 로그가 아직 없습니다." : "서버에 연결하는 중…"}</p>
  {/if}
  {#each lines as l (l.seq)}
    <div class="log-line lv-{l.level.toLowerCase()}">
      <span class="t">{time(l.time_ms)}</span>
      <span class="lv">{l.level}</span>
      <span class="msg">{l.message}{#each extras(l) as [k, v] (k)}<span class="kv"><span class="k">{k}</span>={v}</span>{/each}</span>
      <span class="tg">{l.target}</span>
    </div>
  {/each}
</div>
<LogKeeping kind="server" />
