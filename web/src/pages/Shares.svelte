<script lang="ts">
  import { api, type AgentInfo, type OptValue, type ShareHealth, type ShareInfo, type ShareKind, type SharePatch, type ShareSecrets, type ShareTestReport } from "../api";
  import { app } from "../state.svelte";
  import { limit } from "../lib/format";
  import { say } from "../lib/toast.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import Confirm from "../lib/Confirm.svelte";
  import Meter from "../lib/Meter.svelte";
  import { examplePath, inContainer, isWindows } from "../lib/platform";
  import { t, parts } from "../i18n/index.svelte";

  let shares = $state<ShareInfo[] | null>(null);
  let error: unknown = $state(null);
  let confirm: Confirm;

  async function load() {
    try {
      shares = await api.shares();
      error = null;
    } catch (e) {
      error = e;
    }
  }

  $effect(() => {
    void app.sharesVersion;
    void app.usersVersion;
    void app.resync;
    void load();
  });

  // ---- connection state (DESIGN §20) ----
  /** Seconds, ticking while the page is open, for "next try in 12s". */
  let now = $state(Date.now() / 1000);
  $effect(() => {
    const timer = setInterval(() => (now = Date.now() / 1000), 1000);
    return () => clearInterval(timer);
  });

  /** The latest state: from the live feed when it has spoken, else from the listing. */
  function health(s: ShareInfo): ShareHealth | null {
    return app.shareHealth[s.name.toLowerCase()] ?? s.health;
  }

  const STATE: Record<ShareHealth["state"], { text: string; cls: string }> = {
    idle: { text: "대기", cls: "off" },
    connected: { text: "연결됨", cls: "" },
    connecting: { text: "연결 중", cls: "warn" },
    failed: { text: "끊김", cls: "bad" },
    needs_trust: { text: "키 확인 필요", cls: "warn" },
    disabled: { text: "멈춤", cls: "bad" },
  };

  function ago(at: number | null): string {
    if (at === null) return "";
    const d = Math.max(0, Math.round(now - at));
    if (d < 60) return t("{n}초", { n: d });
    if (d < 3600) return t("{n}분", { n: Math.floor(d / 60) });
    return t("{n}시간", { n: Math.floor(d / 3600) });
  }

  function detail(h: ShareHealth): string {
    switch (h.state) {
      case "idle":
        return t("아직 쓰이지 않았습니다");
      case "connected":
        return h.checked_unix ? t("{ago} 전 응답", { ago: ago(h.checked_unix) }) : "";
      case "connecting":
        return t("다시 연결하는 중입니다");
      case "failed":
        return h.next_try_unix && h.next_try_unix > now
          ? t("{ago} 전부터 · {n}초 뒤 다시 시도", { ago: ago(h.since_unix), n: Math.ceil(h.next_try_unix - now) })
          : t("{ago} 전부터 · 곧 다시 시도", { ago: ago(h.since_unix) });
      case "needs_trust":
        return t("점검에서 호스트 키를 확인하고 신뢰하세요");
      case "disabled":
        return t("자동 재연결이 꺼져 있습니다. 다시 연결을 누르세요");
    }
  }

  let reconnecting = $state<string | null>(null);

  async function reconnect(s: ShareInfo) {
    reconnecting = s.name;
    try {
      const h = await api.reconnectShare(s.name);
      app.shareHealth[s.name.toLowerCase()] = h;
      if (h.state === "connected") say(t("{name}: 다시 연결했습니다", { name: s.name }));
      else say(t("{name}: 연결하지 못했습니다", { name: s.name }));
    } catch (e) {
      error = e;
    } finally {
      reconnecting = null;
    }
  }

  function saved(message: string) {
    say(message);
    void load();
  }

  // ---- add / change ----
  type Kind = "local" | "ftp" | "sftp" | "agent";
  /** Fields of a share listing that are not remote options. */
  const META = new Set(["name", "kind", "path", "quota", "used", "allow_symlink_create", "mounted_by", "has_password", "has_key", "host_key", "health"]);
  /** Options with their own field in the form; the rest go in the options box. */
  const BASIC: Record<Kind, string[]> = {
    local: [],
    ftp: ["host", "port", "tls", "pin_renew", "user", "root", "encoding"],
    sftp: ["host", "port", "user", "auth", "root"],
    agent: ["agent", "export", "root"],
  };
  const ENCODINGS = ["utf-8", "cp949", "euc-kr", "shift_jis", "euc-jp", "gb18030", "gbk", "big5", "windows-1252", "iso-8859-1"];

  let dialog: HTMLDialogElement;
  let editing = $state<ShareInfo | null>(null);
  let kind = $state<Kind>("local");
  let name = $state("");
  let path = $state("");
  let quota = $state("");
  let allowLinks = $state(false);
  // remote
  let host = $state("");
  let port = $state("");
  let tls = $state("explicit");
  let pinRenew = $state(false);
  let user = $state("");
  let root = $state("");
  let encoding = $state("utf-8");
  let auth = $state("password");
  let password = $state("");
  let keyText = $state("");
  let keyName = $state("");
  let keyPassphrase = $state("");
  let advanced = $state("");
  // agent
  let agent = $state("");
  let exported = $state("");
  let agents = $state<AgentInfo[]>([]);
  const exports = $derived(agents.find((a) => a.name === agent)?.exports ?? []);
  let formError: unknown = $state(null);
  let busy = $state(false);

  const remote = $derived(kind !== "local");

  function options(s: ShareInfo): Record<string, OptValue> {
    const out: Record<string, OptValue> = {};
    for (const [k, v] of Object.entries(s)) if (!META.has(k) && v !== undefined && v !== null) out[k] = v as OptValue;
    return out;
  }

  function formatValue(v: OptValue): string {
    return Array.isArray(v) ? JSON.stringify(v) : String(v);
  }

  /** `key = value` lines into options: numbers, true/false and ["lists"] keep their type. */
  function parseAdvanced(text: string): Record<string, OptValue> {
    const out: Record<string, OptValue> = {};
    for (const raw of text.split("\n")) {
      const line = raw.trim();
      if (!line || line.startsWith("#")) continue;
      const eq = line.indexOf("=");
      if (eq < 1) throw new Error(t("\"{line}\" 줄은 key = value 모양이 아닙니다", { line }));
      const k = line.slice(0, eq).trim();
      const text = line.slice(eq + 1).trim();
      let v: OptValue = text;
      if (text === "true" || text === "false") v = text === "true";
      else if (/^-?\d+$/.test(text)) v = Number(text);
      else if (text.startsWith("[")) {
        try { v = JSON.parse(text); } catch { throw new Error(t("{key}: 목록은 [\"…\", \"…\"] 모양으로 씁니다", { key: k })); }
      } else if (/^".*"$/.test(text)) v = text.slice(1, -1);
      out[k] = v;
    }
    return out;
  }

  function reset() {
    host = port = user = root = password = keyText = keyName = keyPassphrase = advanced = agent = exported = "";
    tls = "explicit";
    pinRenew = false;
    encoding = "utf-8";
    auth = "password";
    api.agents().then(
      (list) => (agents = list),
      () => (agents = []),
    );
  }

  function openAdd() {
    editing = null;
    kind = "local";
    name = "";
    path = "";
    quota = "";
    allowLinks = false;
    reset();
    formError = null;
    dialog.showModal();
  }

  function openEdit(s: ShareInfo) {
    editing = s;
    kind = s.kind;
    name = s.name;
    quota = limit(s.quota).replace(" ", "");
    allowLinks = s.allow_symlink_create;
    reset();
    if (s.kind === "local") {
      path = s.path;
    } else {
      const o = options(s);
      host = String(o.host ?? "");
      port = o.port === undefined ? "" : String(o.port);
      user = String(o.user ?? "");
      root = String(o.root ?? "");
      tls = String(o.tls ?? "explicit");
      pinRenew = o.pin_renew === true;
      encoding = String(o.encoding ?? "utf-8");
      auth = String(o.auth ?? "password");
      agent = String(o.agent ?? "");
      exported = String(o.export ?? "");
      advanced = Object.entries(o)
        .filter(([k]) => !BASIC[s.kind].includes(k))
        .map(([k, v]) => `${k} = ${formatValue(v)}`)
        .join("\n");
    }
    formError = null;
    dialog.showModal();
  }

  async function pickKey(e: Event) {
    const file = (e.currentTarget as HTMLInputElement).files?.[0];
    keyText = file ? await file.text() : "";
    keyName = file?.name ?? "";
  }

  /** The remote options the form asks for, defaults left out. */
  function wanted(): Record<string, OptValue> {
    const o: Record<string, OptValue> = parseAdvanced(advanced);
    const set = (k: string, v: string, dflt = "") => {
      if (v.trim() !== "" && v.trim() !== dflt) o[k] = v.trim();
    };
    set("root", root, "/");
    if (kind === "agent") {
      set("agent", agent);
      set("export", exported);
      return o;
    }
    set("host", host);
    // `bind:value` on a number input hands back a number (or null when empty), not a string.
    const p = String(port ?? "").trim();
    if (p !== "") o.port = Number(p);
    set("user", user);
    if (kind === "ftp") {
      set("tls", tls, "explicit");
      if (pinRenew && tls !== "none") o.pin_renew = true;
      set("encoding", encoding, "utf-8");
    } else {
      set("auth", auth, "password");
    }
    return o;
  }

  function secrets(): ShareSecrets {
    const out: ShareSecrets = {};
    if (kind === "agent") return out;
    if (password !== "") out.password = password;
    if (kind === "sftp" && keyText) out.key = keyText;
    if (kind === "sftp" && keyPassphrase !== "") out.key_passphrase = keyPassphrase;
    return out;
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    formError = null;
    busy = true;
    const q = quota.trim();
    let check: string | null = null;
    try {
      if (editing) {
        const patch: SharePatch = {};
        if (editing.kind === "local") {
          if (path.trim() !== editing.path) patch.kind = { kind: "local", path: path.trim() };
          if (q !== limit(editing.quota).replace(" ", "")) patch.quota = q || "0";
          if (allowLinks !== editing.allow_symlink_create) patch.allow_symlink_create = allowLinks;
        } else {
          const before = options(editing);
          const after = wanted();
          const opts: Record<string, OptValue> = {};
          for (const [k, v] of Object.entries(after)) if (JSON.stringify(before[k]) !== JSON.stringify(v)) opts[k] = v;
          for (const k of Object.keys(before)) if (!(k in after) && !META.has(k)) opts[k] = "";
          if (Object.keys(opts).length) patch.opts = opts;
          const sec = secrets();
          if (Object.keys(sec).length) patch.secrets = sec;
          if (patch.opts || patch.secrets) check = editing.name;
        }
        await api.updateShare(editing.name, patch);
        saved(t("{name} 공유 폴더를 바꿨습니다", { name: editing.name }));
      } else if (kind === "local") {
        await api.addShare({ kind: "local", name: name.trim(), path: path.trim(), quota: q || null, allow_symlink_create: allowLinks });
        saved(t("{name} 공유 폴더를 추가했습니다", { name: name.trim() }));
      } else {
        const body = { kind, name: name.trim(), ...wanted(), secrets: secrets() } as ShareKind & { name: string; secrets: ShareSecrets };
        await api.addShare(body);
        saved(t("{name} 공유 폴더를 추가했습니다", { name: name.trim() }));
        check = name.trim();
      }
      dialog.close();
      if (check) void checkSaved(check);
    } catch (err) {
      formError = err;
    } finally {
      busy = false;
    }
  }

  /** Where a share points, as a URL for remote ones. */
  function where(s: ShareInfo): string {
    if (s.kind === "local") return s.path;
    const o = options(s);
    if (s.kind === "agent") return `agent://${o.agent}/${o.export}${o.root ?? ""}`;
    const scheme = s.kind === "sftp" ? "sftp" : o.tls === "none" || o.tls === "explicit_if_available" ? "ftp" : o.tls === "implicit" ? "ftps" : "ftpes";
    const p = o.port ?? (s.kind === "sftp" ? 22 : o.tls === "implicit" ? 990 : 21);
    const u = o.user ?? (s.kind === "ftp" ? "anonymous" : "");
    return `${scheme}://${u}@${o.host}:${p}${o.root ?? "/"}`;
  }

  // ---- test ----
  let testDialog: HTMLDialogElement;
  let testing = $state<string | null>(null);
  let report = $state<ShareTestReport | null>(null);
  const STEP: Record<string, string> = {
    folder: "폴더가 있는지",
    settings: "설정",
    connect: "접속과 로그인",
    "host key": "호스트 키",
    certificate: "인증서 확인",
    login: "로그인",
    list: "목록을 읽을 수 있는지",
    write: "파일을 쓸 수 있는지",
  };
  /** The FTPS certificate to offer for trust: the one the test refused. */
  const offeredCert = $derived(report?.certificate ?? null);
  /** The key to offer for trust: the server's, when the host key step failed on it. */
  const offeredKey = $derived(
    report?.host_key && report.steps.some((st) => st.step === "host key" && !st.ok && !(st.message ?? "").includes("itself"))
      ? report.host_key
      : null,
  );
  const offered = $derived(offeredCert ?? offeredKey);
  let trusting = $state(false);

  async function test(s: ShareInfo | string) {
    const share = typeof s === "string" ? s : s.name;
    testing = share;
    report = null;
    if (!testDialog.open) testDialog.showModal();
    try {
      const r = await api.testShare(share);
      // A slow test must not fill in the report of the share looked at since.
      if (testing === share) report = r;
    } catch (e) {
      if (testing !== share) return;
      testDialog.close();
      error = e;
    }
  }

  /** After a remote share is saved: quiet when it works, else the report, with the
   * certificate or host key to trust if that is what is missing. */
  async function checkSaved(share: string) {
    try {
      const r = await api.testShare(share);
      if (r.ok) {
        say(t("{name}: 접속을 확인했습니다", { name: share }));
      } else if (!document.querySelector("dialog[open]")) {
        testing = share;
        report = r;
        testDialog.showModal();
      } else {
        say(t("{name}: 연결하지 못했습니다", { name: share }));
      }
      void load();
    } catch (e) {
      error = e;
    }
  }

  async function trust() {
    if (!testing || !offered) return;
    trusting = true;
    const share = testing;
    const cert = offeredCert !== null;
    try {
      await api.trustShare(share, offered);
      say(cert ? t("{name}: 인증서를 신뢰합니다", { name: share }) : t("{name}: 호스트 키를 신뢰합니다", { name: share }));
      void load();
    } catch (e) {
      testDialog.close();
      error = e;
      return;
    } finally {
      trusting = false;
    }
    await test(share);
  }

  // ---- remove ----
  async function remove(s: ShareInfo) {
    const users = s.mounted_by;
    const body = users.length
      ? t("{users} 계정이 이 폴더를 연결해 두었습니다. 삭제하면 그 연결도 함께 사라집니다. 폴더 안의 파일은 지워지지 않습니다.", { users: users.join(", ") })
      : t("폴더 안의 파일은 지워지지 않습니다.");
    if (!(await confirm.ask(t("{name} 공유 폴더를 삭제할까요?", { name: s.name }), body, t("삭제")))) return;
    try {
      await api.removeShare(s.name, users.length > 0);
      saved(t("{name} 공유 폴더를 삭제했습니다", { name: s.name }));
    } catch (e) {
      error = e;
    }
  }

  async function rescan() {
    try {
      await api.quotaRescan();
      say(t("사용량을 다시 세고 있습니다"));
    } catch (e) {
      error = e;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>{t("공유 폴더")}</h1>
    <p>{t("여러 계정이 함께 쓰는 폴더입니다. 이 서버나 다른 FTP·SFTP 서버의 폴더를 계정 화면에서 원하는 경로에 연결합니다.")}</p>
  </div>
  <div class="head-actions">
    <button type="button" class="btn btn-quiet" onclick={rescan}>{t("사용량 다시 세기")}</button>
    <button type="button" class="btn btn-primary" onclick={openAdd}>{t("공유 폴더 추가")}</button>
  </div>
</div>
<ErrorBox {error} />
{#if shares === null}
  {#if !error}<p class="loading">{t("불러오는 중…")}</p>{/if}
{:else if shares.length === 0}
  <div class="empty">
    <h3>{t("공유 폴더가 없습니다")}</h3>
    <button type="button" class="btn btn-primary" onclick={openAdd}>{t("공유 폴더 추가")}</button>
  </div>
{:else}
  <div class="tbl-wrap">
    <table>
      <thead><tr><th>{t("이름")}</th><th>{t("위치")}</th><th>{t("사용량·상태")}</th><th>{t("연결한 계정")}</th><th><span class="sr-only">{t("동작")}</span></th></tr></thead>
      <tbody>
        {#each shares as s (s.name)}
          <tr>
            <td>
              {s.name}
              {#if s.allow_symlink_create}<span class="tag on" title={t("사용자가 이 폴더 안에 링크를 만들 수 있습니다")}>{t("링크 생성")}</span>{/if}
              {#if s.kind === "sftp" && !s.host_key}<span class="tag warn" title={t("점검에서 서버의 호스트 키를 확인하고 신뢰해야 연결됩니다")}>{t("키 확인 필요")}</span>{/if}
            </td>
            <td class="mono wrap">{where(s)}</td>
            <td>
              {#if s.kind === "local"}
                <Meter used={s.used} quota={s.quota} />
              {:else}
                {@const h = health(s)}
                {#if h}
                  <div class="health">
                    <span class="state {STATE[h.state].cls}">{t(STATE[h.state].text)}</span>
                    <small>{detail(h)}</small>
                    {#if h.error && h.state !== "connected"}<small class="health-error" title={h.error}>{h.error}</small>{/if}
                  </div>
                {/if}
              {/if}
            </td>
            <td>{s.mounted_by.length ? s.mounted_by.join(", ") : "—"}</td>
            <td class="act">
              {#if s.kind !== "local"}
                <button type="button" class="btn btn-quiet btn-sm" disabled={reconnecting === s.name} onclick={() => reconnect(s)}>
                  {reconnecting === s.name ? t("연결 중…") : t("다시 연결")}
                </button>
              {/if}
              <button type="button" class="btn btn-quiet btn-sm" onclick={() => test(s)}>{t("점검")}</button>
              <button type="button" class="btn btn-quiet btn-sm" onclick={() => openEdit(s)}>{t("바꾸기")}</button>
              <button type="button" class="btn btn-danger btn-sm" onclick={() => remove(s)}>{t("삭제")}</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<dialog bind:this={dialog}>
  <form onsubmit={submit}>
    <h2>{editing ? t("{name} 공유 폴더 바꾸기", { name: editing.name }) : t("공유 폴더 추가")}</h2>
    {#if !editing}
      <div class="field">
        <label for="sn">{t("이름")}</label>
        <input id="sn" type="text" placeholder={t("예: public")} autocomplete="off" required maxlength="32" pattern="[A-Za-z0-9_.\-]+" bind:value={name} />
        <p class="hint">{t("영문, 숫자, - _ . 만 쓸 수 있습니다. 계정에서 보이는 경로는 연결할 때 한글로 정할 수 있습니다.")}</p>
      </div>
      <fieldset class="field kinds">
        <legend>{t("어디에 있는 폴더인가요")}</legend>
        <div class="checks">
          <label><input type="radio" name="kind" value="local" bind:group={kind} />{t("이 서버")}</label>
          <label><input type="radio" name="kind" value="ftp" bind:group={kind} />{t("FTP 서버")}</label>
          <label><input type="radio" name="kind" value="sftp" bind:group={kind} />{t("SFTP 서버")}</label>
          <label><input type="radio" name="kind" value="agent" bind:group={kind} />{t("에이전트")}</label>
        </div>
      </fieldset>
    {/if}
    {#if !remote}
      <div class="field">
        <label for="sp">{t("폴더")}</label>
        <input id="sp" type="text" class="mono" placeholder={examplePath("share")} required bind:value={path} />
        <p class="hint">
          {#if isWindows()}{t("서버에 이미 있는 폴더여야 합니다. 네트워크 공유는 서비스가 이 컴퓨터 계정(도메인\\컴퓨터$)으로 접근합니다.")}
          {:else if inContainer()}{t("컨테이너 안의 폴더여야 합니다. 호스트 폴더는 볼륨(-v)으로 넣어 두세요.")}
          {:else}{t("서버에 이미 있는 폴더여야 합니다. 네트워크 공유(NFS, SMB)는 운영체제에서 먼저 마운트해 두세요.")}{/if}
        </p>
      </div>
      <div class="field">
        <label for="sq">{t("용량 제한")}</label>
        <input id="sq" type="text" placeholder={t("예: 50GB")} pattern="\s*\d+(\.\d+)?\s*([KMGTkmgt]i?[Bb]?|[Bb])?\s*" bind:value={quota} />
        <p class="hint">{t("이 폴더를 연결한 모든 계정이 함께 씁니다. 비워 두면 제한하지 않습니다.")}</p>
      </div>
      <div class="field">
        <label class="row-check"><input type="checkbox" bind:checked={allowLinks} />{t("사용자가 이 폴더 안에 심볼릭 링크를 만들 수 있음")}</label>
        <p class="hint">{isWindows() ? t("기존 링크와 바로가기는 이 설정과 상관없이 따라갑니다.") : t("기존 심볼릭 링크는 이 설정과 상관없이 따라갑니다.")}</p>
      </div>
    {:else if kind === "agent"}
      <div class="pair">
        <div class="field">
          <label for="ga">{t("에이전트")}</label>
          <select id="ga" required bind:value={agent}>
            {#if agent && !agents.some((a) => a.name === agent)}<option value={agent}>{agent}</option>{/if}
            {#each agents as a (a.name)}<option value={a.name}>{a.name}{a.online ? "" : ` (${t("꺼져 있음")})`}</option>{/each}
          </select>
        </div>
        <div class="field">
          <label for="ge">{t("내보낸 폴더")}</label>
          <input id="ge" type="text" class="mono" list="agent-exports" autocomplete="off" required bind:value={exported} />
          <datalist id="agent-exports">{#each exports as x (x.name)}<option value={x.name}></option>{/each}</datalist>
        </div>
      </div>
      <div class="field">
        <label for="gr">{t("그 안의 폴더")}</label>
        <input id="gr" type="text" class="mono" placeholder="/" bind:value={root} />
        <p class="hint">{t("에이전트를 등록할 때 --export로 내보낸 폴더만 쓸 수 있습니다.")}</p>
      </div>
      {@render options_box()}
    {:else}
      <div class="pair">
        <div class="field">
          <label for="rh">{t("서버 주소")}</label>
          <input id="rh" type="text" class="mono" placeholder="files.example.com" autocomplete="off" required bind:value={host} />
        </div>
        <div class="field port">
          <label for="rp">{t("포트")}</label>
          <input id="rp" type="number" min="1" max="65535" placeholder={kind === "sftp" ? "22" : tls === "implicit" ? "990" : "21"} bind:value={port} />
        </div>
      </div>
      {#if kind === "ftp"}
        <div class="field">
          <label for="rt">{t("암호화")}</label>
          <select id="rt" bind:value={tls}>
            <option value="explicit_if_available">{t("사용 가능한 경우 TLS를 통한 명시적 FTP 사용")}</option>
            <option value="explicit">{t("TLS를 통한 명시적 FTP 필요 (21번 포트)")}</option>
            <option value="implicit">{t("TLS를 통한 묵시적 FTP 필요 (990번 포트)")}</option>
            <option value="none">{t("일반 FTP만 사용 (안전하지 않음)")}</option>
          </select>
          {#if tls === "explicit_if_available"}
            <p class="hint">{t("서버가 TLS를 지원하지 않으면 비밀번호와 파일을 암호화하지 않고 보냅니다. 인증서를 신뢰해 둔 서버에는 암호화 없이 보내지 않습니다.")}</p>
          {:else if tls === "none"}
            <p class="hint">{t("비밀번호와 파일을 암호화하지 않고 보냅니다.")}</p>
          {/if}
          <p class="hint">{t("인증서는 항상 확인합니다. 신뢰할 수 없는 인증서면 저장할 때 지문을 보여 드리니, 맞는지 확인하고 신뢰하세요. 고급 설정의 ca로 신뢰할 수도 있습니다.")}</p>
          {#if tls !== "none"}
            <label class="row-check"><input type="checkbox" bind:checked={pinRenew} />{t("서버 인증서가 바뀌면 자동으로 신뢰")}</label>
            <p class="hint">{t("다른 컴퓨터가 이 서버인 척하면 비밀번호가 넘어갈 수 있습니다. 내부망에서만 켜세요.")}</p>
          {/if}
        </div>
      {/if}
      <div class="pair">
        <div class="field">
          <label for="ru">{t("원격 계정")}</label>
          <input id="ru" type="text" autocomplete="off" placeholder={kind === "ftp" ? "anonymous" : ""} required={kind === "sftp"} bind:value={user} />
        </div>
        {#if kind === "sftp"}
          <div class="field">
            <label for="ra">{t("로그인 방식")}</label>
            <select id="ra" bind:value={auth}>
              <option value="password">{t("비밀번호")}</option>
              <option value="key">{t("개인 키")}</option>
              <option value="key+password">{t("개인 키와 비밀번호")}</option>
            </select>
          </div>
        {/if}
      </div>
      {#if kind === "ftp" || auth !== "key"}
        <div class="field">
          <label for="rw">{t("비밀번호")}</label>
          <input id="rw" type="password" autocomplete="new-password" placeholder={editing?.has_password ? t("저장되어 있음 · 바꿀 때만 입력") : ""} bind:value={password} />
        </div>
      {/if}
      {#if kind === "sftp" && auth !== "password"}
        <div class="pair">
          <div class="field">
            <label for="rk">{t("개인 키 파일")}</label>
            <input id="rk" type="file" onchange={pickKey} />
            <p class="hint">{keyName ? t("{file}을(를) 저장합니다", { file: keyName }) : editing?.has_key ? t("저장되어 있음 · 바꿀 때만 고르세요") : t("OpenSSH 형식 개인 키")}</p>
          </div>
          <div class="field">
            <label for="rkp">{t("키 암호")}</label>
            <input id="rkp" type="password" autocomplete="off" bind:value={keyPassphrase} />
          </div>
        </div>
      {/if}
      <p class="hint secret-note">{isWindows() ? t("비밀번호와 키는 이 컴퓨터에서만 풀 수 있게 암호화해 저장하며, 이 화면에도 다시 보여 주지 않습니다.") : t("비밀번호와 키는 데이터 폴더의 secret.key로 암호화해 저장하며, 이 화면에도 다시 보여 주지 않습니다.")}</p>
      <div class="pair">
        <div class="field">
          <label for="rr">{t("원격 폴더")}</label>
          <input id="rr" type="text" class="mono" placeholder="/" bind:value={root} />
        </div>
        {#if kind === "ftp"}
          <div class="field">
            <label for="re">{t("파일 이름 인코딩")}</label>
            <select id="re" bind:value={encoding}>
              {#each ENCODINGS as e (e)}<option value={e}>{e}</option>{/each}
            </select>
          </div>
        {/if}
      </div>
      {#if editing?.kind === "sftp"}
        <div class="field">
          <span class="label">{t("호스트 키")}</span>
          <p class="mono">{editing.host_key ?? t("아직 신뢰하지 않음: 점검에서 서버의 키를 확인하세요")}</p>
        </div>
      {/if}
      {@render options_box()}
    {/if}
    {#snippet options_box()}
      <details class="field" open={advanced !== ""}>
        <summary>{t("고급 설정")}</summary>
        <textarea id="radv" class="mono" rows="6" spellcheck="false" placeholder={kind === "ftp" ? "passive_host = reply\nserver_timezone = +09:00\nmax_connections = 2" : "max_connections = 2\nrename = plain"} bind:value={advanced}></textarea>
        <p class="hint">
          {#each parts("한 줄에 하나씩 {pair}. 지운 줄은 기본값으로 돌아갑니다.") as p, i (i)}{#if p.slot === "pair"}<code>{t("이름 = 값")}</code>{:else}{p.text}{/if}{/each}
          {#if kind === "ftp"}
            {t("예: {names}.", { names: "passive_host, passive_cmd, list_cmd, list_format, server_timezone, pin_sha256, ca, server_name, tls_min, connect_timeout, data_timeout, retries, max_connections, init_commands" })}
          {:else}
            {t("예: {names}.", { names: "max_connections, connect_timeout, retries, keepalive, rename, preserve_mtime" })}
          {/if}
        </p>
      </details>
    {/snippet}
    <ErrorBox error={formError} />
    <div class="row">
      <button type="button" class="btn btn-quiet" onclick={() => dialog.close()}>{t("취소")}</button>
      <button class="btn btn-primary" disabled={busy}>{editing ? t("저장") : t("공유 폴더 추가")}</button>
    </div>
  </form>
</dialog>

<dialog bind:this={testDialog}>
  <form method="dialog">
    <h2>{t("{name} 점검", { name: testing ?? "" })}</h2>
    {#if report === null}
      <p class="loading">{t("점검하는 중…")}</p>
    {:else}
      <ul class="steps">
        {#each report.steps as st (st.step)}
          <li>
            <span class="state" class:bad={!st.ok}>{STEP[st.step] ? t(STEP[st.step]) : st.step}</span>
            {#if st.message && !(offered && st.step === "host key")}<p class="hint">{st.message}</p>{/if}
          </li>
        {/each}
      </ul>
      {#if offered}
        <div class="trust">
          <p>{offeredCert ? t("서버가 보낸 인증서의 SHA-256 지문") : t("서버가 보낸 호스트 키")}</p>
          <p class="mono break">{offered}</p>
          <p class="hint">{t("원격 서버 관리자에게 받은 지문과 같은지 확인한 뒤 신뢰하세요. 같지 않으면 신뢰하지 마세요.")}</p>
        </div>
      {/if}
      <p>{report.ok ? t("이 폴더를 쓸 수 있습니다.") : t("이 폴더를 쓸 수 없습니다. 위 내용을 확인하세요.")}</p>
    {/if}
    <div class="row">
      {#if offered}
        <button type="button" class="btn btn-quiet" disabled={trusting} onclick={trust}>{offeredCert ? t("이 인증서를 신뢰") : t("이 키를 신뢰")}</button>
      {/if}
      <button class="btn btn-primary">{t("닫기")}</button>
    </div>
  </form>
</dialog>

<Confirm bind:this={confirm} />
