export type DataSource = 'mock' | 'http'

function wantsMock(useMock: string | boolean | undefined): boolean {
  return useMock === true || useMock === 'true'
}

export function assertNoMockInProduction(
  isProduction: boolean,
  useMock: string | boolean | undefined,
): void {
  if (isProduction && wantsMock(useMock)) {
    throw new Error(
      'VITE_USE_MOCK is a development-only demo switch; a production build cannot serve mock data.',
    )
  }
}

export function shouldUseMock(
  isProduction: boolean,
  useMock: string | boolean | undefined,
  apiUrl: string | undefined,
): boolean {
  if (isProduction) return false
  return wantsMock(useMock) || !apiUrl
}
