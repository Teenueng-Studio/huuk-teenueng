<script setup lang="ts">
// First-run setup is intentionally a full-screen flow, not the Branding hub
// with a modal over it. The user should not see the app shell or the brand
// page until every required setup step has been completed.
import BrandPage from '@/pages/BrandPage.vue'
</script>

<template>
  <div class="onboarding-shell">
    <BrandPage force-onboarding />
  </div>
</template>

<style scoped>
.onboarding-shell {
  position: fixed;
  inset: 0;
  z-index: 100;
  display: flex;
  overflow-y: auto;
  background: var(--paper, #f7f7f5);
}
</style>
