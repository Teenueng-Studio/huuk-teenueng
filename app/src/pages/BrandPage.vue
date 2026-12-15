<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import {
  useBrand, useBrandFonts, useDeleteFont, useSaveBrand, useUploadFont, useUploadBrandImage,
  usePermission,
} from '@/core/queries'
import { t } from '@/core/i18n'
import DockBar from '@/components/ui/DockBar.vue'
import type { Brand, FontAsset } from '@/mock/db'
import {
  base64ToBytes, checkImageBounds, fitWithin, imageDimensions,
  resizeToMaxSide, resizeUrlToMaxSide, IMAGE_MAX_SIDE,
} from '@/core/images'
import type { BrandImageKind } from '@/core/images'
import api from '@/api/index'

import BrandIdentityStep from '@/components/brand/BrandIdentityStep.vue'
import BrandVoiceStep from '@/components/brand/BrandVoiceStep.vue'
import BrandLogosStep from '@/components/brand/BrandLogosStep.vue'
import BrandPaletteStep from '@/components/brand/BrandPaletteStep.vue'
import BrandTypographyStep from '@/components/brand/BrandTypographyStep.vue'
import BrandMoodboardStep from '@/components/brand/BrandMoodboardStep.vue'
import BrandFinishedStep from '@/components/brand/BrandFinishedStep.vue'
import BrandPdfView from '@/components/brand/BrandPdfView.vue'
import BrandBgPopover from '@/components/brand/BrandBgPopover.vue'
import BrandBrainPanel from '@/components/brand/BrandBrainPanel.vue'

const { data: brand, isPending, isError, error: loadError, refetch } = useBrand()
const saveBrand = useSaveBrand()
const { can } = usePermission()
const canWrite = computed(() => can('brand.write'))
const props = withDefaults(defineProps<{ forceOnboarding?: boolean }>(), { forceOnboarding: false })
const route = useRoute()
const router = useRouter()
const onboarding = computed(() => props.forceOnboarding || route.query.onboarding === '1')

// ---- first-run brand onboarding wizard ----
const obStep = ref(0)
const obName = ref('')
const obFont = ref('')
const obPalette = ref(['', '', '', ''])
const obVoice = ref('')
const obError = ref('')
const obBusy = ref(false)
const obInitialized = ref(false)

const obStepTitle = computed(() => [
  'Brand Name',
  t('brand.cover'),
  t('brand.logos'),
  t('brand.typography'),
  t('brand.paletteLabel'),
  t('brand.stepVoice'),
][obStep.value] ?? '')

watch(
  [brand, onboarding],
  ([b, on]) => {
    if (!on) {
      obInitialized.value = false
      return
    }
    if (!b || obInitialized.value) return
    obInitialized.value = true
    obStep.value = 0
    obName.value = b.channel
    obFont.value = b.fonts[0] ?? ''
    obPalette.value = [0, 1, 2, 3].map((i) => b.palette[i] ?? '')
    obVoice.value = b.voice
    obError.value = ''
  },
  { immediate: true },
)

function obNext(): void {
  if (obBusy.value) return
  if (obStep.value === 0 && !obName.value.trim()) {
    obError.value = t('brand.onboardingNameRequired')
    return
  }
  if (obStep.value === 3 && !obFont.value) {
    obError.value = t('brand.onboardingFontRequired')
    return
  }
  if (obStep.value === 4 && !obPalette.value.some((color) => color.trim())) {
    obError.value = t('brand.onboardingPaletteRequired')
    return
  }
  if (obStep.value === 5 && !obVoice.value.trim()) {
    obError.value = t('brand.onboardingVoiceRequired')
    return
  }
  obError.value = ''
  if (obStep.value < 5) {
    obStep.value += 1
    return
  }
  void obFinish()
}

function obBack(): void {
  if (obBusy.value) return
  obError.value = ''
  if (obStep.value > 0) obStep.value -= 1
}

function obPickCover(event: Event): void {
  void onPickBgFile(event)
}

function obApplyCoverUrl(): void {
  void applyBgUrl()
}

async function obPickLogo(event: Event): Promise<void> {
  await pickLogo(0, event)
}

const onboardingFonts = [
  { value: 'serif', label: 'Serif' },
  { value: 'sans-serif', label: 'Sans-serif' },
  { value: 'monospace', label: 'Mono' },
] as const

async function obPickFont(event: Event): Promise<void> {
  const family = await importFonts(event)
  if (family) obFont.value = family
}

function obSetColor(index: number, event: Event): void {
  const next = [...obPalette.value]
  next[index] = (event.target as HTMLInputElement).value
  obPalette.value = next
}

function obSetHex(index: number, event: Event): void {
  const input = event.target as HTMLInputElement
  const raw = input.value.trim()
  const value = raw.startsWith('#') ? raw : `#${raw}`
  if (/^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(value)) {
    const normalized = value.length === 4
      ? `#${value[1]}${value[1]}${value[2]}${value[2]}${value[3]}${value[3]}`.toUpperCase()
      : value.toUpperCase()
    const next = [...obPalette.value]
    next[index] = normalized
    obPalette.value = next
  } else {
    input.value = obPalette.value[index] || ''
  }
}

async function obFinish(): Promise<void> {
  if (obBusy.value || !brand.value || !canWrite.value) return
  if (!obName.value.trim()) {
    obStep.value = 0
    obError.value = t('brand.onboardingNameRequired')
    return
  }
  if (!obPalette.value.some((color) => color.trim())) {
    obStep.value = 4
    obError.value = t('brand.onboardingPaletteRequired')
    return
  }
  if (!obVoice.value.trim()) {
    obStep.value = 5
    obError.value = t('brand.onboardingVoiceRequired')
    return
  }
  obBusy.value = true
  obError.value = ''
  try {
    const patch: Partial<Brand> = {
      channel: obName.value.trim(),
      palette: obPalette.value.filter(Boolean),
      voice: obVoice.value,
    }
    if (obFont.value) patch.fonts = [obFont.value]
    await saveBrand.mutateAsync(patch)
    await router.replace('/dashboard')
  } catch (e) {
    obError.value = e instanceof Error ? e.message : String(e)
  } finally {
    obBusy.value = false
  }
}
const doDraft = ref('')
const dontDraft = ref('')
const paletteDraft = ref<string[]>(['', '', '', ''])

// Palette slots with the role they play and where the color shows up.
const PALETTE_SLOTS = ['1', '2', '3', '4'] as const
const PALETTE_ROLES: Record<(typeof PALETTE_SLOTS)[number], string> = {
  '1': 'brand.palettePrimary',
  '2': 'brand.paletteSecondary',
  '3': 'brand.paletteTertiary',
  '4': 'brand.paletteSupporting',
}
const PALETTE_USAGE: Record<(typeof PALETTE_SLOTS)[number], string> = {
  '1': 'brand.paletteUsagePrimary',
  '2': 'brand.paletteUsageSecond',
  '3': 'brand.paletteUsageThird',
  '4': 'brand.paletteUsageFourth',
}
const moodboardDraft = ref('')

// The Style tab is not editable any more, but the printable brand book still
// shows the stored/default style tokens.
const pdfStyle = computed(() => ({
  radius: brand.value?.radius ?? 12,
  fillOpacity: brand.value?.fillOpacity ?? 100,
  strokeWidth: brand.value?.strokeWidth ?? 0,
  shadow: brand.value?.shadow ?? 'soft',
}))

// ---- step wizard (minimal card flow, reference layout) ----
const STEPS = [
  { key: 'identity', title: 'brand.stepIdentity' },
  { key: 'voice', title: 'brand.stepVoice' },
  { key: 'logos', title: 'brand.logos' },
  { key: 'palette', title: 'brand.paletteLabel' },
  { key: 'type', title: 'brand.typography' },
  { key: 'mood', title: 'brand.moodboard' },
] as const
const step = ref(0)
const finished = ref(false)
const bookTabs = ref<HTMLElement | null>(null)

/** Keep the active chapter chip visible on phones, where the tab row is a
 * horizontal scroller narrower than the six chapters. */
function revealActiveChapter(): void {
  const nav = bookTabs.value
  if (!nav) return
  const active = nav.querySelector<HTMLElement>('.brand-book-tab.active')
  if (!active) return
  const navRect = nav.getBoundingClientRect()
  const tabRect = active.getBoundingClientRect()
  const target = nav.scrollLeft + tabRect.left - navRect.left - (nav.clientWidth - tabRect.width) / 2
  nav.scrollTo({ left: Math.max(0, target), behavior: 'smooth' })
}

watch([step, finished], ([, done]) => {
  if (done) return
  void nextTick(revealActiveChapter)
})

function restartStep(): void {
  finished.value = false
  step.value = 0
}

// ---- Brand Card Background Customization (Desktop & Mobile Independent) ----
// The cover lives in the workspace brand record, not localStorage, so every
// browser signed into the account sees the same desktop/mobile cover.
const customBgDesktop = ref('')
const customBgMobile = ref('')

// Older builds cached the demo cover in localStorage. Remove those keys once;
// the workspace brand is the only source of truth now.
try {
  if (typeof window !== 'undefined') {
    for (let i = localStorage.length - 1; i >= 0; i -= 1) {
      const key = localStorage.key(i) ?? ''
      if (key.startsWith('huuk_brand_bg')) localStorage.removeItem(key)
    }
  }
} catch {
  // storage can be unavailable in private mode; nothing to migrate
}

const activeBrandBg = computed(() => customBgDesktop.value || customBgMobile.value || '')

const bgTargetDevice = ref<'desktop' | 'mobile'>('desktop')
const currentActiveBg = computed(() =>
  bgTargetDevice.value === 'desktop' ? customBgDesktop.value : customBgMobile.value,
)

const hasCustomBg = computed(() => Boolean(customBgDesktop.value || customBgMobile.value))
const coverTargetValue = computed(() =>
  bgTargetDevice.value === 'desktop' ? customBgDesktop.value : customBgMobile.value,
)
const coverAspect = computed(() => (bgTargetDevice.value === 'desktop' ? '16 / 9' : '9 / 16'))

const customBgStyle = computed(() => {
  const d = customBgDesktop.value || customBgMobile.value
  const m = customBgMobile.value || customBgDesktop.value
  if (!d && !m) return {}
  return {
    '--brand-bg-desktop': d ? `url("${d}")` : 'none',
    '--brand-bg-mobile': m ? `url("${m}")` : 'none',
  } as Record<string, string>
})

const bgMenuOpen = ref(false)
const bgUrlDraft = ref('')
const bgToolRef = ref<HTMLElement | null>(null)

const COVER_SIZE = {
  desktop: { width: 1600, height: 900 },
  mobile: { width: 1080, height: 1920 },
} as const

function loadImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image()
    image.onload = () => resolve(image)
    image.onerror = () => reject(new Error('could not read that image'))
    image.src = src
  })
}

/** Crop a picked cover to the exact card ratio before uploading it. */
async function cropCover(file: File, device: 'desktop' | 'mobile'): Promise<string> {
  const source = await readFile(file)
  const image = await loadImage(source)
  const { width: targetW, height: targetH } = COVER_SIZE[device]
  const targetRatio = targetW / targetH
  const sourceRatio = image.naturalWidth / image.naturalHeight
  let sx = 0
  let sy = 0
  let sw = image.naturalWidth
  let sh = image.naturalHeight
  if (sourceRatio > targetRatio) {
    sw = Math.round(image.naturalHeight * targetRatio)
    sx = Math.round((image.naturalWidth - sw) / 2)
  } else {
    sh = Math.round(image.naturalWidth / targetRatio)
    sy = Math.round((image.naturalHeight - sh) / 2)
  }
  const canvas = document.createElement('canvas')
  canvas.width = targetW
  canvas.height = targetH
  const ctx = canvas.getContext('2d')
  if (!ctx) return source
  ctx.fillStyle = '#ffffff'
  ctx.fillRect(0, 0, targetW, targetH)
  ctx.imageSmoothingEnabled = true
  ctx.imageSmoothingQuality = 'high'
  ctx.drawImage(image, sx, sy, sw, sh, 0, 0, targetW, targetH)
  return canvas.toDataURL('image/jpeg', 0.88)
}

async function saveCover(device: 'desktop' | 'mobile', url: string): Promise<void> {
  try {
    await saveBrand.mutateAsync(device === 'desktop' ? { coverDesktop: url } : { coverMobile: url })
    if (device === 'desktop') customBgDesktop.value = url
    else customBgMobile.value = url
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  }
}

async function onPickBgFile(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file) return
  const device = bgTargetDevice.value
  let result: string
  try {
    result = await cropCover(file, device)
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
    return
  }
  try {
    const { url } = await uploadImage.mutateAsync({
      name: `cover-${device}.jpg`,
      // The API expects raw base64; cropCover returns a data URL.
      data: result.replace(/^data:[^,]+,/, ''),
      kind: 'cover',
    })
    await saveCover(device, url)
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  }
}

async function applyBgUrl(urlVal?: string): Promise<void> {
  const url = (typeof urlVal === 'string' ? urlVal : bgUrlDraft.value).trim()
  if (!url) return
  if (!url.startsWith('https://') && !url.startsWith('/api/brand/images/')) {
    imageError.value = 'Use an https image URL or upload a cover file.'
    return
  }
  await saveCover(bgTargetDevice.value, url)
  bgUrlDraft.value = ''
}

async function clearBg(): Promise<void> {
  await saveCover(bgTargetDevice.value, '')
  bgUrlDraft.value = ''
}

function onGlobalClick(e: MouseEvent): void {
  const target = e.target as Node
  if (bgMenuOpen.value && bgToolRef.value && !bgToolRef.value.contains(target)) {
    bgMenuOpen.value = false
  }
}

function exportPdf(): void {
  if (typeof window !== 'undefined') {
    window.print()
  }
}

onMounted(() => {
  if (typeof window !== 'undefined') {
    window.addEventListener('click', onGlobalClick)
  }
})

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('click', onGlobalClick)
  }
})

const copiedSlot = ref('')

/** Black or white text, whichever stays readable on this swatch. */
function readableOn(color: string): string {
  const hex = color.trim().replace('#', '')
  const full = hex.length === 3 ? hex.split('').map((c) => c + c).join('') : hex
  if (!/^[0-9a-fA-F]{6}$/.test(full)) return 'var(--ink)'
  const value = parseInt(full, 16)
  const [r, g, b] = [(value >> 16) & 255, (value >> 8) & 255, value & 255].map((channel) => {
    const s = channel / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.45 ? '#171717' : '#ffffff'
}

function hexToRgb(hex: string): string {
  const clean = (hex || '').replace('#', '').trim()
  if (!clean) return 'rgb(0, 0, 0)'
  const full = clean.length === 3 ? clean.split('').map((c) => c + c).join('') : clean
  if (!/^[0-9a-fA-F]{6}$/.test(full)) return 'rgb(0, 0, 0)'
  const val = parseInt(full, 16)
  const r = (val >> 16) & 255
  const g = (val >> 8) & 255
  const b = val & 255
  return `rgb(${r}, ${g}, ${b})`
}

function brandInitials(name?: string): string {
  if (!name) return 'BK'
  const parts = name.trim().split(/\s+/)
  if (parts.length >= 2) {
    return (parts[0][0] + parts[1][0]).toUpperCase()
  }
  return name.slice(0, 2).toUpperCase()
}

async function copyHex(slot: string): Promise<void> {
  const value = paletteDraft.value[Number(slot) - 1] || ''
  if (!value) return
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(value)
    } else {
      const area = document.createElement('textarea')
      area.value = value
      document.body.appendChild(area)
      area.select()
      document.execCommand('copy')
      area.remove()
    }
    copiedSlot.value = slot
    window.setTimeout(() => {
      if (copiedSlot.value === slot) copiedSlot.value = ''
    }, 1600)
  } catch {
    // clipboard unavailable — the hex field still allows a manual copy
  }
}
const fontError = ref('')
const uploading = ref(false)
const imageError = ref('')
const imageNotice = ref('')
const uploadingSlot = ref('')

// Logo slots and the moodboard are image URLs stored in the brand kit; images
// are uploaded to the server (or pasted as https URLs).
const uploadImage = useUploadBrandImage()
const LOGO_LABELS = {
  0: 'brand.logoMain',
  1: 'brand.logoSecondary',
  2: 'brand.logoSocial',
} as Record<number, string>

const logoSlots = computed(() => {
  const rows = brand.value?.logos ?? []
  return [0, 1, 2].map((i) => ({ index: i, url: rows[i] ?? '' }))
})
const moodboard = computed(() => brand.value?.moodboard ?? [])

async function saveLogos(logos: string[]): Promise<void> {
  try {
    await saveBrand.mutateAsync({ logos })
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  }
}

async function saveMoodboard(moodboardList: string[]): Promise<void> {
  try {
    await saveBrand.mutateAsync({ moodboard: moodboardList })
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  }
}

/**
 * Uploads a picked file. Oversized images are downscaled to the 500 px cap
 * automatically (so nobody has to pre-resize a logo); the server still
 * enforces the hard bounds as a safety net.
 */
async function storeImage(kind: BrandImageKind, file: File): Promise<string> {
  const original = (await readFile(file)).split(',')[1] ?? ''
  const size = imageDimensions(base64ToBytes(original))
  if (!size) throw new Error(t('brand.imageUnreadable'))

  let data = original
  let name = file.name
  let resized = false
  const plan = fitWithin(size.width, size.height, IMAGE_MAX_SIDE)
  if (plan.needed) {
    const out = await resizeToMaxSide(file, file.name, IMAGE_MAX_SIDE)
    data = out.data
    name = out.name
    resized = out.resized
    if (!resized) {
      // No canvas support: fall back to the server's verdict.
      const boundsError = checkImageBounds(kind, size.width, size.height)
      if (boundsError) throw new Error(boundsError)
    }
  }

  const after = imageDimensions(base64ToBytes(data)) ?? size
  const boundsError = checkImageBounds(kind, after.width, after.height)
  if (boundsError) throw new Error(boundsError)
  const { url } = await uploadImage.mutateAsync({ name, data, kind })
  if (resized) imageNotice.value = t('brand.imageResized', { size: `${after.width}×${after.height}` })
  return url
}

/** "Fix size" for images stored before the cap: re-encode and replace them. */
async function fixStoredImage(kind: BrandImageKind, url: string): Promise<void> {
  if (!canWrite.value || !url.startsWith('/api/brand/images/')) return
  imageError.value = ''
  imageNotice.value = ''
  uploadingSlot.value = `fix-${url}`
  try {
    const out = await resizeUrlToMaxSide(url, IMAGE_MAX_SIDE)
    if (!out.resized) {
      imageNotice.value = t('brand.imageWithinBounds')
      return
    }
    const uploaded = await uploadImage.mutateAsync({ name: out.name, data: out.data, kind })
    if (kind === 'logo') {
      const next = [0, 1, 2].map((i) => logoSlots.value[i]?.url ?? '')
      const index = next.findIndex((u) => u === url)
      if (index >= 0) next[index] = uploaded.url
      await saveLogos(next)
    } else {
      await saveMoodboard(moodboard.value.map((u) => (u === url ? uploaded.url : u)))
    }
    // The oversized original is no longer referenced.
    const oldName = url.split('/').pop() ?? ''
    if (oldName) await api.deleteBrandImage(oldName).catch(() => undefined)
    imageNotice.value = t('brand.imageResized', {
      size: `${uploaded.width}×${uploaded.height}`,
    })
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  } finally {
    uploadingSlot.value = ''
  }
}

/** True when a stored upload is larger than the cap (checked on render). */
const oversized = ref<Record<string, boolean>>({})
function noteRenderedSize(url: string, event: Event): void {
  if (!url.startsWith('/api/brand/images/')) return
  const img = event.target as HTMLImageElement
  const over = fitWithin(img.naturalWidth, img.naturalHeight, IMAGE_MAX_SIDE).needed
  if (over !== oversized.value[url]) oversized.value = { ...oversized.value, [url]: over }
}

async function pickLogo(index: number, event: Event): Promise<void> {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file || !canWrite.value) return
  imageError.value = ''
  uploadingSlot.value = `logo-${index}`
  try {
    const url = await storeImage('logo', file)
    const next = [0, 1, 2].map((i) => logoSlots.value[i]?.url ?? '')
    next[index] = url
    await saveLogos(next)
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  } finally {
    uploadingSlot.value = ''
  }
}

async function setLogoUrl(index: number, event: Event): Promise<void> {
  const value = (event.target as HTMLInputElement).value.trim()
  if (!canWrite.value) return
  imageError.value = ''
  const next = [0, 1, 2].map((i) => logoSlots.value[i]?.url ?? '')
  next[index] = value
  await saveLogos(next)
}

async function clearLogo(index: number): Promise<void> {
  if (!canWrite.value) return
  const next = [0, 1, 2].map((i) => logoSlots.value[i]?.url ?? '')
  next[index] = ''
  await saveLogos(next)
}

async function addMoodboard(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement
  const files = Array.from(input.files ?? [])
  input.value = ''
  if (!files.length || !canWrite.value) return
  imageError.value = ''
  uploadingSlot.value = 'moodboard'
  try {
    const urls: string[] = []
    for (const file of files) urls.push(await storeImage('moodboard', file))
    await saveMoodboard([...moodboard.value, ...urls].slice(0, 12))
  } catch (e) {
    imageError.value = e instanceof Error ? e.message : String(e)
  } finally {
    uploadingSlot.value = ''
  }
}

async function addMoodboardUrl(): Promise<void> {
  const value = moodboardDraft.value.trim()
  if (!canWrite.value || !value) return
  imageError.value = ''
  moodboardDraft.value = ''
  await saveMoodboard([...moodboard.value, value].slice(0, 12))
}

async function removeMoodboard(index: number): Promise<void> {
  if (!canWrite.value) return
  await saveMoodboard(moodboard.value.filter((_, i) => i !== index))
}

// Keep the brand page and first-run onboarding on the same short list.
// Uploaded fonts are listed separately, so the built-in list stays at three
// generic families plus the Import font action.
const suggestedFonts = onboardingFonts

const { data: fontAssets } = useBrandFonts()
const uploadFont = useUploadFont()
const deleteFont = useDeleteFont()
const importedFonts = computed<FontAsset[]>(() => fontAssets.value ?? [])

watch(
  brand,
  (b) => {
    if (!b) return
    paletteDraft.value = [0, 1, 2, 3].map((i) => b.palette[i] ?? '')
    customBgDesktop.value = b.coverDesktop ?? ''
    customBgMobile.value = b.coverMobile ?? ''
  },
  { immediate: true },
)
const busy = computed(() => saveBrand.isPending.value)
const writeError = computed(() => {
  const e = saveBrand.error.value
  return e ? (e instanceof Error ? e.message : String(e)) : ''
})

async function save(key: 'channel' | 'positioning' | 'slogan' | 'audience' | 'voice', e: Event): Promise<void> {
  if (!canWrite.value || busy.value) return
  try {
    await saveBrand.mutateAsync({ [key]: (e.target as HTMLInputElement).value })
  } catch {
    // error surfaced through writeError
  }
}

async function savePalette(): Promise<void> {
  if (!canWrite.value || busy.value || !brand.value) return
  const palette = paletteDraft.value.map((c) => c.trim()).filter(Boolean)
  try {
    await saveBrand.mutateAsync({ palette })
  } catch {
    // error surfaced through writeError
  }
}

async function selectFont(family: string): Promise<void> {
  if (!canWrite.value || busy.value || brand.value?.fonts[0] === family) return
  fontError.value = ''
  try {
    await saveBrand.mutateAsync({ fonts: [family] })
  } catch (e) {
    fontError.value = e instanceof Error ? e.message : String(e)
  }
}

function readFile(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result ?? ''))
    reader.onerror = () => reject(new Error('could not read the file'))
    reader.readAsDataURL(file)
  })
}

async function importFonts(event: Event): Promise<string | null> {
  const input = event.target as HTMLInputElement
  const files = Array.from(input.files ?? [])
  input.value = ''
  if (!files.length || !canWrite.value) return null
  fontError.value = ''
  uploading.value = true
  try {
    let last: string | null = null
    for (const file of files) {
      const base64 = (await readFile(file)).split(',')[1] ?? ''
      const list = await uploadFont.mutateAsync({ name: file.name, data: base64 })
      const family = list.find((f) => f.family && f.name.toLowerCase().startsWith(file.name.replace(/\.[^.]+$/, '').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '')))?.family
      last = family ?? list[list.length - 1]?.family ?? last
    }
    if (last) await selectFont(last)
    return last
  } catch (e) {
    fontError.value = e instanceof Error ? e.message : String(e)
    return null
  } finally {
    uploading.value = false
  }
}

async function removeFont(asset: FontAsset): Promise<void> {
  if (!canWrite.value) return
  if (typeof window !== 'undefined' && !window.confirm(`${t('brand.fontDelete')}: ${asset.family}?`)) return
  fontError.value = ''
  try {
    await deleteFont.mutateAsync(asset.name)
    if (brand.value?.fonts[0] === asset.family) await saveBrand.mutateAsync({ fonts: [] })
  } catch (e) {
    fontError.value = e instanceof Error ? e.message : String(e)
  }
}

async function addDo(val?: string): Promise<void> {
  const value = (typeof val === 'string' ? val : doDraft.value).trim()
  if (!canWrite.value || !brand.value || !value || busy.value) return
  try {
    await saveBrand.mutateAsync({ dos: [...brand.value.dos, value] })
    doDraft.value = ''
  } catch {
    // keep the draft so nothing typed is lost
  }
}

async function removeDo(index: number): Promise<void> {
  if (!canWrite.value || !brand.value || busy.value) return
  const next = [...brand.value.dos]
  next.splice(index, 1)
  await saveBrand.mutateAsync({ dos: next })
}

async function addDont(val?: string): Promise<void> {
  const value = (typeof val === 'string' ? val : dontDraft.value).trim()
  if (!canWrite.value || !brand.value || !value || busy.value) return
  try {
    await saveBrand.mutateAsync({ donts: [...brand.value.donts, value] })
    dontDraft.value = ''
  } catch {
    // keep the draft so nothing typed is lost
  }
}

async function removeDont(index: number): Promise<void> {
  if (!canWrite.value || !brand.value || busy.value) return
  const next = [...brand.value.donts]
  next.splice(index, 1)
  await saveBrand.mutateAsync({ donts: next })
}
</script>

<template>
  <div class="brandpage" :class="{ 'has-custom-bg': hasCustomBg && step === 0, 'onboarding-mode': onboarding }" :style="customBgStyle">

    <div v-if="onboarding && (isPending || isError || !brand)" class="brand-onboarding-overlay">
      <div class="brand-onboarding-card">
        <header class="brand-onboarding-head">
          <h2>Brand setup</h2>
          <img src="/huuk-wordmark.svg" alt="Huuk" class="brand-onboarding-mark-img" />
        </header>
        <div class="brand-onboarding-body">
          <p class="brand-onboarding-hint">
            {{ isError ? 'Could not load the brand setup.' : 'Preparing your brand setup…' }}
          </p>
          <p v-if="isError" class="autherr">{{ loadError?.message }}</p>
        </div>
        <footer class="brand-onboarding-foot">
          <span />
          <button type="button" class="btn btn-primary w-auto" @click="() => refetch()">
            {{ t('common.tryAgain') }}
          </button>
        </footer>
      </div>
    </div>
    <div v-else-if="isPending" class="muted">Loading brand kit…</div>
    <div v-else-if="isError" class="card">
      <p class="muted">Could not load the brand kit: {{ loadError?.message }}</p>
      <button class="btn" @click="() => refetch()">Try again</button>
    </div>
    <template v-else-if="brand">
      <!-- First-run guided setup: ask for the brand basics before the full kit. -->
      <div v-if="onboarding" class="brand-onboarding-overlay" role="dialog" aria-modal="true" aria-labelledby="brand-onboarding-title">
        <div class="brand-onboarding-stack">
          <p class="brand-onboarding-progress">{{ t('brand.onboardingStep', { n: obStep + 1, total: 6 }) }}</p>
          <div class="brand-onboarding-card">
          <header class="brand-onboarding-head">
            <h2 id="brand-onboarding-title">{{ obStepTitle }}</h2>
            <img src="/huuk-wordmark.svg" alt="Huuk" class="brand-onboarding-mark-img" />
          </header>

          <div class="brand-onboarding-body">
            <template v-if="obStep === 0">
              <p class="brand-onboarding-hint">{{ t('brand.onboardingNameHint') }}</p>
              <input id="onboarding-brand-name" v-model="obName" class="field" maxlength="80" autofocus
                :placeholder="t('brand.channelPlaceholder')" @keydown.enter.prevent="obNext" />
            </template>

            <template v-else-if="obStep === 1">
              <p class="brand-onboarding-hint">{{ t('brand.coverHint') }}</p>
              <div class="bg-device-toggle brand-cover-toggle">
                <button type="button" class="bg-device-btn" :class="{ active: bgTargetDevice === 'desktop' }"
                  @click="bgTargetDevice = 'desktop'">Desktop · 16:9</button>
                <button type="button" class="bg-device-btn" :class="{ active: bgTargetDevice === 'mobile' }"
                  @click="bgTargetDevice = 'mobile'">Mobile · 9:16</button>
              </div>
              <div class="brand-onboarding-cover" :class="{ 'is-mobile': bgTargetDevice === 'mobile' }"
                :style="{
                  backgroundImage: coverTargetValue ? `url(${coverTargetValue})` : undefined,
                  aspectRatio: coverAspect,
                }">
                <span v-if="!coverTargetValue">{{ t('brand.coverEmpty') }}</span>
              </div>
              <p class="brand-onboarding-hint brand-cover-ratio-hint">
                Uploaded images are cropped to the selected ratio: 16:9 desktop, 9:16 mobile.
              </p>
              <div class="brand-onboarding-row">
                <label class="btn w-auto brand-onboarding-upload">
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
                    <polyline points="17 8 12 3 7 8" />
                    <line x1="12" x2="12" y1="3" y2="15" />
                  </svg>
                  <span>{{ t('brand.chooseComputer') }}</span>
                  <input type="file" accept="image/*" hidden @change="obPickCover" />
                </label>
                <span v-if="coverTargetValue" class="brand-onboarding-muted">{{ t('brand.coverReady') }}</span>
              </div>
              <div class="brand-onboarding-row">
                <input v-model="bgUrlDraft" class="field" :placeholder="bgTargetDevice === 'mobile' ? 'or paste a 9:16 image URL' : 'or paste a 16:9 image URL'" @keydown.enter.prevent="obApplyCoverUrl" />
                <button type="button" class="btn w-auto brand-onboarding-linkbtn" :disabled="!bgUrlDraft.trim()" @click="obApplyCoverUrl">{{ t('common.add') }}</button>
              </div>
            </template>

            <template v-else-if="obStep === 2">
              <p class="brand-onboarding-hint">{{ t('brand.logoHint') }}</p>
              <div class="brand-onboarding-logo">
                <img v-if="logoSlots[0]?.url" :src="logoSlots[0].url" alt="" />
                <span v-else>{{ t('brand.logoEmpty') }}</span>
              </div>
              <label class="btn w-auto brand-onboarding-upload">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
                  <polyline points="17 8 12 3 7 8" />
                  <line x1="12" x2="12" y1="3" y2="15" />
                </svg>
                <span>{{ t('brand.chooseComputer') }}</span>
                <input type="file" accept="image/*" hidden @change="obPickLogo" />
              </label>
            </template>

            <template v-else-if="obStep === 3">
              <p class="brand-onboarding-hint">{{ t('brand.pickFontHint') }}</p>
              <div class="brand-onboarding-fonts">
                <button v-for="font in onboardingFonts" :key="font.value" type="button"
                  class="brand-onboarding-font" :class="{ active: obFont === font.value }"
                  :style="{ fontFamily: font.value }" @click="obFont = font.value">
                  <span>Aa Bb 123</span>
                  <strong>{{ font.label }}</strong>
                </button>
              </div>
              <label class="btn w-auto brand-onboarding-upload brand-onboarding-font-upload">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
                  <polyline points="17 8 12 3 7 8" />
                  <line x1="12" x2="12" y1="3" y2="15" />
                </svg>
                <span>{{ uploading ? t('brand.imageUploading') : 'Upload font' }}</span>
                <input type="file" accept=".woff,.woff2,.ttf,.otf" hidden @change="obPickFont" />
              </label>
              <p v-if="obFont && !onboardingFonts.some((font) => font.value === obFont)" class="brand-onboarding-muted">
                Selected: {{ obFont }}
              </p>
            </template>

            <template v-else-if="obStep === 4">
              <p class="brand-onboarding-hint">{{ t('brand.colorsHint') }}</p>
              <div class="brand-onboarding-colors">
                <label v-for="(_, i) in obPalette" :key="i" class="brand-onboarding-color">
                  <input type="color" :value="obPalette[i] || '#ffffff'" @input="(e) => obSetColor(i, e)" />
                  <input class="brand-onboarding-hex" type="text" :value="obPalette[i] || ''"
                    placeholder="#RRGGBB" spellcheck="false" @change="(e) => obSetHex(i, e)" @keydown.enter.prevent="(e) => obSetHex(i, e)" />
                </label>
              </div>
            </template>

            <template v-else>
              <p class="brand-onboarding-hint">{{ t('brand.voiceHint') }}</p>
              <textarea id="onboarding-brand-voice" v-model="obVoice" class="field" rows="5"
                :placeholder="t('brand.voicePlaceholder')"></textarea>
            </template>

            <p v-if="obError" class="autherr" role="alert">{{ obError }}</p>
            <p v-if="fontError" class="autherr" role="alert">{{ fontError }}</p>
            <p v-if="imageError" class="autherr" role="alert">{{ imageError }}</p>
          </div>

          <footer class="brand-onboarding-foot">
            <button type="button" class="btn w-auto" :disabled="obStep === 0 || obBusy" @click="obBack">
              {{ t('brand.onboardingBack') }}
            </button>
            <button type="button" class="btn btn-primary w-auto" :disabled="obBusy" @click="obNext">
              {{ obBusy ? t('common.loading') : (obStep === 5 ? t('brand.onboardingFinish') : t('brand.onboardingContinue')) }}
            </button>
          </footer>
          </div>
        </div>
      </div>

      <p v-if="writeError" class="autherr" role="alert">{{ writeError }}</p>

      <BrandBrainPanel />

      <!-- 0 · identity -->
      <BrandIdentityStep
        v-show="step === 0 && !finished"
        :brand="brand"
        :can-write="canWrite"
        :busy="busy"
        @save="save"
      />

      <!-- 1 · voice -->
      <BrandVoiceStep
        v-show="step === 1 && !finished"
        :brand="brand"
        :can-write="canWrite"
        :busy="busy"
        :has-custom-bg="hasCustomBg && step === 0"
        @save="save"
        @add-do="addDo"
        @remove-do="removeDo"
        @add-dont="addDont"
        @remove-dont="removeDont"
      />

      <!-- 2 · logos -->
      <BrandLogosStep
        v-show="step === 2 && !finished"
        :logo-slots="logoSlots"
        :can-write="canWrite"
        :busy="busy"
        :uploading-slot="uploadingSlot"
        :oversized="oversized"
        :logo-labels="LOGO_LABELS"
        @note-rendered-size="noteRenderedSize"
        @clear-logo="clearLogo"
        @pick-logo="pickLogo"
        @set-logo-url="setLogoUrl"
        @fix-stored-image="fixStoredImage"
      />

      <!-- 3 · palette -->
      <BrandPaletteStep
        v-show="step === 3 && !finished"
        :palette-draft="paletteDraft"
        :can-write="canWrite"
        :busy="busy"
        :copied-slot="copiedSlot"
        :readable-on="readableOn"
        :palette-slots="PALETTE_SLOTS"
        :palette-roles="PALETTE_ROLES"
        :palette-usage="PALETTE_USAGE"
        @update-slot="(i, val) => { paletteDraft[i] = val }"
        @save-palette="savePalette"
        @copy-hex="copyHex"
      />

      <!-- 4 · typography -->
      <BrandTypographyStep
        v-show="step === 4 && !finished"
        :brand="brand"
        :can-write="canWrite"
        :imported-fonts="importedFonts"
        :suggested-fonts="suggestedFonts"
        :uploading="uploading"
        :font-error="fontError"
        @select-font="selectFont"
        @remove-font="removeFont"
        @import-fonts="importFonts"
      />

      <!-- 5 · moodboard -->
      <BrandMoodboardStep
        v-show="step === 5 && !finished"
        :moodboard="moodboard"
        :can-write="canWrite"
        :uploading-slot="uploadingSlot"
        :oversized="oversized"
        :moodboard-draft="moodboardDraft"
        :image-notice="imageNotice"
        :image-error="imageError"
        @update:moodboard-draft="(val) => { moodboardDraft = val }"
        @note-rendered-size="noteRenderedSize"
        @remove-moodboard="removeMoodboard"
        @add-moodboard="addMoodboard"
        @add-moodboard-url="addMoodboardUrl"
        @fix-stored-image="fixStoredImage"
      />

      <!-- Finished State -->
      <BrandFinishedStep
        v-show="finished"
        :brand="brand"
        @export-pdf="exportPdf"
        @restart-step="restartStep"
      />

      <!-- Printable brand guideline slides -->
      <BrandPdfView
        :brand="brand"
        :active-brand-bg="activeBrandBg"
        :custom-bg-style="customBgStyle"
        :logo-slots="logoSlots"
        :palette-draft="paletteDraft"
        :style-draft="pdfStyle"
        :moodboard="moodboard"
        :logo-labels="LOGO_LABELS"
        :palette-slots="PALETTE_SLOTS"
        :palette-roles="PALETTE_ROLES"
        :palette-usage="PALETTE_USAGE"
        :readable-on="readableOn"
        :hex-to-rgb="hexToRgb"
        :brand-initials="brandInitials"
      />

      <DockBar label="Brand steps">
        <div class="brand-dock-row">
          <!-- Chapter Navigation Tabs/Buttons -->
          <nav ref="bookTabs" class="brand-book-tabs" role="tablist" aria-label="Brand chapters">
            <button
              v-for="(s, i) in STEPS"
              :key="s.key"
              type="button"
              role="tab"
              :aria-selected="step === i && !finished"
              class="brand-book-tab w-auto"
              :class="{ active: step === i && !finished }"
              :title="`${i + 1}. ${t(s.title)}`"
              @click="step = i; finished = false"
            >
              <span class="tab-label">{{ t(s.title) }}</span>
            </button>
          </nav>

          <!-- Tools (Background + PDF) placed on the right -->
          <div class="brand-dock-tools">
            <div ref="bgToolRef" class="brand-bg-tool">
              <button
                type="button"
                class="btn-tool w-auto"
                :class="{ active: bgMenuOpen || hasCustomBg }"
                title="Edit background image for Desktop & Mobile"
                aria-label="Edit background image"
                @click.stop="bgMenuOpen = !bgMenuOpen"
              >
                <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <rect width="18" height="18" x="3" y="3" rx="2" ry="2" />
                  <circle cx="9" cy="9" r="2" />
                  <path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" />
                </svg>
                <span class="tool-label">Background</span>
                <span v-if="hasCustomBg" class="custom-badge" title="Custom background active">●</span>
                <svg class="chevron-arrow" width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <path d="m6 9 6 6 6-6" />
                </svg>
              </button>

              <BrandBgPopover
                :is-open="bgMenuOpen"
                :bg-target-device="bgTargetDevice"
                :custom-bg-desktop="customBgDesktop"
                :custom-bg-mobile="customBgMobile"
                :current-active-bg="currentActiveBg"
                @close="bgMenuOpen = false"
                @set-target-device="(d) => { bgTargetDevice = d }"
                @pick-bg-file="onPickBgFile"
                @clear-bg="clearBg"
                @apply-bg-url="applyBgUrl"
              />
            </div>

            <!-- Export to PDF button -->
            <button
              type="button"
              class="btn-tool btn-pdf w-auto"
              title="Export Brand Guideline Book to PDF"
              aria-label="Export Brand Guideline Book to PDF"
              @click="exportPdf"
            >
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" />
                <path d="M14 2v4a2 2 0 0 0 2 2h4" />
                <path d="M10 9H8" />
                <path d="M16 13H8" />
                <path d="M16 17H8" />
              </svg>
              <span class="tool-label">Export PDF</span>
            </button>
          </div>
        </div>
      </DockBar>
    </template>
  </div>
</template>
