#!/usr/bin/env bun
/**
 * Local mock of the Pugu integration API Huuk expects.
 * Contract: docs/PUGU_INTEGRATION.md
 *
 *   bun ops/scripts/mock-pugu.mjs
 *   PUGU_API_URL=http://127.0.0.1:8790 PUGU_SERVICE_TOKEN=mock-pugu-service
 */
const port = Number(process.env.PUGU_MOCK_PORT || 8790)
const serviceToken = process.env.PUGU_SERVICE_TOKEN || 'mock-pugu-service'
const workspaceToken = process.env.PUGU_MOCK_WORKSPACE_TOKEN || 'pgi_mock_workspace_7'

const brain = {
  workspaceId: 7,
  generatedAt: new Date().toISOString(),
  revision: '1',
  voice: [{ id: 'v1', title: 'Warm', tone: 'warm, direct', do: ['show process'], dont: ['hype'], examples: ['slow mornings'], updatedAt: new Date().toISOString() }],
  audiences: [{ id: 'a1', title: 'Creators', description: 'City creators', painPoints: ['time'], goals: ['reach'], channels: ['tiktok'], updatedAt: new Date().toISOString() }],
  products: [{ id: 'p1', title: 'Planner', summary: 'Plan fast', audience: 'Creators', price: 'free', differentiators: ['fast'], updatedAt: new Date().toISOString() }],
  pillars: [{ id: 'm1', title: 'Calm', message: 'Slow mornings', proofPoints: ['story'], audience: 'Creators', updatedAt: new Date().toISOString() }],
}

/** @type {Map<string, Record<string, unknown>>} */
const rows = new Map()
let failNext = false

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

function bearer(req) {
  const header = req.headers.get('authorization') || ''
  return header.startsWith('Bearer ') ? header.slice(7) : ''
}

function requireToken(req, expected) {
  const token = bearer(req)
  if (!token) return json(401, { code: 'invalid_token', message: 'missing bearer token' })
  if (token !== expected) return json(401, { code: 'invalid_token', message: 'invalid or revoked token' })
  return null
}

function upsertRows(list) {
  const written = []
  for (const row of list) {
    const id = String(row.huukId || '')
    if (!id) continue
    const previous = rows.get(id) || {}
    const next = { ...previous, ...row, huukId: id, lastSyncedAt: new Date().toISOString() }
    rows.set(id, next)
    written.push(next)
  }
  return written
}

const server = Bun.serve({
  port,
  hostname: '127.0.0.1',
  async fetch(req) {
    const url = new URL(req.url)
    if (url.pathname === '/debug/fail' && req.method === 'POST') {
      failNext = true
      return json(200, { ok: true })
    }
    if (url.pathname === '/debug/rows') {
      return json(200, { rows: [...rows.values()] })
    }
    if (url.pathname === '/integrations/huuk/authorize') {
      const redirect = url.searchParams.get('redirect_uri')
      const state = url.searchParams.get('state') || ''
      if (!redirect) return json(400, { code: 'invalid_request', message: 'redirect_uri is required' })
      const target = new URL(redirect)
      target.searchParams.set('code', 'one-time-code')
      target.searchParams.set('state', state)
      return Response.redirect(target.toString(), 302)
    }
    if (url.pathname === '/api/integrations/v1/health') {
      return json(200, { ok: true })
    }
    if (url.pathname === '/api/integrations/v1/token' && req.method === 'POST') {
      const denied = requireToken(req, serviceToken)
      if (denied) return denied
      const body = await req.json().catch(() => ({}))
      if (body.code !== 'one-time-code') {
        return json(401, { code: 'invalid_code', message: 'unknown or replayed link code' })
      }
      return json(200, {
        token: workspaceToken,
        credential: workspaceToken,
        workspaceId: '7',
        workspace_id: '7',
        workspaceName: 'Mock Pugu',
        workspace_name: 'Mock Pugu',
        scopes: ['brand:read', 'calendar:read', 'calendar:write'],
      })
    }
    if (url.pathname === '/api/integrations/v1/token/revoke' && req.method === 'POST') {
      const denied = requireToken(req, workspaceToken)
      if (denied) return denied
      return json(200, { ok: true })
    }
    if (url.pathname === '/api/integrations/v1/brand-brain') {
      const denied = requireToken(req, workspaceToken)
      if (denied) return denied
      if (failNext) {
        failNext = false
        return json(503, { code: 'unavailable', message: 'pugu is down' })
      }
      return json(200, brain)
    }
    if (url.pathname === '/api/integrations/v1/content-calendar') {
      const denied = requireToken(req, workspaceToken)
      if (denied) return denied
      if (failNext) {
        failNext = false
        return json(503, { code: 'unavailable', message: 'pugu is down' })
      }
      const since = url.searchParams.get('updatedSince')
      const list = [...rows.values()].filter((row) => !since || String(row.lastSyncedAt || '') >= since)
      return json(200, { rows: list })
    }
    if (
      (url.pathname === '/api/integrations/v1/content-calendar/upsert' ||
        url.pathname === '/api/integrations/v1/content-calendar/batch') &&
      req.method === 'POST'
    ) {
      const denied = requireToken(req, workspaceToken)
      if (denied) return denied
      if (failNext) {
        failNext = false
        return json(503, { code: 'unavailable', message: 'pugu is down' })
      }
      const body = await req.json().catch(() => ({}))
      const written = upsertRows(Array.isArray(body.rows) ? body.rows : [])
      return json(200, { ok: true, rows: written })
    }
    return json(404, { code: 'not_found', message: `no mock route for ${url.pathname}` })
  },
})

console.log(`mock Pugu listening on http://127.0.0.1:${server.port}`)
