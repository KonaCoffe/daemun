<script lang="ts">
  // `[retention]` edited while the server runs (DESIGN §7.1): saved to config.toml and
  // applied at once, with a cleanup by the new limits.
  import { api, type Retention } from "../api";
  import { say } from "./toast.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import { t } from "../i18n/index.svelte";

  let r = $state<Retention | null>(null);
  let busy = $state(false);
  let error: unknown = $state(null);

  const fields: { key: keyof Retention; label: string; unit: string; hint: string }[] = [
    { key: "audit_days", label: "감사 기록 보관 기간", unit: "일", hint: "이보다 오래된 날의 감사 기록을 지웁니다." },
    { key: "audit_max_mb", label: "감사 기록 최대 용량", unit: "MB", hint: "모두 합쳐 넘으면 가장 오래된 날부터 지웁니다." },
    { key: "log_days", label: "서버 로그 보관 기간", unit: "일", hint: "이보다 오래된 날의 서버 로그를 지웁니다." },
    { key: "log_max_mb", label: "서버 로그 최대 용량", unit: "MB", hint: "모두 합쳐 넘으면 가장 오래된 파일부터 지웁니다." },
    { key: "log_file_max_mb", label: "서버 로그 파일 하나의 크기", unit: "MB", hint: "넘으면 같은 날의 다음 파일(daemun.날짜.1.log …)에 이어 씁니다." },
  ];

  $effect(() => {
    api.retention().then((v) => (r = v), (e) => (error = e));
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (!r) return;
    const next = Object.fromEntries(fields.map((f) => [f.key, Number(r![f.key])])) as unknown as Retention;
    if (Object.values(next).some((v) => !Number.isInteger(v) || v < 0)) {
      say(t("0 이상의 정수를 입력하세요"));
      return;
    }
    busy = true;
    error = null;
    try {
      r = await api.setRetention(next);
      say(t("저장했습니다. 새 기준으로 바로 정리했습니다"));
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }
</script>

<section>
  <h2>{t("로그 보관")}</h2>
  <p class="hint">
    {t("감사 기록과 서버 로그를 얼마나 남길지 정합니다. 저장하면 서버를 다시 시작하지 않아도 바로 적용되고, 새 기준으로 한 번 정리합니다.")}
    {t("그 뒤에는 매시간 정리합니다. 0이면 제한하지 않습니다. 오늘 쓰고 있는 파일은 지우지 않습니다.")}
  </p>
  {#if r}
    <form class="retention mt-m" onsubmit={save}>
      {#each fields as f (f.key)}
        <div class="field">
          <label for="ret-{f.key}">{t(f.label)}</label>
          <div class="unit">
            <input id="ret-{f.key}" type="number" min="0" inputmode="numeric" required bind:value={r[f.key]} />
            <span>{t(f.unit)}</span>
          </div>
          <p class="hint">{t(f.hint)}</p>
        </div>
      {/each}
      <button class="btn btn-primary" disabled={busy}>{t("저장")}</button>
    </form>
  {/if}
  <ErrorBox {error} />
</section>

<style>
  .retention { max-width: 520px; }
  .unit { display: flex; align-items: center; gap: 10px; }
  .unit input { width: 160px; }
</style>
