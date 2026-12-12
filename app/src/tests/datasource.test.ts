import { describe, expect, it } from 'vitest'
import { assertNoMockInProduction, shouldUseMock } from '@/api/dataSource'

describe('data-source guard', () => {
  it('refuses the in-memory mock in a production build', () => {
    expect(() => assertNoMockInProduction(true, 'true')).toThrow(/VITE_USE_MOCK/)
    expect(() => assertNoMockInProduction(true, true)).toThrow(/VITE_USE_MOCK/)
  })

  it('allows a normal production build with the API base unset (same-origin /api)', () => {
    expect(() => assertNoMockInProduction(true, undefined)).not.toThrow()
    expect(() => assertNoMockInProduction(true, '')).not.toThrow()
  })

  it('never selects the mock in production, even with the demo flag set', () => {
    expect(shouldUseMock(true, 'true', undefined)).toBe(false)
    expect(shouldUseMock(true, undefined, undefined)).toBe(false)
    expect(shouldUseMock(true, undefined, 'https://api.huuk.example')).toBe(false)
  })

  it('keeps the mock available for development', () => {
    expect(shouldUseMock(false, undefined, undefined)).toBe(true)
    expect(shouldUseMock(false, 'true', 'https://api.huuk.example')).toBe(true)
    expect(shouldUseMock(false, undefined, 'https://api.huuk.example')).toBe(false)
    expect(shouldUseMock(false, 'false', undefined)).toBe(true)
  })
})
