<script lang="ts">
  // The switch of the web terminal (DESIGN §24); off unless someone turned it on.
  import { api } from "../api";
  import { app, loadSession } from "../state.svelte";
  import { say } from "./toast.svelte";
  import { shellAccount } from "./platform";
  import ErrorBox from "./ErrorBox.svelte";
  import PasswordConfirm from "./PasswordConfirm.svelte";
  import { t } from "../i18n/index.svelte";

  let on = $state<boolean | null>(null);
  let error: unknown = $state(null);
  let confirm: PasswordConfirm;

  $effect(() => {
    api.webTerminal().then((s) => (on = s.on), (e) => (error = e));
  });

  function change() {
    const next = !on;
    confirm.ask(
      next ? t("웹 터미널을 켤까요?") : t("웹 터미널을 끌까요?"),
      next
        ? t("터미널 권한이 있는 관리자가 브라우저에서 {account}으로 명령을 실행할 수 있게 됩니다. 필요할 때만 켜고 다 쓰면 끄세요.", { account: shellAccount() })
        : t("열려 있는 웹 터미널이 곧 끊깁니다."),
      next ? t("켜기") : t("끄기"),
      async (own) => {
        on = (await api.setWebTerminal(next, own)).on;
        await loadSession();
        say(on ? t("웹 터미널을 켰습니다") : t("웹 터미널을 껐습니다"));
      },
    );
  }
</script>

<section>
  <h2>{t("웹 터미널")}</h2>
  <dl class="facts">
    <dt>{t("상태")}</dt>
    <dd>{#if on === null}{error ? "—" : "…"}{:else}<span class="state" class:warn={on} class:off={!on}>{on ? t("켜짐") : t("꺼짐")}</span>{/if}</dd>
  </dl>
  <p class="hint">{t("켜도 터미널 권한이 있는 관리자만 쓸 수 있습니다. 새 관리자에게는 이 권한이 없습니다.")}</p>
  {#if app.server && on !== null}
    <p class="mt-m"><button type="button" class="btn btn-quiet" onclick={change}>{on ? t("끄기") : t("켜기")}</button></p>
  {/if}
  <ErrorBox {error} />
</section>
<PasswordConfirm bind:this={confirm} />
