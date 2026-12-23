<script lang="ts">
  // How the console itself is reached (DESIGN §12.4): saved to config.toml and applied at
  // once. The answer still comes over the old connection; then this page follows.
  import { api, type WebAccess } from "../api";
  import { say } from "./toast.svelte";
  import Confirm from "./Confirm.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import { t } from "../i18n/index.svelte";

  let loaded = $state(false);
  let busy = $state(false);
  let error: unknown = $state(null);
  let confirm: Confirm;

  let open = $state(false);
  let address = $state("0.0.0.0");
  let port = $state("8022");
  let https = $state(false);
  let cert = $state("");
  let key = $state("");
  /** Set when the console moved to an address this page cannot follow. */
  let moved = $state(false);

  const isLocal = (host: string) => host === "localhost" || host === "[::1]" || host.startsWith("127.");
  /** Loopback address the console used, kept when it stays on this server. */
  let loopback = "127.0.0.1";

  function split(listen: string): { host: string; port: string } {
    const i = listen.lastIndexOf(":");
    return { host: listen.slice(0, i), port: listen.slice(i + 1) };
  }

  function show(w: WebAccess) {
    const at = split(w.listen);
    open = !isLocal(at.host);
    if (open) address = at.host;
    else loopback = at.host;
    port = at.port;
    https = w.tls_cert !== null;
    cert = w.tls_cert ?? "";
    key = w.tls_key ?? "";
    loaded = true;
  }

  $effect(() => {
    api.web().then(show, (e) => (error = e));
  });

  /** Where this browser finds the console after the change; null when it cannot. */
  function next(w: WebAccess): string | null {
    const at = split(w.listen);
    const here = location.hostname;
    let host = at.host;
    if (host === "0.0.0.0" || host === "[::]") host = here;
    else if (isLocal(host)) {
      if (!isLocal(here)) return null;
      if (here === "localhost") host = here;
    }
    return `${w.tls_cert ? "https" : "http"}://${host}:${at.port}`;
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    const p = Number(port);
    if (!Number.isInteger(p) || p < 1 || p > 65535) {
      say(t("1부터 65535 사이의 다른 포트를 입력하세요"));
      return;
    }
    const typed = address.trim();
    const host = open ? (typed.includes(":") && !typed.startsWith("[") ? `[${typed}]` : typed) : loopback;
    const wanted: WebAccess = {
      listen: `${host}:${p}`,
      tls_cert: https ? cert.trim() : null,
      tls_key: https ? key.trim() : null,
      allow_http: open && !https,
    };
    if (wanted.allow_http) {
      const ok = await confirm.ask(
        t("암호화하지 않고 열까요?"),
        t("같은 네트워크에서 관리자 비밀번호, 세션, 웹 터미널 내용을 엿볼 수 있습니다. 믿을 수 있는 내부망에서만 쓰세요."),
        t("HTTP로 열기"),
      );
      if (!ok) return;
    } else if (next(wanted) === null) {
      const ok = await confirm.ask(
        t("이 서버에서만 접속하게 할까요?"),
        t("지금 쓰는 이 컴퓨터에서는 더 이상 웹 관리에 접속할 수 없습니다."),
        t("이 서버에서만 접속"),
      );
      if (!ok) return;
    }
    busy = true;
    error = null;
    try {
      const w = await api.setWeb(wanted);
      show(w);
      const url = next(w);
      moved = url === null;
      if (url !== null && url !== location.origin) {
        say(t("저장했습니다. 새 주소로 옮겨 갑니다"));
        setTimeout(() => location.assign(url + "/settings"), 1200);
      } else {
        say(t("저장했습니다. 바로 적용됩니다"));
      }
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }
</script>

{#if loaded}
  <form class="web mt-m" onsubmit={save}>
    <div class="field">
      <label for="web-scope">{t("접속 허용")}</label>
      <select id="web-scope" bind:value={open}>
        <option value={false}>{t("이 서버에서만 접속")}</option>
        <option value={true}>{t("다른 컴퓨터에서도 접속")}</option>
      </select>
    </div>
    {#if open}
      <div class="field">
        <label for="web-address">{t("받을 주소")}</label>
        <input id="web-address" type="text" class="mono" required spellcheck="false" autocomplete="off" bind:value={address} />
        <p class="hint">{t("0.0.0.0이면 이 서버의 모든 주소에서 받습니다.")}</p>
      </div>
    {/if}
    <div class="field">
      <label for="web-port">{t("포트")}</label>
      <input id="web-port" type="text" inputmode="numeric" required bind:value={port} />
    </div>
    <div class="field">
      <label for="web-scheme">{t("암호화")}</label>
      <select id="web-scheme" bind:value={https}>
        <option value={false}>{t("HTTP (암호화하지 않음)")}</option>
        <option value={true}>{t("HTTPS (인증서 필요)")}</option>
      </select>
      {#if open && !https}
        <p class="hint">{t("같은 네트워크에서 관리자 비밀번호, 세션, 웹 터미널 내용을 엿볼 수 있습니다. 믿을 수 있는 내부망에서만 쓰세요.")}</p>
      {/if}
    </div>
    {#if https}
      <div class="field">
        <label for="web-cert">{t("인증서 파일 (PEM)")}</label>
        <input id="web-cert" type="text" class="mono" required spellcheck="false" autocomplete="off" bind:value={cert} />
      </div>
      <div class="field">
        <label for="web-key">{t("개인 키 파일 (PEM)")}</label>
        <input id="web-key" type="text" class="mono" required spellcheck="false" autocomplete="off" bind:value={key} />
        <p class="hint">{t("이 서버에 있는 파일의 전체 경로를 적으세요.")}</p>
      </div>
    {/if}
    <button class="btn btn-primary" disabled={busy}>{t("저장")}</button>
    <p class="hint">{t("저장하면 서버를 다시 시작하지 않아도 바로 적용됩니다. 열려 있는 웹 터미널은 끊기고, 주소나 암호화가 바뀌면 다시 로그인해야 할 수 있습니다.")}</p>
  </form>
{/if}
{#if moved}<p class="notice">{t("이제 이 서버에서만 웹 관리에 접속할 수 있습니다.")}</p>{/if}
<ErrorBox {error} />
<Confirm bind:this={confirm} />

<style>
  .web { max-width: 520px; }
</style>
