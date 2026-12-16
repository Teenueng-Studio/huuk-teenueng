// Deep links between Huuk and Pugu (#48). Navigation only — data always
// flows through the server integration, never cross-origin calls. Huuk only
// ever knows a Pugu entry by the ids Pugu itself returned (brand-brain
// entries, content-calendar huukIds); unknown ids fall back to the list or
// sheet root instead of a blank screen.

const PUGU_WEB = 'https://pugu.teenueng.com'

function query(params: Record<string, string | undefined>): string {
  const parts = Object.entries(params)
    .filter((entry): entry is [string, string] => typeof entry[1] === 'string' && entry[1] !== '')
    .map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(value)}`)
  return parts.length ? `?${parts.join('&')}` : ''
}

/** Pugu content-calendar sheet, optionally scrolled to one row by huukId. */
export function puguSheetRowUrl(puguWorkspaceId: string, huukId?: string): string {
  if (!huukId) return `${PUGU_WEB}/sheet/content-calendar${query({ workspace: puguWorkspaceId })}`
  return `${PUGU_WEB}/sheet/content-calendar/${encodeURIComponent(huukId)}${query({ workspace: puguWorkspaceId })}`
}

/** Pugu brand-brain entry list, optionally deep-linked to one entry. */
export function puguEntryUrl(entryType: string, puguWorkspaceId?: string, entryId?: string): string {
  if (!puguWorkspaceId && !entryId) return `${PUGU_WEB}/entries?type=${encodeURIComponent(entryType)}`
  if (!entryId) return `${PUGU_WEB}/entries${query({ type: entryType, workspace: puguWorkspaceId })}`
  return `${PUGU_WEB}/entries${query({ type: entryType, workspace: puguWorkspaceId, entry: entryId })}`
}

/** Canonical Huuk links, for Pugu's "Open in Huuk" actions (docs + tooltips). */
export function huukPostUrl(postId: string): string {
  return `https://huuk.teenueng.com/#/plan?post=${encodeURIComponent(postId)}`
}

export function huukContentUrl(contentId: string): string {
  return `https://huuk.teenueng.com/#/studio/${encodeURIComponent(contentId)}`
}
