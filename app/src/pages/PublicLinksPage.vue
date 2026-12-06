<script setup lang="ts">
// Public link-in-bio page (/#/l/{slug}). No shell, no login: this is the page
// the workspace shares with its audience. Only enabled links are returned.
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { usePublicLinkPage } from '@/core/queries'
import LinkPageView from '@/components/ui/LinkPageView.vue'

const route = useRoute()
const slug = computed(() => (typeof route.params.slug === 'string' ? route.params.slug : ''))
const { data, isPending, isError } = usePublicLinkPage(slug)
</script>

<template>
  <div class="public-links">
    <template v-if="data">
      <LinkPageView :page="data" fill />
    </template>
    <div v-else-if="isPending" class="public-links-state">
      <span class="public-links-pulse" aria-hidden="true" />
      <p>Loading link page…</p>
    </div>
    <div v-else-if="isError" class="public-links-state">
      <p class="public-links-eyebrow">404</p>
      <h1>This link page isn’t live.</h1>
      <p class="public-links-hint">The page may be unpublished, or the link is wrong.</p>
      <a class="public-links-home" href="/">Go to Huuk</a>
    </div>
  </div>
</template>

<style scoped>
.public-links {
  min-height: 100vh;
  background: #f4efe6;
}
.public-links-state {
  min-height: 100vh;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 32px;
  text-align: center;
  font-family: var(--font, system-ui, -apple-system, 'Segoe UI', sans-serif);
  color: #171310;
  background: #f4efe6;
}
.public-links-state h1 {
  margin: 0;
  font-family: var(--font-display, var(--font, Georgia, serif));
  font-size: clamp(26px, 7vw, 36px);
  letter-spacing: -0.02em;
}
.public-links-state p {
  margin: 0;
  color: rgba(23, 19, 16, 0.62);
}
.public-links-eyebrow {
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 12px;
  letter-spacing: 0.12em;
  text-transform: uppercase;
  color: rgba(23, 19, 16, 0.45) !important;
}
.public-links-hint {
  max-width: 32ch;
}
.public-links-home {
  margin-top: 12px;
  padding: 10px 18px;
  border-radius: 9999px;
  background: #171310;
  color: #f4efe6;
  font-size: 14px;
  font-weight: 650;
  text-decoration: none;
}
.public-links-home:hover {
  background: #2a241e;
}
.public-links-pulse {
  width: 10px;
  height: 10px;
  border-radius: 9999px;
  background: #171310;
  opacity: 0.5;
  animation: public-links-pulse 1s ease-in-out infinite alternate;
}
@keyframes public-links-pulse {
  from { transform: scale(0.7); opacity: 0.25; }
  to { transform: scale(1.1); opacity: 0.7; }
}
</style>
