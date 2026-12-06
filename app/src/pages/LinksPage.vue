<script setup lang="ts">
// Promote · Link page — edit the workspace's public link-in-bio page.
// One page per workspace; the public route lives at /#/l/{slug}.
import { computed, ref, watch } from 'vue'
import {
  useBrand, useLinkPage, usePermission, useSaveLinkPage, useSetup,
} from '@/core/queries'
import type { LinkItem, LinkPage, LinkPageInput, LinkTheme } from '@/mock/db'
import LinkPageView from '@/components/ui/LinkPageView.vue'
import DockBar from '@/components/ui/DockBar.vue'
import { useWidePane } from '@/composables/useWidePane'

const root = ref<HTMLElement | null>(null)
const { wide } = useWidePane(root, 'links-scroll')

const { data, isPending, isError, error: loadError, refetch } = useLinkPage()
const { data: setup } = useSetup()
const { data: brand } = useBrand()
const saveMutation = useSaveLinkPage()
const { can } = usePermission()

const canWrite = computed(() => can('campaigns.write'))

const draft = ref<LinkPageInput | null>(null)
const baseline = ref<LinkPageInput | null>(null)
const updatedAt = ref('')
const error = ref('')
const notice = ref('')
const copied = ref(false)
let noticeTimer: number | undefined

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function newLinkId(): string {
  return `lnk-${Math.random().toString(36).slice(2, 10)}`
}

function slugify(value: string): string {
  return value
    .toLowerCase()
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40)
}

function toInput(page: LinkPage): LinkPageInput {
  return {
    title: page.title,
    bio: page.bio,
    slug: page.slug,
    avatarUrl: page.avatarUrl,
    theme: page.theme,
    accent: page.accent,
    published: page.published,
    links: page.links.map((link) => ({ ...link })),
  }
}

function loadFrom(page: LinkPage, suggestSlug: boolean): void {
  const input = toInput(page)
  if (!input.slug && suggestSlug) input.slug = slugify(setup.value?.workspaceName ?? '')
  baseline.value = clone(input)
  draft.value = clone(input)
  updatedAt.value = page.updatedAt
}

const dirty = computed(() => {
  if (!draft.value || !baseline.value) return false
  return JSON.stringify(draft.value) !== JSON.stringify(baseline.value)
})

watch(
  data,
  (page) => {
    if (!page) return
    // Keep unsaved edits when the query revalidates underneath the user.
    if (draft.value && dirty.value) return
    loadFrom(page, true)
  },
  { immediate: true },
)

// The setup query may resolve after the page: fill the suggested slug once.
watch(
  () => setup.value?.workspaceName,
  (name) => {
    if (!draft.value || !baseline.value || !name) return
    if (draft.value.slug || baseline.value.slug) return
    draft.value.slug = slugify(name)
    baseline.value.slug = slugify(name)
  },
)

const previewPage = computed<LinkPage>(() => ({
  ...(draft.value ?? {
    title: '',
    bio: '',
    slug: '',
    avatarUrl: '',
    theme: 'light' as LinkTheme,
    accent: '#111111',
    published: false,
    links: [],
  }),
  updatedAt: updatedAt.value,
}))

const previewHref = computed(() => (draft.value?.slug ? `#/l/${draft.value.slug}` : ''))

const publicUrl = computed(() => {
  const slug = draft.value?.slug
  if (!slug) return ''
  if (typeof window === 'undefined') return `/#/l/${slug}`
  return `${window.location.origin}${window.location.pathname}#/l/${slug}`
})

const suggestedSlug = computed(() => slugify(setup.value?.workspaceName ?? ''))

const brandLogos = computed(() =>
  (brand.value?.logos ?? []).filter(
    (logo) => /^https?:\/\//i.test(logo) || (logo.startsWith('/') && !logo.startsWith('//')),
  ),
)
const accentPresets = computed(() => {
  const palette = (brand.value?.palette ?? []).filter((color) => /^#[0-9a-f]{6}$/i.test(color))
  return Array.from(new Set([...palette.slice(0, 6), '#111111', '#e2603f', '#2f6f4f', '#2d4f8f']))
})

const enabledCount = computed(() => (draft.value?.links ?? []).filter((link) => link.enabled).length)

const THEMES: { id: LinkTheme; label: string; hint: string }[] = [
  { id: 'light', label: 'Paper', hint: 'Warm, editorial' },
  { id: 'dark', label: 'Ink', hint: 'Bold, night mode' },
  { id: 'accent', label: 'Accent', hint: 'Full colour wash' },
]

function onSlugInput(event: Event): void {
  const el = event.target as HTMLInputElement
  const clean = el.value.toLowerCase().replace(/[^a-z0-9-]/g, '').slice(0, 40)
  if (draft.value) draft.value.slug = clean
  if (el.value !== clean) el.value = clean
}

function useAvatar(url: string): void {
  if (!draft.value) return
  draft.value.avatarUrl = url
}

function setAccent(color: string): void {
  if (!draft.value) return
  draft.value.accent = color
}

function addLink(): void {
  if (!draft.value || !canWrite.value) return
  if (draft.value.links.length >= 20) {
    error.value = 'A link page can hold up to 20 links.'
    return
  }
  draft.value.links.push({ id: newLinkId(), label: '', url: '', enabled: true })
  error.value = ''
}

function removeLink(id: string): void {
  if (!draft.value || !canWrite.value) return
  draft.value.links = draft.value.links.filter((link) => link.id !== id)
}

function moveLink(index: number, direction: -1 | 1): void {
  const links = draft.value?.links
  if (!links) return
  const target = index + direction
  if (target < 0 || target >= links.length) return
  const [row] = links.splice(index, 1)
  links.splice(target, 0, row)
}

function toggleLink(link: LinkItem): void {
  if (!canWrite.value) return
  link.enabled = !link.enabled
}

async function copyLink(): Promise<void> {
  if (!publicUrl.value || typeof navigator === 'undefined' || !navigator.clipboard) return
  try {
    await navigator.clipboard.writeText(publicUrl.value)
    copied.value = true
    window.clearTimeout(noticeTimer)
    noticeTimer = window.setTimeout(() => { copied.value = false }, 1800)
  } catch {
    error.value = 'Could not copy the link — select it manually.'
  }
}

async function save(): Promise<void> {
  if (!draft.value || !canWrite.value) return
  error.value = ''
  notice.value = ''
  const input: LinkPageInput = {
    ...clone(draft.value),
    title: draft.value.title.trim(),
    bio: draft.value.bio.trim(),
    slug: draft.value.slug.trim().toLowerCase(),
    avatarUrl: draft.value.avatarUrl.trim(),
    accent: draft.value.accent.trim().toLowerCase(),
    links: draft.value.links.map((link) => ({
      ...link,
      label: link.label.trim(),
      url: link.url.trim(),
    })),
  }
  try {
    const saved = await saveMutation.mutateAsync(input)
    loadFrom(saved, false)
    notice.value = 'Link page saved.'
    window.clearTimeout(noticeTimer)
    noticeTimer = window.setTimeout(() => { notice.value = '' }, 2200)
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}
</script>

<template>
  <div ref="root" class="links-page" :class="{ wide }">
    <DockBar label="Link page controls">
      <div class="links-dock">
        <div class="links-dock-status">
          <span class="links-dot" :class="{ live: draft?.published }" />
          <span>{{ draft?.published ? 'Published' : 'Draft' }}</span>
          <span class="links-dock-sep" aria-hidden="true" />
          <span class="links-dock-muted">{{ enabledCount }} links live</span>
        </div>
        <div class="links-dock-actions">
          <button
            type="button"
            class="btn w-auto"
            :disabled="!previewHref"
            :title="previewHref ? 'Copy public link' : 'Choose a page link first'"
            @click="copyLink"
          >
            {{ copied ? 'Copied!' : 'Copy link' }}
          </button>
          <a
            class="btn w-auto"
            :class="{ disabled: !previewHref }"
            :href="previewHref || undefined"
            target="_blank"
            rel="noopener"
          >Open page</a>
          <button
            type="button"
            class="btn btn-primary w-auto"
            :disabled="!canWrite || !dirty || saveMutation.isPending.value"
            @click="save"
          >
            {{ saveMutation.isPending.value ? 'Saving…' : 'Save changes' }}
          </button>
        </div>
      </div>
    </DockBar>

    <div v-if="isPending" class="links-state muted">Loading link page…</div>
    <div v-else-if="isError" class="card links-state">
      <p class="muted">Could not load the link page: {{ loadError?.message }}</p>
      <button type="button" class="btn w-auto" @click="() => refetch()">Try again</button>
    </div>

    <div v-else-if="draft" class="links-grid">
      <div class="links-editor">
        <p v-if="notice" class="links-notice" role="status">{{ notice }}</p>
        <p v-if="error" class="links-error" role="alert">{{ error }}</p>
        <p v-if="!canWrite" class="links-error" role="status">
          You need the “Campaigns · write” permission to edit this page.
        </p>

        <section class="links-section">
          <header class="links-section-head">
            <div>
              <h3 class="links-h2">Profile</h3>
              <p>What visitors see at the top of your page.</p>
            </div>
          </header>

          <div class="links-fields">
            <div>
              <label class="lbl" for="link-title">Page title</label>
              <input
                id="link-title"
                class="field"
                v-model="draft.title"
                :disabled="!canWrite"
                maxlength="200"
                placeholder="Studio Channel"
              />
            </div>
            <div>
              <label class="lbl" for="link-slug">Page link</label>
              <div class="links-slug">
                <span>/#/l/</span>
                <input
                  id="link-slug"
                  class="field"
                  :value="draft.slug"
                  :disabled="!canWrite"
                  :placeholder="suggestedSlug || 'your-page'"
                  maxlength="40"
                  spellcheck="false"
                  autocapitalize="off"
                  @input="onSlugInput"
                />
              </div>
            </div>
            <div class="links-span-2">
              <label class="lbl" for="link-bio">Bio</label>
              <textarea
                id="link-bio"
                class="field"
                rows="3"
                v-model="draft.bio"
                :disabled="!canWrite"
                maxlength="300"
                placeholder="One line about you or your studio."
              />
              <p class="links-counter">{{ draft.bio.length }} / 300</p>
            </div>
            <div class="links-span-2">
              <label class="lbl" for="link-avatar">Avatar URL</label>
              <div class="links-avatar-row">
                <input
                  id="link-avatar"
                  class="field"
                  v-model="draft.avatarUrl"
                  :disabled="!canWrite"
                  placeholder="https://… or use your brand logo"
                />
                <button
                  v-for="(logo, index) in brandLogos"
                  :key="logo"
                  type="button"
                  class="links-logo w-auto"
                  :class="{ active: draft.avatarUrl === logo }"
                  :title="`Use brand logo ${index + 1}`"
                  @click="useAvatar(logo)"
                >
                  <img :src="logo" alt="" />
                </button>
              </div>
            </div>
          </div>
        </section>

        <section class="links-section">
          <header class="links-section-head">
            <div>
              <h3 class="links-h2">Style</h3>
              <p>Match the page to your brand kit.</p>
            </div>
          </header>

          <div class="links-themes">
            <button
              v-for="theme in THEMES"
              :key="theme.id"
              type="button"
              class="links-theme w-auto"
              :class="{ active: draft.theme === theme.id }"
              :disabled="!canWrite"
              @click="draft.theme = theme.id"
            >
              <span class="links-theme-swatch" :class="theme.id" :style="theme.id === 'accent' ? { background: draft.accent } : undefined">
                <span />
                <span />
              </span>
              <strong>{{ theme.label }}</strong>
              <small>{{ theme.hint }}</small>
            </button>
          </div>

          <label class="lbl">Accent</label>
          <div class="links-accents">
            <button
              v-for="color in accentPresets"
              :key="color"
              type="button"
              class="links-swatch w-auto"
              :class="{ active: draft.accent.toLowerCase() === color.toLowerCase() }"
              :style="{ background: color }"
              :title="color"
              :disabled="!canWrite"
              @click="setAccent(color)"
            />
            <label class="links-color w-auto" title="Custom accent">
              <input
                type="color"
                :value="draft.accent"
                :disabled="!canWrite"
                @input="setAccent(($event.target as HTMLInputElement).value)"
              />
              <span>{{ draft.accent }}</span>
            </label>
          </div>
        </section>

        <section class="links-section">
          <header class="links-section-head">
            <div>
              <h3 class="links-h2">Links</h3>
              <p>Reorder with the arrows; disabled rows stay hidden until you turn them back on.</p>
            </div>
            <button type="button" class="btn w-auto" :disabled="!canWrite || draft.links.length >= 20" @click="addLink">
              + Add link
            </button>
          </header>

          <div v-if="!draft.links.length" class="links-empty">
            No links yet. Add the first one — shop, newsletter, latest video…
          </div>
          <div v-else class="links-rows">
            <div v-for="(link, index) in draft.links" :key="link.id" class="links-row" :class="{ off: !link.enabled }">
              <div class="links-row-order">
                <button type="button" class="links-icon w-auto" title="Move up" :disabled="index === 0" @click="moveLink(index, -1)">↑</button>
                <button
                  type="button"
                  class="links-icon w-auto"
                  title="Move down"
                  :disabled="index === draft.links.length - 1"
                  @click="moveLink(index, 1)"
                >↓</button>
              </div>
              <div class="links-row-fields">
                <input
                  class="field"
                  v-model="link.label"
                  :disabled="!canWrite"
                  maxlength="80"
                  placeholder="Link label"
                  :aria-label="`Link ${index + 1} label`"
                />
                <input
                  class="field links-url"
                  v-model="link.url"
                  :disabled="!canWrite"
                  maxlength="500"
                  placeholder="https://…"
                  inputmode="url"
                  :aria-label="`Link ${index + 1} URL`"
                />
              </div>
              <div class="links-row-actions">
                <button
                  type="button"
                  class="links-toggle w-auto"
                  :class="{ on: link.enabled }"
                  :disabled="!canWrite"
                  :aria-pressed="link.enabled"
                  :aria-label="link.enabled ? 'Hide link' : 'Show link'"
                  @click="toggleLink(link)"
                >
                  <span />
                </button>
                <button
                  type="button"
                  class="links-icon links-icon-danger w-auto"
                  title="Delete link"
                  :disabled="!canWrite"
                  @click="removeLink(link.id)"
                >×</button>
              </div>
            </div>
          </div>
        </section>

        <section class="links-section links-publish">
          <div>
            <h3 class="links-h2">Publish</h3>
            <p>
              {{ draft.published
                ? 'Anyone with the link can open this page right now.'
                : 'Saved as a draft — the public link returns “not found”.' }}
            </p>
          </div>
          <label class="links-switch w-auto">
            <input type="checkbox" v-model="draft.published" :disabled="!canWrite" />
            <span class="links-switch-track"><span /></span>
            <span>{{ draft.published ? 'Published' : 'Draft' }}</span>
          </label>
        </section>

        <p v-if="updatedAt" class="links-updated">Last saved {{ updatedAt }}</p>
      </div>

      <aside class="links-preview" aria-label="Live preview">
        <div class="links-preview-head">
          <span>Live preview</span>
          <span v-if="draft.slug" class="links-preview-slug">/#/l/{{ draft.slug }}</span>
        </div>
        <div class="links-phone">
          <div class="links-phone-screen">
            <LinkPageView :page="previewPage" preview />
          </div>
        </div>
        <div v-if="publicUrl" class="links-public">
          <a :href="publicUrl" target="_blank" rel="noopener">{{ publicUrl }}</a>
        </div>
      </aside>
    </div>
  </div>
</template>

<style scoped>
.links-page {
  display: flex;
  flex-direction: column;
  gap: 18px;
  min-height: 0;
  width: 100%;
  padding-bottom: 24px;
}
.links-dock {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  flex-wrap: wrap;
}
.links-dock-status {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 15px;
  font-weight: 650;
  color: var(--ink);
}
.links-dot {
  width: 8px;
  height: 8px;
  border-radius: 9999px;
  background: #b8b2a8;
  flex: 0 0 auto;
}
.links-dot.live {
  background: var(--success, #178a4c);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--success, #178a4c) 18%, transparent);
}
.links-dock-sep {
  width: 1px;
  height: 16px;
  background: var(--line);
}
.links-dock-muted {
  font-size: 13.5px;
  font-weight: 550;
  color: var(--muted);
}
.links-dock-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
}
.links-dock-actions .btn {
  width: auto;
  white-space: nowrap;
}
a.btn.disabled {
  opacity: 0.45;
  pointer-events: none;
}
.links-state {
  padding: 28px;
  text-align: center;
  display: grid;
  gap: 12px;
  justify-items: center;
}
.links-grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 22px;
  align-items: start;
}
.links-page.wide .links-grid {
  grid-template-columns: minmax(0, 1fr) 360px;
  gap: 28px;
}
.links-editor {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 16px;
}
.links-notice,
.links-error {
  margin: 0;
  padding: 10px 14px;
  border-radius: 12px;
  font-size: 14.5px;
  font-weight: 600;
}
.links-notice {
  background: var(--success-wash, #e8f6ee);
  color: var(--success, #178a4c);
}
.links-error {
  background: var(--danger-wash, #fdecec);
  color: var(--danger, #b42318);
}
.links-section {
  background: var(--surface);
  border-radius: var(--radius, 12px);
  box-shadow: var(--shadow-xs);
  padding: 20px;
}
.links-section-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  margin-bottom: 14px;
}
.links-h2 {
  margin: 0;
  font-size: 17px;
  font-weight: 750;
  letter-spacing: -0.01em;
  color: var(--ink);
}
.links-section p {
  margin: 4px 0 0;
  font-size: 13.5px;
  line-height: 1.45;
  color: var(--muted);
}
.links-fields {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 14px;
}
.links-span-2 {
  grid-column: 1 / -1;
}
@media (min-width: 640px) {
  .links-fields {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
.links-slug {
  display: flex;
  align-items: stretch;
  border-radius: var(--radius-sm);
  overflow: hidden;
  background: color-mix(in srgb, var(--ink) 6%, var(--surface));
  border: 1px solid color-mix(in srgb, var(--ink) 18%, transparent);
}
.links-slug > span {
  display: inline-flex;
  align-items: center;
  padding: 0 10px;
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 13px;
  color: var(--muted);
  background: color-mix(in srgb, var(--ink) 5%, transparent);
  white-space: nowrap;
}
.links-slug .field {
  border: none;
  background: transparent;
  border-radius: 0;
  min-width: 0;
}
.links-slug .field:focus {
  box-shadow: none;
}
.links-counter {
  margin: 4px 0 0 !important;
  text-align: right;
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 11.5px !important;
}
.links-avatar-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.links-avatar-row .field {
  flex: 1;
  min-width: 180px;
}
.links-logo {
  width: 42px !important;
  height: 42px;
  padding: 4px !important;
  border-radius: 10px;
  border: 1px solid var(--line);
  background: var(--surface);
  display: inline-grid;
  place-items: center;
  cursor: pointer;
  flex: 0 0 auto;
}
.links-logo img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
}
.links-logo.active {
  border-color: var(--ink);
  box-shadow: 0 0 0 2px var(--ink);
}
.links-themes {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
  margin-bottom: 16px;
}
.links-theme {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  width: 100% !important;
  padding: 10px !important;
  border-radius: 14px;
  border: 1px solid var(--line);
  background: var(--surface);
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s, box-shadow 0.15s, transform 0.1s;
}
.links-theme:hover:not(:disabled) {
  border-color: var(--ink);
  transform: translateY(-1px);
}
.links-theme.active {
  border-color: var(--ink);
  box-shadow: 0 0 0 2px var(--ink);
}
.links-theme strong {
  margin-top: 6px;
  font-size: 13.5px;
  color: var(--ink);
}
.links-theme small {
  font-size: 11.5px;
  color: var(--muted);
  line-height: 1.3;
}
.links-theme-swatch {
  display: block;
  width: 100%;
  height: 42px;
  border-radius: 9px;
  padding: 8px;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  gap: 4px;
  box-sizing: border-box;
}
.links-theme-swatch span {
  display: block;
  height: 6px;
  border-radius: 9999px;
  background: currentColor;
  opacity: 0.28;
}
.links-theme-swatch span + span {
  width: 72%;
}
.links-theme-swatch.light {
  background: #f4efe6;
  color: #171310;
}
.links-theme-swatch.light span {
  background: #ffffff;
  opacity: 1;
  box-shadow: 0 1px 3px rgba(23, 19, 16, 0.14);
}
.links-theme-swatch.dark {
  background: #131211;
  color: #f6f0e7;
}
.links-theme-swatch.dark span {
  background: rgba(255, 255, 255, 0.16);
  opacity: 1;
}
.links-theme-swatch.accent span {
  background: rgba(255, 255, 255, 0.55);
  opacity: 1;
}
.links-accents {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.links-swatch {
  width: 30px !important;
  height: 30px;
  border-radius: 9999px;
  border: 2px solid transparent;
  box-shadow: 0 0 0 1px var(--line);
  cursor: pointer;
  flex: 0 0 auto;
  transition: transform 0.12s, box-shadow 0.12s;
}
.links-swatch:hover:not(:disabled) {
  transform: scale(1.08);
}
.links-swatch.active {
  box-shadow: 0 0 0 2px var(--surface), 0 0 0 4px var(--ink);
}
.links-color {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  width: auto;
  padding: 4px 10px 4px 4px;
  border-radius: 9999px;
  border: 1px solid var(--line);
  background: var(--surface);
  cursor: pointer;
}
.links-color input[type='color'] {
  width: 24px;
  height: 24px;
  padding: 0;
  border: none;
  border-radius: 9999px;
  background: none;
  cursor: pointer;
}
.links-color span {
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 12px;
  color: var(--muted);
}
.links-empty {
  padding: 26px 18px;
  border: 1px dashed var(--line);
  border-radius: 14px;
  text-align: center;
  font-size: 14px;
  color: var(--muted);
}
.links-rows {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.links-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px;
  border-radius: 14px;
  border: 1px solid var(--line);
  background: color-mix(in srgb, var(--ink) 2.5%, var(--surface));
  transition: opacity 0.15s, border-color 0.15s;
}
.links-row.off {
  opacity: 0.55;
}
.links-row:focus-within {
  border-color: var(--ink);
}
.links-row-order {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 0 0 auto;
}
.links-row-fields {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex: 1;
  min-width: 0;
}
.links-row-fields .field {
  font-size: 14.5px;
  padding: 6px 10px;
  background: var(--surface);
}
.links-row-fields .links-url {
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 12.5px;
}
.links-row-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}
.links-icon {
  width: 26px !important;
  height: 26px;
  padding: 0 !important;
  display: inline-grid;
  place-items: center;
  border-radius: 7px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--muted);
  font-size: 15px;
  line-height: 1;
  cursor: pointer;
}
.links-icon:hover:not(:disabled) {
  color: var(--ink);
  border-color: var(--ink);
}
.links-icon:disabled {
  opacity: 0.35;
  cursor: default;
}
.links-icon-danger {
  font-size: 18px;
}
.links-icon-danger:hover:not(:disabled) {
  color: var(--danger, #b42318);
  border-color: var(--danger, #b42318);
}
.links-toggle {
  width: 40px !important;
  height: 24px;
  padding: 3px !important;
  border-radius: 9999px;
  border: none;
  background: color-mix(in srgb, var(--ink) 18%, var(--surface));
  cursor: pointer;
  transition: background 0.15s;
  flex: 0 0 auto;
}
.links-toggle span {
  display: block;
  width: 18px;
  height: 18px;
  border-radius: 9999px;
  background: var(--surface);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.22);
  transition: transform 0.15s;
}
.links-toggle.on {
  background: var(--ink);
}
.links-toggle.on span {
  transform: translateX(16px);
}
.links-publish {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 18px;
  flex-wrap: wrap;
}
.links-switch {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  width: auto;
  cursor: pointer;
  font-size: 14px;
  font-weight: 650;
  color: var(--ink);
  flex: 0 0 auto;
}
.links-switch input {
  position: absolute;
  opacity: 0;
  pointer-events: none;
}
.links-switch-track {
  width: 46px;
  height: 26px;
  padding: 3px;
  border-radius: 9999px;
  background: color-mix(in srgb, var(--ink) 18%, var(--surface));
  transition: background 0.15s;
  box-sizing: border-box;
}
.links-switch-track span {
  display: block;
  width: 20px;
  height: 20px;
  border-radius: 9999px;
  background: var(--surface);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.22);
  transition: transform 0.15s;
}
.links-switch input:checked + .links-switch-track {
  background: var(--ink);
}
.links-switch input:checked + .links-switch-track span {
  transform: translateX(20px);
}
.links-switch input:focus-visible + .links-switch-track {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}
.links-updated {
  margin: 0;
  text-align: right;
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 11.5px;
  color: var(--muted);
}
.links-preview {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
@media (max-width: 819px) {
  .links-preview {
    position: static;
  }
}
.links-preview-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 12.5px;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted);
}
.links-preview-slug {
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 11px;
  letter-spacing: 0;
  text-transform: none;
  color: var(--ink);
  background: var(--wash);
  border-radius: 9999px;
  padding: 3px 9px;
  max-width: 190px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.links-phone {
  width: min(100%, 340px);
  margin: 0 auto;
  padding: 9px;
  border-radius: 42px;
  background: #171310;
  box-shadow: 0 24px 60px rgba(23, 19, 16, 0.24);
}
.links-phone-screen {
  height: 600px;
  border-radius: 34px;
  overflow-y: auto;
  overscroll-behavior: contain;
  scrollbar-width: none;
}
.links-phone-screen::-webkit-scrollbar {
  display: none;
}
.links-public {
  text-align: center;
  min-width: 0;
}
.links-public a {
  display: inline-block;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--mono, ui-monospace, monospace);
  font-size: 11.5px;
  color: var(--muted);
  text-decoration: none;
}
.links-public a:hover {
  color: var(--ink);
  text-decoration: underline;
  text-underline-offset: 2px;
}
</style>
