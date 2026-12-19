<script lang="ts">
  import { retry } from "../state.svelte";
  import img from "../assets/error-disconnected.webp";
  import { t } from "../i18n/index.svelte";
</script>

<div class="empty page">
  <img src={img} alt="" />
  <h3>{t("서버와 연결이 끊겼습니다")}</h3>
  <p class="muted">{t("Daemun 서비스가 멈췄거나 다시 시작하는 중입니다. 5초마다 다시 연결을 시도합니다.")}</p>
  <button type="button" class="btn btn-quiet" onclick={retry}>{t("지금 다시 연결")}</button>
</div>
