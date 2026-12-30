<script lang="ts">
  import { api, type AuditEntry, type UserInfo } from "../api";
  import { app } from "../state.svelte";
  import { clock } from "../lib/format";
  import ErrorBox from "../lib/ErrorBox.svelte";
  import LogKeeping from "../lib/LogKeeping.svelte";
  import { t, tx, parts } from "../i18n/index.svelte";
  import emptyImg from "../assets/empty-audit.webp";

  const periods = [
    { key: "today", label: "오늘" },
    { key: "7", label: "최근 7일" },
    { key: "30", label: "최근 30일" },
  ];

  let period = $state("today");
  let user = $state("");
  let action = $state("");
  let entries = $state<AuditEntry[] | null>(null);
  let users = $state<UserInfo[]>([]);
  let actions = $state<string[]>([]);
  let error: unknown = $state(null);

  function from(): number {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    if (period !== "today") d.setDate(d.getDate() - Number(period) + 1);
    return Math.floor(d.getTime() / 1000);
  }

  async function load() {
    error = null;
    try {
      entries = await api.audit({ from: from(), user, action });
      const seen = new Set([...actions, ...entries.map((e) => e.action)]);
      actions = [...seen].sort();
    } catch (e) {
      entries = null;
      error = e;
    }
  }

  $effect(() => {
    void [period, user, action, app.resync];
    void load();
  });

  $effect(() => {
    api.users().then((u) => (users = u), () => {});
  });

  // Keys are the `op` values the server writes (see crates/daemun-server: ssh.rs, sftp.rs,
  // sessions.rs, admin/users.rs, and daemun-web auth.rs).
  const actionLabel: Record<string, () => string> = {
    login: () => tx("event", "로그인"),
    "login-failed": () => tx("event", "로그인 실패"),
    logout: () => tx("event", "로그아웃"),
    "open-write": () => tx("event", "파일 쓰기"),
    remove: () => tx("event", "파일 삭제"),
    rmdir: () => tx("event", "폴더 삭제"),
    mkdir: () => tx("event", "폴더 만들기"),
    rename: () => tx("event", "이름 변경"),
    kick: () => tx("event", "세션 끊기"),
    "user-add": () => tx("event", "계정 추가"),
    "user-update": () => tx("event", "계정 변경"),
    "user-del": () => tx("event", "계정 삭제"),
    "user-mount": () => tx("event", "공유 폴더 연결 변경"),
    "share-add": () => tx("event", "공유 폴더 추가"),
    "share-update": () => tx("event", "공유 폴더 변경"),
    "share-del": () => tx("event", "공유 폴더 삭제"),
    "share-trust": () => tx("event", "원격 호스트 키·인증서 신뢰"),
    "share-pin-renew": () => tx("event", "원격 인증서 자동 신뢰"),
    "share-host-key-changed": () => tx("event", "원격 호스트 키 바뀜(연결 거부)"),
    shell: () => tx("event", "SSH 셸 열기"),
    exec: () => tx("event", "SSH 명령 실행"),
    "shell-denied": () => tx("event", "SSH 셸·명령 거부(권한 없음)"),
    "mount-import": () => tx("event", "공유 폴더 연결 CSV 가져오기"),
    "share-reconnect": () => tx("event", "원격 공유 폴더 다시 연결"),
    "web-set": () => tx("event", "웹 관리 접속 설정 변경"),
    "log-level": () => tx("event", "로그 수준 변경"),
    "log-prune": () => tx("event", "로그 파일 정리"),
    symlink: () => tx("event", "링크 만들기"),
    "web-login": () => tx("event", "웹 관리 로그인"),
    "web-login-failed": () => tx("event", "웹 관리 로그인 실패"),
    "web-setup": () => tx("event", "첫 관리자 만들기"),
    "web-setup-failed": () => tx("event", "첫 관리자 만들기 실패"),
    "web-confirm-failed": () => tx("event", "웹 관리 비밀번호 확인 실패"),
    "web-terminal": () => tx("event", "웹 터미널 열기"),
    "web-terminal-end": () => tx("event", "웹 터미널 끝"),
    "web-terminal-denied": () => tx("event", "웹 터미널 거부"),
    "web-terminal-set": () => tx("event", "웹 터미널 켜고 끄기"),
    "admin-add": () => tx("event", "관리자 추가"),
    "admin-update": () => tx("event", "관리자 변경"),
    "admin-del": () => tx("event", "관리자 삭제"),
    "firewall-set": () => tx("event", "방화벽 설정 변경"),
    "retention-set": () => tx("event", "로그 보관 설정 변경"),
    "shell-end": () => tx("event", "SSH 셸·명령 끝"),
    "agent-add": () => tx("event", "에이전트 추가"),
    "agent-rekey": () => tx("event", "에이전트 새 토큰"),
    "agent-del": () => tx("event", "에이전트 삭제"),
    "agent-enroll": () => tx("event", "에이전트 등록"),
    "agent-online": () => tx("event", "에이전트 연결"),
    "agent-offline": () => tx("event", "에이전트 끊김"),
    "agent-connect": () => tx("event", "에이전트로 접속(ssh -J)"),
    "agent-connect-denied": () => tx("event", "에이전트 접속 거부"),
    "agent-denied": () => tx("event", "에이전트 요청 거부"),
    "agent-update": () => tx("event", "에이전트 업데이트"),
    "agent-update-failed": () => tx("event", "에이전트 업데이트 실패"),
    "agent-update-refused": () => tx("event", "에이전트 업데이트 거부"),
  };
  const label = (a: string) => (a in actionLabel ? actionLabel[a]() : a);
</script>

<div class="page-head">
  <div>
    <h1>{t("감사 기록")}</h1>
    <p>
      {#each parts("누가, 언제, 무엇을 했는지 남깁니다. 로그인, 파일 올리기·지우기·이름 변경, 셸 명령, 관리 작업이 대상입니다. 서버 동작과 오류는 {link}에서 봅니다.") as p, i (i)}{#if p.slot === "link"}<a href="/logs">{t("서버 로그")}</a>{:else}{p.text}{/if}{/each}
    </p>
  </div>
</div>
<div class="filters">
  <div class="field">
    <label for="fDay">{t("기간")}</label>
    <select id="fDay" bind:value={period}>
      {#each periods as p (p.key)}<option value={p.key}>{t(p.label)}</option>{/each}
    </select>
  </div>
  <div class="field">
    <label for="fUser">{tx("field", "계정")}</label>
    <select id="fUser" bind:value={user}>
      <option value="">{t("모두")}</option>
      {#each users as u (u.name)}<option value={u.name}>{u.name}</option>{/each}
    </select>
  </div>
  <div class="field">
    <label for="fOp">{tx("field", "동작")}</label>
    <select id="fOp" bind:value={action}>
      <option value="">{t("모두")}</option>
      {#each actions as a (a)}<option value={a}>{label(a)}</option>{/each}
    </select>
  </div>
</div>
<ErrorBox {error} />
{#if entries && entries.length === 0}
  <div class="empty">
    <img src={emptyImg} alt="" />
    <h3>{t("이 조건에 맞는 기록이 없습니다")}</h3>
  </div>
{:else if entries}
  <div class="tbl-wrap">
    <table>
      <thead><tr><th>{t("시각")}</th><th>{tx("field", "계정")}</th><th>{t("주소")}</th><th>{tx("field", "동작")}</th><th>{t("대상")}</th></tr></thead>
      <tbody>
        {#each entries as e, i (i)}
          <tr>
            <td class="mono">{clock(e.time_unix)}</td>
            <td>{e.user ?? ""}</td>
            <td class="mono">{e.peer ?? ""}</td>
            <td><span class="state" class:bad={!e.ok}>{label(e.action)}</span></td>
            <td class="wrap">
              {#if e.target}<span class="mono">{e.target}</span>{/if}
              {#if e.detail}<span class="muted"> {e.detail}</span>{/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
<LogKeeping kind="audit" />
