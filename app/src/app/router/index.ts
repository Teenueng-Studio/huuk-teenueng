import { createRouter, createWebHashHistory } from 'vue-router'
import type { RouteRecordRaw } from 'vue-router'
import { screens } from '@/core/screens'
import { currentUser } from '@/core/auth'
import LoginPage from '@/pages/LoginPage.vue'
import RegisterPage from '@/pages/RegisterPage.vue'
import PlansPage from '@/pages/PlansPage.vue'
import WorkspaceSetupPage from '@/pages/WorkspaceSetupPage.vue'

// Heavy dev-reference and public reader pages are code-split dynamically so
// the main application bundle stays lean and fast.
const ComponentsPage = () => import('@/pages/ComponentsPage.vue')
const ReadPage = () => import('@/pages/ReadPage.vue')
const ReviewPage = () => import('@/pages/ReviewPage.vue')
const PublicLinksPage = () => import('@/pages/PublicLinksPage.vue')
const NotFoundPage = () => import('@/pages/NotFoundPage.vue')

// One sheet, one route — routes derived from the hub registry (compact IA).
// Legacy deep links (the old per-feature paths) redirect into the owning hub
// + tab, so bookmarks keep working.
const legacy: RouteRecordRaw[] = [
  { path: '/settings', redirect: (to) => ({ path: '/branding', query: to.query }) },
  { path: '/brand', redirect: (to) => ({ path: '/branding', query: { ...to.query, tab: 'brand' } }) },
  { path: '/home', redirect: (to) => ({ path: '/dashboard', query: to.query }) },
  { path: '/planner', redirect: (to) => ({ path: '/plan', query: { ...to.query, tab: 'monthly' } }) },
  {
    path: '/planner/:month',
    redirect: (to) => ({ path: '/plan', query: { ...to.query, tab: 'monthly', m: String(to.params.month) } }),
  },
  { path: '/calendar', redirect: (to) => ({ path: '/plan', query: { ...to.query, tab: 'calendar' } }) },
  { path: '/ideas', redirect: (to) => ({ path: '/plan', query: { ...to.query, tab: 'ideas' } }) },
  { path: '/hashtags', redirect: (to) => ({ path: '/plan', query: { ...to.query, tab: 'hashtags' } }) },
  { path: '/feed', redirect: (to) => ({ path: '/content', query: { ...to.query, tab: 'feed' } }) },
  {
    path: '/studio/:id?',
    redirect: (to) => ({
      path: '/content',
      query: { ...to.query, tab: 'studio', ...(typeof to.params.id === 'string' && to.params.id ? { id: to.params.id } : {}) },
    }),
  },
  { path: '/live', redirect: (to) => ({ path: '/dashboard', query: to.query }) },
  {
    path: '/campaigns/:id?',
    redirect: (to) => ({
      path: '/promote',
      query: { ...to.query, tab: 'campaigns', ...(typeof to.params.id === 'string' && to.params.id ? { id: to.params.id } : {}) },
    }),
  },
  { path: '/ads', redirect: (to) => ({ path: '/promote', query: { ...to.query, tab: 'ads' } }) },
  { path: '/performance', redirect: (to) => ({ path: '/dashboard', query: { ...to.query, tab: 'performance' } }) },
  { path: '/finance', redirect: (to) => ({ path: '/dashboard', query: { ...to.query, tab: 'finance' } }) },
  // The Analyze hub was folded into Dashboard (Performance / Finance tabs).
  {
    path: '/analyze',
    redirect: (to) => {
      const tab = to.query.tab === 'finance' ? 'finance' : to.query.tab === 'performance' ? 'performance' : undefined
      return { path: '/dashboard', query: tab ? { tab } : {} }
    },
  },
  { path: '/members', redirect: (to) => ({ path: '/branding', query: { ...to.query, tab: 'members' } }) },
  { path: '/links', redirect: (to) => ({ path: '/promote', query: { ...to.query, tab: 'links' } }) },
]

const routes: RouteRecordRaw[] = [
  { path: '/', redirect: (to) => ({ path: screens[0].to, query: to.query }) },
  { path: '/profile', redirect: (to) => ({ path: '/', query: to.query }) },
  { path: '/setup', redirect: (to) => ({ path: '/', query: to.query }) },
  ...screens.map((s) => ({ path: s.path, component: s.component })),
  ...legacy,
  // Local sign-in/registration (LoginPage redirects to OIDC in production).
  { path: '/login', component: LoginPage, meta: { public: true } },
  { path: '/register', component: RegisterPage, meta: { public: true } },
  // Public packages page (no app shell).
  { path: '/plans', component: PlansPage, meta: { public: true } },
  // First-run workspace creation (App.vue renders it full-screen while the
  // signed-in account has no workspace yet).
  { path: '/welcome', component: WorkspaceSetupPage, meta: { standalone: true } },
  // Public published-content reader (no app shell).
  { path: '/read', component: ReadPage, meta: { standalone: true, public: true } },
  { path: '/read/:slug', component: ReadPage, meta: { standalone: true, public: true } },
  // Public review link (no app shell, no login required).
  { path: '/review/:token', component: ReviewPage, meta: { standalone: true, public: true } },
  // Public link-in-bio page (one per workspace, no app shell).
  { path: '/l/:slug', component: PublicLinksPage, meta: { standalone: true, public: true } },
  // Design-system gallery (dev reference).
  { path: '/components', component: ComponentsPage, meta: { standalone: true, public: true } },
  { path: '/:pathMatch(.*)*', component: NotFoundPage },
]

const router = createRouter({ history: createWebHashHistory(), routes })

// Signed-in users skip the onboarding pages (but may revisit /plans).
router.beforeEach((to) => {
  if (currentUser.value && (to.path === '/login' || to.path === '/register')) return '/'

  // Screen-local query flags must not ride into another hub. Studio ids leak
  // into Dashboard/Plan URLs and onboarding=1 belongs only to Branding.
  const query = { ...to.query }
  let changed = false
  if (to.path !== '/branding' && query.onboarding !== undefined) {
    delete query.onboarding
    changed = true
  }
  if (!['/content', '/promote'].includes(to.path) && query.id !== undefined) {
    delete query.id
    changed = true
  }
  if (changed) return { path: to.path, query, hash: to.hash }
  return true
})

export default router
