<script lang="ts">
  import { api, type Mount, type ShareInfo, type UserInfo, type UserPatch } from "../api";
  import { PERMS, limit } from "./format";
  import ErrorBox from "./ErrorBox.svelte";
  import { examplePath, shellAccount } from "./platform";

  let { onsaved }: { onsaved: (message: string) => void } = $props();

  let dialog: HTMLDialogElement;
  let editing = $state<UserInfo | null>(null);
  let name = $state("");
  let password = $state("");
  let home = $state("");
  let perm = $state<string[]>([]);
  let enabled = $state(true);
  let shell = $state(false);
  let quota = $state("");
  /** Mount rows being edited; `perm` as a list of letters for the checkboxes. */
  let mounts = $state<{ path: string; share: string; sub: string; perm: string[] }[]>([]);
  let shares = $state<ShareInfo[]>([]);
  let error: unknown = $state(null);
  let busy = $state(false);

  export function openAdd() {
    editing = null;
    name = "";
    home = "";
    perm = ["r", "w"];
    enabled = true;
    shell = false;
    quota = "";
    mounts = [];
    show();
  }

  export function openEdit(u: UserInfo) {
    editing = u;
    name = u.name;
    home = u.home;
    perm = [...u.perm];
    enabled = u.enabled;
    shell = u.shell;
    quota = limit(u.quota).replace(" ", "");
    mounts = u.mounts.map((m) => ({ path: m.path, share: m.share, sub: m.sub ?? "", perm: [...m.perm] }));
    show();
  }

  function show() {
    password = "";
    error = null;
    dialog.showModal();
    api.shares().then(
      (list) => (shares = list),
      () => (shares = []),
    );
  }

  function addMount() {
    mounts.push({ path: "/", share: shares[0]?.name ?? "", sub: "", perm: ["r"] });
  }

  const letters = (keys: string[]) => PERMS.map((p) => p.key).filter((k) => keys.includes(k)).join("");

  function mountList(): Mount[] {
    return mounts.map((m) => ({ path: m.path.trim(), share: m.share, sub: m.sub.trim() || null, perm: letters(m.perm) }));
  }

  const sameMounts = (a: Mount[], b: Mount[]) =>
    JSON.stringify(a.map((m) => [m.path, m.share, m.sub ?? null, m.perm])) ===
    JSON.stringify(b.map((m) => [m.path, m.share, m.sub ?? null, m.perm]));

  const permString = () => letters(perm);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    busy = true;
    try {
      if (editing) {
        const patch: UserPatch = {};
        if (password) patch.password = password;
        if (home !== editing.home) patch.home = home;
        if (permString() !== editing.perm) patch.perm = permString();
        if (enabled !== editing.enabled) patch.enabled = enabled;
        if (shell !== editing.shell) patch.shell = shell;
        if (quota.trim() !== limit(editing.quota).replace(" ", "")) patch.quota = quota.trim() || "0";
        if (Object.keys(patch).length) await api.updateUser(editing.name, patch);
        const list = mountList();
        if (!sameMounts(list, editing.mounts)) await api.setMounts(editing.name, list);
        onsaved(`${editing.name} 계정을 바꿨습니다`);
      } else {
        await api.addUser({ name: name.trim(), password, home: home.trim(), perm: permString(), shell, quota: quota.trim() || null, mounts: mountList() });
        onsaved(`${name.trim()} 계정을 추가했습니다`);
      }
      dialog.close();
    } catch (err) {
      error = err;
    } finally {
      busy = false;
    }
  }
</script>

<dialog bind:this={dialog}>
  <form onsubmit={submit}>
    <h2>{editing ? `${editing.name} 계정 바꾸기` : "계정 추가"}</h2>
    {#if !editing}
      <div class="field">
        <label for="un">이름</label>
        <input id="un" type="text" placeholder="예: vendor-jp" autocomplete="off" required maxlength="32" pattern="[A-Za-z0-9_.\-]+" bind:value={name} />
        <p class="hint">영문, 숫자, - _ . 만 쓸 수 있습니다.</p>
      </div>
    {/if}
    <div class="field">
      <label for="upw">{editing ? "새 비밀번호" : "비밀번호"}</label>
      <input id="upw" type="password" autocomplete="new-password" minlength="8" required={!editing} bind:value={password} />
      <p class="hint">{editing ? "바꾸지 않으려면 비워 두세요. " : ""}8자 이상</p>
    </div>
    <div class="field">
      <label for="uh">홈 폴더</label>
      <input id="uh" type="text" class="mono" placeholder={examplePath("home")} required bind:value={home} />
      <p class="hint">서버에 이미 있는 폴더여야 합니다.</p>
    </div>
    <div class="field">
      <span class="group-label">권한</span>
      <div class="checks">
        {#each PERMS as p (p.key)}
          <label><input type="checkbox" value={p.key} bind:group={perm} />{p.long}</label>
        {/each}
      </div>
    </div>
    <div class="field">
      <label for="uq">홈 폴더 용량 제한</label>
      <input id="uq" type="text" placeholder="예: 10GB" pattern="\s*\d+(\.\d+)?\s*([KMGTkmgt]i?[Bb]?|[Bb])?\s*" bind:value={quota} />
      <p class="hint">비워 두면 제한하지 않습니다. 공유 폴더는 따로 셉니다.</p>
    </div>
    <div class="field">
      <span class="group-label">연결한 공유 폴더</span>
      <div class="mounts">
        {#each mounts as m, i (i)}
          <div class="mount-row">
            <input type="text" class="mono" aria-label="계정에서 보일 경로" placeholder="/공용" required bind:value={m.path} />
            <select aria-label="공유 폴더" required bind:value={m.share}>
              {#if m.share && !shares.some((s) => s.name === m.share)}<option value={m.share}>{m.share}</option>{/if}
              {#each shares as s (s.name)}<option value={s.name}>{s.name}</option>{/each}
            </select>
            <button type="button" class="btn btn-quiet btn-sm" onclick={() => mounts.splice(i, 1)}>빼기</button>
            <input type="text" class="mono sub" aria-label="공유 폴더 안의 하위 폴더" placeholder="하위 폴더 (선택)" bind:value={m.sub} />
            <div class="checks">
              {#each PERMS as p (p.key)}
                <label><input type="checkbox" value={p.key} bind:group={m.perm} />{p.label}</label>
              {/each}
            </div>
          </div>
        {/each}
      </div>
      {#if shares.length}
        <button type="button" class="btn btn-quiet btn-sm mt-s" onclick={addMount}>공유 폴더 연결</button>
        <p class="hint">계정 권한과 여기서 고른 권한이 모두 있어야 허용됩니다. 접속 중인 세션에도 바로 반영됩니다.</p>
      {:else}
        <p class="hint">연결할 공유 폴더가 없습니다. 공유 폴더 화면에서 먼저 추가하세요.</p>
      {/if}
    </div>
    <div class="field">
      <label class="row-check"><input type="checkbox" bind:checked={shell} />SSH 셸과 명령 실행 허용</label>
      <p class="hint" class:warn-text={shell}>
        명령은 {shellAccount()}으로 실행되어 그 계정이 할 수 있는 모든 일을 할 수 있습니다. 서버 관리자에게만 허용하세요.
        {#if editing?.shell && !shell}저장하면 이 계정의 접속이 모두 끊깁니다.{/if}
      </p>
    </div>
    {#if editing}
      <div class="field">
        <label class="row-check"><input type="checkbox" bind:checked={enabled} />이 계정으로 접속할 수 있음</label>
      </div>
    {/if}
    <ErrorBox {error} />
    <div class="row">
      <button type="button" class="btn btn-quiet" onclick={() => dialog.close()}>취소</button>
      <button class="btn btn-primary" disabled={busy}>{editing ? "저장" : "계정 추가"}</button>
    </div>
  </form>
</dialog>
