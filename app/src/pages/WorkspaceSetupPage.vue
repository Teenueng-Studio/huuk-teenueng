<script setup lang="ts">
// First-run onboarding: a signed-in account without any workspace lands here
// to create its first one. Workspaces keep brands and social accounts apart,
// so this happens before the planner is usable.
import { computed, ref } from 'vue'
import { useRouter } from 'vue-router'
import { useQueryClient } from '@tanstack/vue-query'
import { qk, useCreateWorkspace } from '@/core/queries'
import { currentName, globalLogout, restore } from '@/core/auth'
import { setActiveWorkspace } from '@/core/workspace'
import { t } from '@/core/i18n'

const router = useRouter()
const qc = useQueryClient()
const createWorkspace = useCreateWorkspace()

const name = ref('')
const error = ref('')
const signingOut = ref(false)
const busy = computed(() => createWorkspace.isPending.value)
const signedInName = computed(() => currentName.value ?? '')

function friendlyError(message: string): string {
  return /missing permission/i.test(message) ? t('ws.noPermission') : message
}

async function signOut(): Promise<void> {
  if (signingOut.value) return
  signingOut.value = true
  try {
    qc.clear()
    await globalLogout()
  } finally {
    signingOut.value = false
  }
}

async function submit(): Promise<void> {
  const value = name.value.trim()
  if (!value || busy.value) return
  error.value = ''
  try {
    const workspace = await createWorkspace.mutateAsync(value)
    setActiveWorkspace(workspace.id)
    // A new workspace must not inherit demo/background choices cached by a
    // previous workspace in the same browser.
    if (typeof localStorage !== 'undefined') {
      for (const key of ['huuk_brand_bg', 'huuk_brand_bg_desktop', 'huuk_brand_bg_mobile']) {
        localStorage.removeItem(key)
      }
    }
    // First-workspace bootstrap upgrades the starter Viewer role on the
    // server; refresh the session user before permission checks render.
    await restore()
    await qc.invalidateQueries()
    // Make sure the brand query is the fresh workspace's blank brand before
    // deciding whether first-run setup is complete. A cached demo brand here
    // would otherwise skip onboarding and flash the app.
    await qc.refetchQueries({ queryKey: qk.brand })
    // Continue straight into first-run brand onboarding. Keeping the query
    // flag makes OnboardingPage ask for the name, background, logo, colours,
    // fonts and voice instead of dropping the user onto a prefilled demo.
    await router.replace({ path: '/branding', query: { tab: 'brand', onboarding: '1' } })
  } catch (e) {
    error.value = friendlyError(e instanceof Error ? e.message : String(e))
  }
}
</script>

<template>
  <div class="min-h-screen grid place-items-center p-6 bg-wash">
    <form class="form-onboarding flex flex-col gap-2.5 p-8 bg-surface border border-faint rounded-panel shadow-lg" @submit.prevent="submit">
      <img src="/huuk-wordmark.svg" alt="Huuk by teenueng" class="h-9 w-auto self-start" />
      <h1 class="m-0 text-2xl font-bold text-ink">{{ t('ws.onboardingTitle') }}</h1>
      <p class="text-sm text-muted m-0">Next: brand identity — name, logo, colours, fonts and voice.</p>

      <label class="lbl text-sm font-medium text-ink" for="ws-onboarding-name">{{ t('ws.nameLabel') }}</label>
      <input id="ws-onboarding-name" v-model="name" class="field" maxlength="80" autofocus
        :placeholder="t('ws.namePlaceholder')" />
      <p v-if="error" class="autherr text-xs text-danger" role="alert">{{ error }}</p>

      <button type="submit" class="btn btn-primary mt-1.5" :disabled="!name.trim() || busy">
        {{ busy ? t('common.loading') : t('ws.create') }}
      </button>

      <div class="flex items-center justify-between gap-3 pt-2 border-t border-faint">
        <span class="text-xs text-muted min-w-0 truncate">
          <template v-if="signedInName">{{ t('ws.signedInAs', { name: signedInName }) }}</template>
        </span>
        <button type="button" class="btn w-auto text-xs py-1.5 px-3 flex-none" :title="t('ws.signOutHint')" :disabled="signingOut" @click="signOut">
          {{ signingOut ? t('common.loading') : t('ws.signOut') }}
        </button>
      </div>
    </form>
  </div>
</template>

<style scoped>
.form-onboarding .field,
.form-onboarding input.field {
  background: #ffffff !important;
  border: 1px solid #d4d4d8 !important;
  color: #18181b;
}
.form-onboarding .field::placeholder,
.form-onboarding input.field::placeholder {
  color: #71717a;
  opacity: 1;
}
.form-onboarding .field:focus,
.form-onboarding input.field:focus {
  border-color: #18181b !important;
  box-shadow: 0 0 0 3px rgba(24, 24, 27, 0.08);
  outline: none;
}
</style>
