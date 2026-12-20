/**
 * Pure, testable helper functions with zero VS Code runtime dependency.
 */

import type { UiLanguageSetting } from './i18nCore';
import {
  DEFAULT_PROVIDERS,
  type BrowseDisplayMode,
  type HoverDisplayMode,
  type LogLevel,
  type MarkdownViewMode,
  type ProviderConfig,
  type ProviderStatus,
  type ProviderType,
  type Range,
  type ProviderTestResult,
} from './types';

// ---------------------------------------------------------------------------
// NDJSON line framing buffer (handles chunked multi-byte UTF-8 / CJK splits)
// ---------------------------------------------------------------------------

export class NdjsonLineBuffer {
  private buffer: Buffer = Buffer.alloc(0);

  /** Append raw byte chunk and return all complete non-empty UTF-8 lines. */
  push(chunk: Buffer | Uint8Array | string): string[] {
    const incoming =
      typeof chunk === 'string'
        ? Buffer.from(chunk, 'utf8')
        : Buffer.isBuffer(chunk)
          ? chunk
          : Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);

    if (incoming.length === 0) {
      return [];
    }

    this.buffer = this.buffer.length === 0 ? Buffer.from(incoming) : Buffer.concat([this.buffer, incoming]);
    const lines: string[] = [];

    let newlineIndex = this.buffer.indexOf(0x0a); // '\n'
    while (newlineIndex !== -1) {
      const lineBytes = this.buffer.subarray(0, newlineIndex);
      this.buffer = this.buffer.subarray(newlineIndex + 1);
      const line = lineBytes.toString('utf8').replace(/\r$/, '').trim();
      if (line.length > 0) {
        lines.push(line);
      }
      newlineIndex = this.buffer.indexOf(0x0a);
    }

    return lines;
  }

  /** Flush any trailing partial line (for stream close). */
  flush(): string[] {
    if (this.buffer.length === 0) {
      return [];
    }
    const line = this.buffer.toString('utf8').replace(/\r$/, '').trim();
    this.buffer = Buffer.alloc(0);
    return line.length > 0 ? [line] : [];
  }

  /** Clear buffered bytes. */
  reset(): void {
    this.buffer = Buffer.alloc(0);
  }
}

// ---------------------------------------------------------------------------
// Provider list pure transforms & sanitization
// ---------------------------------------------------------------------------

function copyOptionalTrimmedFields(
  src: {
    mirror?: unknown;
    baseUrl?: unknown;
    model?: unknown;
    apiKeySecret?: unknown;
    apiKeyEnv?: unknown;
  },
  dst: ProviderConfig,
): void {
  const assign = (key: 'mirror' | 'baseUrl' | 'model' | 'apiKeySecret' | 'apiKeyEnv', value: unknown) => {
    if (typeof value === 'string' && value.trim().length > 0) {
      dst[key] = value.trim();
    }
  };
  assign('mirror', src.mirror);
  assign('baseUrl', src.baseUrl);
  assign('model', src.model);
  assign('apiKeySecret', src.apiKeySecret);
  assign('apiKeyEnv', src.apiKeyEnv);
}

export function cloneProvider(provider: ProviderConfig): ProviderConfig {
  const copy: ProviderConfig = {
    id: provider.id,
    type: provider.type,
    enabled: provider.enabled,
  };
  copyOptionalTrimmedFields(provider, copy);
  if (provider.rateLimit !== undefined) {
    copy.rateLimit = { ...provider.rateLimit };
  }
  if (provider.batch !== undefined) {
    copy.batch = { ...provider.batch };
  }
  if (provider.timeoutMs !== undefined) {
    copy.timeoutMs = provider.timeoutMs;
  }
  return copy;
}

/**
 * Sanitize a raw providers setting from `settings.json`.
 * Never preserves plaintext `apiKey` for persistence back to `settings.json`.
 * Falls back to a single `google2` entry if empty/invalid.
 */
export function sanitizeProviders(raw: unknown): ProviderConfig[] {
  if (!Array.isArray(raw) || raw.length === 0) {
    return DEFAULT_PROVIDERS.map(cloneProvider);
  }

  const validTypes = new Set(['google2', 'google', 'bing', 'openaiCompatible']);
  const seenIds = new Set<string>();
  const result: ProviderConfig[] = [];

  for (const item of raw) {
    if (!item || typeof item !== 'object') {
      continue;
    }
    const rec = item as Record<string, unknown>;
    const id = typeof rec.id === 'string' ? rec.id.trim() : '';
    const rawType = typeof rec.type === 'string' ? rec.type : '';
    if (id.length === 0 || !validTypes.has(rawType) || seenIds.has(id)) {
      continue;
    }
    seenIds.add(id);

    const entry: ProviderConfig = {
      id,
      type: rawType as ProviderType,
      enabled: typeof rec.enabled === 'boolean' ? rec.enabled : true,
    };

    copyOptionalTrimmedFields(rec, entry);
    if (rec.rateLimit && typeof rec.rateLimit === 'object') {
      const rl = rec.rateLimit as Record<string, unknown>;
      if (
        typeof rl.maxConcurrency === 'number' &&
        typeof rl.requestsPerSec === 'number' &&
        typeof rl.burst === 'number'
      ) {
        entry.rateLimit = {
          maxConcurrency: Math.max(1, Math.floor(rl.maxConcurrency)),
          requestsPerSec: Math.max(0.1, rl.requestsPerSec),
          burst: Math.max(1, Math.floor(rl.burst)),
        };
      }
    }
    if (rec.batch && typeof rec.batch === 'object') {
      const batch = rec.batch as Record<string, unknown>;
      if (typeof batch.maxItems === 'number' && typeof batch.maxChars === 'number') {
        entry.batch = {
          maxItems: Math.max(1, Math.floor(batch.maxItems)),
          maxChars: Math.max(1, Math.floor(batch.maxChars)),
        };
      }
    }
    if (typeof rec.timeoutMs === 'number' && rec.timeoutMs >= 500) {
      entry.timeoutMs = Math.floor(rec.timeoutMs);
    }

    result.push(entry);
  }

  return result.length > 0 ? result : DEFAULT_PROVIDERS.map(cloneProvider);
}

export function generateUniqueProviderId(baseId: string, existing: readonly ProviderConfig[]): string {
  const clean = baseId.trim().replace(/[^a-zA-Z0-9_-]/g, '-').toLowerCase() || 'provider';
  const ids = new Set(existing.map((p) => p.id));
  if (!ids.has(clean)) {
    return clean;
  }
  let suffix = 2;
  while (ids.has(`${clean}-${suffix}`)) {
    suffix += 1;
  }
  return `${clean}-${suffix}`;
}

export function addProvider(
  providers: readonly ProviderConfig[],
  entry: ProviderConfig,
): ProviderConfig[] {
  const list = providers.map(cloneProvider);
  const copy = cloneProvider(entry);
  const id = generateUniqueProviderId(copy.id, list);
  if (id !== copy.id && copy.apiKeySecret === `rstrans.${copy.id}`) {
    copy.apiKeySecret = `rstrans.${id}`;
  }
  copy.id = id;
  list.push(copy);
  return list;
}

export function removeProvider(
  providers: readonly ProviderConfig[],
  id: string,
): ProviderConfig[] {
  return providers.filter((p) => p.id !== id).map(cloneProvider);
}

export function toggleProviderEnabled(
  providers: readonly ProviderConfig[],
  id: string,
): ProviderConfig[] {
  return providers.map((p) => {
    const copy = cloneProvider(p);
    if (copy.id === id) {
      copy.enabled = !copy.enabled;
    }
    return copy;
  });
}

export function moveProvider(
  providers: readonly ProviderConfig[],
  id: string,
  direction: 'up' | 'down',
): ProviderConfig[] {
  const list = providers.map(cloneProvider);
  const idx = list.findIndex((p) => p.id === id);
  if (idx === -1) {
    return list;
  }
  const target = direction === 'up' ? idx - 1 : idx + 1;
  if (target < 0 || target >= list.length) {
    return list;
  }
  const tmp = list[idx];
  list[idx] = list[target];
  list[target] = tmp;
  return list;
}

/** Redact `apiKey` fields before logging or displaying configuration objects. */
export function redactProviderForLog(provider: ProviderConfig): Record<string, unknown> {
  const out: Record<string, unknown> = { ...provider };
  if ('apiKey' in out && out.apiKey) {
    out.apiKey = '[REDACTED]';
  }
  return out;
}

// ---------------------------------------------------------------------------
// Scroll sync direction lock
// ---------------------------------------------------------------------------

export type ScrollSource = 'editor' | 'preview';

export class ScrollSyncLock {
  private activeSource: ScrollSource | null = null;
  private expiresAt = 0;

  constructor(private readonly lockDurationMs = 300) {}

  /**
   * Attempt to acquire scroll sync lock for `source`.
   * Returns true if `source` is allowed to drive the counterpart pane.
   */
  tryAcquire(source: ScrollSource, now = Date.now()): boolean {
    if (this.activeSource !== null && this.activeSource !== source && now < this.expiresAt) {
      return false;
    }
    this.activeSource = source;
    this.expiresAt = now + this.lockDurationMs;
    return true;
  }

  /** Whether events coming from `source` should currently be suppressed. */
  isBlocked(source: ScrollSource, now = Date.now()): boolean {
    return this.activeSource !== null && this.activeSource !== source && now < this.expiresAt;
  }

  /** Release the lock immediately. */
  release(): void {
    this.activeSource = null;
    this.expiresAt = 0;
  }
}

// ---------------------------------------------------------------------------
// Hover "One-click replace" safe handle store (short opaque ID, TTL + cap)
// ---------------------------------------------------------------------------

export interface HoverReplacePayload {
  uri: string;
  range: Range;
  replacementText: string;
  version: number;
}

interface StoredHoverHandle {
  payload: HoverReplacePayload;
  expiresAt: number;
}

export class HoverReplaceStore {
  private readonly entries = new Map<string, StoredHoverHandle>();
  private nextId = 1;

  constructor(
    private readonly ttlMs = 5 * 60 * 1000,
    private readonly maxEntries = 100,
  ) {}

  put(payload: HoverReplacePayload, now = Date.now()): string {
    this.prune(now);
    while (this.entries.size >= this.maxEntries) {
      const oldestKey = this.entries.keys().next().value;
      if (oldestKey === undefined) {
        break;
      }
      this.entries.delete(oldestKey);
    }
    const handle = `h${(this.nextId++).toString(36)}`;
    this.entries.set(handle, {
      payload,
      expiresAt: now + this.ttlMs,
    });
    return handle;
  }

  /** Retrieve and consume a handle once (returns undefined if expired/missing). */
  take(handle: string, now = Date.now()): HoverReplacePayload | undefined {
    this.prune(now);
    const entry = this.entries.get(handle);
    if (!entry) {
      return undefined;
    }
    this.entries.delete(handle);
    return entry.expiresAt >= now ? entry.payload : undefined;
  }

  /** Inspect without removing (returns undefined if expired/missing). */
  peek(handle: string, now = Date.now()): HoverReplacePayload | undefined {
    this.prune(now);
    const entry = this.entries.get(handle);
    return entry && entry.expiresAt >= now ? entry.payload : undefined;
  }

  prune(now = Date.now()): void {
    for (const [key, entry] of this.entries) {
      if (entry.expiresAt < now) {
        this.entries.delete(key);
      }
    }
  }

  get size(): number {
    return this.entries.size;
  }
}

// ---------------------------------------------------------------------------
// Provider display names & status bar formatting
// ---------------------------------------------------------------------------

export function formatShortProviderName(id: string, type?: ProviderType, maxLen = 6): string {
  if (!id && !type) {
    return '—';
  }
  const idLower = id.toLowerCase();
  const typeLower = (type ?? '').toLowerCase();
  if (idLower === 'deepseek') {
    return 'DS';
  }
  if (typeLower === 'google2' || idLower === 'google2') {
    return 'G2';
  }
  if (typeLower === 'google' || idLower === 'google') {
    return 'G';
  }
  if (typeLower === 'bing' || idLower === 'bing') {
    return 'Bing';
  }
  if (!id) {
    return '—';
  }
  return id.length <= maxLen ? id : `${id.slice(0, Math.max(1, maxLen - 1))}…`;
}

export function formatProviderDisplayName(id: string, type?: ProviderType): string {
  const idLower = id.toLowerCase();
  const typeLower = (type ?? '').toLowerCase();
  if (typeLower === 'google2' || idLower === 'google2') {
    return 'Google2';
  }
  if (typeLower === 'google' || idLower === 'google') {
    return 'Google';
  }
  if (typeLower === 'bing' || idLower === 'bing') {
    return 'Bing';
  }
  return id;
}

export type ProviderHealthState =
  | 'disabled'
  | 'unconfigured'
  | 'checking'
  | 'cooling'
  | 'error'
  | 'healthy'
  | 'untested';

export interface ProviderHealthInput {
  enabled: boolean;
  needsKey: boolean;
  isChecking: boolean;
  daemonConnected: boolean;
  runtime?: ProviderStatus;
  testResult?: ProviderTestResult;
}

export interface ProviderHealthResolution {
  state: ProviderHealthState;
  latencyMs?: number;
  retryAfterSecs?: number;
  error?: string;
}

export function providerRequiresApiKey(type: ProviderType): boolean {
  return type === 'google2' || type === 'openaiCompatible';
}

/**
 * Resolve a provider's real display health state with strict priority so a
 * disabled, unconfigured, or failing provider is never falsely marked healthy.
 */
export function resolveProviderHealthState(
  input: ProviderHealthInput,
): ProviderHealthResolution {
  if (!input.enabled) {
    return { state: 'disabled' };
  }
  if (input.needsKey) {
    return { state: 'unconfigured' };
  }
  if (input.isChecking) {
    return { state: 'checking' };
  }
  if (input.runtime?.state === 'open' || input.runtime?.state === 'halfOpen') {
    return {
      state: 'cooling',
      retryAfterSecs: input.runtime.retryAfterSecs,
      error: input.runtime.lastError,
    };
  }
  if (input.testResult && !input.testResult.ok) {
    return {
      state: 'error',
      error: input.testResult.error ?? input.runtime?.lastError,
    };
  }
  if (input.runtime?.lastError && input.runtime.consecutiveFailures > 0) {
    return {
      state: 'error',
      error: input.runtime.lastError,
    };
  }
  if (!input.daemonConnected) {
    return { state: 'untested' };
  }
  if (input.testResult?.ok) {
    return {
      state: 'healthy',
      latencyMs: input.testResult.latencyMs,
    };
  }
  return { state: 'untested' };
}

/**
 * Compute visual leading indentation column count for a line, expanding tabs
 * to the next tab stop according to `tabSize`.
 */
export function computeVisualIndent(lineText: string, tabSize = 4): number {
  const safeTab = Math.max(1, Math.floor(tabSize));
  let col = 0;
  for (let i = 0; i < lineText.length; i += 1) {
    const ch = lineText[i];
    if (ch === ' ') {
      col += 1;
    } else if (ch === '\t') {
      col += safeTab - (col % safeTab);
    } else {
      break;
    }
  }
  return col;
}

/**
 * VS Code aligns native CodeLens items to the first non-whitespace column of
 * the anchored line (`commentLine + 1`), or column 0 when that line is blank.
 * When the comment line is indented deeper than the next line (e.g. followed by
 * a blank line or a closing `}`), prepend non-breaking spaces (`\u00A0`) to
 * align the translated text under the comment start.
 */
export function computeBelowLineIndentPadding(
  commentLineText: string,
  nextLineText: string,
  tabSize = 4,
): string {
  if (commentLineText.trim().length === 0) {
    return '';
  }
  const commentIndent = computeVisualIndent(commentLineText, tabSize);
  const nextIndent =
    nextLineText.trim().length === 0 ? 0 : computeVisualIndent(nextLineText, tabSize);
  const diff = commentIndent - nextIndent;
  // Prefix with ZERO WIDTH SPACE (\u200B) so VS Code's CodeLens title `.trim()`
  // cannot strip the leading non-breaking spaces (\u00A0).
  return diff > 0 ? `\u200B${'\u00A0'.repeat(diff)}` : '';
}

const COMMENT_PREFIX_RE = /^\s*(\/\/\/|\/\/!|\/\/|\/\*\*|\/\*!|\/\*|\*(?=\s|$)|<!--|--|#|;)/;

/**
 * Extract the leading comment marker (e.g. `// `, `* `, `/** `, `# `) from an
 * original comment line so below-line contrast translations keep the same marker.
 */
export function extractCommentLinePrefix(commentLineText: string): string {
  const trimmed = commentLineText.trimStart();
  if (trimmed.startsWith('*/') || trimmed.startsWith('-->')) {
    return '';
  }
  const match = COMMENT_PREFIX_RE.exec(commentLineText);
  return match ? `${match[1]} ` : '';
}

/**
 * Format a below-line translated comment line with the original comment marker
 * preserved (without duplicating the prefix if already present).
 */
export function formatBelowLineCommentText(
  commentLineText: string,
  translatedText: string,
): string {
  const text = translatedText.trim();
  if (text.length === 0) {
    return '';
  }
  const prefix = extractCommentLinePrefix(commentLineText);
  if (!prefix) {
    return text;
  }
  const marker = prefix.trimEnd();
  if (text === marker || text.startsWith(prefix)) {
    return text;
  }
  return `${prefix}${text}`;
}

export interface BrowseLinePresentationInput {
  displayMode: BrowseDisplayMode;
  commentLineText: string;
  nextLineText: string | undefined;
  translatedText: string;
  tabSize?: number;
}

export interface BrowseLinePresentation {
  surface: 'codeLens' | 'inlineEnd';
  text: string;
}

/**
 * Pure presentation planner for global comment contrast lines across all 3
 * display modes (`belowLine`, `belowLineRaw`, `inlineEnd`) and EOF fallback.
 */
export function isUnchangedTranslation(original: string, translated: string): boolean {
  const normOrig = original.trim().replace(/\s+/g, ' ');
  if (normOrig.length === 0) {
    return false;
  }
  const normTrans = translated.trim().replace(/\s+/g, ' ');
  return normOrig === normTrans;
}

export function buildBrowseLinePresentation(
  input: BrowseLinePresentationInput,
): BrowseLinePresentation | undefined {
  const formattedText = formatBelowLineCommentText(input.commentLineText, input.translatedText);
  if (formattedText.length === 0) {
    return undefined;
  }
  const comparableOrig = input.commentLineText.trim().replace(/\s*\*\/\s*$/, '');
  if (isUnchangedTranslation(comparableOrig, formattedText)) {
    return undefined;
  }
  if (input.displayMode === 'inlineEnd' || input.nextLineText === undefined) {
    return { surface: 'inlineEnd', text: formattedText };
  }
  const pad =
    input.displayMode === 'belowLine'
      ? computeBelowLineIndentPadding(
          input.commentLineText,
          input.nextLineText,
          input.tabSize ?? 4,
        )
      : '';
  return { surface: 'codeLens', text: `${pad}${formattedText}` };
}

const LOG_LEVEL_RANK: Record<LogLevel, number> = {
  error: 0,
  warn: 1,
  info: 2,
  debug: 3,
  trace: 4,
};

export function shouldLogLevel(current: LogLevel, incoming: LogLevel): boolean {
  return LOG_LEVEL_RANK[incoming] <= LOG_LEVEL_RANK[current];
}

export function isSupportedDocumentScheme(scheme: string): boolean {
  return scheme === 'file' || scheme === 'untitled';
}

export function makeHoverLockKey(uri: string, line: number, character: number): string {
  return `${uri}:${line}:${character}`;
}

export function sanitizeNonceBytes(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9]/g, '');
}

/**
 * Convert ordinary single line breaks inside prose to Markdown hard line breaks
 * (`  \n`) so structured comment lines (e.g. `@param`, `@throws`, list items) stay
 * on separate lines in VS Code Hover popups while keeping paragraph breaks (`\n\n`)
 * and fenced code blocks untouched.
 */
export function formatMarkdownHardBreaks(text: string): string {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  const out: string[] = [];
  let inFence = false;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const trimmed = line.trimStart();
    if (trimmed.startsWith('```') || trimmed.startsWith('~~~')) {
      inFence = !inFence;
      out.push(line);
      continue;
    }
    if (inFence) {
      out.push(line);
      continue;
    }
    const next = i + 1 < lines.length ? lines[i + 1] : undefined;
    const shouldHardBreak =
      line.trim().length > 0 &&
      next !== undefined &&
      next.trim().length > 0 &&
      !next.trimStart().startsWith('```') &&
      !next.trimStart().startsWith('~~~');
    out.push(shouldHardBreak ? `${line.trimEnd()}  ` : line);
  }
  return out.join('\n');
}

// ---------------------------------------------------------------------------
// Quick-setting enum normalization & direct click-to-cycle helpers
// ---------------------------------------------------------------------------

const BROWSE_DISPLAY_MODES: readonly BrowseDisplayMode[] = [
  'belowLine',
  'belowLineRaw',
  'inlineEnd',
];

const HOVER_DISPLAY_MODES: readonly HoverDisplayMode[] = [
  'replace',
  'appendBelow',
  'prependAbove',
];

const MARKDOWN_VIEW_MODES: readonly MarkdownViewMode[] = ['bilingual', 'replace'];

const UI_LANGUAGE_CYCLE: readonly UiLanguageSetting[] = ['auto', 'zh-CN', 'en'];

export function normalizeHoverDisplayMode(raw: unknown): HoverDisplayMode {
  if (raw === 'appendBelow' || raw === 'prependAbove' || raw === 'replace') {
    return raw;
  }
  return 'replace';
}

export function cycleHoverDisplayMode(current: unknown): HoverDisplayMode {
  const normalized = normalizeHoverDisplayMode(current);
  const idx = HOVER_DISPLAY_MODES.indexOf(normalized);
  return HOVER_DISPLAY_MODES[(idx + 1) % HOVER_DISPLAY_MODES.length];
}

export function cycleMarkdownViewMode(current: unknown): MarkdownViewMode {
  const normalized: MarkdownViewMode = current === 'replace' ? 'replace' : 'bilingual';
  const idx = MARKDOWN_VIEW_MODES.indexOf(normalized);
  return MARKDOWN_VIEW_MODES[(idx + 1) % MARKDOWN_VIEW_MODES.length];
}

export function normalizeBrowseDisplayMode(raw: unknown): BrowseDisplayMode {
  if (raw === 'belowLineRaw' || raw === 'inlineEnd' || raw === 'belowLine') {
    return raw;
  }
  return 'belowLine';
}

export function cycleBrowseDisplayMode(current: unknown): BrowseDisplayMode {
  const normalized = normalizeBrowseDisplayMode(current);
  const idx = BROWSE_DISPLAY_MODES.indexOf(normalized);
  return BROWSE_DISPLAY_MODES[(idx + 1) % BROWSE_DISPLAY_MODES.length];
}

export function cycleUiLanguageSetting(current: UiLanguageSetting): UiLanguageSetting {
  const idx = UI_LANGUAGE_CYCLE.indexOf(current);
  return UI_LANGUAGE_CYCLE[(idx + 1) % UI_LANGUAGE_CYCLE.length];
}
