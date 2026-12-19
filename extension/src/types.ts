/**
 * TypeScript mirror of `crates/rstrans-protocol/src/{config,types,rpc,error}.rs`.
 * Every field name (camelCase), enum variant, method name, and error code matches 1:1.
 */

export const JSONRPC_VERSION = '2.0' as const;

export const RpcMethods = {
  SYSTEM_PING: 'system/ping',
  SYSTEM_SHUTDOWN: 'system/shutdown',
  CONFIG_UPDATE: 'config/update',
  DOC_SYNC: 'doc/sync',
  DOC_CLOSE: 'doc/close',
  TRANSLATE_HOVER: 'translate/hover',
  TRANSLATE_VIEWPORT: 'translate/viewport',
  TRANSLATE_REPLACE: 'translate/replace',
  TRANSLATE_VAR_NAME: 'translate/varName',
  TRANSLATE_TEXT: 'translate/text',
  MARKDOWN_RENDER: 'markdown/render',
  CACHE_STATS: 'cache/stats',
  CACHE_CLEAR: 'cache/clear',
  HISTORY_LIST: 'history/list',
  HISTORY_CLEAR: 'history/clear',
  PROVIDER_STATUS: 'provider/status',
  PROVIDER_RESET_BREAKERS: 'provider/resetBreakers',
  PROVIDER_TEST: 'provider/test',

  CANCEL_REQUEST: '$/cancelRequest',
  STATUS: 'rstrans/status',
  LOG: 'rstrans/log',
} as const;

export const RpcErrorCodes = {
  PARSE_ERROR: -32700,
  INVALID_REQUEST: -32600,
  METHOD_NOT_FOUND: -32601,
  INVALID_PARAMS: -32602,
  INTERNAL_ERROR: -32603,
  REQUEST_CANCELLED: -32800,
  DOCUMENT_NOT_SYNCED: -32001,
  ALL_PROVIDERS_RATE_LIMITED: -32002,
  PROVIDER_ERROR: -32003,
  INVALID_CONFIG: -32004,
} as const;

export type RequestId = number | string;

export interface RpcRequest {
  jsonrpc: typeof JSONRPC_VERSION;
  id: RequestId;
  method: string;
  params: unknown;
}

export interface RpcError {
  code: number;
  message: string;
  data?: unknown;
}

export interface RpcResponse {
  jsonrpc: typeof JSONRPC_VERSION;
  id: RequestId | null;
  result?: unknown;
  error?: RpcError;
}

export interface RpcNotification {
  jsonrpc: typeof JSONRPC_VERSION;
  method: string;
  params: unknown;
}

export interface CancelParams {
  id: RequestId;
}

// ---------------------------------------------------------------------------
// Config types (mirrors config.rs)
// ---------------------------------------------------------------------------

export type ProviderType = 'google2' | 'google1' | 'bing' | 'openaiCompatible';

export interface RateLimitConfig {
  maxConcurrency: number;
  requestsPerSec: number;
  burst: number;
}

export interface BatchConfig {
  maxItems: number;
  maxChars: number;
}

export interface ProviderConfig {
  id: string;
  type: ProviderType;
  enabled: boolean;
  mirror?: string;
  baseUrl?: string;
  model?: string;
  apiKeySecret?: string;
  apiKeyEnv?: string;
  /** Resolved in memory only over IPC; never persisted to settings.json. */
  apiKey?: string;
  rateLimit?: RateLimitConfig;
  batch?: BatchConfig;
  timeoutMs?: number;
}

export interface LanguagesConfig {
  source: string;
  target: string;
  secondary: string;
  skipIfTargetLang: boolean;
}

export interface NetworkConfig {
  proxy: string | null;
  timeoutMs: number;
}

export interface CircuitBreakerConfig {
  baseCooldownSecs: number;
  captchaBaseCooldownSecs: number;
  maxCooldownSecs: number;
  failureThreshold: number;
  jitterRatio: number;
}

export interface CacheConfig {
  enabled: boolean;
  maxMemoryEntries: number;
  maxDiskEntries: number;
  ttlDays: number;
}

export interface ExtractConfig {
  maxFileSizeBytes: number;
  mergeAdjacentLineComments: boolean;
  filterTrivialStrings: boolean;
}

export type HoverDisplayMode = 'replace' | 'appendBelow';

export interface HoverConfig {
  enabled: boolean;
  debounceMs: number;
  contentMode: HoverDisplayMode;
  translateComments: boolean;
  translateStrings: boolean;
  translateLsp: boolean;
  translateDiagnostics: boolean;
  showReplaceAction: boolean;
}

export type BrowseViewMode = 'sideBySide' | 'replace';

export interface BrowseConfig {
  defaultViewMode: BrowseViewMode;
  viewportBufferLines: number;
  scrollDebounceMs: number;
  maxLineWidth: number;
  autoRevealOnCursor: boolean;
  rememberPerWorkspace: boolean;
  rememberedUris: string[];
}

export type NamingStyle =
  | 'camelCase'
  | 'PascalCase'
  | 'snake_case'
  | 'SCREAMING_SNAKE_CASE'
  | 'kebab-case';

export interface EditAssistConfig {
  bidirectionalReplace: boolean;
  preserveCommentPrefix: boolean;
  varNameStyles: NamingStyle[];
}

export type MarkdownViewMode = 'bilingual' | 'replace';

export interface MarkdownConfig {
  defaultViewMode: MarkdownViewMode;
  editDebounceMs: number;
  syncScroll: boolean;
}

export interface GlossaryConfig {
  enabled: boolean;
  useBuiltinTechTerms: boolean;
  doNotTranslate: string[];
  terms: Record<string, string>;
}

export interface SidebarConfig {
  historyEnabled: boolean;
  maxHistoryEntries: number;
}

export type LogLevel = 'error' | 'warn' | 'info' | 'debug' | 'trace';

export interface LoggingConfig {
  level: LogLevel;
}

export interface RuntimeConfig {
  providers: ProviderConfig[];
  languages: LanguagesConfig;
  network: NetworkConfig;
  circuitBreaker: CircuitBreakerConfig;
  cache: CacheConfig;
  extract: ExtractConfig;
  hover: HoverConfig;
  browse: BrowseConfig;
  editAssist: EditAssistConfig;
  markdown: MarkdownConfig;
  glossary: GlossaryConfig;
  sidebar: SidebarConfig;
  logging: LoggingConfig;
}

// ---------------------------------------------------------------------------
// Payload types (mirrors types.rs)
// ---------------------------------------------------------------------------

export interface Position {
  line: number;
  character: number;
}

export interface Range {
  start: Position;
  end: Position;
}

export interface PingResponse {
  version: string;
  uptimeSecs: number;
}

export interface ConfigUpdateParams {
  config: RuntimeConfig;
  workspaceRoots: string[];
}

export interface ConfigUpdateResponse {
  activeProviders: string[];
  resetBreakers: string[];
}

export interface DocSyncParams {
  uri: string;
  version: number;
  languageId: string;
  text: string;
}

export interface DocCloseParams {
  uri: string;
}

export type HoverTargetKind = 'selection' | 'comment' | 'stringLiteral' | 'lsp' | 'diagnostic';

export interface HoverRequest {
  uri: string;
  version?: number;
  position: Position;
  selection?: Range;
  lspMarkdown?: string;
  diagnostics?: string[];
}

export interface HoverResponse {
  targetKind: HoverTargetKind;
  range?: Range;
  originalText: string;
  translatedText: string;
  displayMode: HoverDisplayMode;
  providerId: string;
  fromCache: boolean;
  replacementText?: string;
  skipped: boolean;
}

export interface ViewportRequest {
  uri: string;
  version?: number;
  visibleRanges: Range[];
  bufferLines?: number;
  viewMode?: BrowseViewMode;
  maxLineWidth?: number;
}

export interface RenderedCommentLine {
  line: number;
  originalRange: Range;
  text: string;
}

export interface RenderedComment {
  blockRange: Range;
  lines: RenderedCommentLine[];
  fullTranslation: string;
  providerId: string;
  fromCache: boolean;
}

export interface ViewportResponse {
  comments: RenderedComment[];
  skippedTargetLang: number;
  cacheHits: number;
  networkTranslated: number;
  allProvidersCooling: boolean;
  nextRetryAfterSecs?: number;
}

export interface ReplaceRequest {
  uri: string;
  version?: number;
  selection?: Range;
  position: Position;
}

export interface ReplaceResponse {
  range: Range;
  originalText: string;
  translatedText: string;
  replacementText: string;
  targetLang: string;
  providerId: string;
  fromCache: boolean;
}

export interface VarNameRequest {
  text: string;
}

export interface VarNameCandidate {
  style: NamingStyle;
  name: string;
}

export interface VarNameResponse {
  englishPhrase: string;
  candidates: VarNameCandidate[];
  providerId: string;
  fromCache: boolean;
}

export interface TextTranslateRequest {
  text: string;
  sourceLang?: string;
  targetLang?: string;
  recordHistory?: boolean;
}

export interface TextTranslateResponse {
  translatedText: string;
  detectedSourceLang: string;
  targetLang: string;
  providerId: string;
  fromCache: boolean;
}

export interface MarkdownRenderRequest {
  uri: string;
  version?: number;
  viewMode?: MarkdownViewMode;
  knownBlockHashes: string[];
}

export interface MarkdownBlockPatch {
  hash: string;
  startLine: number;
  endLine: number;
  html: string;
  unchanged: boolean;
}

export interface MarkdownRenderResponse {
  blockOrder: string[];
  patches: MarkdownBlockPatch[];
  viewMode: MarkdownViewMode;
  cacheHits: number;
  networkTranslated: number;
}

export interface CacheStatsResponse {
  memoryEntries: number;
  diskEntries: number;
  hits: number;
  misses: number;
  historyEntries: number;
  dbSizeBytes: number;
}

export interface HistoryListRequest {
  query?: string;
  limit?: number;
}

export interface HistoryEntry {
  id: number;
  sourceText: string;
  translatedText: string;
  sourceLang: string;
  targetLang: string;
  providerId: string;
  createdAt: number;
}

export interface HistoryListResponse {
  entries: HistoryEntry[];
}

export type CircuitBreakerStateKind = 'closed' | 'open' | 'halfOpen';

export interface ProviderStatus {
  id: string;
  type: ProviderType;
  enabled: boolean;
  state: CircuitBreakerStateKind;
  retryAfterSecs?: number;
  consecutiveFailures: number;
  consecutiveTrips: number;
  lastError?: string;
}

export interface StatusNotification {
  providers: ProviderStatus[];
  allCooling: boolean;
  nextRetryAfterSecs?: number;
  activeProviderId?: string;
  summary?: string;
}

export interface ProviderTestResult {
  id: string;
  ok: boolean;
  latencyMs: number;
  sampleTranslation?: string;
  error?: string;
}

export interface ProviderTestResponse {
  results: ProviderTestResult[];
}

export interface LogNotification {
  level: LogLevel;
  target: string;
  message: string;
}

// ---------------------------------------------------------------------------
// Default constants
// ---------------------------------------------------------------------------

export const DEFAULT_PROVIDERS: readonly ProviderConfig[] = [
  { id: 'google2', type: 'google2', enabled: true },
];

export const DEFAULT_VAR_NAME_STYLES: readonly NamingStyle[] = [
  'camelCase',
  'PascalCase',
  'snake_case',
  'SCREAMING_SNAKE_CASE',
  'kebab-case',
];
