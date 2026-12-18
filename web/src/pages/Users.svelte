<script lang="ts">
  import { api, type UserInfo } from "../api";
  import { app } from "../state.svelte";
  import { PERMS } from "../lib/format";
  import { say } from "../lib/toast.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import UserDialog from "../lib/UserDialog.svelte";
  import MountImportDialog from "../lib/MountImportDialog.svelte";
  import Confirm from "../lib/Confirm.svelte";
  import Meter from "../lib/Meter.svelte";
  import emptyImg from "../assets/empty-accounts.webp";

  let users = $state<UserInfo[] | null>(null);
  let error: unknown = $state(null);
  let dialog: UserDialog;
  let importer: MountImportDialog;
  let confirm: Confirm;

  async function load() {
    try {
      users = await api.users();
      error = null;
    } catch (e) {
      error = e;
    }
  }

  $effect(() => {
    void app.usersVersion;
    void app.resync;
    void load();
  });

  function saved(message: string) {
    say(message);
    void load();
  }

  async function remove(u: UserInfo) {
    if (!(await confirm.ask(`${u.name} 계정을 삭제할까요?`, "홈 폴더의 파일은 지워지지 않습니다. 접속 중인 세션은 끊기지 않습니다.", "삭제"))) return;
    try {
      await api.removeUser(u.name);
      saved(`${u.name} 계정을 삭제했습니다`);
    } catch (e) {
      error = e;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>계정</h1>
    <p>계정은 자기 홈 폴더와 연결한 공유 폴더 밖을 볼 수 없습니다. SSH 명령은 셸을 허용한 계정만 실행합니다.</p>
  </div>
  <div class="row">
    <button type="button" class="btn btn-quiet" onclick={() => importer.open()}>CSV로 가져오기</button>
    <button type="button" class="btn btn-primary" onclick={() => dialog.openAdd()}>계정 추가</button>
  </div>
</div>
<ErrorBox {error} />
{#if users === null}
  {#if !error}<p class="loading">불러오는 중…</p>{/if}
{:else if users.length === 0}
  <div class="empty">
    <img src={emptyImg} alt="" />
    <h3>아직 계정이 없습니다</h3>
    <button type="button" class="btn btn-primary" onclick={() => dialog.openAdd()}>계정 추가</button>
  </div>
{:else}
  <div class="tbl-wrap">
    <table>
      <thead><tr><th>이름</th><th>홈 폴더</th><th>권한</th><th>사용량</th><th>공유 폴더</th><th>상태</th><th><span class="sr-only">동작</span></th></tr></thead>
      <tbody>
        {#each users as u (u.name)}
          <tr>
            <td>{u.name}</td>
            <td class="mono">{u.home}</td>
            <td>{#each PERMS as p (p.key)}<span class="tag" class:on={u.perm.includes(p.key)}>{p.label}</span>{/each}{#if u.shell}<span class="tag warn" title="SSH 셸과 명령 실행 허용">셸</span>{/if}</td>
            <td><Meter used={u.used} quota={u.quota} /></td>
            <td>{#each u.mounts as m (m.path)}<div class="mono" title={m.share}>{m.path}</div>{:else}<span class="muted">—</span>{/each}</td>
            <td><span class="state" class:off={!u.enabled}>{u.enabled ? "사용" : "사용 안 함"}</span></td>
            <td class="act">
              <button type="button" class="btn btn-quiet btn-sm" onclick={() => dialog.openEdit(u)}>바꾸기</button>
              <button type="button" class="btn btn-danger btn-sm" onclick={() => remove(u)}>삭제</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<MountImportDialog bind:this={importer} onsaved={saved} />
<UserDialog bind:this={dialog} onsaved={saved} />
<Confirm bind:this={confirm} />
