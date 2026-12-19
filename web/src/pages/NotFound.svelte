<script lang="ts">
  import img from "../assets/error-notfound.webp";
  import { t } from "../i18n/index.svelte";
</script>

<div class="empty page">
  <img class="fade-x" src={img} alt="" />
  <h3>{t("없는 페이지입니다")}</h3>
  <p class="muted">{t("주소가 바뀌었거나 잘못 입력됐습니다.")}</p>
  <a class="btn btn-quiet" href="/">{t("대문으로 가기")}</a>
</div>
