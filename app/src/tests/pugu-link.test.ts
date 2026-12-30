import { describe, expect, it } from 'vitest'
import { safeHandoffUrl } from '@/core/oauth'
import { getPuguLinkStatus, linkPugu, unlinkPugu, getBrandBrain, applyBrandBrain, getPuguSyncState, retryPuguSync } from '@/mock/api'

describe('safeHandoffUrl', () => {
  it('allows first-party Teenueng https URLs', () => {
    expect(safeHandoffUrl('https://pugu.teenueng.com/integrations/huuk/authorize?state=x')).toContain(
      'pugu.teenueng.com',
    )
  })

  it('rejects anything else', () => {
    expect(safeHandoffUrl('http://pugu.teenueng.com/x')).toBeNull()
    expect(safeHandoffUrl('http://127.0.0.1:8790/integrations/huuk/authorize?state=x')).toContain(
      '127.0.0.1:8790',
    )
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

describe('mock Brand Brain', () => {
  it('requires a link before reading', async () => {
    await expect(getBrandBrain()).rejects.toThrow(/link a Pugu workspace/)
  })

  it('reads all four sections and applies voice/audience', async () => {
    await linkPugu()
    try {
      const brain = await getBrandBrain()
      expect(brain.voices.map((v) => v.id)).toEqual(['v1'])
      expect(brain.audiences.map((a) => a.id)).toEqual(['a1'])
      expect(brain.products.map((p) => p.id)).toEqual(['p1'])
      expect(brain.pillars.map((p) => p.id)).toEqual(['m1'])
      await expect(applyBrandBrain({})).rejects.toThrow(/name a voice_id/)
      await expect(applyBrandBrain({ voiceId: 'nope' })).rejects.toThrow(/unknown/)
      const applied = await applyBrandBrain({ voiceId: 'v1', audienceId: 'a1' })
      expect(applied).toMatchObject({ ok: true, voice: 'warm, direct', audience: 'City creators' })
    } finally {
      await unlinkPugu()
    }
  })
})

describe('mock Pugu sync state', () => {
  it('starts empty, records retried rows as synced, and can unlink', async () => {
    expect((await getPuguSyncState()).rows).toEqual([])
    await linkPugu()
    try {
      await expect(retryPuguSync('post:p-1')).resolves.toMatchObject({ ok: true })
      const state = await getPuguSyncState()
      expect(state.rows.map((r) => r.huukId)).toEqual(['post:p-1'])
      expect(state.rows[0].status).toBe('synced')
    } finally {
      await unlinkPugu()
    }
  })

  it('requires a link before retrying', async () => {
    await expect(retryPuguSync('post:p-1')).rejects.toThrow(/link a Pugu workspace/)
  })
})
