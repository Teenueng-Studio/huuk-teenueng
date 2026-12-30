<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import {
  usePosts, useUpdatePost, useAddPost, useDeletePost, useSetup, useLockPost, useUnlockPost,
  usePermission, useBrandBrain, usePuguSyncState, useRetryPuguSync, usePuguLinkStatus,
} from '@/core/queries'
import { puguSheetRowUrl } from '@/core/pugu'
import { currentName } from '@/core/auth'
import { t } from '@/core/i18n'
import { activePlatforms, platformIdBySetupName } from '@/core/platforms'
import { deckFull } from '@/core/deck'
import { activeMonth, activeYear } from '@/core/navdate'
import { useWidePane } from '@/composables/useWidePane'
import type { Post, Status } from '@/mock/db'
import { guardSuppressed } from '@/core/protected'
import MasterTable from '@/components/tables/MasterTable.vue'
import MonthToggle from '@/components/ui/MonthToggle.vue'
import DockBar from '@/components/ui/DockBar.vue'
import StatusFunnel from '@/components/ui/StatusFunnel.vue'
import CopyBar from '@/components/ui/CopyBar.vue'
import Drawer from '@/components/overlays/Drawer.vue'
import ProtectedModal from '@/components/overlays/ProtectedModal.vue'
import Chip from '@/components/ui/Chip.vue'
import IconButton from '@/components/ui/IconButton.vue'

const props = defineProps<{ month?: string; embedded?: boolean }>()
const emit = defineEmits<{ 'update:month': [string] }>()
const route = useRoute()
const router = useRouter()
const root = ref<HTMLElement | null>(null)
const { wide } = useWidePane(root, 'planner-scroll')

function validMonth(value: unknown): number | null {
  const n = Number(value)
  return Number.isInteger(n) && n >= 1 && n <= 12 ? n : null
}

function validYear(value: unknown): number | null {
  const n = Number(value)
  return Number.isInteger(n) && n >= 1970 && n <= 9999 ? n : null
}

const currentMonth = new Date().getMonth() + 1
const month = ref<number>(
  validMonth(props.month) ?? validMonth(route.params.month) ?? currentMonth,
)
const year = ref<number>(activeYear.value)
const m = computed(() => month.value)

// The deck works on one month: whatever month any card picks, every other
// card follows. The planner keeps its URL as its own deep-link source of
// truth, so external changes move its content only — never the route.
watch(month, (value) => {
  activeMonth.value = value
})
watch(activeMonth, (value) => {
  if (validMonth(value) !== null && value !== month.value) month.value = value
})
// Same shared-year contract as the month above (the route stays month-only).
watch(year, (value) => {
  activeYear.value = value
})
watch(activeYear, (value) => {
  if (validYear(value) !== null && value !== year.value) year.value = value
})

// Keep the route param and the selected month in sync (deep links + tab clicks).
watch(
  () => props.month,
  (value) => {
    const n = validMonth(value)
    if (n !== null && n !== month.value) month.value = n
  },
)

const { data: posts, isPending, isError, error: loadError, refetch } = usePosts(m, year)
const { data: setup } = useSetup()
const updatePost = useUpdatePost(m)
const addPost = useAddPost(m)
const deletePost = useDeletePost(m, year)
const lockPost = useLockPost(m, year)
const unlockPost = useUnlockPost(m, year)
const { can } = usePermission()

const canWrite = computed(() => can('posts.write'))
const canLock = computed(() => can('posts.lock'))

// In demo mode (auth off) there is no signed-in account: use the workspace
// owner as the actor so locking/editing stays usable.
const actor = computed(() => currentName.value ?? setup.value?.owner ?? '')

const selectedId = ref<string | null>(null)
const selected = computed(() => (posts.value ?? []).find((p) => p.id === selectedId.value) ?? null)
const draft = ref<Partial<Post>>({})
const guardOpen = ref(false)
// The row editor lives in a popup; closing it drops the selection.
const editorOpen = ref(false)

watch(editorOpen, (open) => {
  if (!open) {
    selectedId.value = null
    draft.value = {}
  }
})

const lockedByOther = computed(() =>
  Boolean(selected.value?.lockedBy && selected.value.lockedBy !== actor.value),
)
const lockedByMe = computed(() =>
  Boolean(selected.value?.lockedBy && selected.value.lockedBy === actor.value),
)
const actionError = computed(() => {
  const e = lockPost.error.value ?? unlockPost.error.value ?? updatePost.error.value
    ?? addPost.error.value ?? deletePost.error.value
  return e ? (e instanceof Error ? e.message : String(e)) : ''
})

const busy = computed(() =>
  updatePost.isPending.value || addPost.isPending.value || deletePost.isPending.value,
)

/** Setup platform names for the platforms the workspace actually uses. */
function defaultPlatforms(): string[] {
  const names = setup.value?.platforms ?? []
  // Instagram rides on the Meta connection, so it counts as active too.
  const active = names.filter((name) => {
    const id = platformIdBySetupName(name)
    return id === 'instagram' || (id !== undefined && activePlatforms.value.includes(id))
  })
  return active.length ? active : [...names]
}

/** Sensible defaults so a fresh month can be set up in one click. */
function blankRow(): Omit<Post, 'id'> {
  const setupRow = setup.value
  const now = new Date()
  const inMonth = now.getFullYear() === year.value && now.getMonth() + 1 === month.value
  const pad = (n: number): string => String(n).padStart(2, '0')
  const date = `${year.value}-${pad(month.value)}-${pad(inMonth ? now.getDate() : 1)}`
  return {
    month: month.value,
    year: year.value,
    topic: t('planner.defaultTopic'),
    pillar: setupRow?.pillars[0] ?? '',
    format: setupRow?.formats[0] ?? '',
    goal: setupRow?.goals[0] ?? '',
    date,
    time: '18:00',
    status: (setupRow?.statuses[0] ?? 'Start') as Status,
    hook: '',
    caption: '',
    cta: '',
    hashtagGroup: '',
    hashtags: [],
    imageUrl: '',
    note: '',
    done: false,
    platforms: defaultPlatforms(),
  }
}

async function addRow(): Promise<void> {
  if (!canWrite.value) return
  try {
    const created = await addPost.mutateAsync(blankRow())
    pick(created)
  } catch {
    // surfaced through actionError
  }
}

async function duplicateRow(): Promise<void> {
  if (!canWrite.value || !selected.value) return
  try {
    const created = await addPost.mutateAsync({
      ...blankRow(),
      ...selected.value,
      topic: `${selected.value.topic} (copy)`,
      hashtags: [...selected.value.hashtags],
      platforms: [...selected.value.platforms],
    } as Omit<Post, 'id'>)
    pick(created)
  } catch {
    // surfaced through actionError
  }
}

async function removeRow(): Promise<void> {
  if (!canWrite.value || !selected.value) return
  if (typeof window !== 'undefined' && !window.confirm(t('planner.deleteConfirm'))) return
  try {
    await deletePost.mutateAsync(selected.value.id)
    editorOpen.value = false
    selectedId.value = null
    draft.value = {}
  } catch {
    // surfaced through actionError
  }
}

function toggleLock(): void {
  if (!canLock.value || !selected.value || !actor.value) return
  if (lockedByMe.value) unlockPost.mutate(selected.value.id)
  else lockPost.mutate(selected.value.id)
}

const brain = useBrandBrain()
const pillarOptions = computed(() => {
  const options = [...(setup.value?.pillars ?? [])]
  const seen = new Set(options)
  // Pugu pillars appear as suggestions alongside local ones.
  for (const pillar of brain.data.value?.pillars ?? []) {
    const title = pillar.title || pillar.message
    if (title && !seen.has(title)) {
      seen.add(title)
      options.push(title)
    }
  }
  return options
})
const formatOptions = computed(() => setup.value?.formats ?? [])
const goalOptions = computed(() => setup.value?.goals ?? [])
const statusOptions = computed<Status[]>(() => (setup.value?.statuses ?? []) as Status[])

function pick(p: Post): void {
  selectedId.value = p.id
  draft.value = { ...p, hashtags: [...p.hashtags], platforms: [...p.platforms] }
  editorOpen.value = true
}

function goMonth(value: string | number): void {
  const next = validMonth(value)
  if (next === null || next === month.value) return
  month.value = next
  editorOpen.value = false
  selectedId.value = null
  // Embedded in the Plan hub: the parent owns the tab/month and the URL.
  if (props.embedded) emit('update:month', String(next))
  else void router.replace({ path: `/planner/${next}`, query: route.query })
}

function setYear(value: number): void {
  const next = validYear(value)
  if (next === null || next === year.value) return
  year.value = next
  editorOpen.value = false
  selectedId.value = null
  // The route stays month-only; the shared year is the deep link for years.
}

const assembled = computed(() => {
  const c = (draft.value.caption ?? '').trim()
  const a = (draft.value.cta ?? '').trim()
  const tags = (draft.value.hashtags ?? []).join(' ')
  return [c, a, tags].filter(Boolean).join('\n')
})

// Only these fields are user-editable — never round-trip id/month/lockedBy/done.
const EDITABLE: (keyof Post)[] = [
  'topic', 'pillar', 'format', 'goal', 'date', 'time', 'status', 'hook', 'caption',
  'cta', 'hashtagGroup', 'hashtags', 'imageUrl', 'note', 'platforms',
]

function save(): void {
  if (!canWrite.value || !selected.value) return
  const patch: Partial<Post> & { user?: string } = { user: actor.value || undefined }
  for (const key of EDITABLE) {
    const value = draft.value[key]
    if (value !== undefined) (patch as Record<string, unknown>)[key] = value
  }
  updatePost.mutate({ id: selected.value.id, patch })
}

const syncState = usePuguSyncState()
const linkState = usePuguLinkStatus()
const retrying = ref(false)
const puguRow = computed(() => {
  if (!selected.value) return null
  const huukId = `post:${selected.value.id}`
  return syncState.data.value?.rows.find((row) => row.huukId === huukId) ?? null
})
const puguRowUrl = computed(() => {
  if (!puguRow.value) return null
  return puguSheetRowUrl(linkState.data.value?.puguWorkspaceId ?? '', puguRow.value.huukId)
})
const puguError = ref('')
const retryPugu = useRetryPuguSync()
async function retryPuguSync(): Promise<void> {
  if (!puguRow.value || retrying.value) return
  retrying.value = true
  puguError.value = ''
  try {
    await retryPugu.mutateAsync(puguRow.value.huukId)
  } catch (e) {
    puguError.value = e instanceof Error ? e.message : String(e)
  } finally {
    retrying.value = false
  }
}

function togglePlatform(platform: string): void {
  const current = [...(draft.value.platforms ?? [])]
  const index = current.indexOf(platform)
  if (index >= 0) current.splice(index, 1)
  else current.push(platform)
  draft.value.platforms = current
}

function openGuard(): void {
  if (guardSuppressed()) return
  guardOpen.value = true
}

// Selecting a card from the calendar deep-links to /plan?…&post=id. The link is
// consumed once: after opening the editor we drop `post` from the URL so a
// refresh (or back/forward) does not re-open the popup.
watch(
  [posts, () => route.query.post],
  ([rows, id]) => {
    if (typeof id !== 'string' || !rows) return
    const found = rows.find((p) => p.id === id)
    if (!found) return
    if (selectedId.value !== found.id) pick(found)
    const query = { ...route.query }
    delete query.post
    void router.replace({ query })
  },
  { immediate: true },
)
</script>

<template>
  <div class="planner-page" ref="root">
    <div class="planner-grid">
    <DockBar label="Planner controls">
      <div class="flex items-center justify-between w-full gap-3">
        <div class="flex items-center gap-2">
          <MonthToggle :model-value="m" :year="year" @update:model-value="goMonth" @update:year="setYear" />
          <span class="dock-sep" aria-hidden="true" />
          <span class="text-xs font-semibold text-muted tracking-wider uppercase">{{ (posts ?? []).length }} Topics</span>
        </div>
        <div class="flex items-center gap-2 ml-auto">
          <RouterLink class="btn btn-icon w-auto" to="/dashboard?tab=performance" title="Import metrics" aria-label="Import metrics">
            <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
              stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M8 2.5v7.5m0 0L5.2 7.2M8 10l2.8-2.8M3 13.5h10" />
            </svg>
          </RouterLink>
          <button class="btn btn-primary btn-icon w-auto" :disabled="!canWrite || busy"
            :title="canWrite ? t('planner.addTopic') : t('auth.noPerm')" aria-label="Add new topic" @click="addRow">{{ busy || addPost.isPending.value ? '…' : '+' }}</button>
        </div>
      </div>
    </DockBar>

    <div class="planner-main">
      <div v-if="isPending" class="muted">Loading rows…</div>
      <div v-else-if="isError" class="card">
        <p class="muted">Could not load posts: {{ loadError?.message }}</p>
        <button class="btn" @click="() => refetch()">{{ t('common.tryAgain') }}</button>
      </div>
      <MasterTable v-else-if="(posts ?? []).length" :rows="posts ?? []" :selected-id="selectedId" @select="pick" />
      <div v-else class="planner-empty">
        <div class="planner-empty-icon" aria-hidden="true">
          <!-- Icon: Marker by SVG Repo — https://www.svgrepo.com/svg/542294/marker (SVG Repo License) -->
          <svg viewBox="0 0 1024 1024" width="24" height="24" fill="currentColor">
            <path d="M426.21 582.39h-3.76c-10.22-0.04-18.47-8.35-18.43-18.57 0.04-10.19 8.31-18.43 18.5-18.43h0.07c67.73 0.24 133.85-6.48 196.53-19.98 52.04-11.21 90.52-24.7 113.64-34.04 0.2-0.08 0.68-0.27 0.86-0.97 0.18-0.7-0.13-1.1-0.27-1.27l-64.66-81.03a66.965 66.965 0 0 1-13.63-53.16l21.35-123.19c0.05-0.3 0.14-0.81-0.48-1.33-0.64-0.54-1.16-0.36-1.44-0.26-147.18 50.86-358.01 63.46-366.92 63.97-10.19 0.59-18.94-7.21-19.53-17.41-0.59-10.2 7.21-18.94 17.41-19.53 2.13-0.12 214.67-12.83 356.95-62 13.01-4.5 27.03-1.86 37.5 7.05 10.46 8.9 15.31 22.3 12.96 35.84l-21.35 123.19c-1.46 8.42 0.76 17.08 6.09 23.76l64.66 81.03c7.65 9.58 10.25 21.88 7.14 33.74-3.11 11.86-11.42 21.29-22.78 25.89-52.6 21.26-163.85 56.72-320.41 56.72zM361.3 829.77c-9.07 0-16.99-6.67-18.29-15.91l-81.08-572.65c-1.43-10.12 5.61-19.48 15.72-20.91 10.11-1.43 19.48 5.61 20.91 15.72l81.08 572.65c1.43 10.12-5.61 19.48-15.72 20.91-0.88 0.12-1.75 0.19-2.62 0.19zM789 830.36H248c-10.22 0-18.5-8.28-18.5-18.5s8.28-18.5 18.5-18.5h541c10.22 0 18.5 8.28 18.5 18.5s-8.28 18.5-18.5 18.5z" />
          </svg>
        </div>
        <div class="planner-empty-copy">
          <strong>{{ t('planner.emptyTitle') }}</strong>
          <p>{{ t('planner.empty') }}</p>
        </div>
      </div>

      <p v-if="!selected && actionError" class="autherr" role="alert">{{ actionError }}</p>
    </div>

    <Drawer
      v-model="editorOpen"
      class="editor-sheet"
      :inline="false"
      :side="deckFull || wide ? 'right' : 'bottom'"
      :width="'480px'"
      contained
      :title="draft.topic || t('planner.newTopic')"
    >
    <template v-if="selected">
    <label class="lbl" for="post-topic">{{ t('planner.topic') }}</label>
    <input id="post-topic" class="field" v-model="draft.topic" />
    <div class="grid3">
      <div>
        <label class="lbl" for="post-pillar">Pillar</label>
        <select id="post-pillar" class="field" v-model="draft.pillar">
          <option v-for="o in pillarOptions" :key="o" :value="o">{{ o }}</option>
        </select>
      </div>
      <div>
        <label class="lbl" for="post-format">Format</label>
        <select id="post-format" class="field" v-model="draft.format">
          <option v-for="o in formatOptions" :key="o" :value="o">{{ o }}</option>
        </select>
      </div>
      <div>
        <label class="lbl" for="post-goal">Goal</label>
        <select id="post-goal" class="field" v-model="draft.goal">
          <option v-for="o in goalOptions" :key="o" :value="o">{{ o }}</option>
        </select>
      </div>
    </div>
    <div class="grid3">
      <div>
        <label class="lbl" for="post-date">Date</label>
        <input id="post-date" class="field" type="date" v-model="draft.date" />
      </div>
      <div>
        <label class="lbl" for="post-time">Time</label>
        <input id="post-time" class="field" type="time" v-model="draft.time" />
      </div>
      <div>
        <label class="lbl" for="post-status">Status</label>
        <select id="post-status" class="field" v-model="draft.status">
          <option v-for="s in statusOptions" :key="s" :value="s">{{ s }}</option>
        </select>
      </div>
    </div>
    <div class="grid3">
      <div>
        <label class="lbl" for="post-hook">Hook</label>
        <input id="post-hook" class="field" v-model="draft.hook" />
      </div>
      <div><label class="lbl" for="post-cta">CTA</label><input id="post-cta" class="field" v-model="draft.cta" /></div>
      <div><label class="lbl" for="post-group">Hashtag group</label><input id="post-group" class="field" v-model="draft.hashtagGroup" /></div>
    </div>
    <label class="lbl" for="post-caption">Caption</label>
    <textarea id="post-caption" class="field" rows="2" v-model="draft.caption" />
    <div class="grid2">
      <div>
        <label class="lbl">Workflow</label>
        <div><StatusFunnel :current="(draft.status ?? 'Start') as Status" @advance="(s) => { draft.status = s }" /></div>
      </div>
      <div>
        <label class="lbl">Platforms</label>
        <div>
          <Chip v-for="pl in (setup?.platforms ?? [])" :key="pl" :label="pl"
            :dark="(draft.platforms ?? []).includes(pl)" role="button" tabindex="0"
            :aria-pressed="(draft.platforms ?? []).includes(pl)" style="cursor: pointer;"
            @click="togglePlatform(pl)"
            @keydown.enter.prevent="togglePlatform(pl)" @keydown.space.prevent="togglePlatform(pl)" />
        </div>
      </div>
    </div>
    <div class="mt"><CopyBar :text="assembled" compact /></div>
    <div v-if="puguRow" class="pugu-sync-row" style="display:flex;align-items:center;flex-wrap:wrap;gap:8px;margin-top:10px">
      <span class="badge" :class="{
        'badge-success': puguRow.status === 'synced',
        'badge-warning': puguRow.status === 'pending',
        'badge-danger': puguRow.status === 'conflict',
      }" style="padding:2px 8px">
        Pugu: {{ puguRow.status }}
      </span>
      <span v-if="puguRow.lastError" class="text-2xs text-danger">{{ puguRow.lastError }}</span>
      <a v-if="puguRowUrl" :href="puguRowUrl" target="_blank" rel="noopener" class="text-xs">{{ t('pugu.openInPugu') }}</a>
      <button v-if="puguRow.status !== 'synced'" type="button" class="btn w-auto text-xs" :disabled="retrying" @click="retryPuguSync">
        {{ t('pugu.retry') }}
      </button>
      <span v-if="puguError" class="text-2xs text-danger">{{ puguError }}</span>
    </div>
    <p v-if="actionError" class="autherr" role="alert">{{ actionError }}</p>
    <p v-if="lockedByOther" class="muted">Row is being edited by {{ selected.lockedBy }} — saving is blocked.</p>
    </template>
    <template #footer>
      <IconButton
        tone="primary"
        :label="updatePost.isPending.value ? t('planner.saving') : t('planner.save')"
        :disabled="lockedByOther || busy || !canWrite"
        @click="save"
      >
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M3 8.5 6.5 12 13 4.5" />
        </svg>
      </IconButton>
      <IconButton label="Duplicate" :disabled="lockedByOther || busy || !canWrite" @click="duplicateRow">
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
          <path d="M10.5 5.5V4A1.5 1.5 0 0 0 9 2.5H4A1.5 1.5 0 0 0 2.5 4v5A1.5 1.5 0 0 0 4 10.5h1.5" />
        </svg>
      </IconButton>
      <IconButton tone="danger" label="Delete" :disabled="lockedByOther || busy || !canWrite" @click="removeRow">
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M3 4.5h10M6.5 4.5V3h3v1.5M5 4.5l.6 8.2a1 1 0 0 0 1 .8h2.8a1 1 0 0 0 1-.8l.6-8.2" />
        </svg>
      </IconButton>
      <IconButton
        :label="lockedByMe ? 'Unlock' : (actor ? 'Lock this row while editing' : 'Log in to lock rows')"
        :disabled="!actor || lockedByOther || !canLock || lockPost.isPending.value || unlockPost.isPending.value"
        @click="toggleLock"
      >
        <svg v-if="lockedByMe" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <rect x="3.5" y="7" width="9" height="6.5" rx="1.5" />
          <path d="M10.5 7V5a2.5 2.5 0 0 0-4.9-.7" />
        </svg>
        <svg v-else viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <rect x="3.5" y="7" width="9" height="6.5" rx="1.5" />
          <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" />
        </svg>
      </IconButton>
      <IconButton label="Request edit of computed field" @click="openGuard">
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M11 2.5 13.5 5 5 13.5H2.5V11z" />
        </svg>
      </IconButton>
    </template>
  </Drawer>
  </div>
  <ProtectedModal :open="guardOpen" field="assembled Copy-Paste"
    @cancel="guardOpen = false" @confirm="guardOpen = false" />
  </div>
</template>

