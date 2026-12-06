// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import * as api from '@/mock/api'
import { linkPage } from '@/mock/db'
import type { LinkPageInput } from '@/mock/db'
import LinkPageView from '@/components/ui/LinkPageView.vue'

const demo = (): LinkPageInput => ({
  title: 'Studio Channel',
  bio: 'Slow living, honest reviews.',
  slug: 'studio-channel',
  avatarUrl: '',
  theme: 'light',
  accent: '#111111',
  published: true,
  links: [
    { id: 'one', label: 'Shop', url: 'https://example.com/shop', enabled: true },
    { id: 'two', label: 'Private', url: 'https://example.com/private', enabled: false },
  ],
})

beforeEach(() => {
  Object.assign(linkPage, {
    ...demo(),
    updatedAt: '2026-03-01 09:00',
  })
})

describe('link page API', () => {
  it('rejects unsafe link schemes', async () => {
    await expect(
      api.saveLinkPage({
        ...demo(),
        links: [{ id: 'bad', label: 'Bad', url: 'javascript:alert(1)', enabled: true }],
      }),
    ).rejects.toThrow(/https/)
  })

  it('requires a slug before publishing', async () => {
    await expect(api.saveLinkPage({ ...demo(), slug: '', published: true })).rejects.toThrow(/page link/i)
  })

  it('serves enabled links publicly, case-insensitively', async () => {
    await api.saveLinkPage(demo())
    const page = await api.getPublicLinkPage('STUDIO-CHANNEL')
    expect(page.title).toBe('Studio Channel')
    expect(page.links.map((link) => link.label)).toEqual(['Shop'])
  })

  it('hides unpublished pages from the public route', async () => {
    await api.saveLinkPage({ ...demo(), published: false })
    await expect(api.getPublicLinkPage('studio-channel')).rejects.toThrow(/not found/i)
  })
})

describe('LinkPageView', () => {
  it('renders the profile and only enabled links', () => {
    const w = mount(LinkPageView, {
      props: {
        page: { ...demo(), updatedAt: '2026-03-01 09:00' },
      },
    })
    expect(w.text()).toContain('Studio Channel')
    expect(w.text()).toContain('Slow living, honest reviews.')
    expect(w.findAll('.lpv-link')).toHaveLength(1)
    expect(w.text()).toContain('Shop')
    expect(w.text()).not.toContain('Private')
    w.unmount()
  })
})
