<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import {
  useSetup, useSaveSetup, useAddOption, useAddUser, useRemoveUser,
  useAddRole, useRemoveRole, usePermission, useAccounts, useDeleteAccount,
  useCreateAccount, useResetAccountPassword,
} from '@/core/queries'
import { currentUser, globalLogout } from '@/core/auth'
import { t } from '@/core/i18n'
import type { OptionList } from '@/api/contract'
import { PERMISSIONS } from '@/core/domain'
import type { Permission } from '@/core/domain'
import type { Role } from '@/mock/db'
import Chip from '@/components/ui/Chip.vue'
import TableFrame from '@/components/tables/TableFrame.vue'
import AccountPanel from '@/components/settings/AccountPanel.vue'

const { data: setup } = useSetup()
const saveSetup = useSaveSetup()
const addOption = useAddOption()
const addUser = useAddUser()
const removeUser = useRemoveUser()
const addRole = useAddRole()
const removeRole = useRemoveRole()
const accountsQ = useAccounts()
const removeAccount = useDeleteAccount()
const resetAccountPw = useResetAccountPassword()
const { can, authRequired } = usePermission()

const canSetup = computed(() => can('setup.write'))
const canManage = computed(() => can('users.manage'))

async function doLogout(): Promise<void> {
  await globalLogout()
}

// ---- scalar fields: local drafts so a rejected save can visibly revert ----
const yearDraft = ref<number | ''>('')
const ownerDraft = ref('')
const workspaceDraft = ref('')
const colorsDraft = ref(false)
const authDraft = ref(false)

watch(
  setup,
  (s) => {
    if (!s) return
    yearDraft.value = s.year
    ownerDraft.value = s.owner
    workspaceDraft.value = s.workspaceName ?? 'workspace'
    colorsDraft.value = s.showEditableColors
    authDraft.value = s.authRequired
  },
  { immediate: true },
)

// Double-click confirm arming state (replaces native window.confirm): the first
// click arms the button (its label flips to "Confirm?"), the second executes.
// Arming resets after 3s.
const confirmId = ref<string | null>(null)
let confirmTimer: number | undefined

async function confirmRemove(id: string, fn: () => Promise<void>): Promise<void> {
  if (confirmId.value !== id) {
    confirmId.value = id
    if (confirmTimer) clearTimeout(confirmTimer)
    confirmTimer = window.setTimeout(() => { confirmId.value = null }, 3000)
    return
  }
  if (confirmTimer) clearTimeout(confirmTimer)
  confirmId.value = null
  await fn()
}

async function saveYear(): Promise<void> {
  if (!canSetup.value) return
  const value = Number(yearDraft.value)
  if (!Number.isInteger(value) || value < 1970 || value > 9999) {
    yearDraft.value = setup.value?.year ?? ''
    return
  }
  if (value === setup.value?.year) return
  try {
    await saveSetup.mutateAsync({ year: value })
  } catch {
    yearDraft.value = setup.value?.year ?? ''
  }
}

async function saveOwner(): Promise<void> {
  if (!canSetup.value) return
  const value = ownerDraft.value.trim()
  if (!value || value === setup.value?.owner) {
    ownerDraft.value = setup.value?.owner ?? ''
    return
  }
  try {
    await saveSetup.mutateAsync({ owner: value })
  } catch {
    ownerDraft.value = setup.value?.owner ?? ''
  }
}

async function saveWorkspace(): Promise<void> {
  if (!canSetup.value) return
  const value = workspaceDraft.value.trim()
  if (!value || value.length > 80 || value === setup.value?.workspaceName) {
    workspaceDraft.value = setup.value?.workspaceName ?? 'workspace'
    return
  }
  try {
    await saveSetup.mutateAsync({ workspaceName: value })
  } catch {
    workspaceDraft.value = setup.value?.workspaceName ?? 'workspace'
  }
}

async function saveColors(): Promise<void> {
  if (!canSetup.value) return
  try {
    await saveSetup.mutateAsync({ showEditableColors: colorsDraft.value })
  } catch {
    colorsDraft.value = setup.value?.showEditableColors ?? false
  }
}

async function saveAuthRequired(): Promise<void> {
  if (!canManage.value) return
  try {
    await saveSetup.mutateAsync({ authRequired: authDraft.value })
  } catch {
    authDraft.value = setup.value?.authRequired ?? false
  }
}

// ---- users ----
const newName = ref('')
const newRole = ref('Editor')

async function addUsr(): Promise<void> {
  const name = newName.value.trim()
  if (!name || !canManage.value || addUser.isPending.value) return
  try {
    await addUser.mutateAsync({ name, role: newRole.value })
    newName.value = ''
  } catch {
    // error shown below
  }
}

async function removeUsr(name: string): Promise<void> {
  if (!canManage.value) return
  try {
    await removeUser.mutateAsync(name)
  } catch {
    // error shown below
  }
}

// ---- options ----
const draft = ref<Record<OptionList, string>>({
  pillars: '', formats: '', goals: '', statuses: '', platforms: '',
})

const LISTS: { key: OptionList; labelKey: string }[] = [
  { key: 'pillars', labelKey: 'setup.list.pillars' },
  { key: 'formats', labelKey: 'setup.list.formats' },
  { key: 'goals', labelKey: 'setup.list.goals' },
  { key: 'statuses', labelKey: 'setup.list.statuses' },
  { key: 'platforms', labelKey: 'setup.list.platforms' },
]

async function add(list: OptionList): Promise<void> {
  const value = draft.value[list].trim()
  if (!value || !canSetup.value || addOption.isPending.value) return
  try {
    await addOption.mutateAsync({ list, item: value })
    draft.value[list] = ''
  } catch {
    // error shown below
  }
}

// ---- roles ----
const roleDraft = ref<Role[]>([])
const roleSignature = ref('')
const newRoleName = ref('')

// Reseed only when the server-side role definition actually changed, so
// unrelated setup refetches never discard in-progress permission edits.
watch(
  setup,
  (s) => {
    const signature = JSON.stringify(s?.roles ?? [])
    if (signature === roleSignature.value) return
    roleSignature.value = signature
    roleDraft.value = (s?.roles ?? []).map((r) => ({ name: r.name, permissions: [...r.permissions] }))
  },
  { immediate: true },
)

function togglePerm(index: number, perm: Permission, on: boolean): void {
  const role = roleDraft.value[index]
  if (!role) return
  const permissions = new Set(role.permissions)
  if (on) permissions.add(perm)
  else permissions.delete(perm)
  role.permissions = [...permissions]
}

function roleInUse(name: string): boolean {
  return (setup.value?.users ?? []).some((u) => u.role === name)
}

async function saveRoles(): Promise<void> {
  if (!canSetup.value || saveSetup.isPending.value) return
  try {
    await saveSetup.mutateAsync({
      roles: roleDraft.value.map((r) => ({ name: r.name, permissions: [...r.permissions] })),
    })
  } catch {
    // error shown below
  }
}

async function addRl(): Promise<void> {
  const name = newRoleName.value.trim()
  if (!name || !canManage.value || addRole.isPending.value) return
  try {
    await addRole.mutateAsync({ name })
    newRoleName.value = ''
  } catch {
    // error shown below
  }
}

async function removeRl(name: string): Promise<void> {
  if (!canManage.value) return
  try {
    await removeRole.mutateAsync(name)
  } catch {
    // error shown below
  }
}

async function removeAcc(account: { name: string; email: string }): Promise<void> {
  if (!canManage.value || account.email === currentUser.value?.email) return
  try {
    await removeAccount.mutateAsync(account.email)
  } catch {
    // error shown below
  }
}

async function resetAcc(account: { name: string; email: string }): Promise<void> {
  if (!canManage.value || account.email === currentUser.value?.email) return
  accError.value = ''
  tempPassword.value = ''
  copiedTemp.value = false
  try {
    const result = await resetAccountPw.mutateAsync(account.email)
    tempPassword.value = result.temporaryPassword
    await nextTick()
    document.getElementById('settings-temp-box')?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
  } catch (e) {
    accError.value = e instanceof Error ? e.message : String(e)
  }
}

// ---- client onboarding (admin creates the account) ----
const createAccount = useCreateAccount()
const accName = ref('')
const accUsername = ref('')
const accEmail = ref('')
const accRole = ref('')
const accPassword = ref('')
const tempPassword = ref('')
const accError = ref('')
const copiedTemp = ref(false)

watch(
  setup,
  (s) => {
    const roles = s?.roles ?? []
    if (!accRole.value || !roles.some((r) => r.name === accRole.value)) {
      accRole.value = roles.some((r) => r.name === 'Client') ? 'Client' : (roles[0]?.name ?? '')
    }
  },
  { immediate: true },
)

async function addAccount(): Promise<void> {
  if (!canManage.value || createAccount.isPending.value) return
  accError.value = ''
  tempPassword.value = ''
  const name = accName.value.trim()
  const email = accEmail.value.trim()
  if (!name || !email.includes('@')) {
    accError.value = t('settings.accountInvalid')
    return
  }
  try {
    const result = await createAccount.mutateAsync({
      name,
      username: accUsername.value.trim() || undefined,
      email,
      role: accRole.value,
      password: accPassword.value || undefined,
    })
    tempPassword.value = result.temporaryPassword ?? ''
    accName.value = ''
    accUsername.value = ''
    accEmail.value = ''
    accPassword.value = ''
  } catch (e) {
    accError.value = e instanceof Error ? e.message : String(e)
  }
}

async function copyTempPassword(): Promise<void> {
  if (!tempPassword.value) return
  try {
    await navigator.clipboard.writeText(tempPassword.value)
    copiedTemp.value = true
    window.setTimeout(() => { copiedTemp.value = false }, 1500)
  } catch {
    accError.value = t('studio.copyFailed')
  }
}

const setupError = computed(() => {
  const e = saveSetup.error.value ?? addOption.error.value ?? addRole.error.value ?? removeRole.error.value
  return e ? (e instanceof Error ? e.message : String(e)) : ''
})

type SettingsTab = 'general' | 'options' | 'team' | 'permissions' | 'account'

const SETTINGS_TABS: { id: SettingsTab; labelKey: string }[] = [
  { id: 'general', labelKey: 'settings.tab.general' },
  { id: 'options', labelKey: 'settings.tab.options' },
  { id: 'team', labelKey: 'settings.tab.team' },
  { id: 'permissions', labelKey: 'settings.tab.permissions' },
  { id: 'account', labelKey: 'settings.tab.account' },
]

const activeTab = ref<SettingsTab>('general')
const showNewAccount = ref(false)
const mobileRoleIndex = ref(0)
const activeRole = computed(() => roleDraft.value[mobileRoleIndex.value] ?? null)

watch(roleDraft, (roles) => {
  if (mobileRoleIndex.value >= roles.length) {
    mobileRoleIndex.value = Math.max(0, roles.length - 1)
  }
})

function initials(name: string): string {
  return (
    name
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .slice(0, 2)
      .map((part) => part[0]?.toUpperCase() ?? '')
      .join('') || '?'
  )
}

function roleUserCount(name: string): number {
  return (setup.value?.users ?? []).filter((user) => user.role === name).length
}

function setAllForRole(index: number, on: boolean): void {
  if (!canManage.value) return
  const role = roleDraft.value[index]
  if (!role) return
  role.permissions = on ? [...PERMISSIONS] : []
}

function roleSnapshot(roles: Role[]): string {
  return JSON.stringify(
    roles.map((role) => ({
      name: role.name,
      permissions: [...role.permissions].sort(),
    })),
  )
}

const rolesDirty = computed(
  () => roleSnapshot(roleDraft.value) !== roleSnapshot(setup.value?.roles ?? []),
)

const PERMISSION_GROUPS: { labelKey: string; items: { key: Permission; labelKey: string }[] }[] = [
  {
    labelKey: 'settings.permGroup.workspace',
    items: [
      { key: 'setup.write', labelKey: 'settings.perm.setupWrite' },
      { key: 'users.manage', labelKey: 'settings.perm.usersManage' },
      { key: 'brand.write', labelKey: 'settings.perm.brandWrite' },
      { key: 'platforms.manage', labelKey: 'settings.perm.platformsManage' },
    ],
  },
  {
    labelKey: 'settings.permGroup.content',
    items: [
      { key: 'content.write', labelKey: 'settings.perm.contentWrite' },
      { key: 'content.publish', labelKey: 'settings.perm.contentPublish' },
      { key: 'content.delete', labelKey: 'settings.perm.contentDelete' },
      { key: 'posts.write', labelKey: 'settings.perm.postsWrite' },
      { key: 'posts.lock', labelKey: 'settings.perm.postsLock' },
      { key: 'ideas.write', labelKey: 'settings.perm.ideasWrite' },
      { key: 'hashtags.write', labelKey: 'settings.perm.hashtagsWrite' },
    ],
  },
  {
    labelKey: 'settings.permGroup.marketing',
    items: [
      { key: 'campaigns.write', labelKey: 'settings.perm.campaignsWrite' },
      { key: 'campaigns.delete', labelKey: 'settings.perm.campaignsDelete' },
      { key: 'metrics.import', labelKey: 'settings.perm.metricsImport' },
      { key: 'finance.write', labelKey: 'settings.perm.financeWrite' },
    ],
  },
]
</script>

<template>
  <div v-if="setup" class="settings-shell">
    <p v-if="authRequired && !canSetup" class="settings-alert" role="status">
      <strong>{{ t('settings.readOnlyTitle') }}</strong>
      <span>{{ t('setup.readOnlyHint') }}</span>
    </p>

    <div v-if="currentUser" class="settings-account-strip">
      <div class="settings-account-identity">
        <span class="settings-account-label">Signed in as</span>
        <strong>{{ currentUser.name }}</strong>
        <span class="settings-account-email">{{ currentUser.email ?? (currentUser.username ? '@' + currentUser.username : '') }}</span>
      </div>
      <button type="button" class="btn btn-danger w-auto" @click="doLogout">
        {{ t('auth.logout') }}
      </button>
    </div>

    <nav class="settings-tabs" role="tablist" :aria-label="t('settings.title')">
      <button
        v-for="tab in SETTINGS_TABS"
        :key="tab.id"
        type="button"
        role="tab"
        class="settings-tab"
        :class="{ active: activeTab === tab.id }"
        :aria-selected="activeTab === tab.id"
        @click="activeTab = tab.id"
      >
        {{ t(tab.labelKey) }}
        <span v-if="tab.id === 'team'" class="settings-tab-count">{{ setup.users.length }}</span>
      </button>
    </nav>

    <div class="settings-content">
    <!-- General Workspace Settings -->
    <section v-if="activeTab === 'general'" class="settings-section" role="tabpanel">
      <div class="settings-section-head">
        <div>
          <h2 class="settings-title">{{ t('settings.generalTitle') }}</h2>
          <p class="settings-desc">{{ t('settings.generalDesc') }}</p>
        </div>
        <span v-if="canSetup" class="settings-save-note">{{ t('settings.autosave') }}</span>
      </div>
      <div class="settings-card">
        <div class="settings-grid3">
          <div class="settings-field-group">
            <label class="lbl" for="setup-year">{{ t('setup.year') }}</label>
            <input id="setup-year" class="field" type="number" v-model.number="yearDraft" :disabled="!canSetup || saveSetup.isPending.value"
              min="1970" max="9999" :title="canSetup ? '' : t('auth.noPerm')" @change="saveYear" />
          </div>
          <div class="settings-field-group">
            <label class="lbl" for="setup-owner">{{ t('setup.owner') }}</label>
            <input id="setup-owner" class="field" v-model="ownerDraft" :disabled="!canSetup || saveSetup.isPending.value"
              :title="canSetup ? '' : t('auth.noPerm')" @change="saveOwner" />
          </div>
          <div class="settings-field-group">
            <label class="lbl" for="setup-workspace">{{ t('setup.workspace') }}</label>
            <input id="setup-workspace" class="field" v-model="workspaceDraft" :disabled="!canSetup || saveSetup.isPending.value"
              maxlength="80" :title="canSetup ? '' : t('auth.noPerm')" @change="saveWorkspace" />
          </div>
        </div>
        <label class="settings-checkbox-label settings-inline-toggle">
          <input type="checkbox" v-model="colorsDraft" :disabled="!canSetup || saveSetup.isPending.value"
            :title="canSetup ? '' : t('auth.noPerm')" @change="saveColors" />
          <span>{{ t('setup.showEditableColors') }}</span>
        </label>
      </div>
    </section>

    <!-- Option Lists (Single Source of Truth) -->
    <section v-else-if="activeTab === 'options'" class="settings-section" role="tabpanel">
      <div class="settings-section-head">
        <div>
          <h2 class="settings-title">{{ t('settings.optionsTitle') }}</h2>
          <p class="settings-desc">{{ t('settings.optionsDesc') }}</p>
        </div>
      </div>
      <div class="settings-options-grid">
        <div v-for="l in LISTS" :key="l.key" class="settings-option-card">
          <div class="settings-option-title">{{ t(l.labelKey) }}</div>
          <div class="settings-option-chips">
            <Chip v-for="(v, i) in (setup[l.key] as string[])" :key="`${v}-${i}`" :label="v" />
          </div>
          <div class="row mt-auto pt-2">
            <input class="field" style="flex: 1;" v-model="draft[l.key]" :placeholder="`new ${t(l.labelKey).toLowerCase()}`"
              :aria-label="`New ${t(l.labelKey)}`" :disabled="!canSetup" :title="canSetup ? '' : t('auth.noPerm')"
              @keyup.enter="add(l.key)" />
            <button class="btn w-auto" :disabled="!canSetup || addOption.isPending.value || !(draft[l.key] ?? '').trim()"
              :title="canSetup ? '' : t('auth.noPerm')" @click="add(l.key)">{{ t('common.add') }}</button>
          </div>
        </div>
      </div>
    </section>

    <!-- Users Directory -->
    <section v-else-if="activeTab === 'team'" class="settings-section" role="tabpanel">
      <header class="settings-section-head">
        <div>
          <h2 class="settings-title">{{ t('settings.teamTitle') }}</h2>
          <p class="settings-desc">{{ t('settings.teamDesc') }}</p>
        </div>
      </header>

      <div class="settings-card">
        <div class="settings-card-head">
          <div>
            <h3 class="settings-subtitle">{{ t('settings.directory') }}</h3>
            <p class="settings-desc">{{ t('settings.directoryHint') }}</p>
          </div>
          <span class="settings-count">{{ setup.users.length }} {{ t('settings.people') }}</span>
        </div>
        <div class="settings-list-container">
          <div v-for="u in setup.users" :key="u.username ?? u.name" class="settings-list-row">
            <span class="settings-avatar" aria-hidden="true">{{ initials(u.name) }}</span>
            <div class="settings-person">
              <span class="settings-item-name">{{ u.name }}</span>
              <span class="settings-item-sub">
                <template v-if="u.username">@{{ u.username }} · </template>{{ u.role }}
              </span>
            </div>
            <span class="settings-role-badge">{{ u.role }}</span>
            <button
              class="settings-text-btn danger"
              :class="{ confirming: confirmId === `user:${u.username ?? u.name}` }"
              :disabled="setup.users.length <= 1 || !canManage || removeUser.isPending.value"
              :title="canManage ? t('settings.remove') : t('auth.noPerm')"
              :aria-label="`Remove user ${u.username ?? u.name}`"
              @click="confirmRemove(`user:${u.username ?? u.name}`, () => removeUsr(u.username ?? u.name))"
            >
              {{ confirmId === `user:${u.username ?? u.name}` ? t('settings.confirm') : t('settings.remove') }}
            </button>
          </div>
        </div>
        <div class="settings-add-row">
          <input
            class="field settings-grow"
            v-model="newName"
            :placeholder="t('settings.newMemberPlaceholder')"
            :aria-label="t('settings.newMemberPlaceholder')"
            :disabled="!canManage"
            :title="canManage ? '' : t('auth.noPerm')"
            @keyup.enter="addUsr"
          />
          <select
            class="field w-auto"
            v-model="newRole"
            :aria-label="t('settings.role')"
            :disabled="!canManage"
            :title="canManage ? '' : t('auth.noPerm')"
          >
            <option v-for="r in setup.roles" :key="r.name" :value="r.name">{{ r.name }}</option>
          </select>
          <button
            class="btn btn-primary w-auto"
            :disabled="!canManage || addUser.isPending.value || !newName.trim()"
            :title="canManage ? '' : t('auth.noPerm')"
            @click="addUsr"
          >
            {{ t('common.add') }}
          </button>
        </div>
        <p v-if="addUser.error.value || removeUser.error.value" class="autherr" role="alert">
          {{ (addUser.error.value ?? removeUser.error.value)?.message }}
        </p>
      </div>
    </section>

    <!-- Client Sign-In Accounts -->
    <template v-if="activeTab === 'team' && canManage">
      <section class="settings-card" role="tabpanel">
        <div class="settings-card-head">
          <div>
            <h3 class="settings-subtitle">{{ t('settings.accountList') }}</h3>
            <p class="settings-desc">{{ t('setup.accountsHint') }}</p>
          </div>
          <button
            type="button"
            class="btn btn-primary w-auto"
            @click="showNewAccount = !showNewAccount"
          >
            {{ showNewAccount ? t('common.cancel') : t('settings.newAccount') }}
          </button>
        </div>

        <div class="settings-list-container">
          <div v-for="a in accountsQ.data.value ?? []" :key="a.email" class="settings-list-row">
            <span class="settings-avatar" aria-hidden="true">{{ initials(a.name) }}</span>
            <div class="settings-person">
              <span class="settings-item-name">{{ a.name }}</span>
              <span class="settings-item-sub">@{{ a.username }} · {{ a.email }}</span>
            </div>
            <span class="settings-session-chip">{{ a.sessions }} {{ t('setup.sessions') }}</span>
            <div class="settings-row-actions">
              <button
                class="settings-text-btn"
                :disabled="a.email === currentUser?.email || resetAccountPw.isPending.value"
                :title="a.email === currentUser?.email ? t('settings.resetSelfHint') : t('setup.resetPassword')"
                @click="resetAcc(a)"
              >
                {{ t('settings.reset') }}
              </button>
              <button
                class="settings-text-btn danger"
                :class="{ confirming: confirmId === `account:${a.email}` }"
                :disabled="a.email === currentUser?.email || removeAccount.isPending.value"
                :title="a.email === currentUser?.email ? t('settings.removeSelfHint') : t('setup.removeAccount')"
                :aria-label="`Remove account ${a.email}`"
                @click="confirmRemove(`account:${a.email}`, () => removeAcc(a))"
              >
                {{ confirmId === `account:${a.email}` ? t('settings.confirm') : t('settings.remove') }}
              </button>
            </div>
          </div>
          <p v-if="!(accountsQ.data.value ?? []).length" class="settings-empty">
            {{ t('settings.noAccounts') }}
          </p>
        </div>

        <p
          v-if="accountsQ.error.value || removeAccount.error.value || resetAccountPw.error.value || accError"
          class="autherr"
          role="alert"
        >
          {{ (accountsQ.error.value ?? removeAccount.error.value ?? resetAccountPw.error.value)?.message ?? accError }}
        </p>

        <div v-if="tempPassword" id="settings-temp-box" role="status" class="settings-temp-box">
          <strong>{{ t('setup.tempPassword') }}</strong>
          <code class="settings-temp-code">{{ tempPassword }}</code>
          <button class="btn w-auto" @click="copyTempPassword">
            {{ copiedTemp ? t('studio.copied') : t('setup.copyPassword') }}
          </button>
        </div>

        <div v-if="showNewAccount" class="settings-subcard">
          <h4 class="settings-subtitle">{{ t('setup.createAccount') }}</h4>
          <p class="settings-desc">{{ t('setup.createAccountHint') }}</p>
          <div class="settings-grid2">
            <div>
              <label class="lbl" for="acc-name">{{ t('setup.accountName') }}</label>
              <input id="acc-name" class="field" v-model="accName" />
            </div>
            <div>
              <label class="lbl" for="acc-username">{{ t('auth.username') }}</label>
              <input id="acc-username" class="field" v-model="accUsername" autocomplete="off"
                :placeholder="t('setup.accountUsernameHint')" />
            </div>
            <div>
              <label class="lbl" for="acc-email">{{ t('setup.accountEmail') }}</label>
              <input id="acc-email" class="field" type="email" v-model="accEmail" autocomplete="off" />
            </div>
            <div>
              <label class="lbl" for="acc-role">{{ t('setup.accountRole') }}</label>
              <select id="acc-role" class="field" v-model="accRole">
                <option v-for="r in setup.roles" :key="r.name" :value="r.name">{{ r.name }}</option>
              </select>
            </div>
            <div>
              <label class="lbl" for="acc-pass">{{ t('setup.accountPassword') }}</label>
              <input id="acc-pass" class="field" type="text" v-model="accPassword" autocomplete="new-password"
                :placeholder="t('setup.accountPasswordHint')" />
            </div>
          </div>
          <div class="row mt-3.5">
            <button class="btn btn-primary w-auto" :disabled="createAccount.isPending.value" @click="addAccount">
              {{ t('setup.createAccountBtn') }}
            </button>
          </div>
        </div>
      </section>
    </template>

    <!-- Permissions Matrix -->
    <section v-else-if="activeTab === 'permissions'" class="settings-section" role="tabpanel">
      <header class="settings-section-head">
        <div>
          <h2 class="settings-title">{{ t('settings.permissionsTitle') }}</h2>
          <p class="settings-desc">{{ t('settings.permissionsDesc') }}</p>
        </div>
        <span v-if="rolesDirty" class="settings-dirty">{{ t('settings.unsaved') }}</span>
      </header>

      <div class="settings-auth-card" :class="{ 'auth-off': !authDraft }">
        <label class="settings-checkbox-label settings-auth-label">
          <input type="checkbox" v-model="authDraft" :disabled="!canManage || saveSetup.isPending.value"
            :title="canManage ? '' : t('auth.noPerm')" @change="saveAuthRequired" />
          <span>
            <strong>{{ t('settings.requireAuthTitle') }}</strong>
            <small>{{ t('settings.requireAuthDesc') }}</small>
          </span>
        </label>
      </div>

      <div class="settings-card">
        <div class="settings-card-head">
          <div>
            <h3 class="settings-subtitle">{{ t('auth.roles') }}</h3>
            <p class="settings-desc">{{ t('settings.rolesHint') }}</p>
          </div>
          <span class="settings-count">{{ roleDraft.length }} {{ t('settings.rolesCount') }}</span>
        </div>

        <div class="settings-mobile-role">
          <label for="perm-role">{{ t('settings.mobileRole') }}</label>
          <select id="perm-role" class="field" v-model.number="mobileRoleIndex">
            <option v-for="(r, i) in roleDraft" :key="r.name" :value="i">{{ r.name }}</option>
          </select>
        </div>

        <div class="settings-perms-table">
          <TableFrame>
            <thead>
              <tr>
                <th scope="col" class="settings-perm-name">{{ t('settings.permission') }}</th>
                <th scope="col" v-for="(r, i) in roleDraft" :key="r.name" class="settings-perm-role">
                  <div class="settings-role-head">
                    <span class="settings-role-name">{{ r.name }}</span>
                    <button
                      type="button"
                      class="settings-icon-btn"
                      :class="{ confirming: confirmId === `role:${r.name}` }"
                      :disabled="!canManage || roleDraft.length <= 1 || roleInUse(r.name) || removeRole.isPending.value"
                      :title="canManage ? (roleInUse(r.name) ? t('settings.roleInUse') : t('settings.removeRole')) : t('auth.noPerm')"
                      :aria-label="`Remove role ${r.name}`"
                      @click="confirmRemove(`role:${r.name}`, () => removeRl(r.name))"
                    >
                      {{ confirmId === `role:${r.name}` ? '✓' : '×' }}
                    </button>
                  </div>
                  <div class="settings-role-meta">{{ t('settings.roleMembers', { n: roleUserCount(r.name) }) }}</div>
                  <div class="settings-role-actions">
                    <button type="button" :disabled="!canManage" @click="setAllForRole(i, true)">{{ t('settings.all') }}</button>
                    <button type="button" :disabled="!canManage" @click="setAllForRole(i, false)">{{ t('settings.clear') }}</button>
                  </div>
                </th>
              </tr>
            </thead>
            <tbody>
              <template v-for="group in PERMISSION_GROUPS" :key="group.labelKey">
                <tr class="settings-perm-group">
                  <td :colspan="roleDraft.length + 1">{{ t(group.labelKey) }}</td>
                </tr>
                <tr v-for="item in group.items" :key="item.key" class="settings-perm-row">
                  <td class="settings-perm-name">
                    <span>{{ t(item.labelKey) }}</span>
                    <code>{{ item.key }}</code>
                  </td>
                  <td v-for="(r, i) in roleDraft" :key="r.name" class="settings-perm-cell">
                    <label class="settings-perm-check">
                      <input
                        type="checkbox"
                        :checked="r.permissions.includes(item.key)"
                        :disabled="!canManage"
                        :aria-label="`${r.name}: ${t(item.labelKey)}`"
                        :title="canManage ? '' : t('auth.noPerm')"
                        @change="togglePerm(i, item.key, ($event.target as HTMLInputElement).checked)"
                      />
                    </label>
                  </td>
                </tr>
              </template>
            </tbody>
          </TableFrame>
        </div>

        <div class="settings-mobile-perms">
          <template v-if="activeRole">
            <div v-for="group in PERMISSION_GROUPS" :key="group.labelKey" class="settings-mobile-group">
              <h4>{{ t(group.labelKey) }}</h4>
              <label v-for="item in group.items" :key="item.key" class="settings-perm-toggle">
                <span>{{ t(item.labelKey) }}</span>
                <input
                  type="checkbox"
                  :checked="activeRole.permissions.includes(item.key)"
                  :disabled="!canManage"
                  :aria-label="`${activeRole.name}: ${t(item.labelKey)}`"
                  @change="togglePerm(mobileRoleIndex, item.key, ($event.target as HTMLInputElement).checked)"
                />
              </label>
            </div>
          </template>
        </div>

        <div class="settings-role-add">
          <input
            class="field settings-grow"
            v-model="newRoleName"
            :placeholder="t('settings.newRolePlaceholder')"
            :aria-label="t('settings.newRolePlaceholder')"
            :disabled="!canManage"
            :title="canManage ? '' : t('auth.noPerm')"
            @keyup.enter="addRl"
          />
          <button
            class="btn w-auto"
            :disabled="!canManage || addRole.isPending.value || !newRoleName.trim()"
            :title="canManage ? '' : t('auth.noPerm')"
            @click="addRl"
          >
            {{ t('auth.addRole') }}
          </button>
        </div>

        <div class="settings-save-bar">
          <span v-if="rolesDirty" class="settings-dirty">{{ t('settings.unsaved') }}</span>
          <button
            class="btn btn-primary w-auto"
            :disabled="!canSetup || !rolesDirty || saveSetup.isPending.value"
            :title="canSetup ? '' : t('auth.noPerm')"
            @click="saveRoles"
          >
            {{ t('auth.savePerms') }}
          </button>
        </div>
        <p v-if="setupError" class="autherr" role="alert">{{ setupError }}</p>
      </div>
    </section>

    <section v-else-if="activeTab === 'account'" class="settings-section" role="tabpanel">
      <AccountPanel />
    </section>
    </div>
  </div>
</template>

<style scoped>
/* Make settings inputs read as visible fill boxes, not floating text. */
.settings-field-group .field {
  background: color-mix(in srgb, var(--ink) 8%, var(--surface)) !important;
  border: 1px solid color-mix(in srgb, var(--ink) 22%, transparent) !important;
  box-shadow: inset 0 1px 2px rgba(10, 10, 10, 0.05) !important;
  padding: 10px 12px !important;
  border-radius: 10px !important;
}
.settings-field-group .field:focus,
.settings-field-group .field:focus-visible {
  border-color: var(--ink) !important;
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ink) 12%, transparent) !important;
  outline: none;
}
.settings-checkbox-label input[type="checkbox"] {
  width: 16px;
  height: 16px;
  accent-color: var(--ink);
}
.settings-shell {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.settings-alert {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 0 0 14px;
  padding: 12px 14px;
  border: 1px solid rgba(180, 120, 20, 0.28);
  border-radius: var(--radius);
  background: rgba(245, 190, 80, 0.12);
  color: var(--ink);
  font-size: 14px;
}
.settings-alert strong { font-size: 13px; text-transform: uppercase; letter-spacing: 0.06em; }
.settings-alert span { color: var(--ink-soft); }

.settings-account-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  margin: 14px 0 12px;
  padding: 14px 16px;
  border: 1px solid var(--faint);
  border-radius: var(--radius);
  background: var(--wash);
}
.settings-account-identity {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.settings-account-label {
  color: var(--muted);
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
}
.settings-account-identity strong {
  color: var(--ink);
  font-size: 16px;
  line-height: 1.2;
}
.settings-account-email {
  color: var(--muted);
  font-size: 13px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.settings-tabs {
  position: sticky;
  top: -1px;
  z-index: 6;
  display: flex;
  gap: 4px;
  overflow-x: auto;
  padding: 2px 0 10px;
  background: var(--surface);
  border-bottom: 1px solid var(--faint);
  scrollbar-width: none;
}
.settings-tabs::-webkit-scrollbar { display: none; }

.settings-tab {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font: inherit;
  font-size: 14px;
  font-weight: 600;
  color: var(--muted);
  background: transparent;
  border: 0;
  border-radius: 999px;
  padding: 8px 13px;
  cursor: pointer;
  transition: background 0.15s, color 0.15s;
}
.settings-tab:hover { background: var(--wash); color: var(--ink); }
.settings-tab.active { background: var(--ink); color: var(--surface); }
.settings-tab-count {
  display: inline-grid;
  place-items: center;
  min-width: 19px;
  height: 19px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--wash);
  color: var(--ink);
  font-size: 11.5px;
  font-weight: 700;
}
.settings-tab.active .settings-tab-count { background: rgba(255, 255, 255, 0.18); color: inherit; }

.settings-content {
  display: flex;
  flex-direction: column;
  gap: 18px;
  padding-top: 18px;
  min-width: 0;
}
.settings-content .settings-section {
  border-bottom: 0;
  padding-bottom: 0;
}

.settings-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 16px;
  border: 1px solid var(--faint);
  border-radius: var(--radius);
  background: var(--surface);
  min-width: 0;
}

.settings-card-head,
.settings-section-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.settings-card-head { margin: 0; }
.settings-section-head { margin-bottom: 2px; }
.settings-section-head > div,
.settings-card-head > div { min-width: 0; }

.settings-save-note {
  font-size: 12.5px;
  color: var(--muted);
  white-space: nowrap;
}
.settings-dirty {
  align-self: center;
  font-size: 12.5px;
  font-weight: 700;
  color: #b45309;
}
.settings-count {
  align-self: center;
  font-size: 12.5px;
  font-weight: 700;
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.05em;
}
.settings-inline-toggle { margin-top: 2px; }

.settings-avatar {
  display: inline-grid;
  place-items: center;
  flex: 0 0 auto;
  width: 34px;
  height: 34px;
  border-radius: 999px;
  background: var(--wash);
  color: var(--ink);
  font-size: 12.5px;
  font-weight: 800;
  letter-spacing: 0.02em;
}

.settings-person {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  flex: 1 1 180px;
}
.settings-person .settings-item-name,
.settings-person .settings-item-sub {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.settings-list-row { gap: 10px; flex-wrap: wrap; }
.settings-row-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: auto;
}

.settings-text-btn {
  font: inherit;
  font-size: 12.5px;
  font-weight: 700;
  color: var(--ink-soft);
  background: transparent;
  border: 1px solid transparent;
  border-radius: 8px;
  padding: 5px 9px;
  cursor: pointer;
}
.settings-text-btn:hover { background: var(--wash); color: var(--ink); }
.settings-text-btn:disabled { opacity: 0.4; cursor: not-allowed; }
.settings-text-btn.danger { color: #b91c1c; }
.settings-text-btn.danger:hover { background: rgba(185, 28, 28, 0.08); }
.settings-text-btn.confirming { background: rgba(185, 28, 28, 0.1); border-color: rgba(185, 28, 28, 0.25); }

.settings-icon-btn {
  display: inline-grid;
  place-items: center;
  width: 26px;
  height: 26px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--muted);
  font: inherit;
  font-size: 15px;
  cursor: pointer;
}
.settings-icon-btn:hover { background: rgba(185, 28, 28, 0.08); color: #b91c1c; }
.settings-icon-btn:disabled { opacity: 0.35; cursor: not-allowed; }

.settings-empty {
  margin: 0;
  padding: 18px 14px;
  color: var(--muted);
  font-size: 14px;
}

.settings-subcard {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 14px;
  border: 1px solid var(--faint);
  border-radius: var(--radius);
  background: var(--wash);
}
.settings-subcard .lbl { margin-top: 0; }

.settings-auth-card {
  padding: 14px;
  border: 1px solid var(--faint);
  border-radius: var(--radius);
  background: var(--wash);
}
.settings-auth-card.auth-off {
  border-color: rgba(185, 28, 28, 0.3);
  background: rgba(185, 28, 28, 0.06);
}
.settings-auth-label { align-items: flex-start; width: 100%; }
.settings-auth-label > span { display: flex; flex-direction: column; gap: 2px; }
.settings-auth-label strong { color: var(--ink); font-size: 14px; }
.settings-auth-label small { color: var(--muted); font-size: 13px; line-height: 1.35; }

.settings-mobile-role {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.settings-mobile-role label { font-size: 12.5px; font-weight: 700; color: var(--muted); }

.settings-perms-table { min-width: 0; }
.settings-perms-table :deep(.tblwrap) { border: 1px solid var(--faint); border-radius: var(--radius); }
.settings-perms-table :deep(.tbl th),
.settings-perms-table :deep(.tbl td) { padding: 8px 10px; }
.settings-perms-table :deep(.tbl thead th) {
  position: sticky;
  top: 0;
  z-index: 2;
  background: var(--wash);
  vertical-align: top;
}
.settings-perms-table :deep(.settings-perm-name) {
  position: sticky;
  left: 0;
  z-index: 1;
  min-width: 200px;
  background: var(--surface);
}
.settings-perms-table :deep(thead .settings-perm-name) { z-index: 3; background: var(--wash); }

.settings-role-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.settings-role-name { font-size: 12.5px; font-weight: 800; color: var(--ink); }
.settings-role-meta {
  margin-top: 2px;
  font-size: 11px;
  font-weight: 600;
  color: var(--muted);
  text-transform: none;
  letter-spacing: 0;
}
.settings-role-actions {
  display: flex;
  gap: 4px;
  margin-top: 5px;
}
.settings-role-actions button {
  font: inherit;
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--muted);
  background: var(--surface);
  border: 1px solid var(--faint);
  border-radius: 6px;
  padding: 2px 6px;
  cursor: pointer;
}
.settings-role-actions button:hover { background: var(--wash); color: var(--ink); }
.settings-role-actions button:disabled { opacity: 0.4; cursor: not-allowed; }

.settings-perm-group td {
  background: var(--wash);
  color: var(--ink);
  font-size: 11px;
  font-weight: 800;
  letter-spacing: 0.06em;
  text-transform: uppercase;
}
.settings-perm-row { cursor: default !important; }
.settings-perm-name { display: flex; flex-direction: column; gap: 1px; }
.settings-perm-name span { font-size: 14px; font-weight: 600; color: var(--ink); }
.settings-perm-name code { font-size: 11px; color: var(--muted); background: transparent; }
.settings-perm-cell { text-align: center; }
.settings-perm-check {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 34px;
  min-height: 30px;
  cursor: pointer;
}
.settings-perm-check input,
.settings-perm-toggle input {
  width: 18px;
  height: 18px;
  accent-color: var(--accent-strong, var(--accent));
  cursor: pointer;
}

.settings-mobile-perms { display: none; }
.settings-mobile-group { display: flex; flex-direction: column; gap: 2px; margin-bottom: 12px; }
.settings-mobile-group h4 {
  margin: 0 0 4px;
  font-size: 11px;
  font-weight: 800;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--muted);
}
.settings-perm-toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 9px 2px;
  border-bottom: 1px solid var(--wash);
  font-size: 14px;
  color: var(--ink);
  cursor: pointer;
}

.settings-role-add {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding-top: 12px;
  border-top: 1px solid var(--faint);
}
.settings-grow { flex: 1 1 180px; min-width: 0; }

.settings-save-bar {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 10px;
  padding-top: 12px;
  border-top: 1px solid var(--faint);
}

@media (max-width: 720px) {
  .settings-perms-table { display: none; }
  .settings-mobile-role { display: flex; }
  .settings-mobile-perms { display: block; }
  .settings-row-actions { width: 100%; margin-left: 44px; }
  .settings-list-row { align-items: flex-start; }
  .settings-save-bar { justify-content: space-between; }
}

@media (min-width: 721px) {
  .settings-mobile-role,
  .settings-mobile-perms { display: none; }
}
</style>
