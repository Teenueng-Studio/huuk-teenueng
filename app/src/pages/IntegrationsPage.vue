<script setup lang="ts">
// Integrations hub tab — Pugu workspace handoff (Brand Brain + content calendar).
import { computed, ref } from 'vue'
import { usePuguLinkStatus, useUnlinkPugu, usePermission } from '@/core/queries'
import { beginPuguLink } from '@/core/oauth'
import { t } from '@/core/i18n'
import InfoTip from '@/components/ui/InfoTip.vue'

const { data: status, isPending } = usePuguLinkStatus()
const unlink = useUnlinkPugu()
const { can } = usePermission()
const canManage = computed(() => can('platforms.manage'))

const actionError = ref('')
const connecting = ref(false)
const confirmUnlink = ref(false)

async function connect(): Promise<void> {
  if (!canManage.value || connecting.value) return
  connecting.value = true
  actionError.value = ''
  try {
    const err = await beginPuguLink()
    if (err) actionError.value = err
  } finally {
    connecting.value = false
  }
}

async function disconnect(): Promise<void> {
  if (!canManage.value || unlink.isPending.value) return
  if (!confirmUnlink.value) {
    confirmUnlink.value = true
    return
  }
  confirmUnlink.value = false
  actionError.value = ''
  try {
    await unlink.mutateAsync()
  } catch (e) {
    actionError.value = e instanceof Error ? e.message : String(e)
  }
}
</script>

<template>
  <div class="w-full px-6 sm:px-8 py-6 text-left font-sans flex flex-col flex-1">
    <header class="mb-6">
      <div class="flex items-center gap-2">
        <div role="heading" aria-level="2" class="text-base sm:text-lg font-bold text-ink tracking-tight font-sans capitalize">
          {{ t('pugu.title') }}
        </div>
        <InfoTip :text="t('pugu.hint')" />
      </div>
    </header>

    <p v-if="actionError" class="autherr text-xs text-danger mb-4" role="alert">{{ actionError }}</p>

    <div class="grid grid-cols-1 md:grid-cols-3 gap-5">
      <div class="border border-faint bg-surface rounded-xl p-5 flex flex-col justify-between">
        <div>
          <div class="flex items-center justify-between gap-2 mb-3">
            <strong class="text-base font-bold text-ink">Pugu</strong>
            <span
              v-if="!isPending"
              class="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-xs font-medium border"
              :class="{
                'bg-success-wash border-success text-success': status?.linked,
                'bg-wash border-faint text-muted': !status?.linked,
              }"
            >
              {{ status?.linked ? t('pugu.linked') : t('pugu.notLinked') }}
            </span>
          </div>
          <div class="my-4 min-h-[72px]">
            <template v-if="status?.linked">
              <div class="text-2xs uppercase font-extrabold tracking-wider text-muted">{{ t('pugu.workspace') }}</div>
              <div class="text-xl font-extrabold text-ink tracking-tight leading-tight">
                {{ status.puguWorkspaceName || status.puguWorkspaceId }}
              </div>
              <div class="text-xs text-muted mt-1 font-mono">ID: {{ status.puguWorkspaceId }}</div>
              <div v-if="status.lastSyncAt" class="text-xs text-muted mt-1">
                {{ t('pugu.lastSync') }}: {{ status.lastSyncAt }}
              </div>
              <div v-else class="text-xs text-muted mt-1">{{ t('pugu.neverSynced') }}</div>
            </template>
            <template v-else>
              <div class="text-sm text-muted leading-relaxed">{{ t('pugu.linkHint') }}</div>
            </template>
          </div>
        </div>

        <div class="pt-4 mt-3 border-t border-faint flex items-center gap-2">
          <template v-if="status?.linked">
            <button
              type="button"
              class="btn btn-danger text-xs py-1.5 px-3 flex-1"
              :class="{ 'font-bold ring-2 ring-danger': confirmUnlink }"
              :disabled="!canManage || unlink.isPending.value"
              @click="disconnect"
            >
              {{ confirmUnlink ? t('pugu.confirmUnlink') : t('pugu.unlink') }}
            </button>
          </template>
          <template v-else>
            <button
              type="button"
              class="btn btn-primary text-xs py-2 w-full"
              :disabled="!canManage || connecting"
              @click="connect"
            >
              {{ t('pugu.connect') }}
            </button>
          </template>
        </div>
      </div>
    </div>
  </div>
</template>
