/**
 * Pure, testable helper functions with zero VS Code runtime dependency.
 */

import { MESSAGES, type UiLocale } from './i18nCore';
import {
  DEFAULT_PROVIDERS,
  type LogLevel,
  type ProviderConfig,
  type ProviderStatus,
  type ProviderType,
  type Range,
  type StatusNotification,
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

export function cloneProvider(provider: ProviderConfig): ProviderConfig {
  const copy: ProviderConfig = {
    id: provider.id,
    type: provider.type,
    enabled: provider.enabled,
  };
  if (provider.mirror !== undefined && provider.mirror.trim().length > 0) {
    copy.mirror = provider.mirror.trim();
  }
  if (provider.baseUrl !== undefined && provider.baseUrl.trim().length > 0) {
    copy.baseUrl = provider.baseUrl.trim();
  }
  if (provider.model !== undefined && provider.model.trim().length > 0) {
    copy.model = provider.model.trim();
  }
  if (provider.apiKeySecret !== undefined && provider.apiKeySecret.trim().length > 0) {
    copy.apiKeySecret = provider.apiKeySecret.trim();
  }
  if (provider.apiKeyEnv !== undefined && provider.apiKeyEnv.trim().length > 0) {
    copy.apiKeyEnv = provider.apiKeyEnv.trim();
  }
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

    if (typeof rec.mirror === 'string' && rec.mirror.trim().length > 0) {
      entry.mirror = rec.mirror.trim();
    }
    if (typeof rec.baseUrl === 'string' && rec.baseUrl.trim().length > 0) {
      entry.baseUrl = rec.baseUrl.trim();
    }
    if (typeof rec.model === 'string' && rec.model.trim().length > 0) {
      entry.model = rec.model.trim();
    }
    if (typeof rec.apiKeySecret === 'string' && rec.apiKeySecret.trim().length > 0) {
      entry.apiKeySecret = rec.apiKeySecret.trim();
    }
    if (typeof rec.apiKeyEnv === 'string' && rec.apiKeyEnv.trim().length > 0) {
      entry.apiKeyEnv = rec.apiKeyEnv.trim();
    }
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
  const id = generateUniqueProviderId(entry.id, list);
  list.push({ ...cloneProvider(entry), id });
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

export function formatShortProviderName(id: string, type?: ProviderType): string {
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
  return id.length <= 6 ? id : `${id.slice(0, 5)}…`;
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

export interface StatusBarDisplay {
  text: string;
  tooltipMarkdown: string;
  isCooling: boolean;
  command: 'rstrans.openControlCenter';
}

export interface FormatStatusBarOptions {
  locale?: UiLocale;
  targetLang?: string;
  targetLangLabel: string;
  targetLangShort: string;
  hoverEnabled: boolean;
  browseActive: boolean;
  status: StatusNotification | null;
  primaryProviderId: string;
  remainingCooldownSecs: number | null;
  daemonConnected: boolean;
}

function truncateErrorSnippet(raw: string, maxLen = 64): string {
  const compact = raw.replace(/\s+/g, ' ').trim();
  if (compact.length <= maxLen) {
    return compact;
  }
  return `${compact.slice(0, maxLen - 1)}…`;
}

export function formatStatusBar(options: FormatStatusBarOptions): StatusBarDisplay {
  const locale: UiLocale = options.locale ?? 'en';
  const msg = MESSAGES[locale].statusBar;
  const headerLine = `**RsTrans** · ${options.targetLangLabel}`;
  const switchLine = `$(comment) ${msg.hoverLabel} ${options.hoverEnabled ? msg.on : msg.off} &nbsp;·&nbsp; $(split-vertical) ${msg.browseLabel} ${options.browseActive ? msg.on : msg.off}`;

  if (!options.daemonConnected) {
    const tooltipMarkdown = [
      headerLine,
      switchLine,
      '---',
      `$(sync~spin) ${msg.connecting}`,
      '---',
      `[${msg.linkControlCenter}](command:rstrans.openControlCenter) · [${msg.linkRestartDaemon}](command:rstrans.restartDaemon) · [${msg.linkSettings}](command:rstrans.openSettings)`,
    ].join('\n\n');

    return {
      text: '$(sync~spin) RsTrans',
      tooltipMarkdown,
      isCooling: false,
      command: 'rstrans.openControlCenter',
    };
  }

  const providers = options.status?.providers ?? [];
  const activeProviderId = options.status?.activeProviderId ?? options.primaryProviderId;
  const activeProviderStatus = providers.find((p) => p.id === activeProviderId);
  const shortProvider = formatShortProviderName(
    activeProviderId || 'none',
    activeProviderStatus?.type,
  );
  const remaining =
    options.remainingCooldownSecs !== null && options.remainingCooldownSecs > 0
      ? options.remainingCooldownSecs
      : null;

  const isAllCooling = Boolean(options.status?.allCooling) && remaining !== null;
  const isActiveCooling =
    !isAllCooling &&
    Boolean(activeProviderStatus?.enabled) &&
    activeProviderStatus?.state === 'open' &&
    remaining !== null;

  let text: string;
  let isCooling = false;
  if (isAllCooling) {
    text = `$(warning) ${msg.cooling} ${remaining}s`;
    isCooling = true;
  } else if (isActiveCooling) {
    text = `$(warning) ${shortProvider} ${remaining}s`;
    isCooling = true;
  } else {
    text = `$(globe) ${options.targetLangShort} · ${shortProvider}`;
  }

  const tooltipMarkdown = buildProviderTooltipMarkdown({
    locale,
    headerLine,
    switchLine,
    providers,
    allCooling: isAllCooling,
    remainingSecs: remaining,
  });

  return {
    text,
    tooltipMarkdown,
    isCooling,
    command: 'rstrans.openControlCenter',
  };
}

function buildProviderTooltipMarkdown(options: {
  locale: UiLocale;
  headerLine: string;
  switchLine: string;
  providers: readonly ProviderStatus[];
  allCooling: boolean;
  remainingSecs: number | null;
}): string {
  const msg = MESSAGES[options.locale].statusBar;
  const sections: string[] = [options.headerLine, options.switchLine];

  if (options.allCooling) {
    const retryNote =
      options.remainingSecs !== null ? msg.allCoolingWithSecs(options.remainingSecs) : msg.allCooling;
    sections.push(retryNote);
  }

  sections.push('---');

  if (options.providers.length === 0) {
    sections.push(msg.noProviders);
  } else {
    const providerLines = options.providers.map((p) => {
      const displayName = formatProviderDisplayName(p.id, p.type);
      const showTypeSuffix =
        p.id.toLowerCase() !== p.type.toLowerCase() &&
        p.type !== 'google2' &&
        p.type !== 'google';
      const typeSuffix = showTypeSuffix ? ` \`(${p.type})\`` : '';

      if (!p.enabled) {
        return `- $(circle-slash) **${displayName}**${typeSuffix} · ${msg.disabled}`;
      }
      if (p.state === 'open') {
        const secsPart = p.retryAfterSecs ? ` ${p.retryAfterSecs}s` : '';
        const errPart = p.lastError ? ` · ${truncateErrorSnippet(p.lastError)}` : '';
        return `- $(warning) **${displayName}**${typeSuffix} · ${msg.cooling}${secsPart}${errPart}`;
      }
      if (p.state === 'halfOpen') {
        const errPart = p.lastError ? ` · ${truncateErrorSnippet(p.lastError)}` : '';
        return `- $(sync) **${displayName}**${typeSuffix} · ${msg.probing}${errPart}`;
      }
      return `- $(pass-filled) **${displayName}**${typeSuffix} · ${msg.healthy}`;
    });
    sections.push(providerLines.join('\n'));
  }

  sections.push('---');

  const baseLinks = `[${msg.linkControlCenter}](command:rstrans.openControlCenter) · [${msg.linkTargetLang}](command:rstrans.changeTargetLanguage) · [${msg.linkProviders}](command:rstrans.manageProviders) · [${msg.linkSettings}](command:rstrans.openSettings)`;
  sections.push(
    options.allCooling
      ? `[${msg.linkResetBreakers}](command:rstrans.resetCircuitBreakers) · ${baseLinks}`
      : baseLinks,
  );

  return sections.join('\n\n');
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

export function normalizeConfigValue<T>(value: T | undefined, fallback: T): T {
  return value === undefined ? fallback : value;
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
