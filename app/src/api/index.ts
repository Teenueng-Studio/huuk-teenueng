// Data-source switch.
//
// - dev without VITE_API_URL (or VITE_USE_MOCK=true) → in-memory mock
// - otherwise                                       → HTTP client → Rust backend
//
// The mock is a dynamic import behind a build-time condition: production
// builds fold it to false, so Vite drops the branch and no mock code ships.
import type { Api } from './contract'
import * as http from './http'
import { assertNoMockInProduction } from './dataSource'

assertNoMockInProduction(import.meta.env.PROD, import.meta.env.VITE_USE_MOCK)

const useMock = !import.meta.env.PROD && (
  import.meta.env.VITE_USE_MOCK === 'true' || !import.meta.env.VITE_API_URL
)

/** True when the app runs on the in-memory mock (dev / explicit opt-in). */
export const usingMock = useMock

const api: Api = useMock
  ? (await import('@/mock/api')).mockApi
  : http

export default api
