export const PERMISSIONS = [
  'setup.write',
  'users.manage',
  'posts.write',
  'posts.lock',
  'metrics.import',
  'finance.write',
  'brand.write',
  'ideas.write',
  'hashtags.write',
  'platforms.manage',
  'content.write',
  'content.publish',
  'content.delete',
  'campaigns.write',
  'campaigns.delete',
] as const

export type Permission = (typeof PERMISSIONS)[number]

export interface PlatformGoal {
  platform: string
  start: number
  goal: number
}

export const platformGoals: PlatformGoal[] = [
  { platform: 'Facebook', start: 18420, goal: 35000 },
  { platform: 'Instagram', start: 12860, goal: 110000 },
  { platform: 'TikTok', start: 9640, goal: 108000 },
  { platform: 'Youtube', start: 4210, goal: 80000 },
]

export function plus7(dateStr: string): string {
  const d = new Date(dateStr + 'T00:00:00')
  d.setDate(d.getDate() + 7)
  return d.toISOString().slice(0, 10)
}
