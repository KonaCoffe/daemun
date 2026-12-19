import type { FirewallState } from "../api";
import { isWindows } from "./platform";
import { t } from "../i18n/index.svelte";

/** Text and dot colour (`.state` modifier) for the firewall rule state. */
export function firewallText(f: FirewallState | undefined, port?: number): { text: string; cls: string } {
  switch (f?.state) {
    case "in_sync":
      return { text: t("{rule}: daemun.exe가 여는 TCP 포트만 허용 (지금 {port})", { rule: f.rule, port: port ?? "-" }), cls: "" };
    case "out_of_sync":
      return { text: t("규칙이 설정과 다릅니다: {reason}", { reason: f.reason }), cls: "warn" };
    case "overridden_by_policy":
      return { text: t("그룹 정책이 로컬 규칙을 무시합니다. 규칙이 효과가 없습니다."), cls: "bad" };
    case "no_permission":
      return { text: t("방화벽을 바꿀 권한이 없습니다. 관리자로 daemun firewall sync를 실행하세요."), cls: "warn" };
    case "unmanaged":
      return isWindows()
        ? { text: t("Daemun이 방화벽 규칙을 관리하지 않습니다."), cls: "off" }
        : { text: t("이 서버에서는 Daemun이 방화벽을 다루지 않습니다. 필요하면 포트를 직접 여세요."), cls: "off" };
    default:
      return { text: t("확인 중…"), cls: "off" };
  }
}
