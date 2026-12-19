<script lang="ts">
  import { app } from "../state.svelte";
  import { isWindows, restartHint } from "../lib/platform";
  import RetentionForm from "../lib/RetentionForm.svelte";
  import { t, parts } from "../i18n/index.svelte";

  const s = $derived(app.status);
  const https = location.protocol === "https:";
</script>

<div class="page-head">
  <div>
    <h1>{t("설정")}</h1>
  </div>
</div>
<div class="narrow">
  <p class="notice">
    {#each parts("아래 로그 보관 외의 설정을 바꾸려면 서버의 데이터 폴더{where}에 있는 {file}을 고친 뒤 {restart}", { restart: restartHint() }) as p, i (i)}{#if p.slot === "where"}{#if s?.data_dir}&#32;(<code>{s.data_dir}</code>){:else if isWindows()}&#32;({t("기본")} <code>%ProgramData%\Daemun</code>){/if}{:else if p.slot === "file"}<code>config.toml</code>{:else}{p.text}{/if}{/each}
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
      <dt>HTTPS</dt><dd>{https ? t("켜짐") : t("꺼짐 (이 서버에서만 접속)")}</dd>
    </dl>
    <p class="hint">
      {#each parts("127.0.0.1이 아닌 주소로 열려면 {section}의 {cert}와 {key}를 지정해야 합니다.") as p, i (i)}{#if p.slot === "section"}<code>[web]</code>{:else if p.slot === "cert"}<code>tls_cert</code>{:else if p.slot === "key"}<code>tls_key</code>{:else}{p.text}{/if}{/each}
    </p>
  </section>

  <section>
    <h2>{t("호스트 키")}</h2>
    <dl class="facts"><dt>Ed25519</dt><dd class="mono break">{s?.host_key_fingerprint ?? "…"}</dd></dl>
    <p class="notice mt-m">{t("키를 새로 만들면 모든 클라이언트가 \"호스트 키가 바뀌었다\"는 경고를 보게 됩니다. 사용자에게 새 지문을 먼저 알리세요.")}</p>
  </section>

  <RetentionForm />
</div>
