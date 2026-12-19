// Wording that depends on what the server runs on (DESIGN §25). Everything reads
// `app.status`, so it follows the server, not the browser. Before the status arrives, and
// from servers that predate the field, the server is taken to be Windows.
import type { Platform } from "../api";
import { app } from "../state.svelte";
import { t } from "../i18n/index.svelte";

export function platform(): Platform {
  return app.status?.platform ?? "windows";
}

export function isWindows(): boolean {
  return platform() === "windows";
}

export function inContainer(): boolean {
  return app.status?.container ?? false;
}

/** Example paths for form placeholders. */
export function examplePath(kind: "home" | "share"): string {
  if (isWindows()) return kind === "home" ? "D:\\sftp\\vendor-jp" : t("D:\\공용 또는 \\\\nas\\share\\dept");
  if (inContainer()) return kind === "home" ? "/srv/sftp/vendor-jp" : t("/srv/sftp/공용");
  if (platform() === "macos") return kind === "home" ? "/Users/Shared/sftp/vendor-jp" : "/Volumes/nas/dept";
  return kind === "home" ? "/srv/sftp/vendor-jp" : t("/srv/share/dept 또는 /mnt/nas/dept");
}

/** Who the commands of a shell or the web terminal run as. */
export function shellAccount(): string {
  if (isWindows()) return t("Daemun 서비스 계정(LocalSystem)");
  if (inContainer()) return t("컨테이너 안의 Daemun 계정");
  return t("Daemun을 실행하는 계정(root로 실행했다면 root)");
}

/** What may already listen on port 22. */
export function port22Hint(): string {
  switch (platform()) {
    case "windows":
      return t("22번은 Windows 내장 OpenSSH와 겹칠 수 있습니다.");
    case "macos":
      return t("22번은 macOS 원격 로그인(sshd)과 겹칠 수 있고, 1024보다 작은 포트는 root 권한이 필요합니다.");
    default:
      return inContainer()
        ? t("컨테이너 안의 포트입니다. 밖에서 쓰는 포트는 docker run -p(또는 compose의 ports)로 정합니다.")
        : t("22번은 시스템 sshd와 겹칠 수 있고, 1024보다 작은 포트는 root나 CAP_NET_BIND_SERVICE 권한이 필요합니다.");
  }
}

/** How the server was started, for the dashboard. */
export function runModeText(mode: string | undefined): string {
  if (mode === "service") return t("Windows 서비스");
  if (inContainer()) return t("컨테이너(daemun run)");
  return isWindows() ? t("콘솔(daemun run)") : "daemun run";
}

/** How to restart after editing config.toml. */
export function restartHint(): string {
  if (isWindows()) return t("서비스를 다시 시작하세요(daemun service restart).");
  if (inContainer()) return t("컨테이너를 다시 시작하세요(docker restart).");
  if (platform() === "macos") return t("Daemun을 다시 시작하세요(launchd라면 sudo launchctl kickstart -k system/io.github.konnacoffe.daemun).");
  return t("Daemun을 다시 시작하세요(systemd라면 sudo systemctl restart daemun).");
}
