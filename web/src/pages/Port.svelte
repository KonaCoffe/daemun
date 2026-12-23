<script lang="ts">
  import { api, PORT_STEPS, type FirewallState, type PortStep } from "../api";
  import { app, onPortStep } from "../state.svelte";
  import { firewallText } from "../lib/firewall";
  import { say } from "../lib/toast.svelte";
  import FirewallForm from "../lib/FirewallForm.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import Icon from "../lib/Icon.svelte";
  import { isWindows, port22Hint } from "../lib/platform";
  import { t, parts } from "../i18n/index.svelte";

  const s = $derived(app.status);
  let next = $state<number | undefined>();
  let busy = $state(false);
  let error: unknown = $state(null);
  let fwError: unknown = $state(null);
  let fwBusy = $state(false);
  let fwOverride = $state<FirewallState | null>(null);
  const fw = $derived(firewallText(fwOverride ?? s?.firewall, s?.port));

  type StepState = "" | "run" | "done" | "fail";
  let steps = $state<Record<PortStep, { state: StepState; message: string | null }>>(blank());
  let target = 0;

  const labels: Record<PortStep, { title: string; hint?: string }> = $derived(isWindows() ? {
    bind_new: { title: "새 포트에서 연결 받기 시작", hint: "옛 포트도 계속 열려 있습니다." },
    firewall_both: { title: "방화벽 규칙 확인", hint: "규칙은 포트가 아니라 daemun.exe 프로세스에 걸려 있어 새 포트도 바로 열립니다." },
    self_check: { title: "새 포트로 직접 접속해 확인" },
    stop_old: { title: "옛 포트에서 연결 받기 중지", hint: "이미 접속한 세션은 그대로 유지됩니다." },
    firewall_new: { title: "방화벽 규칙 다시 확인", hint: "옛 포트는 더 이상 듣지 않으므로 닫힌 것과 같습니다." },
  } : {
    bind_new: { title: "새 포트에서 연결 받기 시작", hint: "옛 포트도 계속 열려 있습니다." },
    firewall_both: { title: "방화벽", hint: "이 서버에서는 Daemun이 방화벽을 다루지 않아 건너뜁니다. 필요하면 새 포트를 직접 여세요." },
    self_check: { title: "새 포트로 직접 접속해 확인" },
    stop_old: { title: "옛 포트에서 연결 받기 중지", hint: "이미 접속한 세션은 그대로 유지됩니다." },
    firewall_new: { title: "방화벽", hint: "건너뜁니다. 옛 포트는 더 이상 듣지 않습니다." },
  });

  function blank() {
    return Object.fromEntries(PORT_STEPS.map((k) => [k, { state: "" as StepState, message: null }])) as Record<
      PortStep,
      { state: StepState; message: string | null }
    >;
  }

  $effect(() =>
    onPortStep((e) => {
      if (e.port !== target) return;
      steps[e.step] = { state: e.ok ? "done" : "fail", message: e.message };
      const i = PORT_STEPS.indexOf(e.step);
      const after = PORT_STEPS[i + 1];
      if (e.ok && after && steps[after].state === "") steps[after].state = "run";
    }),
  );

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    const port = Number(next);
    if (!Number.isInteger(port) || port < 1 || port > 65535 || port === s?.port) {
      say(t("1부터 65535 사이의 다른 포트를 입력하세요"));
      return;
    }
    target = port;
    steps = blank();
    steps.bind_new.state = "run";
    busy = true;
    try {
      app.status = await api.changePort(port);
      for (const k of PORT_STEPS) if (steps[k].state !== "fail") steps[k].state = "done";
      say(t("포트를 {port}로 바꿨습니다", { port }));
    } catch (err) {
      error = err;
      for (const k of PORT_STEPS) if (steps[k].state === "run") steps[k].state = "fail";
    } finally {
      busy = false;
    }
  }

  async function sync() {
    fwError = null;
    fwBusy = true;
    try {
      fwOverride = await api.syncFirewall();
      say(t("방화벽 규칙을 다시 맞췄습니다"));
    } catch (err) {
      fwError = err;
    } finally {
      fwBusy = false;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>{t("포트")}</h1>
    <p>{t("접속 중인 사람은 끊기지 않습니다. 새 포트가 열린 것을 확인한 다음에 옛 포트를 닫습니다.")}</p>
  </div>
</div>
<form class="portform" onsubmit={submit}>
  <div class="field">
    <label for="newPort">{t("새 포트")}</label>
    <input id="newPort" type="number" min="1" max="65535" inputmode="numeric" required bind:value={next} />
  </div>
  <button class="btn btn-primary" disabled={busy}>{t("포트 바꾸기")}</button>
</form>
<p class="hint">{#each parts("지금 포트는 {port}입니다.") as p, i (i)}{#if p.slot === "port"}<b>{s?.port ?? "…"}</b>{:else}{p.text}{/if}{/each} {port22Hint()}</p>
<ErrorBox {error} />
<ol class="steps">
  {#each PORT_STEPS as k (k)}
    <li class={steps[k].state}>
      {t(labels[k].title)}
      {#if steps[k].message}<small>{steps[k].message}</small>{:else if labels[k].hint}<small>{t(labels[k].hint)}</small>{/if}
    </li>
  {/each}
</ol>

<section>
  <h2>{t("방화벽")}</h2>
  <dl class="facts">
    <dt>{t("규칙")}</dt><dd><span class="state {fw.cls}">{fw.text}</span></dd>
  </dl>
  {#if isWindows()}
    <p class="mt-m">
      <button type="button" class="btn btn-quiet" disabled={fwBusy} onclick={sync}><Icon name="firewall" />{t("규칙 다시 맞추기")}</button>
    </p>
    <FirewallForm onchanged={() => (fwOverride = null)} />
  {/if}
  <ErrorBox error={fwError} />
</section>
