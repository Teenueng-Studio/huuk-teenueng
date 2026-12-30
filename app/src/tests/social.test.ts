// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest'
import * as api from '@/mock/api'

describe('Meta Facebook publishing (mock)', () => {
  it('publishes to a connected Meta Page', async () => {
    const result = await api.publishContentSocial('c-welcome', {
      platform: 'facebook',
      message: 'Hello from Huuk',
      link: 'https://example.com/post',
    })
    expect(result.platform).toBe('facebook')
    expect(result.externalId).toContain('_')
    expect(result.url).toContain('facebook.com')
    expect(result.publishedAt).toBeTruthy()
  })

  it('rejects an oversized message', async () => {
    await expect(api.publishContentSocial('c-welcome', { platform: 'facebook', message: 'x'.repeat(60001) }))
      .rejects.toThrow(/message/)
  })

  it('publishes to Threads once connected', async () => {
    await api.connectPlatform('threads', '@studio')
    const result = await api.publishContentSocial('c-welcome', {
      platform: 'threads',
      message: 'Hello Threads',
    })
    expect(result.platform).toBe('threads')
    expect(result.url).toContain('threads.com')
  })

  it('requires a hero image before publishing to Instagram', async () => {
    await expect(api.publishContentSocial('c-welcome', {
      platform: 'instagram',
      message: 'Hello Instagram',
    })).rejects.toThrow(/hero image/)
  })
})

describe('X and TikTok publishing (mock)', () => {
  it('publishes text to X once connected', async () => {
    await api.connectPlatform('x', '@studio')
    const result = await api.publishContentSocial('c-welcome', {
      platform: 'x',
      message: 'Hello X',
    })
    expect(result.platform).toBe('x')
    expect(result.url).toContain('x.com/i/status/')
  })

  it('rejects over-long X text', async () => {
    await expect(api.publishContentSocial('c-welcome', {
      platform: 'x',
      message: 'x'.repeat(281),
    })).rejects.toThrow(/280/)
  })

  it('publishes to TikTok once connected with a video URL', async () => {
    await api.connectPlatform('tiktok', '@studio')
    const created = await api.createContent({ title: 'Clip', videoUrl: 'https://example.com/clip.mp4' })
    const result = await api.publishContentSocial(created.id, {
      platform: 'tiktok',
      message: 'Hello TikTok',
      privacyLevel: 'SELF_ONLY',
    })
    expect(result.platform).toBe('tiktok')
    expect(result.url).toContain('tiktok.com')
  })

  it('requires a public video URL for TikTok', async () => {
    await expect(api.publishContentSocial('c-welcome', {
      platform: 'tiktok',
      message: 'Hello TikTok',
    })).rejects.toThrow(/video URL/)
  })

  it('refuses TikTok Direct Post without an explicit privacy choice', async () => {
    await api.connectPlatform('tiktok', '@studio')
    const created = await api.createContent({ title: 'Clip 2', videoUrl: 'https://example.com/clip.mp4' })
    await expect(api.publishContentSocial(created.id, {
      platform: 'tiktok',
      message: 'Hello TikTok',
    })).rejects.toThrow(/privacy/)
  })
})
