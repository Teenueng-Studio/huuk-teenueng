#!/usr/bin/env bun
import { SQL } from 'bun'
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dir, '..', '..')
const DATA_DIR = path.join(ROOT, 'data')
const BACKUP_DIR = path.join(DATA_DIR, 'backups')

const argv = process.argv.slice(2)
const command = argv[0] && !argv[0].startsWith('-') ? argv.shift() : 'seed'
const flags = {}
for (let i = 0; i < argv.length; i += 1) {
  const arg = argv[i]
  if (!arg.startsWith('--')) continue
  const key = arg.slice(2)
  const next = argv[i + 1]
  if (next && !next.startsWith('--')) {
    flags[key] = next
    i += 1
  } else {
    flags[key] = true
  }
}

const OPT = {
  api: flags.api || process.env.HUUK_API || 'http://127.0.0.1:8787',
  email: flags.email || 'thontrapoowadol@gmail.com',
  name: flags.name || 'Thontrapoowadol',
  username: flags.username || 'thontrapoowadol',
  password: flags.password || 'thont-demo-2026',
  workspace: flags.workspace || 'Thont Studio',
  adminEmail: flags['admin-email'] || process.env.ADMIN_EMAIL || 'owner@studio.local',
  adminPassword: flags['admin-password'] || process.env.ADMIN_PASSWORD || 'demo1234',
  snapshot: flags.snapshot || path.join(DATA_DIR, 'content-planner.json'),
  manifest: flags.manifest || path.join(DATA_DIR, '.thont-seed-manifest.json'),
  dbUrl: flags['db-url'] || process.env.DATABASE_URL || '',
  delay: Number(flags.delay ?? 220),
  reset: Boolean(flags.reset),
}

const DEFAULT_DB_URL = 'postgres://huuk:huuk_dev_password@127.0.0.1:5432/huuk_db'
const TODAY = new Date()
const TODAY_ISO = isoDate(TODAY.getUTCFullYear(), TODAY.getUTCMonth() + 1, TODAY.getUTCDate())

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

function pad2(n) {
  return String(n).padStart(2, '0')
}

function isoDate(year, month, day) {
  return `${year}-${pad2(month)}-${pad2(day)}`
}

function lastDayOf(year, month) {
  return new Date(Date.UTC(year, month, 0)).getUTCDate()
}

function addDays(dateStr, days) {
  const d = new Date(`${dateStr}T00:00:00Z`)
  d.setUTCDate(d.getUTCDate() + days)
  return d.toISOString().slice(0, 10)
}

function rfc3339(dateStr, time = '09:00:00') {
  return `${dateStr}T${time}Z`
}

function stampNow() {
  return new Date().toISOString().replace(/\.\d{3}Z$/, 'Z')
}

function hashSeed(value) {
  let h = 2166136261
  for (let i = 0; i < value.length; i += 1) {
    h ^= value.charCodeAt(i)
    h = Math.imul(h, 16777619)
  }
  return h >>> 0
}

function prng(seed) {
  let a = seed >>> 0
  return () => {
    a |= 0
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function pick(rng, list) {
  return list[Math.floor(rng() * list.length) % list.length]
}

function shuffle(rng, list) {
  const copy = [...list]
  for (let i = copy.length - 1; i > 0; i -= 1) {
    const j = Math.floor(rng() * (i + 1))
    ;[copy[i], copy[j]] = [copy[j], copy[i]]
  }
  return copy
}

function titleCase(value) {
  return value.replace(/(^|\s)\S/g, (m) => m.toUpperCase())
}

class ApiClient {
  constructor({ base, token = null, workspaceId = null, delay = 220 }) {
    this.base = base.replace(/\/+$/, '')
    this.token = token
    this.workspaceId = workspaceId
    this.delay = delay
  }

  async request(method, endpoint, body) {
    await sleep(this.delay)
    for (let attempt = 0; attempt < 7; attempt += 1) {
      const headers = { accept: 'application/json' }
      if (body !== undefined) headers['content-type'] = 'application/json'
      if (this.token) headers.authorization = `Bearer ${this.token}`
      if (this.workspaceId) headers['x-workspace-id'] = this.workspaceId
      let response
      try {
        response = await fetch(`${this.base}${endpoint}`, {
          method,
          headers,
          body: body === undefined ? undefined : JSON.stringify(body),
          signal: AbortSignal.timeout(45000),
        })
      } catch (error) {
        if (attempt === 6) throw error
        await sleep(1200)
        continue
      }
      if (response.status === 429) {
        const retry = Number(response.headers.get('retry-after') || '6')
        await sleep((retry + 1) * 1000)
        continue
      }
      const text = await response.text()
      let data = null
      if (text) {
        try {
          data = JSON.parse(text)
        } catch {
          data = text
        }
      }
      if (!response.ok) {
        const message =
          data?.error?.message || data?.error || data?.message || (typeof data === 'string' ? data : response.statusText)
        throw new Error(`${method} ${endpoint} -> ${response.status}: ${message}`)
      }
      return data
    }
    throw new Error(`too many retries for ${method} ${endpoint}`)
  }

  get(endpoint) {
    return this.request('GET', endpoint)
  }

  post(endpoint, body) {
    return this.request('POST', endpoint, body)
  }

  patch(endpoint, body) {
    return this.request('PATCH', endpoint, body)
  }

  put(endpoint, body) {
    return this.request('PUT', endpoint, body)
  }

  del(endpoint) {
    return this.request('DELETE', endpoint)
  }
}

async function login(client, email, password) {
  const result = await client.post('/api/auth/login', { email, password })
  client.token = result.token
  return result
}

const PILLARS = ['Slow Living', 'Honest Reviews', 'Behind the Scenes', 'Seasonal']
const FORMATS = ['Short-video', 'Long-video']
const GOALS = ['Reach 100K', '10K subscribe']
const PLATFORMS = ['Instagram', 'TikTok', 'Facebook', 'Youtube']
const STATUSES = ['Start', 'Design', 'Dev', 'Done']

const TAG_GROUPS = [
  {
    title: 'Reach',
    tags: ['slowliving', 'slowlivingth', 'slowlivingideas', 'quietlife', 'intentionaliving', 'simplify'],
  },
  {
    title: 'Niche',
    tags: ['slowmorning', 'homeroutine', 'deskreset', 'selfcare', 'routineideas', 'homecafe'],
  },
  {
    title: 'Branded',
    tags: ['thontstudio', 'maderoomforslow', 'honestreview', 'behindthescenes', 'studiolife'],
  },
  {
    title: 'Seasonal',
    tags: ['newyearreset', 'songkran', 'midyearreset', 'cozyseason', 'giftguide', 'yearend'],
  },
  {
    title: 'Collab',
    tags: ['brandcollab', 'creatorcommunity', 'slowbusiness', 'ugc', 'partnership'],
  },
  {
    title: 'Launch',
    tags: ['newseries', 'homecafeseries', 'giftguide', 'yearendit', 'slowseason'],
  },
]

const SLOW_TOPICS = [
  'A slow morning with no phone',
  'The Sunday reset that actually works',
  'Five-minute tidy before bed',
  'The one-thing-a-day rule',
  'My coffee ritual, slowly',
  'A digital sunset at 9pm',
  'Home cafe on a rainy morning',
  'The seasonal wardrobe reset',
  'A reading nook by the window',
  'A mindful grocery run',
  'The art of doing one thing',
  'A walk without headphones',
  'Slow breakfast, no rush',
  'The ten-minute balcony garden',
  'A candlelit evening routine',
  'The paper planner comeback',
  'A no-spend weekend',
  'The quiet hour',
  'Laundry, but make it calm',
  'A slow start to Monday',
  'The evening wind-down menu',
  'A rainy day at home',
  'The one-pan dinner',
  'A slow Sunday in Bangkok',
  'The five-sense check-in',
  'A screen-free afternoon',
  'The weekly home reset',
  'A slow morning in Chiang Mai',
  'The comfort food list',
  'A gentle end to the year',
]

const REVIEW_TOPICS = [
  'I used the viral desk lamp for six months',
  'Is the 2,000 baht kettle worth it?',
  'Budget versus premium bedding',
  'Three organizers that lasted a year',
  'My honest thoughts on the standing desk',
  'What I stopped buying this year',
  'A year with the same tote bag',
  'Kitchen tools I actually use',
  'The linen sheets, six months later',
  'An honest review of my camera bag',
  'The best 500 baht purchase of the year',
  'Two years with the same headphones',
  'The slow-living books worth keeping',
  'A no-buy month: what I learned',
  'The capsule wardrobe experiment',
  'The reusable bottle lineup',
  'What survived my desk setup',
  'The budget coffee grinder test',
  'A year of the same skincare',
  'The home office chair, revisited',
  'Three subscriptions I kept',
  'The overrated kitchen gadgets',
  'An honest look at my camera gear',
  'The 300 baht lamp that surprised me',
  'Two years of the same journal',
  'The best thrift find this year',
  'What I regret buying for the studio',
  'The quiet tech in my bag',
  'An honest review of my editing laptop',
  'The slow wardrobe add-ons I love',
]

const BTS_TOPICS = [
  'Planning a month of content in one hour',
  'What I shoot with',
  'A week of filming, honestly',
  'My editing workflow',
  'How I choose brand partners',
  'A tour of the studio corner',
  'Mistakes from year one',
  'What changed after two years',
  'The shot list behind a slow vlog',
  'How I batch-film Sundays',
  'The outtakes I almost deleted',
  'My lighting setup, simplified',
  'How I write captions that sound like me',
  'The content calendar, unedited',
  'A day of admin and emails',
  'How I archive old posts',
  'The gear I sold this year',
  'What a brand pitch looks like',
  'Filming the same corner for two years',
  'My colour grade recipe',
  'How I plan a campaign in Notion',
  'The weekly review ritual',
  'The one-hour photo dump',
  'Behind the gift guide shoot',
  'A quiet day of filming',
  'What I keep in my camera bag',
  'The making of a home cafe post',
  'How I say no to collabs',
  'My end-of-year archive ritual',
  'The first video versus now',
]

const SEASONAL_BY_MONTH = {
  1: ['New year, same calm', 'A gentle January reset', 'The one-word plan for the year', 'Slow goals that stick'],
  2: ['A quiet Valentine at home', 'The home cafe date night', 'A love letter to slow mornings', 'February reading list'],
  3: ['Spring home refresh', 'The wardrobe edit', 'A lighter desk setup', 'March reset checklist'],
  4: ['Songkran, slowly', 'A quiet Songkran at home', 'The Songkran home reset', 'Water, rest, and reset'],
  5: ['The home cafe series', 'A slow May morning', 'The balcony herbal garden', 'May reading list'],
  6: ['Mid-year reset', 'The half-year review', 'A slower summer start', 'The six-month wardrobe check'],
  7: ['A rainy July routine', 'The winter blanket edit', 'July desk refresh', 'The comfort food list'],
  8: ['A quiet August', 'The books that slowed me down', 'The one-hour August reset', 'A late-summer home cafe'],
  9: ['Cozy season kickoff', 'The September reset', 'A softer evening routine', 'The 9.9 slow shopping list'],
  10: ['The October home refresh', 'A slow Halloween at home', 'The 10.10 home edit', 'A rainy day reading list'],
  11: ['The gift guide that is not loud', '11.11 things we actually use', 'A slow November weekend', 'The cozy corner update'],
  12: ['12.12 and a quieter end of year', 'The year in review', 'A slow December morning', 'The gift of doing less'],
}

const HOOKS = {
  'Slow Living': [
    'POV: you choose the slower option',
    'A small ritual that changed my week',
    'This is your sign to slow down',
    'No phone, just coffee',
    'The calm version of a busy day',
    'You do not need a new routine, just a smaller one',
  ],
  'Honest Reviews': [
    'I used it for six months so you do not have to',
    'The honest version nobody posts',
    'Worth the money? Let us talk',
    'What I would buy again, and what I would skip',
    'The quiet review after the hype',
    'Two years later, here is the truth',
  ],
  'Behind the Scenes': [
    'Behind the scenes of a quiet week',
    'Here is the messy middle',
    'What it actually takes',
    'The part of content creation nobody films',
    'A look inside the process',
    'From idea to post, honestly',
  ],
  Seasonal: [
    'A seasonal reset, without the pressure',
    'The gentle version of a new season',
    'A slower way to start the month',
    'What I am keeping and what I am letting go',
    'A small seasonal ritual',
    'The calm checklist for this month',
  ],
}

const CAPTIONS = {
  'Slow Living': [
    'A small ritual I keep coming back to. What is one slow habit you are protecting this month?',
    'No rush, no notifications, just a little room to breathe. Save this for your next quiet morning.',
    'The slower option is often the better one. Here is how it looked this week.',
    'A gentle reminder that rest is part of the work. Tell me your favourite way to slow down.',
  ],
  'Honest Reviews': [
    'Six months of everyday use, and here is what I actually think. Ask me anything before you buy.',
    'The good, the annoying, and the part the launch video skipped. Save this for later.',
    'I would buy this again, but only for the right reason. Here is the honest breakdown.',
    'Two years in, this is what lasted and what I would skip next time.',
  ],
  'Behind the Scenes': [
    'A look at the process behind the polished version. The messy middle is where the work happens.',
    'This is what a quiet week of filming really looks like. More process, less perfection.',
    'The systems that keep this studio calm. Steal the parts that help.',
    'From a messy note to a finished post. Here is the whole path.',
  ],
  Seasonal: [
    'A gentle reset for the new month. Take what helps and leave the rest.',
    'A slower way to mark the season. Save this for your own reset day.',
    'A small checklist, no pressure. What are you making room for this month?',
    'The season does not need to be loud. Here is the quiet version.',
  ],
}

const CTAS = ['Save for later', 'Share this with a friend', 'Comment your version', 'Follow for more slow living', 'Send this to your calm friend']

const CONTENT_ITEMS = [
  {
    slug: 'the-slow-morning-experiment',
    title: 'The slow morning experiment',
    kind: 'article',
    status: 'published',
    plannedDate: '2025-01-15',
    tags: ['slowmorning', 'routine', 'experiment'],
    excerpt: 'One calm hour before the city wakes, and what it changed about the rest of the day.',
    seoTitle: 'The slow morning experiment',
    seoDescription: 'A two-year experiment in starting the day slowly, without notifications.',
    body: `# The slow morning experiment\n\nI started with one rule: no phone for the first hour. No inbox, no analytics, no scrolling. Just coffee, a notebook, and whatever the morning wanted to be.\n\n## What I noticed\n\n- The first post of the day got easier to write\n- I stopped confusing urgency with importance\n- The quiet hour became the most reliable part of my creative work\n\nThe experiment lasted longer than I expected. Two years later, it is still the first thing I protect in my calendar.\n\n> A calm start does not make the day smaller. It makes the day yours.`,
  },
  {
    slug: 'about-thont-studio',
    title: 'About Thont Studio',
    kind: 'page',
    status: 'published',
    plannedDate: '2025-01-20',
    tags: ['about', 'studio'],
    excerpt: 'Slow living, honest reviews, and a small studio in Bangkok.',
    seoTitle: 'About Thont Studio',
    seoDescription: 'The story and values behind Thont Studio.',
    body: `# About Thont Studio\n\nThont Studio is a small, independent content studio built around one idea: make room for slow.\n\nWe film routines, review the things we actually use, and show the process behind the work. No hype, no fake urgency, no pretending the mess is not there.\n\n\nIf you are a brand that cares about thoughtful work, the door is open.`,
  },
  {
    slug: 'work-with-me',
    title: 'Work with Thont Studio',
    kind: 'page',
    status: 'published',
    plannedDate: '2025-03-01',
    tags: ['collab', 'work-with-me'],
    excerpt: 'Partnerships, honest reviews, and long-form collaborations.',
    seoTitle: 'Work with Thont Studio',
    seoDescription: 'How to collaborate with Thont Studio.',
    body: `# Work with Thont Studio\n\nI work with a small number of brands each quarter. The fit matters more than the budget.\n\n## What I make\n\n- Honest reviews after real use\n- Slow-living series and recurring segments\n- Photography and short-form for thoughtful products\n\n## What I do not make\n\n- Fake urgency or misleading claims\n- Reviews without using the product first\n\nSend a short brief with the product, timeline, and what you want people to feel.`,
  },
  {
    slug: 'buying-less-for-a-year',
    title: 'Buying less for a year',
    kind: 'article',
    status: 'published',
    plannedDate: '2025-06-18',
    tags: ['buying-less', 'slow-wardrobe', 'review'],
    excerpt: 'A year of fewer purchases, better things, and a much quieter closet.',
    seoTitle: 'Buying less for a year',
    seoDescription: 'What happened when I stopped buying things I did not need.',
    body: `# Buying less for a year\n\nI did not set a spending ban. I set a question: would I still want this in a year?\n\n## The rules\n\n- Wait seven days before buying anything non-essential\n- Replace, do not duplicate\n- If I cannot name where it will live, it does not come home\n\nThe surprise was not the money saved. It was how much calmer the apartment felt.`,
  },
  {
    slug: 'my-honest-review-policy',
    title: 'My honest review policy',
    kind: 'article',
    status: 'published',
    plannedDate: '2025-09-05',
    tags: ['reviews', 'policy', 'studio'],
    excerpt: 'How I handle gifted products, affiliate links, and the reviews I turn down.',
    seoTitle: 'My honest review policy',
    seoDescription: 'The rules behind every review on this channel.',
    body: `# My honest review policy\n\nEvery review on this channel follows the same rules.\n\n1. I use the product for at least thirty days before filming.\n2. Gifts are labelled. Affiliate links are labelled.\n3. Brands do not get approval over the final edit.\n4. If the product is not a fit, I say so or I do not publish.\n\nTrust is the whole business. I am not going to trade it for one campaign.`,
  },
  {
    slug: 'press-kit',
    title: 'Press kit',
    kind: 'page',
    status: 'published',
    plannedDate: '2025-10-01',
    tags: ['press', 'media'],
    excerpt: 'Short bio, audience, and previous collaborations.',
    seoTitle: 'Thont Studio press kit',
    seoDescription: 'Press information for Thont Studio.',
    body: `# Press kit\n\nThont Studio is a slow-living content studio based in Bangkok.\n\n## Audience\n\n22 to 38, city creatives, mostly Thailand with a growing Southeast Asia audience.\n\n## Formats\n\nShort-form, long-form, photography, and written guides.\n\n## Previous collaborations\n\nHome, kitchen, stationery, and everyday tech brands. Full list available on request.`,
  },
  {
    slug: 'slow-travel-in-thailand',
    title: 'Slow travel in Thailand',
    kind: 'article',
    status: 'published',
    plannedDate: '2025-12-10',
    tags: ['travel', 'slowtrip', 'thailand'],
    excerpt: 'A quieter way to travel: fewer stops, longer stays, and one good notebook.',
    seoTitle: 'Slow travel in Thailand',
    seoDescription: 'A gentle guide to travelling slowly in Thailand.',
    body: `# Slow travel in Thailand\n\nThis year I traded the checklist for a slower plan: three stops, ten days, no early alarms.\n\n## What made it better\n\n- Staying long enough to find a favourite cafe\n- Taking the train instead of the flight\n- Leaving one afternoon completely empty\n\n## What I packed\n\nOne bag, two books, and a notebook. The rest was optional.`,
  },
  {
    slug: 'year-in-review-2025',
    title: 'Year in review: 2025',
    kind: 'article',
    status: 'published',
    plannedDate: '2025-12-28',
    tags: ['review', 'year-end', 'studio'],
    excerpt: 'The posts, the mistakes, and the quiet wins from the first year of Thont Studio.',
    seoTitle: 'Year in review: 2025',
    seoDescription: 'A look back at the first year of Thont Studio.',
    body: `# Year in review: 2025\n\nAt the start of the year I had a phone, a window, and a question: can content be calm?\n\n## What worked\n\n- One meaningful post per day instead of five rushed ones\n- Filming the same corner until it became a character\n- Saying no to collaborations that did not fit\n\n## What I would do differently\n\nI would start the newsletter earlier. I would also stop chasing every platform at once.`,
  },
  {
    slug: 'link-hub',
    title: 'Link hub',
    kind: 'page',
    status: 'published',
    plannedDate: '2026-01-01',
    tags: ['links', 'studio'],
    excerpt: 'Everything in one place: latest videos, shop, newsletter, and contact.',
    seoTitle: 'Thont Studio links',
    seoDescription: 'All Thont Studio links in one place.',
    body: `# Thont Studio links\n\nEverything in one place.\n\n- Latest videos\n- Shop and recommendations\n- Newsletter\n- Work with me\n- Contact\n\nThanks for being here.`,
  },
  {
    slug: 'the-desk-reset-checklist',
    title: 'The desk reset checklist',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-01-09',
    tags: ['deskreset', 'routine', 'checklist'],
    excerpt: 'A ten-minute reset for a calmer place to work.',
    seoTitle: 'The desk reset checklist',
    seoDescription: 'A simple checklist for resetting your desk in ten minutes.',
    body: `# The desk reset checklist\n\nA calm desk is not an aesthetic. It is a smaller number of decisions.\n\n## The ten-minute reset\n\n- Clear the surface completely\n- Keep only what this week needs\n- Put the rest in one tray, not five piles\n- Wipe the screen and the keyboard\n- Set out one thing that makes you want to sit down\n\nThat is it. The goal is not perfect. The goal is lighter.`,
  },
  {
    slug: 'home-cafe-under-3000-baht',
    title: 'A home cafe for under 3,000 baht',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-02-12',
    tags: ['homecafe', 'budget', 'review'],
    excerpt: 'The small setup that made our mornings feel like a cafe.',
    seoTitle: 'A home cafe for under 3,000 baht',
    seoDescription: 'A budget home cafe setup that actually gets used.',
    body: `# A home cafe for under 3,000 baht\n\nWe did not buy a new machine. We bought a better routine.\n\n## What we added\n\n- Two proper cups\n- A small tray\n- A cloth napkin\n- One good bag of coffee\n\nTotal: under 3,000 baht.\n\nThe best part is not the setup. It is that we sit down for ten minutes before the day starts.`,
  },
  {
    slug: 'how-i-plan-content-around-a-9-to-5',
    title: 'How I plan content around a 9 to 5',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-04-22',
    tags: ['contentplanning', 'routine', 'workflow'],
    excerpt: 'The realistic weekly system that keeps the studio calm.',
    seoTitle: 'How I plan content around a 9 to 5',
    seoDescription: 'A realistic content planning system for people with a day job.',
    body: `# How I plan content around a 9 to 5\n\nI do not have a full filming day. I have small windows, so the system has to fit them.\n\n## The week\n\n- Sunday: choose three ideas and write the hooks\n- Tuesday evening: film one short\n- Thursday evening: edit and schedule\n- Saturday morning: one long-form or photo set\n\n## The rule\n\nIf it does not fit the calendar, it does not go in the calendar.`,
  },
  {
    slug: 'what-200-posts-taught-me',
    title: 'What 200 posts taught me',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-08-14',
    tags: ['reflection', 'studio', 'two-years'],
    excerpt: 'Lessons from two years of publishing slowly and steadily.',
    seoTitle: 'What 200 posts taught me',
    seoDescription: 'Lessons from two years and 200 posts.',
    body: `# What 200 posts taught me\n\nI kept waiting for the post that would make everything click. It never came. What came instead was a body of work.\n\n## The lessons\n\n- Consistency is a byproduct of a calm routine\n- The first ten seconds matter, but the first ten posts matter more\n- The audience remembers how you made them feel, not your posting time\n- The best ideas come from the life you are trying to protect\n\nTwo hundred posts later, the work is quieter and better.`,
  },
  {
    slug: 'gift-guide-things-we-actually-use',
    title: 'Gift guide: things we actually use',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-11-18',
    tags: ['giftguide', 'review', 'seasonal'],
    excerpt: 'A short gift guide with no filler and no last-minute panic.',
    seoTitle: 'Gift guide: things we actually use',
    seoDescription: 'A small, honest gift guide for slow-living homes.',
    body: `# Gift guide: things we actually use\n\nThis is not a list of things to buy. It is a list of things that survived a year in our home.\n\n- The mug that gets used every morning\n- The lamp that makes the corner feel finished\n- The notebook that is almost full\n- The blanket that is always on the chair\n- The one cookbook with the stained pages\n\nBuy less, choose well, and wrap it slowly.`,
  },
  {
    slug: 'the-slow-morning-experiment-24-months-later',
    title: 'The slow morning experiment: 24 months later',
    kind: 'article',
    status: 'published',
    plannedDate: '2026-11-25',
    tags: ['slowmorning', 'two-years', 'reflection'],
    excerpt: 'Two years after the first quiet hour, here is what stayed.',
    seoTitle: 'The slow morning experiment: 24 months later',
    seoDescription: 'What two years of slow mornings actually changed.',
    body: `# The slow morning experiment: 24 months later\n\nTwo years ago I wrote about one quiet hour. I did not expect it to become the spine of the whole studio.\n\n## What stayed\n\n- The no-phone first hour\n- The notebook before the inbox\n- One meaningful post instead of five rushed ones\n\n## What changed\n\nThe mornings are not perfect. Some weeks are messy. But the practice is still there, and that is the point.`,
  },
  {
    slug: 'hook-bank-30-openers',
    title: 'Hook bank: 30 openers',
    kind: 'note',
    status: 'review',
    plannedDate: '2026-05-15',
    tags: ['hooks', 'notes', 'content'],
    excerpt: 'Thirty openers to test in the next month.',
    seoTitle: '',
    seoDescription: '',
    body: `# Hook bank\n\n- I tried this for a month so you do not have to\n- The honest version nobody posts\n- A small ritual that changed my week\n- No phone, just coffee\n- What I would buy again\n- The quiet review after the hype\n- Here is the messy middle\n- The part nobody films\n\nAdd ten more before the next batch.`,
  },
  {
    slug: 'shot-list-rainy-day-reset',
    title: 'Shot list: rainy day reset',
    kind: 'note',
    status: 'review',
    plannedDate: '2026-10-10',
    tags: ['shotlist', 'notes', 'production'],
    excerpt: 'A quiet shot list for the rainy-day reset video.',
    seoTitle: '',
    seoDescription: '',
    body: `# Shot list: rainy day reset\n\n1. Window with rain\n2. Kettle close-up\n3. Notebook on the table\n4. Wardrobe reset wide shot\n5. Tea and blanket detail\n6. Final wide shot, lamps on\n\nKeep the cuts slow. Let the room breathe.`,
  },
  {
    slug: 'monthly-retrospective-template',
    title: 'Monthly retrospective template',
    kind: 'note',
    status: 'draft',
    plannedDate: '2026-06-30',
    tags: ['template', 'notes', 'planning'],
    excerpt: 'The four questions I answer at the end of every month.',
    seoTitle: '',
    seoDescription: '',
    body: `# Monthly retrospective\n\n1. What felt easy this month?\n2. What felt heavy?\n3. Which post did I want to make again?\n4. What am I removing next month?\n\nKeep it to one page.`,
  },
  {
    slug: 'script-two-year-honest-review',
    title: 'Script draft: the two-year honest review',
    kind: 'note',
    status: 'draft',
    plannedDate: '2026-12-02',
    tags: ['script', 'notes', 'review'],
    excerpt: 'A first pass at the two-year honest review script.',
    seoTitle: '',
    seoDescription: '',
    body: `# The two-year honest review\n\nHook: I kept the same setup for two years. Here is what survived.\n\n## Beats\n\n- The things I still use every day\n- The things I would not buy again\n- The one purchase that changed the routine\n- What I am not replacing this year\n\nEnd on the quiet morning shot.`,
  },
  {
    slug: 'holiday-shipping-deadlines',
    title: 'Holiday shipping deadlines',
    kind: 'page',
    status: 'scheduled',
    scheduledInDays: 8,
    plannedDate: null,
    tags: ['giftguide', 'shipping', 'seasonal'],
    excerpt: 'The dates to know if you are ordering from the gift guide.',
    seoTitle: 'Holiday shipping deadlines',
    seoDescription: 'Shipping deadlines for the Thont Studio gift guide.',
    body: `# Holiday shipping deadlines\n\nIf you are ordering from the gift guide, here are the dates to keep in mind.\n\n- Standard shipping: order by December 15\n- Express shipping: order by December 20\n- Digital gifts: any time before December 31\n\nThank you for shopping slowly this season.`,
  },
  {
    slug: 'new-year-reset-guide-2027',
    title: 'A gentle new year reset guide',
    kind: 'article',
    status: 'scheduled',
    scheduledInDays: 22,
    plannedDate: null,
    tags: ['newyearreset', 'guide', 'seasonal'],
    excerpt: 'A calm, practical reset for the first week of the year.',
    seoTitle: 'A gentle new year reset guide',
    seoDescription: 'A slow, practical guide to starting the new year.',
    body: `# A gentle new year reset guide\n\nNo giant goals. No new personality. Just a little room.\n\n## The first week\n\n- Clear one surface\n- Pick one word for the year\n- Put one thing back on the calendar that you actually enjoy\n- Leave one evening completely empty\n\nThat is enough.`,
  },
]

const CAMPAIGNS = [
  {
    name: 'New Year Slow Reset',
    objective: 'Start the year with a calm content series around small routines.',
    status: 'auto',
    startDate: '2025-01-02',
    endDate: '2025-01-31',
    platforms: ['Instagram', 'Facebook'],
    pillars: ['Slow Living'],
    hashtags: ['newyearreset', 'slowliving'],
    budget: 6000,
    goalMetric: 'views',
    goalTarget: 60000,
    notes: 'Four short videos and one long-form morning routine.',
    linkSlugs: ['the-slow-morning-experiment'],
  },
  {
    name: 'Spring Home Refresh',
    objective: 'A gentle spring reset for small spaces.',
    status: 'auto',
    startDate: '2025-03-01',
    endDate: '2025-03-31',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Slow Living', 'Honest Reviews'],
    hashtags: ['springrefresh', 'homereset'],
    budget: 8000,
    goalMetric: 'reach',
    goalTarget: 120000,
    notes: 'Before-and-after desk, wardrobe, and balcony.',
    linkSlugs: ['work-with-me'],
  },
  {
    name: 'Songkran Slow Days',
    objective: 'A quiet Songkran series for people staying home.',
    status: 'auto',
    startDate: '2025-04-05',
    endDate: '2025-04-20',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Slow Living', 'Seasonal'],
    hashtags: ['songkran', 'slowdays'],
    budget: 5000,
    goalMetric: 'views',
    goalTarget: 90000,
    notes: 'Home reset, cooling drinks, and a slow holiday diary.',
    linkSlugs: ['slow-travel-in-thailand'],
  },
  {
    name: 'Mid-Year Reset',
    objective: 'Review the first half of the year and reset the studio.',
    status: 'auto',
    startDate: '2025-06-01',
    endDate: '2025-06-30',
    platforms: ['Instagram', 'Youtube'],
    pillars: ['Behind the Scenes', 'Slow Living'],
    hashtags: ['midyearreset', 'studioreset'],
    budget: 7000,
    goalMetric: 'likes',
    goalTarget: 12000,
    notes: 'One long-form studio review plus four short videos.',
    linkSlugs: ['buying-less-for-a-year'],
  },
  {
    name: 'Cozy Season Kickoff',
    objective: 'Welcome the cooler season with softer routines.',
    status: 'auto',
    startDate: '2025-09-01',
    endDate: '2025-09-30',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Slow Living'],
    hashtags: ['cozyseason', 'eveningroutine'],
    budget: 9000,
    goalMetric: 'views',
    goalTarget: 180000,
    notes: 'Evening routines, blankets, and home cafe content.',
    linkSlugs: ['my-honest-review-policy'],
  },
  {
    name: 'Holiday Gift Guide 2025',
    objective: 'A small, honest gift guide for slow-living homes.',
    status: 'auto',
    startDate: '2025-11-10',
    endDate: '2025-12-15',
    platforms: ['Instagram', 'Facebook', 'Youtube'],
    pillars: ['Honest Reviews', 'Seasonal'],
    hashtags: ['giftguide', 'holiday'],
    budget: 12000,
    goalMetric: 'views',
    goalTarget: 250000,
    notes: 'Gift guide article plus four review clips.',
    linkSlugs: ['press-kit'],
  },
  {
    name: 'Year in Review 2025',
    objective: 'Close the year with a reflective long-form piece.',
    status: 'auto',
    startDate: '2025-12-01',
    endDate: '2025-12-31',
    platforms: ['Youtube', 'Instagram'],
    pillars: ['Behind the Scenes'],
    hashtags: ['yearinreview', 'twoyears'],
    budget: 4000,
    goalMetric: 'likes',
    goalTarget: 8000,
    notes: 'A quiet recap and a look at what comes next.',
    linkSlugs: ['year-in-review-2025'],
  },
  {
    name: 'New Year, Same Calm',
    objective: 'A calm start to 2026 with a smaller content plan.',
    status: 'auto',
    startDate: '2026-01-02',
    endDate: '2026-01-31',
    platforms: ['Instagram', 'TikTok', 'Youtube'],
    pillars: ['Slow Living'],
    hashtags: ['newyear2026', 'samecalm'],
    budget: 10000,
    goalMetric: 'views',
    goalTarget: 220000,
    notes: 'One post per day, no extra formats.',
    linkSlugs: ['link-hub', 'the-desk-reset-checklist'],
  },
  {
    name: 'Songkran Home Reset',
    objective: 'A quiet home reset series for the Songkran break.',
    status: 'auto',
    startDate: '2026-04-01',
    endDate: '2026-04-20',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Seasonal', 'Slow Living'],
    hashtags: ['songkran', 'homereset'],
    budget: 7000,
    goalMetric: 'reach',
    goalTarget: 140000,
    notes: 'Four short videos and one carousel.',
    linkSlugs: ['how-i-plan-content-around-a-9-to-5'],
  },
  {
    name: 'Home Cafe Series',
    objective: 'A recurring home cafe series with a small budget.',
    status: 'auto',
    startDate: '2026-05-01',
    endDate: '2026-06-30',
    platforms: ['Instagram', 'TikTok', 'Youtube'],
    pillars: ['Slow Living', 'Honest Reviews'],
    hashtags: ['homecafe', 'coffee'],
    budget: 11000,
    goalMetric: 'views',
    goalTarget: 300000,
    notes: 'Weekly home cafe clips and one long-form setup tour.',
    linkSlugs: ['home-cafe-under-3000-baht'],
  },
  {
    name: 'Mid-Year Reset 2026',
    objective: 'A practical reset for the second half of the year.',
    status: 'auto',
    startDate: '2026-07-01',
    endDate: '2026-07-31',
    platforms: ['Instagram', 'Youtube'],
    pillars: ['Behind the Scenes', 'Slow Living'],
    hashtags: ['midyearreset', 'reset2026'],
    budget: 8000,
    goalMetric: 'likes',
    goalTarget: 18000,
    notes: 'A long-form studio reset and three short videos.',
    linkSlugs: ['what-200-posts-taught-me'],
  },
  {
    name: '9.9 Slow Shopping',
    objective: 'A thoughtful alternative to the 9.9 sale rush.',
    status: 'auto',
    startDate: '2026-09-01',
    endDate: '2026-09-15',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Honest Reviews', 'Seasonal'],
    hashtags: ['999', 'slowshopping', 'review'],
    budget: 6000,
    goalMetric: 'reach',
    goalTarget: 160000,
    notes: 'Only things already in the house, no new haul.',
    linkSlugs: [],
  },
  {
    name: '10.10 Home Refresh',
    objective: 'A small home refresh series for October.',
    status: 'paused',
    startDate: '2026-10-01',
    endDate: '2026-10-20',
    platforms: ['Instagram', 'TikTok'],
    pillars: ['Slow Living'],
    hashtags: ['1010', 'homerefresh'],
    budget: 9000,
    goalMetric: 'views',
    goalTarget: 200000,
    notes: 'Paused while the studio focuses on the gift guide.',
    linkSlugs: [],
  },
  {
    name: '11.11 Gift Guide 2026',
    objective: 'The annual honest gift guide, with fewer and better things.',
    status: 'auto',
    startDate: '2026-11-01',
    endDate: '2026-11-30',
    platforms: ['Instagram', 'Youtube', 'TikTok'],
    pillars: ['Honest Reviews', 'Seasonal'],
    hashtags: ['1111', 'giftguide2026'],
    budget: 15000,
    goalMetric: 'views',
    goalTarget: 420000,
    notes: 'Gift guide article, four review clips, one long-form.',
    linkSlugs: ['gift-guide-things-we-actually-use'],
  },
  {
    name: '12.12 and Year End',
    objective: 'Close 2026 with a quiet sale and a reflective series.',
    status: 'auto',
    startDate: '2026-12-01',
    endDate: '2026-12-31',
    platforms: ['Instagram', 'Youtube', 'TikTok'],
    pillars: ['Slow Living', 'Behind the Scenes'],
    hashtags: ['1212', 'yearend2026'],
    budget: 12000,
    goalMetric: 'likes',
    goalTarget: 25000,
    notes: 'Year-end reflection, gift guide follow-up, and a slow December.',
    linkSlugs: ['the-slow-morning-experiment-24-months-later'],
  },
]

const IDEAS = [
  { topic: 'A week of no takeaway', format: 'Long-video', idea: 'Cook simple meals for five days and film the honest result.', link: '', done: true },
  { topic: 'The 5pm shutdown ritual', format: 'Short-video', idea: 'A small end-of-work ritual for people who work from home.', link: '', done: true },
  { topic: 'One shelf, one story', format: 'Short-video', idea: 'Tell the story of the objects on a single shelf.', link: '', done: false },
  { topic: 'The quiet morning playlist', format: 'Short-video', idea: 'A soft playlist and a slow coffee routine.', link: '', done: false },
  { topic: 'What is in my everyday bag', format: 'Short-video', idea: 'Only the things that survived two years.', link: '', done: true },
  { topic: 'The one-in-one-out rule', format: 'Short-video', idea: 'How the wardrobe stays small without feeling restrictive.', link: '', done: false },
  { topic: 'A budget home office tour', format: 'Long-video', idea: 'The full setup with prices and what I would change.', link: '', done: false },
  { topic: 'Slow Sunday in Bangkok', format: 'Long-video', idea: 'A quiet day in the city with no agenda.', link: '', done: true },
  { topic: 'My honest review backlog', format: 'Long-video', idea: 'Everything I tested but never posted.', link: '', done: false },
  { topic: 'The rainy day reset', format: 'Short-video', idea: 'A short reset routine for grey days.', link: '', done: false },
  { topic: 'Three things I stopped buying', format: 'Short-video', idea: 'The purchases that quietly left the routine.', link: '', done: true },
  { topic: 'The paper planner setup', format: 'Short-video', idea: 'A simple planner walkthrough for a calmer week.', link: '', done: false },
  { topic: 'A no-spend weekend diary', format: 'Long-video', idea: 'Two days at home with no spending and no plans.', link: '', done: false },
  { topic: 'How I archive old content', format: 'Short-video', idea: 'The system behind two years of posts.', link: '', done: false },
  { topic: 'The comfort food list', format: 'Short-video', idea: 'Five meals for a slow week.', link: '', done: false },
  { topic: 'What I keep on my desk', format: 'Short-video', idea: 'Only the things that earn their space.', link: '', done: true },
  { topic: 'The home cafe series: part two', format: 'Short-video', idea: 'Three easy drinks for a slow morning.', link: '', done: false },
  { topic: 'A gentle year-end audit', format: 'Long-video', idea: 'Review the year without turning it into a performance.', link: '', done: false },
  { topic: 'The one-tab workday', format: 'Short-video', idea: 'A focus experiment for people with too many tabs.', link: '', done: false },
  { topic: 'My favourite thrift finds', format: 'Short-video', idea: 'The second-hand pieces that stayed.', link: '', done: false },
  { topic: 'The two-year honest review', format: 'Long-video', idea: 'The setup, the gear, and the habits after two years.', link: '', done: false },
  { topic: 'A slow start to the week', format: 'Short-video', idea: 'Monday without the rush.', link: '', done: false },
  { topic: 'The digital sunset experiment', format: 'Short-video', idea: 'No screens after nine for one week.', link: '', done: false },
  { topic: 'The balcony garden update', format: 'Short-video', idea: 'What survived the rainy season.', link: '', done: false },
  { topic: 'A quiet birthday at home', format: 'Long-video', idea: 'A small celebration with no big production.', link: '', done: false },
  { topic: 'What I learned from 30 days of walking', format: 'Long-video', idea: 'A daily walk and the notes that came from it.', link: '', done: false },
  { topic: 'The gift guide follow-up', format: 'Short-video', idea: 'What people actually bought and what I would swap.', link: '', done: false },
  { topic: 'My end-of-year archive ritual', format: 'Long-video', idea: 'How the studio closes a year.', link: '', done: false },
  { topic: 'The first video versus now', format: 'Short-video', idea: 'A side-by-side look at two years of filming.', link: '', done: false },
  { topic: 'A slow songkran at home', format: 'Short-video', idea: 'A quiet holiday diary for people staying in.', link: '', done: true },
]

function postTopicsForMonth(year, month) {
  const seasonal = SEASONAL_BY_MONTH[month] || []
  const pools = [SLOW_TOPICS, REVIEW_TOPICS, BTS_TOPICS, seasonal]
  const offset = (year - 2025) * 12 + month
  const combined = []
  for (let i = 0; i < 40; i += 1) {
    const pool = pools[i % pools.length]
    if (!pool.length) continue
    combined.push(pool[(offset * 3 + i * 5) % pool.length])
  }
  return [...new Set(combined)]
}

function platformsFor(year, month, index, rng) {
  const early = [['Instagram'], ['Instagram', 'Facebook'], ['Facebook', 'Instagram']]
  const mid2025 = [['Instagram', 'TikTok'], ['Instagram', 'Facebook'], ['TikTok', 'Instagram']]
  const mid2026 = [['Instagram', 'TikTok'], ['Instagram', 'Youtube'], ['Youtube', 'Instagram'], ['TikTok', 'Instagram']]
  const late = [
    ['Instagram', 'TikTok', 'Youtube'],
    ['Instagram', 'Facebook', 'TikTok'],
    ['Instagram', 'Youtube'],
    ['TikTok', 'Youtube', 'Instagram'],
  ]
  if (year === 2025 && month <= 6) return pick(rng, early)
  if (year === 2025) return pick(rng, mid2025)
  if (year === 2026 && month <= 6) return index % 7 === 0 ? pick(rng, mid2025) : pick(rng, mid2026)
  return pick(rng, late)
}

function buildPosts() {
  const rng = prng(hashSeed(`${OPT.email}:posts`))
  const rows = []
  for (const year of [2025, 2026]) {
    for (let month = 1; month <= 12; month += 1) {
      const count = year === 2025 ? ([3, 4, 11].includes(month) ? 8 : 6) : ([5, 9, 10, 11, 12].includes(month) ? 9 : 8)
      const topics = shuffle(rng, postTopicsForMonth(year, month))
      const days = []
      const maxDay = lastDayOf(year, month)
      for (let i = 0; i < count; i += 1) {
        days.push(Math.max(1, Math.min(maxDay, 2 + Math.round((i * (maxDay - 4)) / Math.max(1, count - 1)))))
      }
      for (let i = 0; i < count; i += 1) {
        const day = days[i]
        const date = isoDate(year, month, day)
        const future = date > TODAY_ISO
        const pillar = i % 5 === 4 ? 'Seasonal' : PILLARS[i % 3]
        const platforms = platformsFor(year, month, i, rng)
        const format = i % 6 === 5 ? 'Long-video' : 'Short-video'
        const group = pillar === 'Behind the Scenes' ? 'Branded' : pillar === 'Seasonal' ? 'Seasonal' : 'Niche'
        const tagGroup = TAG_GROUPS.find((item) => item.title === group)
        const tags = shuffle(rng, tagGroup.tags).slice(0, 3 + Math.floor(rng() * 3))
        const topic = topics[i % topics.length] + (year === 2026 && i % 7 === 0 ? ' (revisited)' : '')
        const status = future ? (i % 3 === 0 ? 'Start' : i % 3 === 1 ? 'Design' : 'Dev') : 'Done'
        rows.push({
          month,
          year,
          topic,
          pillar,
          format,
          goal: platforms.includes('Youtube') ? '10K subscribe' : 'Reach 100K',
          date,
          time: pick(rng, ['07:30', '09:00', '12:00', '18:00', '20:00']),
          status,
          hook: pick(rng, HOOKS[pillar]),
          caption: pick(rng, CAPTIONS[pillar]),
          cta: pick(rng, CTAS),
          hashtagGroup: group,
          hashtags: tags,
          imageUrl: '',
          note: future ? (i % 2 === 0 ? 'Draft the hook and shot list.' : '') : i % 9 === 0 ? 'Performed above average; consider a follow-up.' : '',
          done: status === 'Done',
          platforms,
        })
      }
    }
  }
  return rows.sort((a, b) => a.date.localeCompare(b.date))
}

function buildTxns() {
  const rng = prng(hashSeed(`${OPT.email}:finance`))
  const rows = []
  const incomeCategories = [
    ['Sponsorship', 'Brand partnership'],
    ['Affiliate', 'Monthly affiliate payout'],
    ['Digital product', 'Preset and guide sales'],
    ['Brand collab', 'Long-term collaboration'],
    ['Workshop', 'Slow content workshop'],
    ['UGC', 'UGC package'],
  ]
  const expenseCategories = [
    ['Gear', 'Lens and lighting'],
    ['Editing', 'Freelance editor'],
    ['Ads', 'Meta ads test'],
    ['Software', 'Editing and planning tools'],
    ['Props', 'Set and styling props'],
    ['Travel', 'Location shoot'],
    ['Music licensing', 'Music subscription'],
    ['Home studio', 'Studio corner upgrade'],
  ]
  let index = 0
  for (const year of [2025, 2026]) {
    for (let month = 1; month <= 12; month += 1) {
      const growth = 1 + index * 0.085
      const incomeTotal = Math.round((8500 * growth + rng() * 4500) / 100) * 100
      const expenseTotal = Math.round((incomeTotal * (0.34 + rng() * 0.18)) / 100) * 100
      const incomeCount = 2 + (rng() > 0.65 ? 1 : 0)
      const expenseCount = 3 + (rng() > 0.7 ? 1 : 0)
      let remainingIn = incomeTotal
      for (let i = 0; i < incomeCount; i += 1) {
        const last = i === incomeCount - 1
        const amount = last ? remainingIn : Math.round((remainingIn * (0.35 + rng() * 0.2)) / 100) * 100
        remainingIn -= amount
        const [category, sub] = incomeCategories[(index + i) % incomeCategories.length]
        rows.push({
          date: isoDate(year, month, Math.min(lastDayOf(year, month), 3 + i * 8)),
          amount: Math.max(500, amount),
          kind: 'IN',
          category,
          sub,
        })
      }
      let remainingOut = expenseTotal
      for (let i = 0; i < expenseCount; i += 1) {
        const last = i === expenseCount - 1
        const amount = last ? remainingOut : Math.round((remainingOut * (0.2 + rng() * 0.15)) / 100) * 100
        remainingOut -= amount
        const [category, sub] = expenseCategories[(index * 2 + i) % expenseCategories.length]
        rows.push({
          date: isoDate(year, month, Math.min(lastDayOf(year, month), 5 + i * 6)),
          amount: Math.max(200, amount),
          kind: 'OUT',
          category,
          sub,
        })
      }
      index += 1
    }
  }
  return rows
}

function campaignStatus(startDate, endDate) {
  if (endDate < TODAY_ISO) return 'completed'
  if (startDate <= TODAY_ISO && endDate >= TODAY_ISO) return 'active'
  return 'draft'
}

function contentStatusForApi(item) {
  if (item.status === 'review') return 'review'
  return 'draft'
}

function contentScheduleDate(item) {
  if (item.status !== 'scheduled') return null
  return rfc3339(addDays(TODAY_ISO, item.scheduledInDays || 14), '02:00:00')
}

async function runSeed() {
  console.log(`seed target : ${OPT.email}`)
  console.log(`api         : ${OPT.api}`)
  const admin = new ApiClient({ base: OPT.api, delay: Math.max(120, OPT.delay) })
  const target = new ApiClient({ base: OPT.api, delay: OPT.delay })

  let adminReady = false
  let adminPlan = 'free'
  try {
    const adminLogin = await login(admin, OPT.adminEmail, OPT.adminPassword)
    adminPlan = adminLogin?.user?.plan || 'free'
    adminReady = true
  } catch (error) {
    console.warn(`admin login failed (${error.message}); falling back to target login/registration`)
  }

  let password = OPT.password
  if (adminReady) {
    let accounts = []
    try {
      accounts = await admin.get('/api/auth/accounts')
    } catch (error) {
      console.warn(`cannot list accounts: ${error.message}`)
    }
    const existing = Array.isArray(accounts) ? accounts.find((row) => row.email === OPT.email) : null
    if (!existing) {
      const created = await admin.post('/api/auth/accounts', {
        name: OPT.name,
        username: OPT.username,
        email: OPT.email,
        role: 'Viewer',
        password,
      })
      if (created?.temporaryPassword) password = created.temporaryPassword
      console.log(`account     : created ${OPT.email}`)
    }
    try {
      await login(target, OPT.email, password)
    } catch (error) {
      if (!existing) throw error
      const reset = await admin.post(`/api/auth/accounts/${encodeURIComponent(OPT.email)}/reset-password`)
      password = reset.temporaryPassword
      await login(target, OPT.email, password)
      console.log(`account     : password reset for ${OPT.email}`)
    }
  } else {
    try {
      await login(target, OPT.email, password)
    } catch {
      const registered = await target.post('/api/auth/register', {
        name: OPT.name,
        username: OPT.username,
        email: OPT.email,
        password,
      })
      target.token = registered.token
      console.log(`account     : registered ${OPT.email}`)
    }
  }

  let workspaces = await target.get('/api/workspaces')
  let workspace = Array.isArray(workspaces) ? workspaces.find((row) => row.name === OPT.workspace) : null

  if (workspace && OPT.reset) {
    console.log(`reset       : removing workspace ${workspace.name} (${workspace.id})`)
    const visible = await target.get('/api/workspaces')
    if (visible.length <= 1) {
      const adminWorkspaces = adminReady ? await admin.get('/api/workspaces') : []
      const host = adminWorkspaces.find((row) => row.id !== workspace.id)
      if (!host) throw new Error('cannot reset the only workspace: no host workspace available')
      let added = false
      try {
        await admin.post(`/api/workspaces/${host.id}/members`, { email: OPT.email })
        added = true
      } catch (error) {
        if (!String(error.message).includes('plan')) throw error
        await admin.post('/api/auth/plan', { plan: 'agency' })
        try {
          await admin.post(`/api/workspaces/${host.id}/members`, { email: OPT.email })
          added = true
        } finally {
          await admin.post('/api/auth/plan', { plan: adminPlan }).catch(() => {})
        }
      }
      try {
        await target.del(`/api/workspaces/${workspace.id}`)
      } finally {
        if (added) await admin.del(`/api/workspaces/${host.id}/members/${encodeURIComponent(OPT.email)}`).catch(() => {})
      }
    } else {
      await target.del(`/api/workspaces/${workspace.id}`)
    }
    workspace = null
    workspaces = await target.get('/api/workspaces')
    console.log(`reset       : cleared`)
  }

  if (!workspace) {
    workspace = await target.post('/api/workspaces', { name: OPT.workspace })
    console.log(`workspace   : created ${workspace.name} (${workspace.id})`)
  } else {
    console.log(`workspace   : using ${workspace.name} (${workspace.id})`)
  }
  target.workspaceId = workspace.id

  const existingCounts = await Promise.all([
    target.get('/api/posts'),
    target.get('/api/txns'),
    target.get('/api/ideas'),
    target.get('/api/tags'),
    target.get('/api/content'),
    target.get('/api/campaigns'),
  ])
  const existingTotal = existingCounts.reduce((sum, rows) => sum + (Array.isArray(rows) ? rows.length : 0), 0)
  if (existingTotal > 0 && !OPT.reset) {
    throw new Error(`workspace already has ${existingTotal} records; pass --reset to replace`)
  }

  if (adminReady) {
    for (const pillar of PILLARS) {
      await admin.post('/api/setup/options', { list: 'pillars', item: pillar }).catch(() => {})
    }
    for (const goal of GOALS) {
      await admin.post('/api/setup/options', { list: 'goals', item: goal }).catch(() => {})
    }
  }

  await target.patch('/api/brand', {
    channel: 'Thont Studio',
    positioning: 'Slow living, honest reviews',
    slogan: 'Make room for slow',
    audience: '22–38, city creatives in Thailand',
    voice: 'Warm, direct, no hype',
    dos: ['Show the process', 'Use products before reviewing', 'Credit sources'],
    donts: ['No clickbait', 'No fake urgency', 'No unlabelled gifts'],
    palette: ['#F4EFE6', '#D8C3A5', '#8A7F72', '#3E3A35'],
    fonts: ['Noto Sans Thai', 'DejaVu Sans'],
    logos: [],
    moodboard: [],
    coverDesktop: '',
    coverMobile: '',
    radius: 16,
    fillOpacity: 100,
    strokeWidth: 1,
    shadow: 'soft',
  })
  console.log(`brand       : saved`)

  await target.put('/api/links', {
    title: 'Thont Studio',
    bio: 'Slow living, honest reviews, and a quiet corner of the internet.',
    slug: 'thont-studio',
    avatarUrl: '',
    theme: 'light',
    accent: '#8A7F72',
    published: true,
    links: [
      { id: 'lnk-youtube', label: 'Latest videos', url: 'https://www.youtube.com/@thontstudio', enabled: true },
      { id: 'lnk-instagram', label: 'Instagram', url: 'https://www.instagram.com/thontstudio', enabled: true },
      { id: 'lnk-tiktok', label: 'TikTok', url: 'https://www.tiktok.com/@thontstudio', enabled: true },
      { id: 'lnk-guide', label: 'The slow living guide', url: 'https://example.com/thont/guide', enabled: true },
      { id: 'lnk-newsletter', label: 'Join the newsletter', url: 'https://example.com/thont/newsletter', enabled: true },
      { id: 'lnk-work', label: 'Work with me', url: 'mailto:hello@thontstudio.com', enabled: true },
    ],
  })
  console.log(`links       : saved`)

  for (const platform of [
    { id: 'meta', handle: 'https://www.facebook.com/thontstudio' },
    { id: 'youtube', handle: 'https://www.youtube.com/@thontstudio' },
    { id: 'tiktok', handle: 'https://www.tiktok.com/@thontstudio' },
  ]) {
    try {
      await target.post(`/api/platforms/${platform.id}/connect`, { handle: platform.handle })
    } catch (error) {
      console.warn(`connect ${platform.id}: ${error.message}`)
    }
  }
  console.log(`platforms   : connect attempted`)

  const tagIds = {}
  for (const group of TAG_GROUPS) {
    const created = await target.post('/api/tags', { title: group.title })
    tagIds[group.title] = created.id
    for (const tag of group.tags) {
      await target.post(`/api/tags/${created.id}`, { tag })
    }
  }
  console.log(`hashtags    : ${TAG_GROUPS.length} groups`)

  const posts = buildPosts()
  let createdPosts = 0
  for (const post of posts) {
    await target.post('/api/posts', { ...post, lockedBy: null, lockedByKey: null })
    createdPosts += 1
    if (createdPosts % 25 === 0) console.log(`posts       : ${createdPosts}/${posts.length}`)
  }
  console.log(`posts       : ${createdPosts}`)

  const txns = buildTxns()
  for (const txn of txns) {
    await target.post('/api/txns', txn)
  }
  console.log(`finance     : ${txns.length} entries`)

  for (const idea of IDEAS) {
    await target.post('/api/ideas', idea)
  }
  console.log(`ideas       : ${IDEAS.length}`)

  const manifestContent = []
  for (const item of CONTENT_ITEMS) {
    const created = await target.post('/api/content', {
      title: item.title,
      slug: item.slug,
      kind: item.kind,
      status: contentStatusForApi(item),
      body: item.body,
      excerpt: item.excerpt,
      heroImageUrl: '',
      tags: item.tags,
      seoTitle: item.seoTitle || '',
      seoDescription: item.seoDescription || '',
      author: OPT.name,
    })
    let final = created
    if (item.status === 'published') {
      final = await target.post(`/api/content/${created.id}/publish`, { version: created.version })
    } else if (item.status === 'scheduled') {
      const scheduledFor = contentScheduleDate(item)
      final = await target.post(`/api/content/${created.id}/schedule`, {
        version: created.version,
        scheduledFor,
      })
    }
    manifestContent.push({
      id: created.id,
      slug: created.slug,
      title: created.title,
      status: item.status,
      plannedDate: item.plannedDate || scheduledForDate(item),
      scheduledFor: item.status === 'scheduled' ? contentScheduleDate(item) : null,
      version: final.version,
    })
  }
  console.log(`content     : ${manifestContent.length} items`)

  const contentBySlug = new Map(manifestContent.map((row) => [row.slug, row.id]))
  let createdCampaigns = 0
  for (const campaign of CAMPAIGNS) {
    const contentIds = campaign.linkSlugs.map((slug) => contentBySlug.get(slug)).filter(Boolean)
    await target.post('/api/campaigns', {
      name: campaign.name,
      objective: campaign.objective,
      status: campaign.status === 'auto' ? campaignStatus(campaign.startDate, campaign.endDate) : campaign.status,
      startDate: campaign.startDate,
      endDate: campaign.endDate,
      platforms: campaign.platforms,
      pillars: campaign.pillars,
      hashtags: campaign.hashtags,
      budget: campaign.budget,
      goalMetric: campaign.goalMetric,
      goalTarget: campaign.goalTarget,
      notes: campaign.notes,
      contentIds,
    })
    createdCampaigns += 1
  }
  console.log(`campaigns   : ${createdCampaigns}`)

  const months = new Map()
  for (const post of posts) {
    if (post.status !== 'Done') continue
    const key = `${post.year}-${post.month}`
    if (!months.has(key)) months.set(key, { year: post.year, month: post.month, platforms: new Set() })
    for (const platform of post.platforms) months.get(key).platforms.add(platform)
  }
  let imports = 0
  for (const { year, month, platforms } of months.values()) {
    for (const platform of platforms) {
      await target.post('/api/metrics/import', { platform, month, year })
      imports += 1
    }
  }
  console.log(`metrics     : ${imports} imports`)

  const manifest = {
    version: 1,
    seededAt: stampNow(),
    email: OPT.email,
    workspaceId: workspace.id,
    workspaceName: workspace.name,
    content: manifestContent,
    counts: {
      posts: createdPosts,
      txns: txns.length,
      ideas: IDEAS.length,
      hashtags: TAG_GROUPS.length,
      content: manifestContent.length,
      campaigns: createdCampaigns,
      metricImports: imports,
    },
  }
  await mkdir(DATA_DIR, { recursive: true })
  await writeFile(OPT.manifest, JSON.stringify(manifest, null, 2))

  console.log(`waiting     : 7s for persistence`)
  await sleep(7000)

  const verify = {
    posts: (await target.get('/api/posts')).length,
    txns: (await target.get('/api/txns')).length,
    ideas: (await target.get('/api/ideas')).length,
    tags: (await target.get('/api/tags')).length,
    content: (await target.get('/api/content')).length,
    campaigns: (await target.get('/api/campaigns')).length,
  }
  console.log(`verified    : ${JSON.stringify(verify)}`)
  console.log(`manifest    : ${OPT.manifest}`)
  console.log(`login       : ${OPT.email} / ${password}`)
  console.log(`next        : stop the server, then run: bun ops/scripts/seed-thont.mjs enrich`)
}

function scheduledForDate(item) {
  return addDays(TODAY_ISO, item.scheduledInDays || 14)
}

function targetPostIds(snapshot, workspaceId) {
  const ids = new Set()
  for (const [postId, wsId] of Object.entries(snapshot.post_workspace || {})) {
    if (wsId === workspaceId) ids.add(postId)
  }
  for (const post of snapshot.posts || []) {
    if (!snapshot.post_workspace?.[post.id]) {
      if ((snapshot.posts || []).length && workspaceId === 'ws-default') ids.add(post.id)
    }
  }
  return ids
}

function buildRealMetrics(snapshot, workspaceId, manifest) {
  const ids = targetPostIds(snapshot, workspaceId)
  const posts = (snapshot.posts || []).filter((post) => ids.has(post.id))
  const kept = (snapshot.metrics || []).filter((metric) => !ids.has(metric.postId))
  const metricWorkspace = { ...(snapshot.metric_workspace || {}) }
  for (const key of Object.keys(metricWorkspace)) {
    const postId = key.slice(0, key.lastIndexOf(':'))
    if (ids.has(postId)) delete metricWorkspace[key]
  }
  const added = []
  const platformTotals = {}
  for (const post of posts) {
    if (post.status !== 'Done' || !post.date || post.date > TODAY_ISO) continue
    const monthIndex = (post.year - 2025) * 12 + post.month - 1
    for (const platform of post.platforms || []) {
      const rng = prng(hashSeed(`${post.id}:${platform}:thont`))
      const platformFactor = { Instagram: 1, TikTok: 1.55, Facebook: 0.82, Youtube: 1.36 }[platform] || 1
      const formatFactor = post.format === 'Long-video' ? 0.9 : 1.16
      const viral = rng() < 0.045 ? 3.2 + rng() * 4.5 : 1
      const base = 1450 + monthIndex * 475
      const views = Math.round(base * platformFactor * formatFactor * viral * (0.78 + rng() * 0.55))
      const likes = Math.round(views * (0.032 + rng() * 0.048))
      added.push({ postId: post.id, platform, likes, views })
      metricWorkspace[`${post.id}:${platform}`] = workspaceId
      platformTotals[platform] = (platformTotals[platform] || 0) + likes
    }
  }
  return { metrics: [...kept, ...added], metricWorkspace, platformTotals, added }
}

function buildLive(snapshot, workspaceId, posts, metrics) {
  const now = Math.floor(Date.now() / 1000)
  const scores = new Map()
  for (const metric of metrics) {
    scores.set(metric.postId, (scores.get(metric.postId) || 0) + metric.views)
  }
  const recent = posts
    .filter((post) => post.date && post.date <= TODAY_ISO)
    .sort((a, b) => b.date.localeCompare(a.date))
    .slice(0, 18)
  const livePosts = recent.map((post, index) => {
    const views = scores.get(post.id) || 2000 + index * 120
    const likes = Math.max(40, Math.round(views * (0.04 + (index % 5) * 0.007)))
    const map = { Facebook: 'meta', Instagram: 'instagram', TikTok: 'tiktok', Youtube: 'youtube' }
    const platform = (post.platforms || []).map((p) => map[p]).find(Boolean) || 'instagram'
    const kind = platform === 'instagram' ? (post.format === 'Long-video' ? 'video' : 'reel') : post.format === 'Long-video' ? 'video' : 'photo'
    return {
      id: `${platform}-${post.id}`,
      platform,
      kind,
      caption: `${post.topic} — ${post.caption}`,
      mediaUrl: '',
      thumbnailUrl: '',
      permalink: `https://example.com/thont/${post.id}`,
      createdAt: `${post.date}T09:30:00+0000`,
      likes,
      comments: Math.round(likes * (0.04 + (index % 4) * 0.01)),
      shares: platform === 'meta' ? Math.round(likes * 0.06) : 0,
      views,
      reactions: platform === 'meta' ? { like: Math.round(likes * 0.78), love: Math.round(likes * 0.14), wow: Math.round(likes * 0.03) } : {},
      reach: platform === 'instagram' ? Math.round(views * 0.83) : 0,
      saves: platform === 'instagram' ? Math.round(likes * 0.18) : 0,
      clicks: Math.round(views * 0.012),
      linkClicks: Math.round(views * 0.004),
      videoLength: post.format === 'Long-video' ? 480 : 28,
      videoAvgWatchTime: post.format === 'Long-video' ? 132 : 11.4,
      attachmentTitle: platform === 'meta' ? post.topic : '',
      linkUrl: platform === 'meta' ? 'https://example.com/thont/guide' : '',
      fetchedAt: now,
    }
  })
  return {
    fetchedAt: now,
    accounts: [
      { platform: 'meta', id: '102400000000001', username: 'Thont Studio', followers: 18420, posts: 214, engagements: 2860, netFollows: 318, pageViews: 12400, videoViews: 88000 },
      { platform: 'instagram', id: '17841400000000001', username: 'thontstudio', followers: 12860, posts: 176, engagements: 2240, netFollows: 402, pageViews: 9800, videoViews: 164000 },
      { platform: 'youtube', id: 'UC-thontstudio', username: '@thontstudio', followers: 4210, posts: 52, engagements: 920, netFollows: 148, pageViews: 6100, videoViews: 121000 },
      { platform: 'tiktok', id: 'tt-thontstudio', username: '@thontstudio', followers: 9640, posts: 138, engagements: 1760, netFollows: 286, pageViews: 14200, videoViews: 238000 },
    ],
    posts: livePosts,
    error: '',
  }
}

function backdateContent(snapshot, workspaceId, manifest) {
  const byId = new Map((manifest.content || []).map((row) => [row.id, row]))
  const today = TODAY_ISO
  for (const item of snapshot.content || []) {
    if ((snapshot.content_workspace || {})[item.id] !== workspaceId) continue
    const plan = byId.get(item.id)
    if (!plan) continue
    item.author = item.author || OPT.name
    const plannedDate = plan.plannedDate || today
    const planned = new Date(`${plannedDate}T09:00:00Z`)
    const created = new Date(planned.getTime() - 12 * 86400000)
    const updated = new Date(planned.getTime())
    item.createdAt = created.toISOString().replace(/\.\d{3}Z$/, 'Z')
    item.updatedAt = updated.toISOString().replace(/\.\d{3}Z$/, 'Z')
    if (plan.status === 'published') {
      item.publishedAt = updated.toISOString().replace(/\.\d{3}Z$/, 'Z')
      item.scheduledFor = null
    } else if (plan.status === 'scheduled') {
      item.publishedAt = null
      item.scheduledFor = plan.scheduledFor
    } else {
      item.publishedAt = null
      item.scheduledFor = null
    }
    const existing = Array.isArray(item.revisions) ? item.revisions : []
    const firstDraft = {
      revision: 1,
      savedAt: new Date(created.getTime() + 2 * 86400000).toISOString().replace(/\.\d{3}Z$/, 'Z'),
      author: item.author || OPT.name,
      note: 'First draft',
      title: item.title,
      body: (item.body || '').slice(0, 400),
      excerpt: item.excerpt || '',
      seoTitle: item.seoTitle || '',
      seoDescription: item.seoDescription || '',
      tags: [...(item.tags || [])],
      status: 'draft',
    }
    const later = existing.map((revision, index) => ({
      ...revision,
      revision: index + 2,
      savedAt: new Date(updated.getTime() - (index + 1) * 3600000).toISOString().replace(/\.\d{3}Z$/, 'Z'),
    }))
    item.revisions = [firstDraft, ...later].slice(-20)
    item.version = Math.max(2, item.revisions.length + 1)
  }
}

function backdateCampaigns(snapshot, workspaceId) {
  for (const campaign of snapshot.campaigns || []) {
    if ((snapshot.campaign_workspace || {})[campaign.id] !== workspaceId) continue
    const start = campaign.startDate || campaign.start_date
    campaign.owner = OPT.name
    if (start) {
      campaign.createdAt = `${addDays(start, -18)} 09:00`
      campaign.updatedAt = `${addDays(start, 3)} 10:00`
    }
  }
}

function enrichConnections(snapshot, workspaceId) {
  const workspace = (snapshot.workspaces || []).find((row) => row.id === workspaceId)
  if (!workspace) return
  const expires = addDays(TODAY_ISO, 60)
  const connected = {
    meta: {
      handle: 'https://www.facebook.com/thontstudio',
      externalId: '102400000000001',
      scopes: ['pages_show_list', 'pages_read_engagement', 'pages_manage_posts', 'read_insights', 'business_management', 'instagram_basic', 'instagram_manage_insights'],
      tokenType: 'long-lived',
      mediaCount: 214,
      note: 'Facebook Page + linked Instagram',
    },
    youtube: {
      handle: 'https://www.youtube.com/@thontstudio',
      externalId: 'UC-thontstudio',
      scopes: ['youtube.readonly', 'youtube.upload'],
      tokenType: 'refresh',
      mediaCount: 52,
      note: 'Quota 10,000 units/day',
    },
    tiktok: {
      handle: 'https://www.tiktok.com/@thontstudio',
      externalId: 'tt-thontstudio',
      scopes: ['user.info.basic', 'video.publish'],
      tokenType: 'refresh',
      mediaCount: 138,
      note: 'Audited app required to publish',
    },
  }
  for (const connection of workspace.connections || []) {
    const info = connected[connection.id]
    if (!info) continue
    connection.status = 'connected'
    connection.handle = info.handle
    connection.externalId = info.externalId
    connection.scopes = info.scopes
    connection.tokenType = info.tokenType
    connection.expiresAt = expires
    connection.lastSync = `${TODAY_ISO} 06:00`
    connection.mediaCount = info.mediaCount
    connection.note = info.note
  }
}

function buildAds() {
  const now = Math.floor(Date.now() / 1000)
  const campaigns = [
    { id: 'cmp-ads-thont-1', name: 'Cozy Season — Traffic', objective: 'OUTCOME_TRAFFIC', status: 'ACTIVE', dailyBudget: 45000, spend: 1860, clicks: 1240, impressions: 42000, reach: 31500, resultLabel: 'Link clicks', roas: 0 },
    { id: 'cmp-ads-thont-2', name: 'Gift Guide 2026 — Sales', objective: 'OUTCOME_SALES', status: 'ACTIVE', dailyBudget: 60000, spend: 4250, clicks: 2880, impressions: 96000, reach: 71000, resultLabel: 'Purchases', roas: 3.1 },
    { id: 'cmp-ads-thont-3', name: 'Year End — Reach', objective: 'OUTCOME_AWARENESS', status: 'ACTIVE', dailyBudget: 30000, spend: 890, clicks: 620, impressions: 128000, reach: 102000, resultLabel: 'Impressions', roas: 0 },
  ]
  const adsets = campaigns.map((campaign, index) => ({
    id: `adset-thont-${index + 1}`,
    campaignId: campaign.id,
    name: index === 0 ? 'Bangkok 25-44' : index === 1 ? 'Gift shoppers TH' : 'Broad TH',
    status: 'ACTIVE',
    effectiveStatus: 'ACTIVE',
    dailyBudget: 0,
    lifetimeBudget: 0,
    optimizationGoal: index === 1 ? 'OFFSITE_CONVERSIONS' : 'LINK_CLICKS',
    billingEvent: 'IMPRESSIONS',
    bidAmount: 0,
    startTime: index === 0 ? '2026-09-01T02:00:00+0000' : index === 1 ? '2026-11-01T02:00:00+0000' : '2026-12-01T02:00:00+0000',
    endTime: '',
    targeting: index === 0 ? '25-44 · TH · 3 interests' : index === 1 ? '25-54 · TH · purchasers 180d' : '18-54 · TH',
    promotedObject: 'page 102400000000001',
  }))
  return {
    fetchedAt: now,
    accounts: [{ id: 'act_102400000000001', name: 'Thont Studio Ads', status: 'active', currency: 'THB', timezone: 'Asia/Bangkok', business: 'Thont Studio' }],
    campaigns: campaigns.map((campaign, index) => ({
      id: campaign.id,
      accountId: 'act_102400000000001',
      name: campaign.name,
      objective: campaign.objective,
      status: campaign.status,
      effectiveStatus: campaign.status,
      buyingType: 'AUCTION',
      dailyBudget: campaign.dailyBudget,
      lifetimeBudget: 0,
      budgetRemaining: campaign.dailyBudget - 12500,
      bidStrategy: 'LOWEST_COST_WITHOUT_CAP',
      specialAdCategories: ['NONE'],
      startTime: adsets[index].startTime,
      stopTime: '',
      createdTime: adsets[index].startTime,
    })),
    adsets,
    ads: adsets.map((adset, index) => ({
      id: `ad-thont-${index + 1}`,
      adsetId: adset.id,
      name: `${campaigns[index].name} — ad`,
      status: 'ACTIVE',
      effectiveStatus: 'ACTIVE',
      creativeTitle: index === 0 ? 'Slow mornings, cozy season' : index === 1 ? 'Things we actually use' : 'A quieter end of year',
      creativeBody: index === 1 ? 'The 2026 gift guide is here.' : '',
      imageUrl: '',
      thumbnailUrl: '',
      storyId: `live-${index + 1}`,
      previewUrl: '',
    })),
    insights: campaigns.map((campaign) => ({
      campaignId: campaign.id,
      spend: campaign.spend,
      impressions: campaign.impressions,
      reach: campaign.reach,
      frequency: Number((campaign.impressions / campaign.reach).toFixed(2)),
      clicks: campaign.clicks,
      ctr: Number(((campaign.clicks / campaign.impressions) * 100).toFixed(2)),
      cpc: Number((campaign.spend / campaign.clicks).toFixed(2)),
      cpm: Number(((campaign.spend / campaign.impressions) * 1000).toFixed(2)),
      results: campaign.resultLabel === 'Purchases' ? 132 : campaign.clicks,
      resultLabel: campaign.resultLabel,
      roas: campaign.roas,
    })),
    audit: [
      { at: `${TODAY_ISO} 09:10`, actor: OPT.name, action: 'campaign created', target: campaigns[0].id, detail: 'paused for review' },
      { at: `${TODAY_ISO} 09:24`, actor: OPT.name, action: 'budget updated', target: campaigns[0].id, detail: 'daily 450.00 THB' },
      { at: `${TODAY_ISO} 10:02`, actor: OPT.name, action: 'campaign activated', target: campaigns[0].id, detail: 'status ACTIVE' },
    ],
    error: '',
  }
}

async function loadSnapshot() {
  const dbUrl = OPT.dbUrl || DEFAULT_DB_URL
  let sql = null
  try {
    sql = new SQL(dbUrl)
    const rows = await sql`SELECT payload FROM app_state_snapshots WHERE id = 1`
    if (rows.length) {
      const payload = rows[0].payload
      console.log(`snapshot    : PostgreSQL (${dbUrl.replace(/:\/\/.*@/, '://***@')})`)
      return { snapshot: typeof payload === 'string' ? JSON.parse(payload) : payload, sql, source: 'db' }
    }
    await sql.close().catch(() => {})
    sql = null
  } catch (error) {
    console.warn(`database    : unavailable (${error.message})`)
  }
  if (sql) {
    await sql.close().catch(() => {})
    sql = null
  }
  if (!existsSync(OPT.snapshot)) throw new Error(`snapshot not found: ${OPT.snapshot}`)
  const raw = await readFile(OPT.snapshot, 'utf8')
  console.log(`snapshot    : ${OPT.snapshot}`)
  return { snapshot: JSON.parse(raw), sql: null, source: 'file' }
}

async function writeSnapshot(snapshot, sql) {
  const raw = JSON.stringify(snapshot, null, 2)
  if (sql) {
    await sql.begin(async (tx) => {
      await tx`
        INSERT INTO app_state_snapshots (id, version, payload, updated_at)
        VALUES (1, 2, ${snapshot}::jsonb, NOW())
        ON CONFLICT (id) DO UPDATE
        SET version = EXCLUDED.version, payload = EXCLUDED.payload, updated_at = NOW()
      `
      await tx`DELETE FROM store_meta WHERE key = 'normalized_version'`
    })
    console.log(`database    : snapshot replaced; normalized marker cleared`)
  }
  if (existsSync(OPT.snapshot) || !sql) {
    await mkdir(path.dirname(OPT.snapshot), { recursive: true })
    const tmp = `${OPT.snapshot}.${Date.now()}.tmp`
    await writeFile(tmp, raw)
    await rename(tmp, OPT.snapshot)
    console.log(`file        : ${OPT.snapshot}`)
  }
}

async function runEnrich() {
  let up = false
  try {
    const response = await fetch(`${OPT.api.replace(/\/+$/, '')}/api/health`, { signal: AbortSignal.timeout(1500) })
    up = response.ok
  } catch {
    up = false
  }
  if (up) throw new Error('server is still running; stop it before enrich (the running store would overwrite the snapshot)')
  await sleep(3000)
  try {
    const again = await fetch(`${OPT.api.replace(/\/+$/, '')}/api/health`, { signal: AbortSignal.timeout(1500) })
    if (again.ok) throw new Error('server is still running; wait for a full shutdown before enrich')
  } catch (error) {
    if (String(error.message).includes('still running')) throw error
  }
  if (!existsSync(OPT.manifest)) throw new Error(`manifest not found: ${OPT.manifest}; run seed first`)
  const manifest = JSON.parse(await readFile(OPT.manifest, 'utf8'))
  const loaded = await loadSnapshot()
  const snapshot = loaded.snapshot
  await mkdir(BACKUP_DIR, { recursive: true })
  const stamp = new Date().toISOString().replace(/[:.]/g, '-')
  const backupPath = path.join(BACKUP_DIR, `thont-pre-enrich-${stamp}.json`)
  await writeFile(backupPath, JSON.stringify(snapshot, null, 2))
  const workspace = (snapshot.workspaces || []).find(
    (row) => row.id === manifest.workspaceId || (row.name === OPT.workspace && (!row.owner || row.owner === OPT.email)),
  )
  if (!workspace) throw new Error(`workspace not found in snapshot: ${OPT.workspace}`)
  const workspaceId = workspace.id
  console.log(`enrich      : ${workspace.name} (${workspaceId})`)

  if (!workspace.owner || workspace.owner.toLowerCase() !== OPT.email) {
    console.warn(`owner       : expected ${OPT.email}, snapshot has ${workspace.owner || '(shared)'}`)
  }

  const workspaceRole = 'Workspace Owner'
  if (!(snapshot.setup.roles || []).some((role) => role.name === workspaceRole)) {
    snapshot.setup.roles = snapshot.setup.roles || []
    snapshot.setup.roles.push({
      name: workspaceRole,
      permissions: [
        'posts.write', 'posts.lock', 'metrics.import', 'finance.write', 'brand.write', 'ideas.write',
        'hashtags.write', 'platforms.manage', 'content.write', 'content.publish', 'content.delete',
        'campaigns.write', 'campaigns.delete',
      ],
    })
  }
  const directoryUser = (snapshot.setup.users || []).find(
    (user) => user.username && user.username.toLowerCase() === OPT.username.toLowerCase(),
  )
  if (directoryUser) directoryUser.role = workspaceRole
  workspace.owner = OPT.email
  workspace.members = (workspace.members || []).filter((email) => email.toLowerCase() !== OPT.email)
  snapshot.setup.authRequired = true
  console.log(`ownership   : ${OPT.email} · role ${workspaceRole} · authRequired on`)

  const postIds = targetPostIds(snapshot, workspaceId)
  const posts = (snapshot.posts || []).filter((post) => postIds.has(post.id))
  const metricResult = buildRealMetrics(snapshot, workspaceId, manifest)
  snapshot.metrics = metricResult.metrics
  snapshot.metric_workspace = metricResult.metricWorkspace
  console.log(`metrics     : ${metricResult.added.length} rows for ${posts.length} posts`)
  console.log(`likes       : ${JSON.stringify(metricResult.platformTotals)}`)

  backdateContent(snapshot, workspaceId, manifest)
  backdateCampaigns(snapshot, workspaceId)
  workspace.live = buildLive(snapshot, workspaceId, posts, metricResult.added)
  workspace.ads = buildAds()
  workspace.adsManage = false
  enrichConnections(snapshot, workspaceId)
  console.log(`live        : ${workspace.live.accounts.length} accounts, ${workspace.live.posts.length} posts`)
  console.log(`ads         : ${workspace.ads.campaigns.length} campaigns`)

  const backup = backupPath
  await writeSnapshot(snapshot, loaded.sql)
  if (loaded.sql) await loaded.sql.close().catch(() => {})
  console.log(`backup      : ${backup}`)
  console.log(`next        : start the server again (bun run dev / the existing dev command)`)
}

async function main() {
  if (command === 'seed') return runSeed()
  if (command === 'enrich') return runEnrich()
  console.log('usage: bun ops/scripts/seed-thont.mjs [seed|enrich] [--reset] [--api URL] [--password PASS]')
  process.exit(1)
}

main().catch((error) => {
  console.error(`error: ${error.message}`)
  process.exit(1)
})
