<script setup lang="ts">
// Brand Brain (Pugu) panel: read-only Voice/Audiences/Products/Pillars synced
// from the linked Pugu workspace, with explicit opt-in one-way mapping into
// Huuk's flat Brand. Huuk never overwrites local Brand fields by itself.
import { computed, ref } from 'vue'
import { useBrandBrain, useRefreshBrandBrain, useApplyBrandBrain, usePuguLinkStatus } from '@/core/queries'
import { puguEntryUrl } from '@/core/pugu'
import { t } from '@/core/i18n'
import type { BrainVoice, BrainAudience, BrainProduct, BrainPillar } from '@/api/contract'

const brain = useBrandBrain()
const link = usePuguLinkStatus()
const refresh = useRefreshBrandBrain()
const apply = useApplyBrandBrain()

const error = ref('')
const applied = ref('')

function section<T extends { id: string; title: string }>(items: T[] | undefined): T[] {
  return items ?? []
}

async function onRefresh(): Promise<void> {
  error.value = ''
  applied.value = ''
  try {
    await refresh.mutateAsync()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

async function onApply(kind: 'voice' | 'audience', item: BrainVoice | BrainAudience): Promise<void> {
  error.value = ''
  applied.value = ''
  try {
    await apply.mutateAsync(
      kind === 'voice' ? { voiceId: item.id } : { audienceId: item.id },
    )
    applied.value = kind === 'voice' ? t('pugu.appliedVoice') : t('pugu.appliedAudience')
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

function openInPugu(entryType: string, entryId: string): void {
  window.open(
    puguEntryUrl(entryType, link.data.value?.puguWorkspaceId, entryId),
    '_blank',
    'noopener',
  )
}

const voices = computed(() => section<BrainVoice>(brain.data.value?.voices))
const audiences = computed(() => section<BrainAudience>(brain.data.value?.audiences))
const products = computed(() => section<BrainProduct>(brain.data.value?.products))
const pillars = computed(() => section<BrainPillar>(brain.data.value?.pillars))
</script>

<template>
  <section class="brand-brain-panel" aria-label="Brand Brain (Pugu)">
    <div class="brand-brain-head">
      <h3>{{ t('pugu.brainTitle') }}</h3>
      <div class="brand-brain-actions">
        <span v-if="brain.data.value?.updatedAt" class="muted text-xs">
          {{ t('pugu.lastSync') }}: {{ brain.data.value.updatedAt }}
          <template v-if="brain.data.value?.stale">· {{ t('pugu.stale') }}</template>
        </span>
        <button type="button" class="btn w-auto" :disabled="refresh.isPending.value" @click="onRefresh">
          {{ t('pugu.refresh') }}
        </button>
      </div>
    </div>

    <p v-if="error" class="autherr text-xs text-danger" role="alert">{{ error }}</p>
    <p v-if="applied" class="text-xs text-success" role="status">{{ applied }}</p>
    <p v-if="brain.data.value?.stale" class="text-xs text-warning" role="status">{{ t('pugu.staleHint') }}</p>

    <div v-if="brain.isPending.value" class="muted text-xs">{{ t('common.loading') }}</div>
    <div v-else-if="brain.data.value" class="brand-brain-grid">
      <div class="brand-brain-section">
        <h4>{{ t('pugu.voices') }} ({{ voices.length }})</h4>
        <ul>
          <li v-for="v in voices" :key="v.id">
            <strong>{{ v.title || v.tone }}</strong>
            <span v-if="v.tone && v.title" class="muted"> — {{ v.tone }}</span>
            <div class="brand-brain-row-actions">
              <button type="button" class="btn w-auto text-xs" @click="onApply('voice', v)">{{ t('pugu.useVoice') }}</button>
              <button type="button" class="btn w-auto text-xs" @click="openInPugu('voice', v.id)">{{ t('pugu.openInPugu') }}</button>
            </div>
          </li>
        </ul>
      </div>
      <div class="brand-brain-section">
        <h4>{{ t('pugu.audiences') }} ({{ audiences.length }})</h4>
        <ul>
          <li v-for="a in audiences" :key="a.id">
            <strong>{{ a.title || a.description }}</strong>
            <span v-if="a.title && a.description" class="muted"> — {{ a.description }}</span>
            <div class="brand-brain-row-actions">
              <button type="button" class="btn w-auto text-xs" @click="onApply('audience', a)">{{ t('pugu.useAudience') }}</button>
              <button type="button" class="btn w-auto text-xs" @click="openInPugu('audiences', a.id)">{{ t('pugu.openInPugu') }}</button>
            </div>
          </li>
        </ul>
      </div>
      <div class="brand-brain-section">
        <h4>{{ t('pugu.products') }} ({{ products.length }})</h4>
        <ul>
          <li v-for="p in products" :key="p.id">
            <strong>{{ p.title }}</strong>
            <span v-if="p.summary" class="muted"> — {{ p.summary }}</span>
            <div class="brand-brain-row-actions">
              <button type="button" class="btn w-auto text-xs" @click="openInPugu('products', p.id)">{{ t('pugu.openInPugu') }}</button>
            </div>
          </li>
        </ul>
      </div>
      <div class="brand-brain-section">
        <h4>{{ t('pugu.pillars') }} ({{ pillars.length }})</h4>
        <ul>
          <li v-for="p in pillars" :key="p.id">
            <strong>{{ p.title || p.message }}</strong>
            <span v-if="p.title && p.message" class="muted"> — {{ p.message }}</span>
            <div class="brand-brain-row-actions">
              <button type="button" class="btn w-auto text-xs" @click="openInPugu('messaging-pillars', p.id)">{{ t('pugu.openInPugu') }}</button>
            </div>
          </li>
        </ul>
      </div>
    </div>
    <p v-else class="muted text-xs">{{ t('pugu.notLinkedHint') }}</p>
  </section>
</template>

<style scoped>
.brand-brain-panel {
  margin: 0 0 1.25rem;
  padding: 1rem 1.15rem 1.15rem;
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 16px;
  background: var(--surface, #fff);
  overflow: visible;
}
.brand-brain-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
  flex-wrap: wrap;
  margin-bottom: 0.75rem;
}
.brand-brain-head h3 {
  margin: 0;
  font-size: 0.95rem;
}
.brand-brain-actions {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  flex-wrap: wrap;
}
.brand-brain-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
  gap: 0.85rem;
}
.brand-brain-section h4 {
  margin: 0 0 0.4rem;
  font-size: 0.75rem;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.brand-brain-section ul {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.55rem;
}
.brand-brain-row-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.35rem;
  margin-top: 0.3rem;
}
</style>
