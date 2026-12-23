<script lang="ts">
  import { app } from "../state.svelte";
  import { isWindows, restartHint } from "../lib/platform";
  import Admins from "../lib/Admins.svelte";
  import WebTerminalSwitch from "../lib/WebTerminalSwitch.svelte";
  import WebForm from "../lib/WebForm.svelte";
  import RetentionForm from "../lib/RetentionForm.svelte";
  import { t, parts } from "../i18n/index.svelte";

  const s = $derived(app.status);
  const https = location.protocol === "https:";
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
</script>

<div class="page-head">
  <div>
    <h1>{t("설정")}</h1>
  </div>
</div>
<div class="narrow">
  <p class="notice">
    {#each parts("이 화면과 포트 화면에 없는 설정을 바꾸려면 서버의 데이터 폴더{where}에 있는 {file}을 고친 뒤 {restart}", { restart: restartHint() }) as p, i (i)}{#if p.slot === "where"}{#if s?.data_dir}&#32;(<code>{s.data_dir}</code>){:else if isWindows()}&#32;({t("기본")} <code>%ProgramData%\Daemun</code>){/if}{:else if p.slot === "file"}<code>config.toml</code>{:else}{p.text}{/if}{/each}
  </p>

  <section>
    <h2>{t("접속")}</h2>
    <dl class="facts">
      <dt>{t("SFTP 주소")}</dt><dd class="mono">{s ? `${s.listen_addr}:${s.port}` : "…"}</dd>
      <dt>{t("대문")}</dt><dd>{s ? (s.gate_open ? t("열림") : t("닫힘")) : "…"}</dd>
    </dl>
  </section>

  <section>
    <h2>{t("웹 관리")}</h2>
    <dl class="facts">
      <dt>{t("주소")}</dt><dd class="mono">{location.host}</dd>
      <dt>HTTPS</dt><dd>{https ? t("켜짐") : local ? t("꺼짐") : t("꺼짐 (암호화되지 않음)")}</dd>
    </dl>
    {#if !https && !local}
      <p class="notice">{t("HTTP로 접속했습니다. 비밀번호와 세션이 암호화되지 않은 채 네트워크를 지나갑니다. 믿을 수 있는 내부망에서만 쓰세요.")}</p>
    {/if}
    <WebForm />
  </section>

  <WebTerminalSwitch />

  <Admins />

  <section>
    <h2>{t("호스트 키")}</h2>
    <dl class="facts"><dt>Ed25519</dt><dd class="mono break">{s?.host_key_fingerprint ?? "…"}</dd></dl>
    <p class="notice mt-m">{t("키를 새로 만들면 모든 클라이언트가 \"호스트 키가 바뀌었다\"는 경고를 보게 됩니다. 사용자에게 새 지문을 먼저 알리세요.")}</p>
  </section>

  <RetentionForm />
</div>
