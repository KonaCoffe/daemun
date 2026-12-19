<script lang="ts">
  // A shell in the browser (DESIGN §24). xterm.js loads only when a terminal opens, so the
  // other pages do not carry it.
  import { onDestroy } from "svelte";
  import type { Terminal as XTerm } from "@xterm/xterm";
  import type { FitAddon } from "@xterm/addon-fit";
  import { api, type TerminalTarget } from "../api";
  import { loadSession } from "../state.svelte";
  import { mirrorStyles } from "../lib/cspStyles";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import { isWindows, shellAccount } from "../lib/platform";
  import { t, parts } from "../i18n/index.svelte";

  type Phase = "idle" | "connecting" | "open" | "closed";

  let targets = $state<TerminalTarget[]>([]);
  let target = $state("server");
  let phase = $state<Phase>("idle");
  let closedWhy = $state("");
  let error: unknown = $state(null);
  let host: HTMLDivElement;

  let term: XTerm | null = null;
  let fit: FitAddon | null = null;
  let ws: WebSocket | null = null;
  let observer: ResizeObserver | null = null;
  let unmirror: (() => void) | null = null;

  // Agents come and go with their tunnels, so the list is read again whenever a terminal
  // closes. A target that went away falls back to this server.
  function loadTargets() {
    api.terminalTargets().then(
      (t) => {
        targets = t;
        if (!t.some((x) => x.id === target)) target = "server";
      },
      (e) => (error = e),
    );
  }

  $effect(loadTargets);

  const selected = $derived(targets.find((t) => t.id === target));

  function label(x: TerminalTarget): string {
    return x.kind === "server" ? t("이 서버 (Daemun)") : t("에이전트 {name}", { name: x.name ?? x.id });
  }

  /** What the close code means; see crates/daemun-web/src/terminal.rs. */
  function why(code: number, reason: string): string {
    switch (code) {
      case 1000:
        return reason ? t("셸이 끝났습니다 ({reason}).", { reason }) : t("셸이 끝났습니다.");
      case 1001:
        return t("서버가 멈추는 중이라 닫혔습니다.");
      case 4001:
        return t("15분 동안 입력이 없어 닫았습니다.");
      case 4003:
        return t("로그아웃했거나 터미널 권한이 없어져 닫았습니다.");
      case 4011:
        return t("터미널을 시작하지 못했습니다. 위의 메시지를 확인하세요.");
      default:
        return t("연결이 거부되었거나 끊겼습니다.");
    }
  }

  function teardown() {
    observer?.disconnect();
    observer = null;
    if (ws) {
      ws.onclose = null;
      ws.close(1000);
      ws = null;
    }
    term?.dispose();
    term = null;
    fit = null;
    unmirror?.();
    unmirror = null;
  }

  async function connect() {
    teardown();
    error = null;
    closedWhy = "";
    phase = "connecting";
    let xterm: typeof import("@xterm/xterm");
    let addon: typeof import("@xterm/addon-fit");
    try {
      [xterm, addon] = await Promise.all([
        import("@xterm/xterm"),
        import("@xterm/addon-fit"),
        import("@xterm/xterm/css/xterm.css"),
      ]);
    } catch (e) {
      error = e;
      phase = "idle";
      return;
    }
    host.replaceChildren();
    unmirror = mirrorStyles(host);
    const t = new xterm.Terminal({
      fontFamily: '"Cascadia Mono", Consolas, "IBM Plex Mono", "Malgun Gothic", monospace',
      fontSize: 14,
      cursorBlink: true,
      scrollback: 5000,
      theme: {
        background: "#1E2422",
        foreground: "#DCE2DF",
        cursor: "#C08F2A",
        selectionBackground: "#4F5A56",
      },
    });
    const f = new addon.FitAddon();
    t.loadAddon(f);
    t.open(host);
    f.fit();
    term = t;
    fit = f;

    const socket = new WebSocket(api.terminalUrl(target, t.cols, t.rows));
    socket.binaryType = "arraybuffer";
    ws = socket;
    const enc = new TextEncoder();
    const send = (data: Uint8Array | string) => {
      if (socket.readyState === WebSocket.OPEN) socket.send(data);
    };
    socket.onopen = () => {
      phase = "open";
      t.focus();
    };
    socket.onmessage = (m) => t.write(new Uint8Array(m.data as ArrayBuffer));
    socket.onclose = (e) => {
      phase = "closed";
      closedWhy = why(e.code, e.reason);
      t.options.cursorBlink = false;
      ws = null;
      loadTargets();
      // A refused upgrade (1006) may mean the session itself ended.
      if (e.code === 1006 || e.code === 4003) void loadSession();
    };
    t.onData((d) => send(enc.encode(d)));
    t.onBinary((d) => send(Uint8Array.from(d, (c) => c.charCodeAt(0) & 0xff)));
    t.onResize(({ cols, rows }) => send(JSON.stringify({ type: "resize", cols, rows })));
    observer = new ResizeObserver(() => fit?.fit());
    observer.observe(host);
  }

  function disconnect() {
    ws?.close(1000);
  }

  onDestroy(teardown);
</script>

<div class="page-head">
  <div>
    <h1>{t("터미널")}</h1>
    {#if selected?.kind === "agent"}
      <p>
        {#each parts("명령은 에이전트 {name}의 서비스 계정으로 실행됩니다. 에이전트가 {flag}로 등록되어 연결된 경우에만 목록에 나옵니다.", { name: selected.name ?? selected.id }) as p, i (i)}{#if p.slot === "flag"}<code>--shell</code>{:else}{p.text}{/if}{/each}
      </p>
    {:else}
      <p>
        {t("명령은 {account}으로 실행됩니다. 셸을 허용한 연결된 에이전트도 대상으로 고를 수 있습니다.", {
          account: isWindows() ? t("서비스 계정(LocalSystem), 곧 서버 관리자 권한") : shellAccount(),
        })}
      </p>
    {/if}
  </div>
</div>

<ErrorBox {error} />

<div class="term-bar">
  <label for="tmTarget">{t("대상")}</label>
  <select id="tmTarget" bind:value={target} disabled={phase === "connecting" || phase === "open"}>
    {#each targets as x (x.id)}<option value={x.id}>{label(x)}</option>{/each}
  </select>
  {#if phase === "open"}
    <span class="state">{t("연결됨")}</span>
    <button type="button" class="btn btn-quiet btn-sm" onclick={disconnect}>{t("끊기")}</button>
  {:else}
    <button type="button" class="btn btn-primary btn-sm" disabled={phase === "connecting" || !targets.length} onclick={connect}>
      {phase === "closed" ? t("다시 열기") : phase === "connecting" ? t("여는 중…") : t("열기")}
    </button>
    {#if phase === "closed"}<span class="state off">{closedWhy}</span>{/if}
  {/if}
  <span class="spacer"></span>
  <span class="hint">{t("입력이 15분 없으면 닫힙니다. 열고 닫은 기록이 감사 로그에 남습니다.")}</span>
</div>

<div class="term-host">
  <!-- xterm owns this element's children. -->
  <div class="term-screen" bind:this={host}></div>
</div>
