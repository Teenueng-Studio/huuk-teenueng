// Shared OAuth hand-off: ask the server to create the CSRF state, then send the
// browser to the provider's own login page. Used by the connection dialog and
// by the live mirror's "reconnect" action.
import api from '@/api'
import type { PlatformId } from './platforms'
import { t } from './i18n'

// Provider hosts this app will ever redirect to (defense against a compromised
// or misconfigured API response).
const ALLOWED_OAUTH_HOSTS = [
  'facebook.com',
  'www.facebook.com',
  'accounts.google.com',
  'www.tiktok.com',
  'threads.com',
  'www.threads.com',

]

export function safeAuthorizeUrl(raw: string): string | null {
  try {
    const url = new URL(raw)
    if (url.protocol !== 'https:') return null
    const composioHost =
      url.hostname === 'composio.dev' || url.hostname.endsWith('.composio.dev')
    if (!composioHost && !ALLOWED_OAUTH_HOSTS.some((host) => url.hostname === host)) return null
    return url.toString()
  } catch {
    return null
  }
}

/**
 * Safe target for the first-party Pugu handoff: https on a Teenueng domain
 * only. Composio links keep using {@link safeAuthorizeUrl}.
 */
export function safeHandoffUrl(raw: string): string | null {
  try {
    const url = new URL(raw)
    const host = url.hostname.toLowerCase()
    const local = host === 'localhost' || host === '127.0.0.1'
    if (url.protocol === 'http:' && local) return url.toString()
    if (url.protocol !== 'https:') return null
    if (host === 'teenueng.com' || host.endsWith('.teenueng.com')) return url.toString()
    return null
  } catch {
    return null
  }
}

/**
 * Starts the Pugu workspace handoff for the active workspace and redirects
 * the browser to Pugu's authorize page. Backend failures surface as the
 * returned string; null means navigating away.
 */
export async function beginPuguLink(): Promise<string | null> {
  try {
    const res = await api.linkPugu()
    const target = safeHandoffUrl(res.url)
    if (!target) return t('slogin.badRedirect')
    window.location.href = target
    return null
  } catch (e) {
    return e instanceof Error ? e.message : String(e)
  }
}

/**
 * Starts the OAuth flow for `platform` and redirects the browser on success.
 * Returns an error message when the provider is not configured or the URL is
 * unsafe; returns null when the browser is navigating away.
 */
export async function beginOAuth(platform: PlatformId): Promise<string | null> {
  try {
    const res = await api.startOauth(platform)
    if (res.mode === 'redirect' && res.url) {
      const target = safeAuthorizeUrl(res.url)
      if (!target) return t('slogin.badRedirect')
      window.location.href = target
      return null
    }
    return t('slogin.notConfigured')
  } catch (e) {
    return e instanceof Error ? e.message : String(e)
  }
}

/** Connect readiness of one catalog row. Managed OAuth is always ready; an
 * unmanaged toolkit is ready once its one-time Auth Config exists. */
export type ToolkitConnectState = 'ready' | 'setup-needed'

export function toolkitConnectState(toolkit: {
  managed: boolean
  hasAuthConfig: boolean
}): ToolkitConnectState {
  return toolkit.managed || toolkit.hasAuthConfig ? 'ready' : 'setup-needed'
}

/**
 * Starts the generic Composio Connect Link for any `toolkit` and redirects the
 * browser on success. Backend failures (e.g. the actionable missing-Auth-Config
 * message) surface as the returned string; null means navigating away.
 */
export async function beginToolkitConnect(toolkit: string): Promise<string | null> {
  try {
    const res = await api.connectComposioToolkit(toolkit)
    if (res.mode === 'redirect' && res.url) {
      const target = safeAuthorizeUrl(res.url)
      if (!target) return t('slogin.badRedirect')
      window.location.href = target
      return null
    }
    return t('slogin.notConfigured')
  } catch (e) {
    return e instanceof Error ? e.message : String(e)
  }
}
