<script lang="ts">
  import { retry } from "../state.svelte";
  import img from "../assets/error-disconnected.webp";
</script>

<div class="empty page">
  <img src={img} alt="" />
  <h3>서버와 연결이 끊겼습니다</h3>
  <p class="muted">Daemun 서비스가 멈췄거나 다시 시작하는 중입니다. 5초마다 다시 연결을 시도합니다.</p>
  <button type="button" class="btn btn-quiet" onclick={retry}>지금 다시 연결</button>
</div>
