<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useQueryClient } from '@tanstack/vue-query'
import AppShell from '@/components/layout/AppShell.vue'
import ErrorBoundary from '@/components/ui/ErrorBoundary.vue'
import ScreensDeck from '@/components/layout/ScreensDeck.vue'
import LoginPage from '@/pages/LoginPage.vue'
import OnboardingPage from '@/pages/OnboardingPage.vue'
import WorkspaceSetupPage from '@/pages/WorkspaceSetupPage.vue'
import { restore } from '@/core/auth'
import { rememberLoginRedirect } from '@/core/login-redirect'
import { invalidateWorkspaceData, useBrand, useBrandFonts, usePermission, useSetup, useWorkspaces } from '@/core/queries'
import { applyBrandTheme, persistBrandTheme } from '@/core/theme'
import { activeWorkspaceId, setActiveWorkspace } from '@/core/workspace'
import { t } from '@/core/i18n'

const route = useRoute()
const router = useRouter()
const { isLoggedIn } = usePermission()
const { data: setup, isPending: setupPending, refetch: refetchSetup } = useSetup()
const restored = ref(false)

// A signed-in account always needs at least one workspace before the planner
// is usable; workspaces keep each account's brands and connections separate.
const {
  data: workspaces,
  isSuccess: workspacesLoaded,
  isPending: workspacesPending,
  isFetching: workspacesFetching,
  isError: workspacesError,
  refetch: refetchWorkspaces,
} = useWorkspaces()

const queryClient = useQueryClient()
watch(
  [workspaces, isLoggedIn],
  ([list, loggedIn]) => {
    if (!loggedIn || !Array.isArray(list) || list.length === 0) return
    if (!activeWorkspaceId.value || !list.some((workspace) => workspace.id === activeWorkspaceId.value)) {
      setActiveWorkspace(list[0].id)
      invalidateWorkspaceData(queryClient)
    }
  },
  { immediate: true },
)

// The brand's palette/fonts (CI) theme the whole site — public data.
const { data: brand, isPending: brandPending, isError: brandError, refetch: refetchBrand } = useBrand()
const { data: fontAssets } = useBrandFonts()

// A query that raced the anonymous boot must be replayed after the session
// is established (the query cache resets on sign-in). This is what makes the
// post-signup workspace/brand onboarding load instead of sitting empty.
watch(
  isLoggedIn,
  (loggedIn) => {
    if (!loggedIn) return
    void refetchWorkspaces()
    void refetchBrand()
  },
  { immediate: true },
)
watch([brand, fontAssets], () => {
  applyBrandTheme(brand.value, fontAssets.value ?? [])
  // Remember it for the next boot — but never persist the pending state
  // (undefined), or a reload would wipe a good remembered theme.
  if (brand.value !== undefined) persistBrandTheme(brand.value, fontAssets.value ?? [])
}, { immediate: true, deep: true })

// Restore the session once, before deciding between the login gate and the app.
onMounted(async () => {
  await restore().catch(() => undefined)
  restored.value = true
  // The session reset can strand the public setup query; replay it if needed.
  if (setup.value === undefined) void refetchSetup()
})


const ready = computed(() => restored.value && !setupPending.value)
// The planner is a signed-in product: every non-public route redirects to
// /login until a session exists (the API still enforces its own auth).
const showLogin = computed(() => ready.value && !isLoggedIn.value)
function queryValue(name: string): string {
  const fromRoute = route.query[name]
  if (typeof fromRoute === 'string' && fromRoute) return fromRoute
  if (typeof window === 'undefined') return ''
  return new URLSearchParams(window.location.search).get(name) ?? ''
}
const authError = computed(() => queryValue('auth_error'))
const AUTH_ERROR_COPY: Record<string, string> = {
  teueneng_missing_state: 'auth.oidcMissingState',
  teueneng_state_mismatch: 'auth.oidcStateMismatch',
  teueneng_state_unknown: 'auth.oidcStateUnknown',
  teueneng_state_expired: 'auth.oidcStateExpired',
  teueneng_provider_denied: 'auth.oidcProviderDenied',
  teueneng_missing_code: 'auth.oidcMissingCode',
  teueneng_not_configured: 'auth.oidcNotConfigured',
  teueneng_token_exchange: 'auth.oidcTokenExchange',
  teueneng_userinfo: 'auth.oidcUserinfo',
  teueneng_email_unverified: 'auth.oidcEmailUnverified',
  teueneng_failed: 'auth.oidcFailed',
}
const authErrorMessage = computed(() => t(AUTH_ERROR_COPY[authError.value] ?? 'auth.oidcFailed'))
watch(
  () => showLogin.value && !route.meta.public && route.path !== '/login' && !authError.value && queryValue('local') !== '1',
  (shouldRedirect) => {
    if (!shouldRedirect) return
    // In production the product has no intermediate login screen: an
    // unauthenticated visit goes straight to Teenueng Auth/Zitadel. The
    // break-glass `?local=1` link keeps the local form reachable.
    if (import.meta.env.PROD && route.query.local !== '1') {
      window.location.replace('/api/auth/oidc/start')
      return
    }
    rememberLoginRedirect(route.fullPath)
    void router.replace({
      path: '/login',
      query: route.query.local === '1' ? { local: '1' } : {},
    })
  },
  { immediate: true },
)
const workspaceGatePending = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    !workspacesLoaded.value &&
    (workspacesPending.value || workspacesFetching.value),
)
const workspaceGateError = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    workspacesError.value &&
    !workspacesFetching.value,
)
const showWorkspaceSetup = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    workspacesLoaded.value &&
    (workspaces.value?.length ?? 0) === 0,
)
const brandGatePending = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    workspacesLoaded.value &&
    (workspaces.value?.length ?? 0) > 0 &&
    brandPending.value,
)
const brandGateError = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    workspacesLoaded.value &&
    (workspaces.value?.length ?? 0) > 0 &&
    brandError.value &&
    !brandPending.value,
)
const brandSetupComplete = computed(() => {
  const b = brand.value
  if (!b) return false
  return Boolean(
    b.channel.trim() &&
    b.voice.trim() &&
    b.fonts.some((font) => font.trim()) &&
    b.palette.some((color) => color.trim()),
  )
})
const needsBrandSetup = computed(
  () =>
    ready.value &&
    !route.meta.public &&
    isLoggedIn.value &&
    workspacesLoaded.value &&
    (workspaces.value?.length ?? 0) > 0 &&
    brand.value !== undefined &&
    !brandSetupComplete.value &&
    !(route.path === '/branding' && route.query.onboarding === '1'),
)
const showBrandOnboarding = computed(
  () => needsBrandSetup.value || (route.path === '/branding' && route.query.onboarding === '1'),
)
watch(
  needsBrandSetup,
  (needed) => {
    if (needed) void router.replace({ path: '/branding', query: { tab: 'brand', onboarding: '1' } })
  },
  { immediate: true },
)
</script>

<template>
  <!-- Public content delivery renders without the planner shell. -->
  <RouterView v-if="route.meta.public && route.path !== '/login'" />
  <!-- Production gate: nothing to do before signing in. -->
  <div v-if="showLogin && authError" class="min-h-screen grid place-items-center p-6 bg-wash">
    <div class="card p-6 max-w-sm w-full text-center grid gap-3">
      <p class="font-semibold text-ink m-0">Teenueng sign-in failed</p>
      <p class="text-sm text-muted m-0">{{ authErrorMessage }}</p>
      <a class="btn btn-primary justify-self-center" href="/api/auth/oidc/start">Try again</a>
    </div>
  </div>
  <LoginPage v-else-if="showLogin" />
  <!-- Session restore / workspace lookup: no intermediate loading page. -->
  <div v-else-if="!ready || workspaceGatePending" aria-hidden="true"></div>
  <!-- Workspace lookup failed: give the user a retry instead of an empty shell. -->
  <div v-else-if="workspaceGateError" class="min-h-screen grid place-items-center p-6 bg-wash">
    <div class="card p-6 max-w-sm w-full text-center grid gap-3">
      <p class="font-semibold text-ink m-0">{{ t('ws.loadError') }}</p>
      <button type="button" class="btn w-auto justify-self-center" @click="refetchWorkspaces()">
        {{ t('common.tryAgain') }}
      </button>
    </div>
  </div>
  <!-- Brand lookup failed: retry instead of falling through to the app shell. -->
  <div v-else-if="brandGateError" class="min-h-screen grid place-items-center p-6 bg-wash">
    <div class="card p-6 max-w-sm w-full text-center grid gap-3">
      <p class="font-semibold text-ink m-0">Could not load your workspace brand.</p>
      <button type="button" class="btn w-auto justify-self-center" @click="refetchBrand()">
        {{ t('common.tryAgain') }}
      </button>
    </div>
  </div>
  <!-- First run: a signed-in account without a workspace creates one first. -->
  <WorkspaceSetupPage v-else-if="showWorkspaceSetup" />
  <OnboardingPage v-else-if="showBrandOnboarding" />
  <div v-else-if="brandGatePending" aria-hidden="true"></div>
  <AppShell v-else>
    <ErrorBoundary>
      <!-- Standalone pages (Content Studio) skip the card deck. -->
      <RouterView v-if="route.meta.standalone" />
      <ScreensDeck v-else />
    </ErrorBoundary>
  </AppShell>
</template>
