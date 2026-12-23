<script lang="ts">
  // Who may connect (DESIGN §10): `[firewall]` in config.toml, applied to the rule at once.
  import { api, type FirewallPatch } from "../api";
  import { app } from "../state.svelte";
  import { say } from "./toast.svelte";
  import Confirm from "./Confirm.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import { t } from "../i18n/index.svelte";

  let { onchanged }: { onchanged: () => void } = $props();

  const PRIVATE = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10";
  const managed = $derived(app.status?.firewall.state !== "unmanaged");
  const now = $derived(app.status?.firewall_remote ?? "");
  const any = $derived(["any", "*"].includes(now.trim().toLowerCase()));

  let scope = $state<"private" | "custom" | "any">("private");
  let custom = $state("");
  let busy = $state(false);
  let error: unknown = $state(null);
  let confirm: Confirm;

  $effect(() => {
    scope = any ? "any" : now === PRIVATE ? "private" : "custom";
    custom = any ? "" : now.split(",").join("\n");
  });

  async function apply(patch: FirewallPatch, message: string) {
    busy = true;
    error = null;
    try {
      app.status = await api.setFirewall(patch);
      onchanged();
      say(message);
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (scope === "any") {
      const ok = await confirm.ask(
        t("모든 주소에서 접속하게 할까요?"),
        t("이 서버가 인터넷에 닿아 있으면 누구나 로그인을 시도할 수 있습니다."),
        t("모두 허용"),
      );
      if (!ok) return;
    }
    const remote =
      scope === "any" ? "any" : scope === "private" ? PRIVATE : custom.split(/[\s,]+/).filter(Boolean).join(",");
    await apply({ remote }, t("접속을 허용할 주소를 바꿨습니다"));
  }

  async function toggle() {
    if (!managed) return apply({ manage: true }, t("이제 Daemun이 방화벽 규칙을 관리합니다"));
    const ok = await confirm.ask(
      t("방화벽 관리를 끌까요?"),
      t("Daemun이 만든 규칙을 지웁니다. 다른 규칙이 포트를 열어 두지 않았다면 다른 컴퓨터에서는 SFTP도 이 웹 관리도 접속할 수 없습니다."),
      t("관리 끄기"),
    );
    if (ok) await apply({ manage: false }, t("Daemun이 방화벽 규칙을 지웠습니다"));
  }
</script>

{#if managed && any}
  <p class="notice mt-m">{t("지금은 모든 주소에서 접속할 수 있습니다. 내부망에서만 쓴다면 범위를 좁히세요.")}</p>
{/if}
{#if app.server}
  {#if managed}
    <form class="fw mt-m" onsubmit={save}>
      <div class="field">
        <label for="fw-scope">{t("접속을 허용할 주소")}</label>
        <select id="fw-scope" bind:value={scope}>
          <option value="private">{t("내부망만 (사설 IP 대역)")}</option>
          <option value="custom">{t("직접 지정")}</option>
          <option value="any">{t("모든 주소")}</option>
        </select>
        {#if scope === "private"}<p class="hint mono">{PRIVATE.split(",").join(", ")}</p>{/if}
      </div>
      {#if scope === "custom"}
        <div class="field">
          <textarea class="mono" rows="5" spellcheck="false" aria-label={t("주소 목록")} placeholder={"10.1.0.0/16\n192.168.0.20-192.168.0.40"} required bind:value={custom}></textarea>
          <p class="hint">{t("한 줄에 하나씩 주소, 대역(10.0.0.0/8) 또는 범위(10.0.0.1-10.0.0.9)를 적습니다.")}</p>
        </div>
      {/if}
      <button class="btn btn-primary" disabled={busy}>{t("저장")}</button>
      <p class="hint">{t("SFTP 포트와 웹 관리 포트에 함께 적용됩니다. 목록 밖에 있는 에이전트도 접속할 수 없습니다.")}</p>
    </form>
  {:else}
    <dl class="facts mt-m"><dt>{t("관리를 켜면 허용할 주소")}</dt><dd class="mono">{now}</dd></dl>
  {/if}
  <p class="mt-m"><button type="button" class="btn btn-quiet" disabled={busy} onclick={toggle}>{managed ? t("방화벽 관리 끄기") : t("방화벽 관리 켜기")}</button></p>
{:else if managed}
  <dl class="facts mt-m"><dt>{t("접속을 허용할 주소")}</dt><dd class="mono">{now}</dd></dl>
{/if}
<ErrorBox {error} />
<Confirm bind:this={confirm} />

<style>
  .fw { max-width: 520px; }
</style>
