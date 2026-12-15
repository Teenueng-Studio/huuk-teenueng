import { describe, expect, it } from 'vitest'
import { safeHandoffUrl } from '@/core/oauth'
import { getPuguLinkStatus, linkPugu, unlinkPugu } from '@/mock/api'

describe('safeHandoffUrl', () => {
  it('allows first-party Teenueng https URLs', () => {
    expect(safeHandoffUrl('https://pugu.teenueng.com/integrations/huuk/authorize?state=x')).toContain(
      'pugu.teenueng.com',
    )
  })

  it('rejects anything else', () => {
    expect(safeHandoffUrl('http://pugu.teenueng.com/x')).toBeNull()
    expect(safeHandoffUrl('https://composio.dev.evil.example/link')).toBeNull()
    expect(safeHandoffUrl('https://evil.example/link')).toBeNull()
    expect(safeHandoffUrl('not a url')).toBeNull()
  })
})

describe('mock Pugu link', () => {
  it('starts unlinked, links, reports status, and unlinks', async () => {
    expect((await getPuguLinkStatus()).linked).toBe(false)
    const link = await linkPugu()
    expect(link.url).toContain('pugu.test')
    const status = await getPuguLinkStatus()
    expect(status.linked).toBe(true)
    expect(status.puguWorkspaceName).toBe('Acme')
    await expect(linkPugu()).rejects.toThrow(/already linked/)
    await expect(unlinkPugu()).resolves.toMatchObject({ ok: true })
    expect((await getPuguLinkStatus()).linked).toBe(false)
  })
})
