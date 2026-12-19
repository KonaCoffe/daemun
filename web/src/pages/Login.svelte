<script lang="ts">
  import { api, ApiError, describeError } from "../api";
  import { app, applySession } from "../state.svelte";
  import scene from "../assets/login-scene.webp";
  import LangPicker from "../lib/LangPicker.svelte";
  import { t } from "../i18n/index.svelte";

  let name = $state("");
  let password = $state("");
  let error = $state("");
  let busy = $state(false);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = "";
    busy = true;
    try {
      const s = await api.login(name.trim(), password);
      password = "";
      applySession(s.admin, s.csrf, s.admins_exist, s.terminal);
    } catch (err) {
      error =
        err instanceof ApiError && err.code === "unauthorized"
          ? t("이름이나 비밀번호가 맞지 않습니다. 5번 틀리면 10분 동안 로그인할 수 없습니다.")
          : describeError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="login">
  <div class="side"><img src={scene} alt="" /></div>
  <div class="form">
    {#if !app.adminsExist}
      <form onsubmit={(e) => e.preventDefault()}>
        <h1>{t("Daemun 관리")}</h1>
        <p>{t("아직 관리자 계정이 없습니다. 서버에서 다음 명령으로 첫 관리자를 만든 뒤 이 페이지를 새로 고치세요.")}</p>
        <p class="notice"><code>{t("daemun admin add <이름>")}</code></p>
        <button type="button" class="btn btn-quiet btn-block mt-l" onclick={() => location.reload()}>{t("새로 고침")}</button>
        <LangPicker />
      </form>
    {:else}
      <form onsubmit={submit}>
        <h1>{t("Daemun 관리")}</h1>
        <div class="field">
          <label for="lu">{t("관리자 이름")}</label>
          <input id="lu" type="text" autocomplete="username" required bind:value={name} />
        </div>
        <div class="field">
          <label for="lp">{t("비밀번호")}</label>
          <input id="lp" type="password" autocomplete="current-password" required bind:value={password} />
          {#if error}<div class="error" role="alert">{error}</div>{/if}
        </div>
        <button class="btn btn-primary btn-block" disabled={busy}>{t("로그인")}</button>
        <LangPicker />
      </form>
    {/if}
  </div>
</div>
