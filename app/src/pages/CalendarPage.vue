<script setup lang="ts">
// Content Calendar — Unified Month Calendar Grid with per-day post chips,
// paired with an Agenda view for daily timeline focus.
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { usePosts, useUpdatePost, usePermission } from '@/core/queries'
import { navDate, yearOfDate } from '@/core/navdate'
import { monthOfDate } from '@/core/deeplink'
import { deckFull } from '@/core/deck'
import { useWidePane } from '@/composables/useWidePane'
import DockBar from '@/components/ui/DockBar.vue'
import Drawer from '@/components/overlays/Drawer.vue'
import PlatformLogo from '@/components/ui/PlatformLogo.vue'
import StatusChip from '@/components/ui/StatusChip.vue'
import { monthName, t } from '@/core/i18n'
import type { Post } from '@/mock/db'

const router = useRouter()
const root = ref<HTMLElement | null>(null)
const { wide } = useWidePane(root, 'cal-scroll')
const isWide = computed(() => deckFull.value || wide.value)

const month = ref<number>(new Date().getMonth() + 1)
const year = ref<number>(new Date().getFullYear())
const { data: posts, isPending, isError, error: loadError, refetch } = usePosts(month, year)
const updatePost = useUpdatePost(month)
const { can } = usePermission()
const canWrite = computed(() => can('posts.write'))
const draggingId = ref<string | null>(null)
const dragOverDate = ref<string | null>(null)
const moveError = ref('')

function onDragStart(post: Post, event: DragEvent): void {
  if (!canWrite.value) return
  draggingId.value = post.id
  moveError.value = ''
  if (event.dataTransfer) {
    event.dataTransfer.effectAllowed = 'move'
    event.dataTransfer.setData('text/plain', post.id)
  }
}

function onDragEnd(): void {
  draggingId.value = null
  dragOverDate.value = null
}

async function dropOn(date: string): Promise<void> {
  const id = draggingId.value
  onDragEnd()
  if (!id || !canWrite.value) return
  const post = list.value.find((p) => p.id === id)
  if (!post || post.date === date) return
  moveError.value = ''
  try {
    await updatePost.mutateAsync({ id, patch: { date } })
    selectDay(date)
  } catch (e) {
    moveError.value = e instanceof Error ? e.message : String(e)
  }
}

// View mode: 'grid' (Month grid) or 'agenda' (daily timeline)
const viewMode = ref<'grid' | 'agenda'>('grid')

// Sync with navbar date
watch(
  navDate,
  (value) => {
    const m = monthOfDate(value)
    if (m !== null) month.value = m
    const y = yearOfDate(value)
    if (y !== null) year.value = y
  },
  { immediate: true },
)

const list = computed<Post[]>(() => posts.value ?? [])
const isEmpty = computed(() => list.value.length === 0)

function isoOf(d: Date): string {
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${d.getFullYear()}-${m}-${day}`
}

const todayISO = computed(() =>
  typeof navDate.value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(navDate.value)
    ? navDate.value
    : isoOf(new Date()),
)

const selectedDay = ref<string>('')
watch(todayISO, (v) => { if (!selectedDay.value) selectedDay.value = v }, { immediate: true })

function isOn(date: string): boolean {
  return date === selectedDay.value
}
function selectDay(date: string): void {
  selectedDay.value = date
}

function byTime(a: Post, b: Post): number {
  return (a.time ?? '').localeCompare(b.time ?? '')
}

const todayPosts = computed(() => list.value.filter((p) => p.date === todayISO.value).sort(byTime))

const days = computed(() => {
  const map = new Map<string, Post[]>()
  for (const p of list.value) {
    if (!p.date) continue
    const arr = map.get(p.date) ?? []
    arr.push(p)
    map.set(p.date, arr)
  }
  return [...map.entries()]
    .sort((a, b) => a[0].localeCompare(b[0]))
    .map(([date, ps]) => ({ date, posts: ps.sort(byTime) }))
})

// Month Calendar Grid calculations
interface MonthCell {
  date: string
  dayNum: number
  isCurrentMonth: boolean
  isToday: boolean
  posts: Post[]
}

const DOW_HEADERS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun']

const monthCells = computed<MonthCell[]>(() => {
  const y = year.value
  const m = month.value
  const first = new Date(y, m - 1, 1)
  // Monday start: 0 = Mon, ..., 6 = Sun
  const startDay = (first.getDay() + 6) % 7
  const totalDays = new Date(y, m, 0).getDate()
  const prevMonthTotal = new Date(y, m - 1, 0).getDate()
  
  const cells: MonthCell[] = []
  const pad = (n: number): string => String(n).padStart(2, '0')

  // Previous month trailing days
  const prevM = m === 1 ? 12 : m - 1
  const prevY = m === 1 ? y - 1 : y
  for (let i = startDay - 1; i >= 0; i--) {
    const d = prevMonthTotal - i
    const dateStr = `${prevY}-${pad(prevM)}-${pad(d)}`
    cells.push({
      date: dateStr,
      dayNum: d,
      isCurrentMonth: false,
      isToday: dateStr === todayISO.value,
      posts: [],
    })
  }

  // Current month days
  for (let d = 1; d <= totalDays; d++) {
    const dateStr = `${y}-${pad(m)}-${pad(d)}`
    const dayPosts = list.value.filter((p) => p.date === dateStr).sort(byTime)
    cells.push({
      date: dateStr,
      dayNum: d,
      isCurrentMonth: true,
      isToday: dateStr === todayISO.value,
      posts: dayPosts,
    })
  }

  // Next month leading days to complete full 7-col grid
  const nextM = m === 12 ? 1 : m + 1
  const nextY = m === 12 ? y + 1 : y
  let nextDayNum = 1
  while (cells.length % 7 !== 0 || cells.length < 35) {
    const dateStr = `${nextY}-${pad(nextM)}-${pad(nextDayNum)}`
    cells.push({
      date: dateStr,
      dayNum: nextDayNum,
      isCurrentMonth: false,
      isToday: dateStr === todayISO.value,
      posts: [],
    })
    nextDayNum++
  }

  return cells
})

const rowCount = computed(() => Math.ceil(monthCells.value.length / 7))

function fmtTime(value: string | undefined): string {
  if (!value) return '—'
  const [h, m] = value.split(':').map(Number)
  if (!Number.isFinite(h)) return value
  const ampm = h >= 12 ? 'PM' : 'AM'
  const hh = h % 12 === 0 ? 12 : h % 12
  return `${hh}:${String(m ?? 0).padStart(2, '0')} ${ampm}`
}

function fmtHour(value: string | undefined): string {
  if (!value) return ''
  const h = Number(value.split(':')[0])
  return Number.isFinite(h) ? `${h % 12 === 0 ? 12 : h % 12} ${h >= 12 ? 'pm' : 'am'}` : ''
}

function parseISO(iso: string): Date {
  const [y, m, d] = iso.split('-').map(Number)
  return new Date(y, (m ?? 1) - 1, d ?? 1)
}

const WD = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']
function weekday(iso: string): string {
  return WD[parseISO(iso).getDay()] ?? ''
}
function dayNum(iso: string): string {
  return String(parseISO(iso).getDate()).padStart(2, '0')
}
function monShort(iso: string): string {
  return ['JAN', 'FEB', 'MAR', 'APR', 'MAY', 'JUN', 'JUL', 'AUG', 'SEP', 'OCT', 'NOV', 'DEC'][
    parseISO(iso).getMonth()
  ]
}

function statusDotClass(status?: string): string {
  const s = (status ?? '').toLowerCase()
  if (s === 'done') return 'bg-emerald-500'
  if (s === 'wip' || s === 'design') return 'bg-amber-500'
  return 'bg-blue-400'
}

const selectedPost = ref<Post | null>(null)
const postSheetOpen = ref(false)

function openPost(p: Post): void {
  selectedPost.value = p
  postSheetOpen.value = true
}

function goToPlanner(p: Post): void {
  postSheetOpen.value = false
  void router.push({ path: '/plan', query: { tab: 'monthly', m: String(month.value), post: p.id } })
}

function goAdd(date?: string): void {
  void router.push({ path: '/plan', query: { tab: 'monthly', m: String(month.value), ...(date ? { date } : {}) } })
}
</script>

<template>
  <div ref="root" class="cal-container">
    <!-- Standard Huuk DockBar (teleports to slide-dock at bottom of deck) -->
    <DockBar label="Calendar controls">
      <div class="flex items-center justify-between w-full gap-3">
        <div class="flex items-center gap-2">
          <!-- View switcher capsule -->
          <div class="inline-flex items-center gap-1 p-1 bg-wash border border-line rounded-full shadow-2xs">
            <button
              type="button"
              class="px-3.5 py-1 rounded-full text-xs font-semibold transition-all cursor-pointer select-none whitespace-nowrap"
              :class="viewMode === 'grid' ? '!bg-ink !text-white shadow-xs font-bold' : 'text-muted hover:text-ink hover:bg-surface/60'"
              @click="viewMode = 'grid'"
            >
              Month
            </button>
            <button
              type="button"
              class="px-3.5 py-1 rounded-full text-xs font-semibold transition-all cursor-pointer select-none whitespace-nowrap"
              :class="viewMode === 'agenda' ? '!bg-ink !text-white shadow-xs font-bold' : 'text-muted hover:text-ink hover:bg-surface/60'"
              @click="viewMode = 'agenda'"
            >
              Agenda
            </button>
          </div>
          <span class="dock-sep" aria-hidden="true" />
          <span class="text-xs font-semibold text-muted tracking-wider uppercase font-mono">
            {{ posts?.length ?? 0 }} Posts
          </span>
        </div>
        <div class="flex items-center gap-2 ml-auto">
          <RouterLink class="btn btn-icon w-auto" to="/dashboard?tab=performance" title="Import metrics" aria-label="Import metrics">
            <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor"
              stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M8 2.5v7.5m0 0L5.2 7.2M8 10l2.8-2.8M3 13.5h10" />
            </svg>
          </RouterLink>
          <button
            type="button"
            class="btn btn-primary btn-icon w-auto"
            :title="t('planner.addTopic')"
            aria-label="New post"
            @click="() => goAdd()"
          >
            +
          </button>
        </div>
      </div>
    </DockBar>

    <div v-if="isPending" class="muted py-8 text-center" role="status">Loading calendar…</div>
    <div v-else-if="isError" class="card" role="alert">
      <p class="muted">Could not load calendar: {{ loadError?.message }}</p>
      <button type="button" class="btn" @click="() => refetch()">Retry</button>
    </div>
    <div
      v-if="moveError && !isPending && !isError"
      class="m-3 px-3.5 py-2 rounded-lg bg-rose-500/10 border border-rose-500/20 text-rose-700 text-xs font-medium"
      role="alert"
    >
      Could not reschedule: {{ moveError }}
    </div>

    <!-- VIEW 1: MONTH CALENDAR GRID FRAME -->
    <div v-else-if="viewMode === 'grid'" class="cal-frame">
      <!-- Days of Week Header -->
      <div class="cal-dow-grid">
        <div v-for="dow in DOW_HEADERS" :key="dow" class="cal-dow-cell">
          {{ dow }}
        </div>
      </div>

      <!-- Days Grid Cells -->
      <div
        class="cal-days-grid"
        :style="{ gridTemplateRows: `repeat(${rowCount}, minmax(0, 1fr))` }"
      >
        <div
          v-for="cell in monthCells"
          :key="cell.date"
          class="cal-day-cell"
          :class="{
            outside: !cell.isCurrentMonth,
            today: cell.isToday,
            'drop-target': dragOverDate === cell.date,
          }"
          @click="selectDay(cell.date)"
          @dragover.prevent="dragOverDate = cell.date"
          @dragleave="dragOverDate === cell.date && (dragOverDate = null)"
          @drop.prevent="dropOn(cell.date)"
        >
          <!-- Cell Header: Day Number -->
          <div class="flex items-center justify-between mb-1 flex-none">
            <span
              class="text-xs font-semibold select-none"
              :class="[
                cell.isToday
                  ? 'w-5 h-5 rounded-full bg-ink text-white flex items-center justify-center font-bold text-[12px] shadow-2xs'
                  : cell.isCurrentMonth ? 'text-ink pl-0.5' : 'text-muted/40 pl-0.5'
              ]"
            >
              {{ cell.dayNum }}
            </span>
          </div>

          <!-- List of posts inside this day cell -->
          <div class="flex flex-col gap-1 overflow-hidden flex-1 min-h-0">
            <button
              v-for="p in cell.posts.slice(0, 3)"
              :key="p.id"
              type="button"
              class="cal-chip flex-none"
              :class="{ dragging: draggingId === p.id }"
              :title="`${p.time || ''} · ${p.topic} (${p.status})`"
              :draggable="canWrite"
              @dragstart="onDragStart(p, $event)"
              @dragend="onDragEnd"
              @click.stop="openPost(p)"
            >
              <span class="cal-dot" :class="statusDotClass(p.status)" />
              <span v-if="p.time" class="cal-time">{{ p.time }}</span>
              <span class="cal-title">{{ p.topic || 'Untitled' }}</span>
            </button>
            <div v-if="cell.posts.length > 3" class="text-[12px] text-muted font-medium pl-1 truncate flex-none">
              +{{ cell.posts.length - 3 }} more
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- VIEW 2: AGENDA / TIMELINE SPLIT VIEW -->
    <div v-else class="smartcal" :class="{ split: isWide }">
      <!-- TODAY (left column) -->
      <section class="sc-today">
        <div class="sc-weekday">{{ weekday(todayISO) }}</div>
        <div class="sc-daterow">
          <div class="sc-bigdate">
            <span class="sc-dd">{{ dayNum(todayISO) }}</span>
            <span class="sc-sep">.</span>
            <span class="sc-dd">{{ String(parseISO(todayISO).getMonth() + 1).padStart(2, '0') }}</span>
            <span class="sc-mon">{{ monShort(todayISO) }}</span>
          </div>
          <div class="sc-times">
            <div v-for="p in todayPosts.slice(0, 3)" :key="p.id" class="sc-time">
              <strong>{{ fmtTime(p.time) }}</strong>
              <span class="muted">{{ p.platforms[0] || p.pillar || '—' }}</span>
            </div>
            <p v-if="!todayPosts.length" class="muted">Nothing planned</p>
          </div>
        </div>

        <div class="sc-taskshead">
          <strong>Today's tasks</strong>
          <span class="sc-pill">Reminders</span>
        </div>

        <div class="sc-tasks">
          <button
            v-for="p in todayPosts"
            :key="p.id"
            type="button"
            class="sc-task"
            @click="openPost(p)"
          >
            <span class="sc-task-title">{{ p.topic || 'Untitled' }}</span>
            <span class="sc-task-foot">
              <span>{{ fmtTime(p.time) }}</span>
              <span class="sc-min">{{ p.status }}</span>
              <span>{{ (p.platforms || []).join(' · ') }}</span>
            </span>
          </button>
          <p v-if="!todayPosts.length" class="muted">Nothing planned for today.</p>
        </div>
      </section>

      <!-- CALENDAR TIMELINE (right column) -->
      <section class="sc-cal">
        <div class="sc-month">
          <strong>Scheduled Days</strong>
        </div>

        <div
          v-for="d in days"
          :key="d.date"
          class="sc-day"
          :class="{ on: isOn(d.date) }"
          @click="selectDay(d.date)"
        >
          <div class="sc-day-left">
            <span class="sc-day-wd">{{ weekday(d.date) }}</span>
            <span class="sc-day-dd">{{ dayNum(d.date) }}</span>
            <span class="sc-day-mm">{{ monShort(d.date) }}</span>
          </div>
          <div class="sc-timeline">
            <div v-for="p in d.posts" :key="p.id" class="sc-slot">
              <span class="sc-hour">{{ fmtHour(p.time) }}</span>
              <button type="button" class="sc-event" @click.stop="openPost(p)">
                {{ p.topic || 'Untitled' }}
              </button>
            </div>
          </div>
        </div>
        <p v-if="isEmpty || !days.length" class="muted">No posts in {{ monthName(month) }} {{ year }}.</p>
      </section>
    </div>

    <!-- Post Quick View & Details Sheet -->
    <Drawer
      v-model="postSheetOpen"
      :side="isWide ? 'right' : 'bottom'"
      :width="'420px'"
      title="Scheduled Content"
    >
      <div v-if="selectedPost" class="p-1 flex flex-col gap-4 text-left">
        <div>
          <div class="flex items-center justify-between gap-2 mb-1.5">
            <span class="text-2xs font-bold uppercase tracking-wider text-muted">Topic</span>
            <StatusChip :status="selectedPost.status" />
          </div>
          <h3 class="text-lg font-bold text-ink leading-snug m-0">
            {{ selectedPost.topic || 'Untitled' }}
          </h3>
        </div>

        <div class="grid grid-cols-2 gap-3 p-3.5 rounded-xl bg-wash border border-line text-xs">
          <div>
            <span class="text-muted block text-2xs uppercase font-bold tracking-wider mb-0.5">Date & Time</span>
            <span class="font-bold text-ink font-mono">{{ selectedPost.date || 'No date' }} {{ selectedPost.time ? `· ${selectedPost.time}` : '' }}</span>
          </div>
          <div>
            <span class="text-muted block text-2xs uppercase font-bold tracking-wider mb-0.5">Format</span>
            <span class="font-bold text-ink">{{ selectedPost.format || 'Standard' }}</span>
          </div>
          <div v-if="selectedPost.pillar">
            <span class="text-muted block text-2xs uppercase font-bold tracking-wider mb-0.5">Content Pillar</span>
            <span class="font-semibold text-ink">{{ selectedPost.pillar }}</span>
          </div>
          <div v-if="selectedPost.platforms?.length">
            <span class="text-muted block text-2xs uppercase font-bold tracking-wider mb-0.5">Platforms</span>
            <div class="flex items-center gap-1.5 mt-0.5">
              <PlatformLogo v-for="pl in selectedPost.platforms" :key="pl" :name="pl" :size="14" />
            </div>
          </div>
        </div>

        <div v-if="selectedPost.hook" class="flex flex-col gap-1">
          <span class="text-2xs font-bold uppercase tracking-wider text-muted">Hook</span>
          <p class="text-xs text-ink bg-surface border border-line rounded-lg p-2.5 m-0 leading-relaxed italic">
            "{{ selectedPost.hook }}"
          </p>
        </div>

        <div v-if="selectedPost.caption" class="flex flex-col gap-1">
          <span class="text-2xs font-bold uppercase tracking-wider text-muted">Caption & Notes</span>
          <p class="text-xs text-ink bg-surface border border-line rounded-lg p-2.5 m-0 leading-relaxed whitespace-pre-wrap">
            {{ selectedPost.caption }}
          </p>
        </div>
      </div>

      <template #footer>
        <div class="flex items-center justify-between w-full gap-2">
          <button type="button" class="btn text-xs py-2 px-3.5 cursor-pointer" @click="postSheetOpen = false">
            Close
          </button>
          <button
            v-if="selectedPost"
            type="button"
            class="btn btn-primary text-xs py-2 px-4 font-semibold cursor-pointer shadow-xs inline-flex items-center gap-1.5"
            @click="goToPlanner(selectedPost)"
          >
            <span>Open in Full Planner</span>
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M5 12h14M12 5l7 7-7 7" />
            </svg>
          </button>
        </div>
      </template>
    </Drawer>
  </div>
</template>
