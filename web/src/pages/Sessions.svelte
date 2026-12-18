<script lang="ts">
  import { api, type SessionInfo } from "../api";
  import { app, refreshStatus } from "../state.svelte";
  import { bytes, clock } from "../lib/format";
  import { say } from "../lib/toast.svelte";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import Confirm from "../lib/Confirm.svelte";
  import emptyImg from "../assets/empty-sessions.webp";

  let error: unknown = $state(null);
  let confirm: Confirm;

  $effect(() => {
    void refreshStatus();
  });

  async function kick(x: SessionInfo) {
    if (!(await confirm.ask(`${x.user} 세션을 끊을까요?`, `${x.peer}에서 접속한 세션입니다. 전송 중인 파일은 중간에 멈춥니다.`, "끊기"))) return;
    error = null;
    try {
      await api.kickSession(x.id);
      app.sessions = app.sessions.filter((s) => s.id !== x.id);
      say("세션을 끊었습니다");
    } catch (e) {
      error = e;
    }
  }
</script>

<div class="page-head">
  <div>
    <h1>접속 중</h1>
  </div>
</div>
<ErrorBox {error} />
{#if app.sessions.length === 0}
  <div class="empty">
    <img src={emptyImg} alt="" />
    <h3>지금 접속한 사람이 없습니다</h3>
  </div>
{:else}
  <div class="tbl-wrap">
    <table>
      <thead>
        <tr><th>계정</th><th>주소</th><th>접속 시각</th><th class="num">받음</th><th class="num">보냄</th><th><span class="sr-only">동작</span></th></tr>
      </thead>
      <tbody>
        {#each app.sessions as x (x.id)}
          <tr>
            <td>{x.user}</td>
            <td class="mono">{x.peer}</td>
            <td class="mono">{clock(x.started_unix)}</td>
            <td class="num">{bytes(x.bytes_sent)}</td>
            <td class="num">{bytes(x.bytes_received)}</td>
            <td class="act"><button type="button" class="btn btn-danger btn-sm" onclick={() => kick(x)}>끊기</button></td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<Confirm bind:this={confirm} />
