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
  // the first administrator
  let code = $state("");
  let again = $state("");

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = "";
    busy = true;
    try {
      const s = await api.login(name.trim(), password);
      password = "";
      applySession(s);
    } catch (err) {
      error =
        err instanceof ApiError && err.code === "unauthorized"
          ? t("이름이나 비밀번호가 맞지 않습니다. 5번 틀리면 10분 동안 로그인할 수 없습니다.")
          : describeError(err);
    } finally {
      busy = false;
    }
  }

  async function setup(e: SubmitEvent) {
    e.preventDefault();
    error = "";
    if (password !== again) {
      error = t("두 비밀번호가 다릅니다");
      return;
    }
    busy = true;
    try {
      const s = await api.setup(code.trim(), name.trim(), password);
      code = password = again = "";
      applySession(s);
    } catch (err) {
      error = describeError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="login">
  <div class="side"><img src={scene} alt="" /></div>
  <div class="form">
    {#if !app.adminsExist}
      <form onsubmit={setup}>
        <h1>{t("첫 관리자 만들기")}</h1>
        <p>{t("아직 관리자가 없습니다. 설치 프로그램이 보여 준 설정 코드를 넣으세요. 코드가 없거나 만료됐으면 서버에서 관리자로 다음 명령을 실행하세요.")}</p>
        <p class="notice"><code>daemun admin setup-code</code></p>
        <div class="field mt-l">
          <label for="sc">{t("설정 코드")}</label>
          <input id="sc" type="text" class="mono" autocomplete="one-time-code" spellcheck="false" placeholder="XXXX-XXXX-XXXX-XXXX" required bind:value={code} />
        </div>
        <div class="field">
          <label for="sn">{t("관리자 이름")}</label>
          <input id="sn" type="text" autocomplete="username" maxlength="32" pattern="[A-Za-z0-9_.\-]+" required bind:value={name} />
        </div>
        <div class="field">
          <label for="sp">{t("비밀번호")}</label>
          <input id="sp" type="password" autocomplete="new-password" minlength="10" required bind:value={password} />
          <p class="hint">{t("10자 이상, 대문자·소문자·숫자·기호 가운데 두 가지 이상")}</p>
        </div>
        <div class="field">
          <label for="sp2">{t("비밀번호 다시 입력")}</label>
          <input id="sp2" type="password" autocomplete="new-password" required bind:value={again} />
          {#if error}<div class="error" role="alert">{error}</div>{/if}
        </div>
        <button class="btn btn-primary btn-block" disabled={busy}>{t("관리자 만들고 로그인")}</button>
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
