// The data-source contract shared by the in-memory mock (`src/mock/api.ts`)
// and the HTTP client (`src/api/http.ts`). `src/api/index.ts` picks one and the
// rest of the app is source-agnostic.
import type {
  Post, SetupConfig, Idea, HashtagGroup, Metric, Txn, Brand,
  PlatformConnection, PlatformId, User,
  Content, ContentKind, ContentRevision, ContentStatus, ContentSummary, PublicContent,
  FontAsset, Campaign, WorkspaceSummary, WorkspaceMembers, LiveData, AdsView,
  LinkPage, LinkPageInput,
} from '@/mock/db'
import type { BrandImageKind } from '@/core/images'

export type OptionList = 'pillars' | 'formats' | 'goals' | 'statuses' | 'platforms'

export interface AuthResult {
  /** Bearer token for non-browser clients; the web app authenticates with the
   * HttpOnly session cookie and must never persist this value. */
  token?: string
  user: User
}

export interface ImportResult {
  imported: number
  metrics: Metric[]
}

export type OauthMode = 'mock' | 'redirect' | 'disabled'

export interface PuguLinkStatus {
  linked: boolean
  puguWorkspaceId: string
  puguWorkspaceName: string
  linkedAt: string | null
  lastSyncAt: string | null
}

export interface BrainVoice {
  id: string
  title: string
  tone: string
  do: string[]
  dont: string[]
  examples: string[]
}

export interface BrainAudience {
  id: string
  title: string
  description: string
  painPoints: string[]
  goals: string[]
  channels: string[]
}

export interface BrainProduct {
  id: string
  title: string
  summary: string
  audience: string
  price: string
  differentiators: string[]
}

export interface BrainPillar {
  id: string
  title: string
  message: string
  proofPoints: string[]
  audience: string
}

export interface BrandBrainView {
  voices: BrainVoice[]
  audiences: BrainAudience[]
  products: BrainProduct[]
  pillars: BrainPillar[]
  updatedAt: string
  revision: number
  stale: boolean
}

export type PuguRowStatus = 'synced' | 'pending' | 'conflict'

export interface PuguRowSync {
  huukId: string
  status: PuguRowStatus
  hash: string
  updatedAt: string
  lastError: string | null
}

export interface PuguAuditEntry {
  at: string
  workspaceId: string
  huukId: string
  op: string
  result: string
}

export interface PuguSyncState {
  rows: PuguRowSync[]
  audit: PuguAuditEntry[]
}

export interface CreateAdCampaignInput {
  name: string
  objective: string
  dailyBudget?: number
  lifetimeBudget?: number
  countries: string[]
  link: string
  message: string
  imageUrl?: string
  accountId?: string
}

export interface OauthStatus {
  platform: PlatformId
  mode: OauthMode
  configured: boolean
  authorizeHost?: string
}

export interface OauthStart {
  mode: OauthMode
  url?: string
}

/** One row of the dynamic Composio connector catalog. */
export interface ComposioToolkit {
  slug: string
  name: string
  description: string
  toolsCount: number
  authSchemes: string[]
  managed: boolean
  hasAuthConfig: boolean
}

export interface OauthPick {
  handle: string
  external_id: string
}

export interface OauthPending {
  platform: PlatformId
  accounts: OauthPick[]
}

export interface AccountInfo {
  name: string
  username: string
  email: string
  sessions: number
}

/** Result of an admin-created account; the temporary password is shown once. */
export interface CreatedAccount {
  ok: boolean
  account: AccountInfo & { role: string }
  temporaryPassword: string | null
}

/** Fields accepted when creating a content item. */
export interface ContentDraft {
  title: string
  slug?: string
  kind?: ContentKind
  status?: ContentStatus
  body?: string
  excerpt?: string
  heroImageUrl?: string
  puguEntryIds?: string[]
  puguEntryTitles?: string[]
  videoUrl?: string
  tags?: string[]
  seoTitle?: string
  seoDescription?: string
  author?: string
}

export type ReviewDecision = 'approved' | 'changes_requested'

/** A visitor comment left on a shared review link. */
export interface ReviewComment {
  id: string
  authorName: string
  body: string
  createdAt: string
}

export interface ReviewLinkCreateOptions {
  /** Default 72 hours; capped at 720 hours (30 days). */
  expiresHours?: number
  allowDownload?: boolean
}

/** Returned only when a link is created — `token` is never listed again. */
export interface ReviewLinkCreated {
  id: string
  token: string
  url: string
  createdAt: string
  expiresAt: string
  allowDownload: boolean
}

export interface ReviewLinkSummary {
  id: string
  createdAt: string
  expiresAt: string
  revoked: boolean
  allowDownload: boolean
  commentCount: number
  decision: ReviewDecision | null
}

export interface ReviewContent {
  id: string
  title: string
  excerpt: string
  body: string
  kind: ContentKind
  heroImageUrl: string
  version: number
  updatedAt: string
  author: string
}

export interface PublicReview {
  content: ReviewContent
  workspaceName: string
  expiresAt: string
  allowDownload: boolean
  decision: ReviewDecision | null
  decisionNote: string
  decidedAt: string | null
  comments: ReviewComment[]
}

export interface ReviewCommentInput {
  authorName: string
  body: string
}

export interface ReviewCommentResult {
  comment: ReviewComment
}

export interface ReviewDecisionInput {
  decision: ReviewDecision
  note?: string
}

export interface ReviewDecisionResult {
  decision: ReviewDecision
  decisionNote: string
  decidedAt: string
}

export interface SocialPublishInput {
  platform?: 'facebook' | 'instagram' | 'threads' | 'x' | 'tiktok'
  message?: string
  link?: string
  privacyLevel?: string
  disableComment?: boolean
  disableDuet?: boolean
  disableStitch?: boolean
  brandContentToggle?: boolean
  brandOrganicToggle?: boolean
  inbox?: boolean
}

export interface TikTokCreatorInfo {
  creatorNickname: string
  creatorAvatarUrl: string
  privacyLevelOptions: string[]
  commentDisabled: boolean
  duetDisabled: boolean
  stitchDisabled: boolean
  maxVideoPostDurationSec: number
}

export interface SocialPublishResult {
  platform: string
  externalId: string
  url: string
  publishedAt: string
}

/** Editable fields + the concurrency version for a content update. */
export interface ContentPatchInput {
  version: number
  title?: string
  slug?: string
  kind?: ContentKind
  status?: ContentStatus
  body?: string
  excerpt?: string
  heroImageUrl?: string
  puguEntryIds?: string[]
  puguEntryTitles?: string[]
  videoUrl?: string
  tags?: string[]
  seoTitle?: string
  seoDescription?: string
  note?: string
}

export interface Api {
  listPosts(month?: number, year?: number): Promise<Post[]>
  getSetup(): Promise<SetupConfig>
  saveSetup(patch: Partial<SetupConfig>): Promise<SetupConfig>
  addOption(list: OptionList, item: string): Promise<SetupConfig>
  addUser(name: string, role: string): Promise<SetupConfig>
  removeUser(name: string): Promise<SetupConfig>
  addRole(name: string, permissions?: string[]): Promise<SetupConfig>
  removeRole(name: string): Promise<SetupConfig>

  register(v: { name: string; username: string; email: string; password: string }): Promise<AuthResult>
  login(email: string, password: string): Promise<AuthResult>
  changePassword(oldPassword: string, newPassword: string): Promise<{ ok: boolean }>
  updateProfile(name: string): Promise<{ user: User }>
  setPlan(plan: string): Promise<{ user: User }>
  me(token?: string): Promise<{ user: User }>
  logout(token?: string): Promise<{ ok: boolean }>
  listAccounts(): Promise<AccountInfo[]>
  deleteAccount(email: string): Promise<{ ok: boolean }>
  resetAccountPassword(email: string): Promise<{ ok: boolean; temporaryPassword: string }>
  logoutAll(token?: string): Promise<{ ok: boolean }>

  lockPost(id: string, user: string): Promise<Post>
  unlockPost(id: string, user: string): Promise<Post>
  updatePost(id: string, patch: Partial<Post> & { user?: string }): Promise<Post>
  addPost(draft: Omit<Post, 'id'>): Promise<Post>
  deletePost(id: string): Promise<{ ok: boolean }>

  listIdeas(): Promise<Idea[]>
  addIdea(draft: Omit<Idea, 'id'>): Promise<Idea>
  toggleIdea(id: string): Promise<Idea>
  promoteIdea(id: string, month: number, year?: number): Promise<Post>

  listTags(): Promise<HashtagGroup[]>
  addTag(groupId: string, tag: string): Promise<HashtagGroup>

  listMetrics(): Promise<Metric[]>
  importMetrics(platform: string, month: number, year?: number): Promise<ImportResult>

  listTxns(): Promise<Txn[]>
  addTxn(draft: Omit<Txn, 'id'>): Promise<Txn>

  getBrand(): Promise<Brand>
  saveBrand(patch: Partial<Brand>): Promise<Brand>
  listCampaigns(): Promise<Campaign[]>
  getCampaign(id: string): Promise<Campaign>
  createCampaign(patch: Partial<Campaign>): Promise<Campaign>
  updateCampaign(id: string, patch: Partial<Campaign>): Promise<Campaign>
  deleteCampaign(id: string): Promise<{ ok: boolean }>

  getLinkPage(): Promise<LinkPage>
  saveLinkPage(input: LinkPageInput): Promise<LinkPage>
  getPublicLinkPage(slug: string): Promise<LinkPage>

  listFonts(): Promise<FontAsset[]>
  /** `data` is the base64 payload (no `data:` URL prefix). */
  uploadFont(name: string, data: string): Promise<FontAsset[]>
  deleteFont(name: string): Promise<FontAsset[]>
  /** Uploads a logo/moodboard image; returns the URL to store in the brand. */
  uploadBrandImage(
    name: string,
    data: string,
    kind: BrandImageKind,
  ): Promise<{ url: string; width: number; height: number }>
  deleteBrandImage(name: string): Promise<{ ok: boolean }>

  listWorkspaces(): Promise<WorkspaceSummary[]>
  createWorkspace(name: string): Promise<WorkspaceSummary>
  renameWorkspace(id: string, name: string): Promise<WorkspaceSummary>
  deleteWorkspace(id: string): Promise<{ deleted: string; fallback: string }>
  listWorkspaceMembers(id: string): Promise<WorkspaceMembers>
  addWorkspaceMember(id: string, email: string): Promise<WorkspaceMembers>
  removeWorkspaceMember(id: string, email: string): Promise<WorkspaceMembers>

  listPlatforms(): Promise<PlatformConnection[]>
  /** Mirror of the connected platforms' real posts (refreshed by sync). */
  getLive(): Promise<LiveData>
  /** Meta Ads mirror: accounts, campaigns, ad sets, ads, settings + insights. */
  getAds(): Promise<AdsView>
  syncAds(): Promise<AdsView>
  /** Explicit opt-in for campaign management (pause/budget/duplicate/boost). */
  setAdsManage(enabled: boolean): Promise<{ canManage: boolean }>
  setAdCampaignStatus(id: string, status: 'ACTIVE' | 'PAUSED' | 'ARCHIVED'): Promise<{ ok: boolean }>
  setAdCampaignBudget(
    id: string,
    budget: { dailyBudget?: number; lifetimeBudget?: number },
  ): Promise<{ ok: boolean }>
  duplicateAdCampaign(id: string): Promise<{ campaignId: string }>
  createAdCampaign(input: CreateAdCampaignInput): Promise<{ campaignId: string }>
  createAdBoost(input: {
    name: string
    objective: string
    dailyBudget: number
    days: number
    countries: string[]
    storyId: string
    accountId?: string
  }): Promise<{ campaignId: string }>
  oauthStatus(platform: PlatformId): Promise<OauthStatus>
  startOauth(platform: PlatformId): Promise<OauthStart>
  oauthPending(platform: PlatformId, pick: string): Promise<OauthPending>
  chooseOAuthPage(platform: PlatformId, pick: string, external_id: string): Promise<PlatformConnection>
  connectPlatform(id: PlatformId, handle?: string): Promise<PlatformConnection>
  disconnectPlatform(id: PlatformId): Promise<PlatformConnection>
  syncPlatform(id: PlatformId): Promise<PlatformConnection>
  /** Pugu workspace handoff (#44). */
  getPuguLinkStatus(): Promise<PuguLinkStatus>
  linkPugu(): Promise<{ url: string }>
  unlinkPugu(): Promise<{ ok: boolean }>
  getPuguSyncState(): Promise<PuguSyncState>
  retryPuguSync(huukId: string): Promise<{ ok: boolean }>
  /** Brand Brain sync (#45). */
  getBrandBrain(refresh?: boolean): Promise<BrandBrainView>
  applyBrandBrain(input: { voiceId?: string; audienceId?: string }): Promise<{ ok: boolean; voice?: string | null; audience?: string | null }>

  /** Dynamic Composio connector catalog (backend `GET /api/composio/toolkits`). */
  listComposioToolkits(): Promise<ComposioToolkit[]>
  /** Generic Connect Link for any toolkit (backend `POST /api/composio/{toolkit}/connect`). */
  connectComposioToolkit(toolkit: string): Promise<OauthStart>

  createAccount(v: { name: string; username?: string; email: string; role: string; password?: string }): Promise<CreatedAccount>

  listContent(params?: { status?: string; q?: string }): Promise<ContentSummary[]>
  getContent(id: string): Promise<Content>
  createContent(draft: ContentDraft): Promise<Content>
  updateContent(id: string, patch: ContentPatchInput): Promise<Content>
  publishContent(id: string, version: number): Promise<Content>
  unpublishContent(id: string, version: number): Promise<Content>
  scheduleContent(id: string, version: number, scheduledFor: string): Promise<Content>
  deleteContent(id: string): Promise<{ ok: boolean }>
  duplicateContent(id: string): Promise<Content>
  listContentRevisions(id: string): Promise<ContentRevision[]>
  getContentRevision(id: string, revision: number): Promise<ContentRevision>
  restoreContentRevision(id: string, revision: number, version: number): Promise<Content>
  listPublicContent(): Promise<ContentSummary[]>
  getPublicContent(slug: string): Promise<PublicContent>

  publishContentSocial(contentId: string, input: SocialPublishInput): Promise<SocialPublishResult>
  getTikTokCreatorInfo(): Promise<TikTokCreatorInfo>
  createReviewLink(contentId: string, opts?: ReviewLinkCreateOptions): Promise<ReviewLinkCreated>
  listReviewLinks(contentId: string): Promise<ReviewLinkSummary[]>
  revokeReviewLink(id: string): Promise<{ ok: boolean }>
  getPublicReview(token: string): Promise<PublicReview>
  addReviewComment(token: string, input: ReviewCommentInput): Promise<ReviewCommentResult>
  submitReviewDecision(token: string, input: ReviewDecisionInput): Promise<ReviewDecisionResult>
}
