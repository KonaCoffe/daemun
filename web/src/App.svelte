<script lang="ts">
  import { onMount } from "svelte";
  import { app, loadSession, logout } from "./state.svelte";
  import { route, interceptLinks } from "./router.svelte";
  import { toast } from "./lib/toast.svelte";
  import Icon from "./lib/Icon.svelte";
  import logo from "./assets/logo-mark.webp";
  import Login from "./pages/Login.svelte";
  import Dashboard from "./pages/Dashboard.svelte";
  import Port from "./pages/Port.svelte";
  import Users from "./pages/Users.svelte";
  import Shares from "./pages/Shares.svelte";
  import Agents from "./pages/Agents.svelte";
  import Sessions from "./pages/Sessions.svelte";
  import Audit from "./pages/Audit.svelte";
  import Logs from "./pages/Logs.svelte";
  import Settings from "./pages/Settings.svelte";
  import Terminal from "./pages/Terminal.svelte";
  import Offline from "./pages/Offline.svelte";
  import NotFound from "./pages/NotFound.svelte";
  import LangPicker from "./lib/LangPicker.svelte";
  import { t } from "./i18n/index.svelte";

  const nav = [
    { path: "/", icon: "gate", label: "대문", page: Dashboard },
    { path: "/port", icon: "port", label: "포트", page: Port },
    { path: "/users", icon: "users", label: "계정", page: Users },
    { path: "/shares", icon: "shares", label: "공유 폴더", page: Shares },
    { path: "/agents", icon: "agents", label: "에이전트", page: Agents },
    { path: "/sessions", icon: "sessions", label: "접속 중", page: Sessions },
    { path: "/audit", icon: "audit", label: "감사 기록", page: Audit },
    { path: "/logs", icon: "log", label: "서버 로그", page: Logs },
    { path: "/terminal", icon: "terminal", label: "터미널", page: Terminal, terminal: true },
    { path: "/settings", icon: "settings", label: "설정", page: Settings },
  ];

  /** The terminal shows only while it is on, for admins with the right. */
  const shown = $derived(nav.filter((n) => !n.terminal || app.terminal));
  const current = $derived(shown.find((n) => n.path === route.path));

  $effect(() => {
    const page = current ? t(current.label) : t("없는 페이지");
    document.title = app.admin ? t("{page} · Daemun 관리", { page }) : t("Daemun 관리");
  });

  onMount(() => {
    void loadSession();
  });
</script>

<svelte:document onclick={interceptLinks} />

{#if !app.ready}
  <div class="boot">{t("불러오는 중…")}</div>
{:else if app.offline && !app.admin}
  <main><Offline /></main>
{:else if !app.admin}
  <Login />
{:else}
  <div class="shell">
    <aside class="rail">
      <a class="brand" href="/"
        ><img src={logo} alt="" /><span><b>Daemun</b><small>{app.status?.listen_addr ?? ""}{app.status ? `:${app.status.port}` : ""}</small></span></a
      >
      <nav class="nav" aria-label={t("주 메뉴")}>
        {#each shown as n (n.path)}
          <a href={n.path} aria-current={route.path === n.path ? "page" : undefined}><Icon name={n.icon} /><span>{t(n.label)}</span></a>
        {/each}
      </nav>
      <div class="foot">
        <span>{t("{admin}으로 로그인함", { admin: app.admin })}</span>
        <button type="button" onclick={logout}><Icon name="logout" />{t("로그아웃")}</button>
        <LangPicker />
        <span>v{app.status?.version ?? ""}</span>
      </div>
    </aside>
    <main>
      {#if app.offline}
        <Offline />
      {:else if current}
        <current.page />
      {:else}
        <NotFound />
      {/if}
    </main>
  </div>
{/if}

<div class="toast" class:show={toast.show} role="status" aria-live="polite">{toast.message}</div>
