<script setup lang="ts">
// The public link-in-bio page, shared by the Promote editor preview and the
// real public route. All colours are computed per render from the saved theme
// so no user value is ever injected as raw CSS.
import { computed, ref, watch } from 'vue'
import type { LinkPage } from '@/mock/db'

const props = defineProps<{
  page: LinkPage
  /** True when the public page fills the viewport. */
  fill?: boolean
  /** Editor preview: placeholder copy and no external links. */
  preview?: boolean
}>()

type Rgb = { r: number; g: number; b: number }

function toRgb(hex: string): Rgb | null {
  if (!/^#[0-9a-f]{6}$/i.test(hex)) return null
  return {
    r: parseInt(hex.slice(1, 3), 16),
    g: parseInt(hex.slice(3, 5), 16),
    b: parseInt(hex.slice(5, 7), 16),
  }
}

function luminance({ r, g, b }: Rgb): number {
  const channel = (value: number): number => {
    const s = value / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

const accent = computed(() => (toRgb(props.page.accent) ? props.page.accent : '#111111'))
const accentInk = computed(() => (luminance(toRgb(accent.value)!) > 0.55 ? '#111111' : '#ffffff'))

const vars = computed<Record<string, string>>(() => {
  const theme = props.page.theme
  if (theme === 'dark') {
    return {
      '--lpv-bg': '#131211',
      '--lpv-ink': '#f6f0e7',
      '--lpv-sub': 'rgba(246, 240, 231, 0.66)',
      '--lpv-card': 'rgba(255, 255, 255, 0.075)',
      '--lpv-card-hover': 'rgba(255, 255, 255, 0.13)',
      '--lpv-border': 'rgba(255, 255, 255, 0.15)',
      '--lpv-accent': accent.value,
      '--lpv-accent-ink': accentInk.value,
      '--lpv-avatar-bg': accent.value,
      '--lpv-avatar-ink': accentInk.value,
      '--lpv-shadow': '0 18px 50px rgba(0, 0, 0, 0.35)',
    }
  }
  if (theme === 'accent') {
    const ink = accentInk.value
    return {
      '--lpv-bg': accent.value,
      '--lpv-ink': ink,
      '--lpv-sub': ink === '#ffffff' ? 'rgba(255, 255, 255, 0.72)' : 'rgba(17, 17, 17, 0.62)',
      '--lpv-card': ink === '#ffffff' ? 'rgba(255, 255, 255, 0.16)' : 'rgba(0, 0, 0, 0.08)',
      '--lpv-card-hover': ink === '#ffffff' ? 'rgba(255, 255, 255, 0.24)' : 'rgba(0, 0, 0, 0.14)',
      '--lpv-border': ink === '#ffffff' ? 'rgba(255, 255, 255, 0.26)' : 'rgba(0, 0, 0, 0.14)',
      '--lpv-accent': accent.value,
      '--lpv-accent-ink': ink,
      '--lpv-avatar-bg': ink === '#ffffff' ? 'rgba(255, 255, 255, 0.22)' : 'rgba(0, 0, 0, 0.10)',
      '--lpv-avatar-ink': ink,
      '--lpv-shadow': '0 18px 50px rgba(0, 0, 0, 0.18)',
    }
  }
  return {
    '--lpv-bg': '#f4efe6',
    '--lpv-ink': '#171310',
    '--lpv-sub': 'rgba(23, 19, 16, 0.62)',
    '--lpv-card': 'rgba(255, 255, 255, 0.88)',
    '--lpv-card-hover': '#ffffff',
    '--lpv-border': 'rgba(23, 19, 16, 0.12)',
    '--lpv-accent': accent.value,
    '--lpv-accent-ink': accentInk.value,
    '--lpv-avatar-bg': accent.value,
    '--lpv-avatar-ink': accentInk.value,
    '--lpv-shadow': '0 18px 50px rgba(23, 19, 16, 0.10)',
  }
})

const title = computed(() => {
  const value = props.page.title.trim()
  if (value) return value
  return props.preview ? 'Your page title' : ''
})

const initial = computed(() => (title.value.trim()[0] ?? 'H').toUpperCase())

const avatarBroken = ref(false)
watch(() => props.page.avatarUrl, () => { avatarBroken.value = false })

const enabledLinks = computed(() => props.page.links.filter((link) => link.enabled && link.url.trim()))

function linkHref(url: string): string {
  return props.preview ? '#' : url
}

function onLinkClick(event: MouseEvent): void {
  if (props.preview) event.preventDefault()
}
</script>

<template>
  <div class="lpv" :class="{ 'lpv-fill': fill }" :style="vars">
    <div class="lpv-inner">
      <div v-if="page.avatarUrl && !avatarBroken" class="lpv-avatar lpv-avatar-image">
        <img :src="page.avatarUrl" :alt="title || 'Avatar'" @error="avatarBroken = true" />
      </div>
      <div v-else class="lpv-avatar" aria-hidden="true">{{ initial }}</div>

      <h1 v-if="title" class="lpv-title">{{ title }}</h1>
      <p v-if="page.bio.trim()" class="lpv-bio">{{ page.bio }}</p>

      <nav class="lpv-links" aria-label="Links">
        <a
          v-for="link in enabledLinks"
          :key="link.id"
          class="lpv-link"
          :href="linkHref(link.url)"
          :target="preview ? undefined : '_blank'"
          :rel="preview ? undefined : 'noopener noreferrer nofollow'"
          @click="onLinkClick"
        >
          <span class="lpv-link-label">{{ link.label }}</span>
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M7 17 17 7" />
            <path d="M8 7h9v9" />
          </svg>
        </a>
        <p v-if="!enabledLinks.length" class="lpv-empty">
          {{ preview ? 'Add a link to see it here.' : 'No links yet.' }}
        </p>
      </nav>

      <p class="lpv-foot">
        Made with
        <a v-if="!preview" href="/" rel="noopener">Huuk</a>
        <span v-else>Huuk</span>
      </p>
    </div>
  </div>
</template>

<style scoped>
.lpv {
  width: 100%;
  min-height: 100%;
  padding: 44px 24px 28px;
  background: var(--lpv-bg);
  color: var(--lpv-ink);
  transition: background 0.25s ease, color 0.25s ease;
  font-family: var(--font, system-ui, -apple-system, 'Segoe UI', sans-serif);
  box-sizing: border-box;
}
.lpv-fill {
  min-height: 100vh;
  padding: clamp(48px, 10vh, 96px) 24px 40px;
}
.lpv-inner {
  width: min(100%, 420px);
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
}
.lpv-avatar {
  display: grid;
  place-items: center;
  width: 88px;
  height: 88px;
  border-radius: 9999px;
  background: var(--lpv-avatar-bg);
  color: var(--lpv-avatar-ink);
  font-family: var(--font-display, var(--font, Georgia, serif));
  font-size: 38px;
  font-weight: 700;
  line-height: 1;
  box-shadow: var(--lpv-shadow);
  overflow: hidden;
  flex: 0 0 auto;
}
.lpv-avatar-image img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.lpv-title {
  display: block !important;
  margin: 18px 0 0;
  font-family: var(--font-display, var(--font, Georgia, serif));
  font-size: clamp(28px, 8vw, 36px);
  font-weight: 700;
  letter-spacing: -0.02em;
  line-height: 1.12;
  color: var(--lpv-ink);
}
.lpv-bio {
  margin: 10px 0 0;
  max-width: 34ch;
  font-size: 16px;
  line-height: 1.5;
  color: var(--lpv-sub);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.lpv-links {
  width: 100%;
  margin-top: 30px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.lpv-link {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  width: 100%;
  padding: 16px 20px;
  border-radius: 16px;
  border: 1px solid var(--lpv-border);
  background: var(--lpv-card);
  color: var(--lpv-ink);
  text-decoration: none;
  font-size: 16px;
  font-weight: 650;
  letter-spacing: -0.01em;
  backdrop-filter: blur(10px);
  transition: transform 0.16s ease, background 0.16s ease, border-color 0.16s ease;
  box-sizing: border-box;
}
.lpv-link:hover {
  background: var(--lpv-card-hover);
  border-color: var(--lpv-accent);
  transform: translateY(-2px);
}
.lpv-link:focus-visible {
  outline: 2px solid var(--lpv-accent);
  outline-offset: 2px;
}
.lpv-link-label {
  min-width: 0;
  overflow-wrap: anywhere;
  text-align: left;
}
.lpv-link svg {
  width: 18px;
  height: 18px;
  flex: 0 0 auto;
  opacity: 0.62;
  transition: transform 0.16s ease, opacity 0.16s ease;
}
.lpv-link:hover svg {
  opacity: 1;
  transform: translate(1px, -1px);
}
.lpv-empty {
  margin: 0;
  padding: 28px 16px;
  border: 1px dashed var(--lpv-border);
  border-radius: 16px;
  color: var(--lpv-sub);
  font-size: 15px;
}
.lpv-foot {
  margin: 40px 0 0;
  font-size: 13px;
  color: var(--lpv-sub);
}
.lpv-foot a {
  color: inherit;
  font-weight: 700;
  text-decoration: none;
}
.lpv-foot a:hover {
  color: var(--lpv-ink);
  text-decoration: underline;
  text-underline-offset: 2px;
}
</style>
