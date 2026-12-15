import { describe, expect, it } from 'vitest'
import { toolkitConnectState } from '@/core/oauth'
import { connectComposioToolkit, listComposioToolkits } from '@/mock/api'

describe('connector catalog readiness', () => {
  it('marks managed toolkits ready without an Auth Config', () => {
    expect(toolkitConnectState({ managed: true, hasAuthConfig: false })).toBe('ready')
  })

  it('marks unmanaged toolkits ready once the Auth Config exists', () => {
    expect(toolkitConnectState({ managed: false, hasAuthConfig: true })).toBe('ready')
  })

  it('asks for setup when neither managed nor configured', () => {
    expect(toolkitConnectState({ managed: false, hasAuthConfig: false })).toBe('setup-needed')
  })
})

describe('mock connector catalog', () => {
  it('lists toolkits with the fields the catalog UI renders', async () => {
    const toolkits = await listComposioToolkits()
    expect(toolkits.length).toBeGreaterThan(0)
    for (const tool of toolkits) {
      expect(tool.slug).toBeTruthy()
      expect(tool.name).toBeTruthy()
      expect(typeof tool.toolsCount).toBe('number')
      expect(typeof tool.managed).toBe('boolean')
      expect(typeof tool.hasAuthConfig).toBe('boolean')
    }
  })

  it('connects a ready toolkit in mock mode', async () => {
    await expect(connectComposioToolkit('facebook')).resolves.toMatchObject({ mode: 'mock' })
  })

  it('rejects a toolkit without an Auth Config with an actionable message', async () => {
    await expect(connectComposioToolkit('tiktok')).rejects.toThrow(/Auth Config/)
  })
})
