import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const markers = [
  'owner@studio.local',
  'demo1234',
  'studio-channel',
  'lnk-youtube',
  'Slow living, honest reviews',
  'Page picking needs the real server',
]

const assets = join(process.cwd(), 'dist', 'assets')
const hits = []
for (const name of readdirSync(assets)) {
  if (!name.endsWith('.js')) continue
  const text = readFileSync(join(assets, name), 'utf8')
  for (const marker of markers) {
    if (text.includes(marker)) hits.push(`${name}: ${marker}`)
  }
}

if (hits.length > 0) {
  console.error('Mock/demo data leaked into the production bundle:')
  for (const hit of hits) console.error(`  ${hit}`)
  process.exit(1)
}

console.log('Production bundle contains no mock/demo data.')
