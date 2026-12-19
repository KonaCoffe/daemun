<script lang="ts">
  import { app } from "../state.svelte";
  import { isWindows, restartHint } from "../lib/platform";
  import RetentionForm from "../lib/RetentionForm.svelte";

  const s = $derived(app.status);
  const https = location.protocol === "https:";
</script>

<div class="page-head">
  <div>
    <h1>설정</h1>
  </div>
</div>
<div class="narrow">
  <p class="notice">
    아래 로그 보관 외의 설정을 바꾸려면 서버의 데이터 폴더
    {#if s?.data_dir}(<code>{s.data_dir}</code>){:else if isWindows()}(기본 <code>%ProgramData%\Daemun</code>){/if}에 있는
    <code>config.toml</code>을 고친 뒤 {restartHint()}
  </p>

  <section>
    <h2>접속</h2>
    <dl class="facts">
      <dt>SFTP 주소</dt><dd class="mono">{s ? `${s.listen_addr}:${s.port}` : "…"}</dd>
      <dt>대문</dt><dd>{s ? (s.gate_open ? "열림" : "닫힘") : "…"}</dd>
    </dl>
  </section>

  <section>
    <h2>웹 관리</h2>
    <dl class="facts">
      <dt>주소</dt><dd class="mono">{location.host}</dd>
      <dt>HTTPS</dt><dd>{https ? "켜짐" : "꺼짐 (이 서버에서만 접속)"}</dd>
    </dl>
    <p class="hint">127.0.0.1이 아닌 주소로 열려면 <code>[web]</code>의 <code>tls_cert</code>와 <code>tls_key</code>를 지정해야 합니다.</p>
  </section>

  <section>
    <h2>호스트 키</h2>
    <dl class="facts"><dt>Ed25519</dt><dd class="mono break">{s?.host_key_fingerprint ?? "…"}</dd></dl>
    <p class="notice mt-m">키를 새로 만들면 모든 클라이언트가 "호스트 키가 바뀌었다"는 경고를 보게 됩니다. 사용자에게 새 지문을 먼저 알리세요.</p>
  </section>

  <RetentionForm />
</div>
