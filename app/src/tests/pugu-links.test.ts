import { describe, expect, it } from 'vitest'
import { puguEntryUrl, puguSheetRowUrl, huukPostUrl, huukContentUrl } from '@/core/pugu'

describe('Pugu deep links', () => {
  it('builds sheet links with workspace and huukId', () => {
    expect(puguSheetRowUrl('7', 'post:p-1')).toBe(
      'https://pugu.teenueng.com/sheet/content-calendar/post%3Ap-1?workspace=7',
    )
  })

  it('falls back to the sheet root without workspace or entry', () => {
    expect(puguSheetRowUrl('')).toBe('https://pugu.teenueng.com/sheet/content-calendar')
    expect(puguSheetRowUrl('', 'post:p-1')).toBe(
      'https://pugu.teenueng.com/sheet/content-calendar/post%3Ap-1',
    )
  })

  it('builds entry links with type, workspace and entry', () => {
    expect(puguEntryUrl('voice', '7', 'v-1')).toBe(
      'https://pugu.teenueng.com/entries?type=voice&workspace=7&entry=v-1',
    )
  })

  it('falls back to the entry list without workspace or entry', () => {
    expect(puguEntryUrl('audiences', '', '')).toBe(
      'https://pugu.teenueng.com/entries?type=audiences',
    )
    expect(puguEntryUrl('products', '7', '')).toBe(
      'https://pugu.teenueng.com/entries?type=products&workspace=7',
    )
  })

  it('builds Huuk deep links for the Pugu side', () => {
    expect(huukPostUrl('p-1')).toBe('https://huuk.teenueng.com/#/plan?post=p-1')
    expect(huukContentUrl('c-1')).toBe('https://huuk.teenueng.com/#/studio/c-1')
  })
})
