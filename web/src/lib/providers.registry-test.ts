// Test-only provider catalog loader.
//
// Upstream (luqman-v1/9router-go) the catalog the dashboard renders is served
// from internal/providers/provider_registry.go, and parseProviderRegistry
// turns that Go map literal into the shape the endpoint emits, so assertions
// run against what the server really sends.
//
// 9router-rs does not vendor that Go registry (Zen free + Kilo free only, no
// /api/providers/catalog yet), so loadProviderCatalogForTest falls back to a
// catalog derived from the provider data this repo does ship: the alias map
// and static model catalog in ./models (auto-generated from the upstream
// registry). That covers logic tests that merely need a realistic catalog
// installed. Facts that only the Go registry carries (category, authModes,
// website/notice, modelsFetcher, hidden, artwork for every provider) are NOT
// derived here; tests asserting them must gate on hasGoProviderRegistry and
// skip in this repo rather than assert against invented data.
// @ts-ignore - test-only helper, but tsconfig.app.json excludes only
// *.test.ts and its types field is [vite/client], so node types do not
// resolve here even though @types/node is installed.
import { existsSync, readFileSync } from 'node:fs'
// @ts-ignore - see above.
import { resolve } from 'node:path'
import { getModelKind, PROVIDER_ID_TO_ALIAS, PROVIDER_MODELS } from './models'

export interface ProviderCatalogItem {
  id: string
  name: string
  category: 'oauth' | 'free' | 'freeTier' | 'apikey' | 'webCookie' | 'custom'
  alias?: string
  color?: string
  icon?: string
  noAuth?: boolean
  priority?: number
  mediaPriority?: number
  hidden?: boolean
  serviceKinds?: string[]
  authModes?: string[]
  authType?: string
  authHint?: string
  website?: string
  notice?: { text?: string; apiKeyUrl?: string; signupUrl?: string }
  modelsFetcher?: { url: string; type: string }
  credentialForm?: string
  apiKeyOptionalWith?: string
  usage?: boolean
  passthroughModels?: boolean
}

/** Reads a Go string literal body, honouring backslash escapes. */
function goString(raw: string): string {
  return raw.replace(/\\(["\\])/g, '$1').replace(/\\n/g, '\n').replace(/\\t/g, '\t')
}

/** Reads a Go []string{"a", "b"} literal. */
function goStringSlice(raw: string): string[] {
  const out: string[] = []
  const re = /"((?:[^"\\]|\\.)*)"/g
  let m: RegExpExecArray | null
  while ((m = re.exec(raw))) out.push(goString(m[1]))
  return out
}

export function parseProviderRegistry(src: string): ProviderCatalogItem[] {
  const start = src.indexOf('var ProviderRegistry = map[string]ProviderMeta{')
  if (start < 0) throw new Error('ProviderRegistry map not found')
  const items: ProviderCatalogItem[] = []

  // Walk the top-level entries only: an entry starts with a tab-indented key and
  // its fields are indented deeper, so a nested struct literal never opens a
  // false entry.
  const re = /^\t"([a-z0-9-]+)": \{$/gm
  let m: RegExpExecArray | null
  const starts: Array<{ id: string; at: number }> = []
  while ((m = re.exec(src))) starts.push({ id: m[1], at: m.index })
  if (starts.length === 0) throw new Error('no registry entries found')

  for (let i = 0; i < starts.length; i++) {
    const { id, at } = starts[i]
    const end = i + 1 < starts.length ? starts[i + 1].at : src.length
    const body = src.slice(at, end)
    const item: ProviderCatalogItem = { id, name: id, category: 'apikey' }

    const name = body.match(/\bName:\s*"((?:[^"\\]|\\.)*)"/)
    if (name) item.name = goString(name[1])
    const alias = body.match(/\bAlias:\s*"((?:[^"\\]|\\.)*)"/)
    if (alias) item.alias = goString(alias[1])
    const color = body.match(/\bColor:\s*"((?:[^"\\]|\\.)*)"/)
    if (color) item.color = goString(color[1])
    const icon = body.match(/\bIcon:\s*"((?:[^"\\]|\\.)*)"/)
    if (icon) item.icon = goString(icon[1])
    const authType = body.match(/\bAuthType:\s*"((?:[^"\\]|\\.)*)"/)
    if (authType) item.authType = goString(authType[1])
    const authHint = body.match(/\bAuthHint:\s*"((?:[^"\\]|\\.)*)"/)
    if (authHint) item.authHint = goString(authHint[1])
    const website = body.match(/\bWebsite:\s*"((?:[^"\\]|\\.)*)"/)
    if (website) item.website = goString(website[1])
    const form = body.match(/\bCredentialForm:\s*"((?:[^"\\]|\\.)*)"/)
    if (form) item.credentialForm = goString(form[1])
    const optional = body.match(/\bAPIKeyOptionalWith:\s*"((?:[^"\\]|\\.)*)"/)
    if (optional) item.apiKeyOptionalWith = goString(optional[1])

    const priority = body.match(/\bPriority:\s*(\d+)/)
    if (priority) item.priority = Number(priority[1])
    const mediaPriority = body.match(/\bMediaPriority:\s*(\d+)/)
    if (mediaPriority) item.mediaPriority = Number(mediaPriority[1])

    if (/\bNoAuth:\s*true/.test(body)) item.noAuth = true
    if (/\bHidden:\s*true/.test(body)) item.hidden = true
    if (/\bUsage:\s*true/.test(body)) item.usage = true
    if (/\bPassthroughModels:\s*true/.test(body)) item.passthroughModels = true

    const kinds = body.match(/\bServiceKinds:\s*(\[\]string\{[^}]*\})/)
    if (kinds) item.serviceKinds = goStringSlice(kinds[1])
    const modes = body.match(/\bAuthModes:\s*(\[\]string\{[^}]*\})/)
    if (modes) item.authModes = goStringSlice(modes[1])

    const cat = body.match(/\bCategory:\s*Category([A-Za-z]+)/)
    if (cat) item.category = catConstToKey(cat[1]) as ProviderCatalogItem['category']

    const fetcher = body.match(
      /\bModelsFetcher:\s*&Fetcher\{URL:\s*"((?:[^"\\]|\\.)*)",\s*Type:\s*"((?:[^"\\]|\\.)*)"\}/,
    )
    if (fetcher) item.modelsFetcher = { url: goString(fetcher[1]), type: goString(fetcher[2]) }

    const notice = body.match(/\bNotice:\s*&Notice\{([^}]*)\}/)
    if (notice) {
      item.notice = {}
      const text = notice[1].match(/\bText:\s*"((?:[^"\\]|\\.)*)"/)
      if (text) item.notice.text = goString(text[1])
      const apiKeyUrl = notice[1].match(/\bAPIKeyURL:\s*"((?:[^"\\]|\\.)*)"/)
      if (apiKeyUrl) item.notice.apiKeyUrl = goString(apiKeyUrl[1])
      const signupUrl = notice[1].match(/\bSignupURL:\s*"((?:[^"\\]|\\.)*)"/)
      if (signupUrl) item.notice.signupUrl = goString(signupUrl[1])
    }

    items.push(item)
  }
  return items
}

/** Maps the Go Category constant back to the wire value the UI expects. */
function catConstToKey(name: string): string {
  switch (name) {
    case 'OAuth':
      return 'oauth'
    case 'FreeTier':
      return 'freeTier'
    case 'Free':
      return 'free'
    case 'APIKey':
      return 'apikey'
    case 'WebCookie':
      return 'webCookie'
    case 'Custom':
      return 'custom'
    default:
      return 'apikey'
  }
}

const GO_REGISTRY_PATH = resolve(
  // import.meta.dirname is untyped under tsconfig.app.json (see above).
  (import.meta as { dirname?: string }).dirname ?? '.',
  '../../../internal/providers/provider_registry.go',
)

/** True only in a tree that vendors the upstream Go provider registry. */
export const hasGoProviderRegistry = existsSync(GO_REGISTRY_PATH)

/** Display names the derived catalog cannot guess from the id alone. */
const NAME_OVERRIDES: Record<string, string> = {
  openai: 'OpenAI',
  deepseek: 'DeepSeek',
  searxng: 'SearXNG',
  antigravity: 'Antigravity',
  kenari: 'Kenari',
}

/**
 * Catalog derived from ./models: every id the alias map or the static model
 * catalog knows, with serviceKinds read off the models themselves (a model
 * with no kind/type is a chat model). Providers with no static models default
 * to chat, except the two no-auth entries the picker treats specially:
 * opencode (free, no key) and searxng (no-auth web search).
 */
function derivedCatalog(): ProviderCatalogItem[] {
  // PROVIDER_MODELS is keyed by alias for some providers ('ag', 'oc', ...);
  // those keys are the same provider as their alias-map owner, not extra
  // catalog entries, so only model keys nobody aliases to (searxng) add ids.
  const aliasValues = new Set(Object.values(PROVIDER_ID_TO_ALIAS))
  const ids = new Set([
    ...Object.keys(PROVIDER_ID_TO_ALIAS),
    ...Object.keys(PROVIDER_MODELS).filter((id) => !aliasValues.has(id)),
  ])
  return [...ids].map((id) => {
    const alias = PROVIDER_ID_TO_ALIAS[id]
    const models = PROVIDER_MODELS[id] ?? (alias ? (PROVIDER_MODELS[alias] ?? []) : [])
    const kinds = [...new Set(models.map((m) => getModelKind(m)))]
    const item: ProviderCatalogItem = {
      id,
      name:
        NAME_OVERRIDES[id] ??
        id
          .split('-')
          .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
          .join(' '),
      category: 'apikey',
      serviceKinds: kinds.length > 0 ? kinds : ['llm'],
    }
    if (alias) item.alias = alias
    if (id === 'opencode' || id === 'searxng') item.noAuth = true
    if (id === 'searxng') item.serviceKinds = ['webSearch']
    return item
  })
}

/**
 * The catalog to install via __setProviderCatalogForTest: the parsed Go
 * registry where it exists, the ./models-derived catalog in 9router-rs.
 */
export function loadProviderCatalogForTest(): ProviderCatalogItem[] {
  if (hasGoProviderRegistry) {
    return parseProviderRegistry(readFileSync(GO_REGISTRY_PATH, 'utf8'))
  }
  return derivedCatalog()
}
