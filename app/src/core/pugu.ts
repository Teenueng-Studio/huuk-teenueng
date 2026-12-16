// Pugu deep links (navigation only — data flows through the server API).
// Entry-level links gain an entry id in #48; rows link the sheet today.

const PUGU_WEB = 'https://pugu.teenueng.com'

export function puguSheetRowUrl(puguWorkspaceId: string, huukId: string): string {
  const entry = encodeURIComponent(huukId)
  if (!puguWorkspaceId) return `${PUGU_WEB}/sheet/content-calendar/${entry}`
  const ws = encodeURIComponent(puguWorkspaceId)
  return `${PUGU_WEB}/sheet/content-calendar/${entry}?workspace=${ws}`
}

export function puguEntryUrl(entryType: string, puguWorkspaceId: string, entryId?: string): string {
  const type = encodeURIComponent(entryType)
  if (!puguWorkspaceId) return `${PUGU_WEB}/entries?type=${type}`
  const ws = encodeURIComponent(puguWorkspaceId)
  if (!entryId) return `${PUGU_WEB}/entries?type=${type}&workspace=${ws}`
  return `${PUGU_WEB}/entries?type=${type}&workspace=${ws}&entry=${encodeURIComponent(entryId)}`
}
