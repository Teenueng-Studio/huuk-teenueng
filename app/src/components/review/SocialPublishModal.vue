<script setup lang="ts">
// Publish the current content to a connected social channel.
// Facebook and Instagram share the Meta Page connection; Threads, X and TikTok
// connect per workspace through Composio. Instagram posts the content's public
// hero image; TikTok pulls its public video URL.
import { computed, ref, watch } from 'vue'
import api from '@/api'
import { t } from '@/core/i18n'
import { useLive, usePlatforms } from '@/core/queries'
import Dialog from '@/components/overlays/Dialog.vue'
import type { SocialPublishResult, TikTokCreatorInfo } from '@/api/contract'

type Destination = 'facebook' | 'instagram' | 'threads' | 'x' | 'tiktok'

const open = defineModel<boolean>({ default: false })
const props = defineProps<{ contentId: string; title: string; excerpt?: string }>()

const { data: platforms } = usePlatforms()
const { data: live } = useLive()

const destinations = computed<Destination[]>(() => {
  const meta = platforms.value?.find(
    (platform) => platform.id === 'meta' && platform.status === 'connected' && platform.hasToken !== false,
  )
  const connected = (id: string): boolean =>
    platforms.value?.some(
      (platform) => platform.id === id && platform.status === 'connected' && platform.hasToken !== false,
    ) ?? false
  const list: Destination[] = []
  if (meta) list.push('facebook')
  if (meta && live.value?.accounts?.some((account) => account.platform === 'instagram' && account.username)) {
    list.push('instagram')
  }
  if (connected('threads')) list.push('threads')
  if (connected('x')) list.push('x')
  if (connected('tiktok')) list.push('tiktok')
  return list
})

const platform = ref<Destination>('facebook')
const message = ref('')
const link = ref('')
const busy = ref(false)
const error = ref('')
const result = ref<SocialPublishResult | null>(null)
const creator = ref<TikTokCreatorInfo | null>(null)
const privacyLevel = ref('')
const allowComment = ref(false)
const allowDuet = ref(false)
const allowStitch = ref(false)
const brandContent = ref(false)
const brandOrganic = ref(false)
const inbox = ref(false)

function destinationNameFor(destination: Destination): string {
  if (destination === 'instagram') return t('social.instagram')
  if (destination === 'threads') return t('social.threads')
  if (destination === 'x') return t('social.x')
  if (destination === 'tiktok') return t('social.tiktok')
  return t('social.facebook')
}

const destinationName = computed(() => destinationNameFor(platform.value))

const maxLength = computed(() => {
  if (platform.value === 'threads') return 500
  if (platform.value === 'x') return 280
  if (platform.value === 'instagram' || platform.value === 'tiktok') return 2200
  return 60000
})

const hint = computed(() => {
  if (platform.value === 'instagram') return t('social.instagramHint')
  if (platform.value === 'threads') return t('social.threadsHint')
  if (platform.value === 'x') return t('social.xHint')
  if (platform.value === 'tiktok') return t('social.tiktokHint')
  return t('social.publishHint')
})

const canSubmit = computed(() => {
  if (busy.value || result.value || !message.value.trim() || !destinations.value.length) return false
  if (platform.value === 'tiktok' && !inbox.value && !privacyLevel.value) return false
  return true
})

async function loadCreator(): Promise<void> {
  creator.value = null
  privacyLevel.value = ''
  if (platform.value !== 'tiktok') return
  try {
    creator.value = await api.getTikTokCreatorInfo()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

function reset(): void {
  const fallback = props.excerpt?.trim()
    ? `${props.title}\n\n${props.excerpt.trim()}`
    : props.title
  platform.value = destinations.value.includes(platform.value)
    ? platform.value
    : (destinations.value[0] ?? 'facebook')
  message.value = fallback
  link.value = ''
  busy.value = false
  error.value = ''
  result.value = null
  allowComment.value = false
  allowDuet.value = false
  allowStitch.value = false
  brandContent.value = false
  brandOrganic.value = false
  inbox.value = false
  void loadCreator()
}

watch(open, (isOpen) => {
  if (isOpen) reset()
})

watch(destinations, (list) => {
  if (!list.includes(platform.value)) platform.value = list[0] ?? 'facebook'
})

watch(platform, () => {
  error.value = ''
  void loadCreator()
})

async function publish(): Promise<void> {
  if (!canSubmit.value) return
  busy.value = true
  error.value = ''
  result.value = null
  try {
    result.value = await api.publishContentSocial(props.contentId, {
      platform: platform.value,
      message: message.value.trim() || undefined,
      link: link.value.trim() || undefined,
      ...(platform.value === 'tiktok'
        ? {
            privacyLevel: inbox.value ? 'SELF_ONLY' : privacyLevel.value,
            disableComment: !allowComment.value,
            disableDuet: !allowDuet.value,
            disableStitch: !allowStitch.value,
            brandContentToggle: brandContent.value,
            brandOrganicToggle: brandOrganic.value,
            inbox: inbox.value,
          }
        : {}),
    })
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Dialog v-model="open" :title="t('social.publishTitle')">
    <div class="grid gap-3.5">
      <p class="m-0 text-sm text-muted">{{ hint }}</p>
      <label class="grid gap-1 text-sm font-semibold" for="social-platform">
        {{ t('social.destination') }}
      </label>
      <select
        id="social-platform"
        v-model="platform"
        class="field"
        :disabled="busy || Boolean(result) || destinations.length < 2"
        data-testid="social-platform"
      >
        <option v-for="destination in destinations" :key="destination" :value="destination">
          {{ destinationNameFor(destination) }}
        </option>
      </select>
      <p v-if="!destinations.length" class="m-0 text-sm text-danger" role="alert">
        {{ t('social.noDestination') }}
      </p>
      <div v-if="platform === 'tiktok'" class="grid gap-2 border border-line rounded-card p-3" data-testid="tiktok-audit">
        <div v-if="creator" class="flex items-center gap-2">
          <img
            v-if="creator.creatorAvatarUrl"
            :src="creator.creatorAvatarUrl"
            alt=""
            class="h-8 w-8 rounded-full"
          />
          <strong class="text-sm">{{ creator.creatorNickname || t('social.tiktok') }}</strong>
        </div>
        <label class="grid gap-1 text-sm font-semibold" for="tiktok-privacy">
          {{ t('social.tiktokPrivacy') }}
        </label>
        <select
          id="tiktok-privacy"
          v-model="privacyLevel"
          class="field"
          :disabled="busy || Boolean(result) || inbox"
          data-testid="tiktok-privacy"
        >
          <option value="">{{ t('social.tiktokPrivacyPlaceholder') }}</option>
          <option v-for="option in creator?.privacyLevelOptions ?? []" :key="option" :value="option">
            {{ option }}
          </option>
        </select>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="allowComment" type="checkbox" :disabled="busy || Boolean(result)" data-testid="tiktok-comment" />
          {{ t('social.tiktokAllowComment') }}
        </label>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="allowDuet" type="checkbox" :disabled="busy || Boolean(result)" data-testid="tiktok-duet" />
          {{ t('social.tiktokAllowDuet') }}
        </label>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="allowStitch" type="checkbox" :disabled="busy || Boolean(result)" data-testid="tiktok-stitch" />
          {{ t('social.tiktokAllowStitch') }}
        </label>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="brandOrganic" type="checkbox" :disabled="busy || Boolean(result)" />
          {{ t('social.tiktokBrandOrganic') }}
        </label>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="brandContent" type="checkbox" :disabled="busy || Boolean(result)" />
          {{ t('social.tiktokBrandContent') }}
        </label>
        <label class="flex items-center gap-2 text-sm">
          <input v-model="inbox" type="checkbox" :disabled="busy || Boolean(result)" data-testid="tiktok-inbox" />
          {{ t('social.tiktokInbox') }}
        </label>
      </div>
      <label class="grid gap-1 text-sm font-semibold" for="social-message">
        {{ t('social.message') }}
      </label>
      <textarea
        id="social-message"
        v-model="message"
        class="field"
        rows="6"
        :maxlength="maxLength"
        :disabled="busy || Boolean(result)"
        data-testid="social-message"
      />
      <label class="grid gap-1 text-sm font-semibold" for="social-link">
        {{ t('social.link') }}
      </label>
      <input
        id="social-link"
        v-model="link"
        class="field"
        type="url"
        placeholder="https://example.com/post"
        :disabled="busy || Boolean(result)"
        data-testid="social-link"
      />
      <p v-if="error" class="m-0 text-sm text-danger" role="alert">{{ error }}</p>
      <div v-if="result" class="grid gap-1.5 border border-accent-line rounded-card bg-accent-wash/40 p-3.5" data-testid="social-result">
        <strong class="text-sm">{{ t('social.published') }} · {{ destinationName }}</strong>
        <a :href="result.url" target="_blank" rel="noopener" class="text-sm break-all">{{ result.url }}</a>
      </div>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn" @click="open = false">{{ t('common.close') }}</button>
        <button
          type="button"
          class="btn btn-primary w-auto"
          :disabled="!canSubmit"
          data-testid="social-publish"
          @click="publish"
        >{{ busy ? t('social.publishing') : t('social.publish') }}</button>
      </div>
    </div>
  </Dialog>
</template>
