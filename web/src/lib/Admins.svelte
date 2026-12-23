<script lang="ts">
  // One's own password, and for server administrators everyone else (DESIGN §12.4).
  import { api, type AdminInfo, type AdminPatch } from "../api";
  import { app, applySession, loadSession } from "../state.svelte";
  import { say } from "./toast.svelte";
  import ErrorBox from "./ErrorBox.svelte";
  import PasswordConfirm from "./PasswordConfirm.svelte";
  import { t } from "../i18n/index.svelte";

  let admins = $state<AdminInfo[]>([]);
  let error: unknown = $state(null);
  let confirm: PasswordConfirm;

  async function load() {
    try {
      admins = await api.admins();
    } catch (e) {
      error = e;
    }
  }

  $effect(() => {
    if (app.server) void load();
  });

  // ---- own password ----
  let current = $state("");
  let password = $state("");
  let again = $state("");
  let pwError: unknown = $state(null);
  let busy = $state(false);

  async function changePassword(e: SubmitEvent) {
    e.preventDefault();
    pwError = null;
    if (password !== again) {
      say(t("두 비밀번호가 다릅니다"));
      return;
    }
    busy = true;
    try {
      applySession(await api.changePassword(current, password));
      current = password = again = "";
      say(t("비밀번호를 바꿨습니다. 다른 곳의 로그인은 모두 끊겼습니다"));
    } catch (err) {
      pwError = err;
    } finally {
      busy = false;
    }
  }

  // ---- add / change ----
  /** null while closed; `name` empty for a new one. */
  let form = $state<{ old: AdminInfo | null; name: string; password: string; server: boolean; terminal: boolean }>({
    old: null,
    name: "",
    password: "",
    server: false,
    terminal: false,
  });
  const mine = $derived(form.old?.name === app.admin);

  function open(old: AdminInfo | null) {
    form = { old, name: old?.name ?? "", password: "", server: old?.server ?? false, terminal: old?.terminal ?? false };
    editing = true;
    confirm.ask(
      old ? t("{name} 관리자 바꾸기", { name: old.name }) : t("관리자 추가"),
      "",
      old ? t("저장") : t("관리자 추가"),
      save,
    );
  }

  let editing = $state(false);

  async function save(own: string) {
    const { old, name, password, server, terminal } = form;
    if (old) {
      const patch: AdminPatch = {};
      if (password) patch.password = password;
      if (server !== old.server) patch.server = server;
      if (terminal !== old.terminal) patch.terminal = terminal;
      await api.updateAdmin(old.name, patch, own);
      say(t("{name} 관리자를 바꿨습니다", { name: old.name }));
    } else {
      await api.addAdmin({ name: name.trim(), password, server, terminal }, own);
      say(t("{name} 관리자를 추가했습니다", { name: name.trim() }));
    }
    form.password = "";
    // A right of one's own may have changed.
    await loadSession();
    if (app.server) await load();
  }

  function remove(a: AdminInfo) {
    editing = false;
    confirm.ask(
      t("{name} 관리자를 삭제할까요?", { name: a.name }),
      t("이 관리자의 웹 관리 로그인과 열린 터미널이 곧 끊깁니다."),
      t("삭제"),
      async (own) => {
        await api.removeAdmin(a.name, own);
        say(t("{name} 관리자를 삭제했습니다", { name: a.name }));
        await load();
      },
    );
  }
</script>

<section>
  <h2>{t("내 비밀번호 바꾸기")}</h2>
  <form onsubmit={changePassword}>
    <input type="text" autocomplete="username" value={app.admin} hidden readonly />
    <div class="field">
      <label for="pw-now">{t("지금 비밀번호")}</label>
      <input id="pw-now" type="password" autocomplete="current-password" required bind:value={current} />
    </div>
    <div class="field">
      <label for="pw-new">{t("새 비밀번호")}</label>
      <input id="pw-new" type="password" autocomplete="new-password" minlength="10" required bind:value={password} />
      <p class="hint">{t("10자 이상, 대문자·소문자·숫자·기호 가운데 두 가지 이상")}</p>
    </div>
    <div class="field">
      <label for="pw-again">{t("비밀번호 다시 입력")}</label>
      <input id="pw-again" type="password" autocomplete="new-password" required bind:value={again} />
    </div>
    <button class="btn btn-primary" disabled={busy}>{t("비밀번호 바꾸기")}</button>
    <ErrorBox error={pwError} />
  </form>
</section>

{#if app.server}
  <section>
    <h2>{t("관리자")}</h2>
    <div class="tbl-wrap">
      <table>
        <thead><tr><th>{t("이름")}</th><th>{t("권한")}</th><th><span class="sr-only">{t("동작")}</span></th></tr></thead>
        <tbody>
          {#each admins as a (a.name)}
            <tr>
              <td>{a.name}</td>
              <td>
                {#if a.server}<span class="tag warn">{t("서버 관리")}</span>{/if}{#if a.terminal}<span class="tag warn">{t("터미널")}</span>{/if}{#if !a.server}<span class="muted">{t("일반")}</span>{/if}
              </td>
              <td class="act">
                <button type="button" class="btn btn-quiet btn-sm" onclick={() => open(a)}>{t("바꾸기")}</button>
                <button type="button" class="btn btn-danger btn-sm" disabled={a.name === app.admin} onclick={() => remove(a)}>{t("삭제")}</button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <p class="mt-m"><button type="button" class="btn btn-quiet" onclick={() => open(null)}>{t("관리자 추가")}</button></p>
    <ErrorBox {error} />
  </section>
{/if}

<PasswordConfirm bind:this={confirm}>
  {#if editing}
    {#if !form.old}
      <div class="field mt-l">
        <label for="an">{t("관리자 이름")}</label>
        <input id="an" type="text" autocomplete="off" maxlength="32" pattern="[A-Za-z0-9_.\-]+" required bind:value={form.name} />
      </div>
    {/if}
    <div class="field" class:mt-l={form.old}>
      <label for="ap">{form.old ? t("새 비밀번호") : t("비밀번호")}</label>
      <input id="ap" type="password" autocomplete="new-password" minlength="10" required={!form.old} bind:value={form.password} />
      <p class="hint">{form.old ? t("바꾸지 않으려면 비워 두세요.") : ""} {t("10자 이상, 대문자·소문자·숫자·기호 가운데 두 가지 이상")}</p>
    </div>
    <div class="field">
      <label class="row-check"><input type="checkbox" disabled={mine || form.terminal} bind:checked={form.server} />{t("서버 관리 권한")}</label>
      <p class="hint">{t("홈 폴더와 셸 주기, 관리자·방화벽·웹 관리 접속 설정, 에이전트 업데이트를 할 수 있습니다. 서버 전체를 맡길 사람에게만 주세요.")}</p>
    </div>
    <div class="field">
      <label class="row-check"><input type="checkbox" bind:checked={form.terminal} onchange={() => { if (form.terminal) form.server = true; }} />{t("웹 터미널 권한")}</label>
      <p class="hint">{t("웹 터미널을 켰을 때만 쓸 수 있습니다. 서버 관리 권한도 함께 줍니다.")}</p>
    </div>
  {/if}
</PasswordConfirm>
