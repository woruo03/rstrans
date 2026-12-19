/**
 * Pure, testable helper functions with zero VS Code runtime dependency.
 */

import {
  DEFAULT_PROVIDERS,
  type LogLevel,
  type ProviderConfig,
  type ProviderStatus,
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

  const validTypes = new Set(['google2', 'google1', 'bing', 'openaiCompatible']);
  const seenIds = new Set<string>();
  const result: ProviderConfig[] = [];

  for (const item of raw) {
    if (!item || typeof item !== 'object') {
      continue;
    }
    const rec = item as Record<string, unknown>;
    const id = typeof rec.id === 'string' ? rec.id.trim() : '';
    const type = typeof rec.type === 'string' ? rec.type : '';
    if (id.length === 0 || !validTypes.has(type) || seenIds.has(id)) {
      continue;
    }
    seenIds.add(id);

    const entry: ProviderConfig = {
      id,
      type: type as ProviderConfig['type'],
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
// Range overlap & browse cursor auto-reveal helpers
// ---------------------------------------------------------------------------

export function rangesOverlap(a: Range, b: Range): boolean {
  const aEndBeforeBStart =
    a.end.line < b.start.line ||
    (a.end.line === b.start.line && a.end.character < b.start.character);
  const bEndBeforeAStart =
    b.end.line < a.start.line ||
    (b.end.line === a.start.line && b.end.character < a.start.character);
  return !aEndBeforeBStart && !bEndBeforeAStart;
}

export function selectionIntersectsBlockLines(selection: Range, block: Range): boolean {
  return selection.end.line >= block.start.line && selection.start.line <= block.end.line;
}

// ---------------------------------------------------------------------------
// Status bar formatting & log level helpers
// ---------------------------------------------------------------------------

export interface StatusBarDisplay {
  text: string;
  tooltip: string;
  isCooling: boolean;
  command: 'rstrans.resetCircuitBreakers' | 'rstrans.manageProviders';
}

export function formatStatusBar(options: {
  hoverEnabled: boolean;
  browseActive: boolean;
  status: StatusNotification | null;
  primaryProviderId: string;
  remainingCooldownSecs: number | null;
  daemonConnected: boolean;
}): StatusBarDisplay {
  const flags: string[] = [];
  if (options.hoverEnabled) {
    flags.push('H');
  }
  if (options.browseActive) {
    flags.push('B');
  }
  const flagSuffix = flags.length > 0 ? ` [${flags.join('')}]` : '';

  if (!options.daemonConnected) {
    return {
      text: `$(sync~spin) RsTrans${flagSuffix}`,
      tooltip: 'RsTrans 守护进程未连接，点击管理 Provider',
      isCooling: false,
      command: 'rstrans.manageProviders',
    };
  }

  const coolingProviders = (options.status?.providers ?? []).filter(
    (p) => p.enabled && p.state === 'open',
  );
  const hasCooling =
    (options.remainingCooldownSecs !== null && options.remainingCooldownSecs > 0) ||
    Boolean(options.status?.allCooling) ||
    coolingProviders.length > 0;

  const activeProvider = options.status?.activeProviderId ?? options.primaryProviderId;

  if (options.status?.allCooling && options.remainingCooldownSecs !== null && options.remainingCooldownSecs > 0) {
    return {
      text: `$(warning) RsTrans 冷却 ${options.remainingCooldownSecs}s${flagSuffix}`,
      tooltip: buildProviderTooltip(options.status?.providers ?? [], true, options.remainingCooldownSecs),
      isCooling: true,
      command: 'rstrans.resetCircuitBreakers',
    };
  }

  if (hasCooling && options.remainingCooldownSecs !== null && options.remainingCooldownSecs > 0) {
    return {
      text: `$(warning) ${activeProvider} (${options.remainingCooldownSecs}s)${flagSuffix}`,
      tooltip: buildProviderTooltip(options.status?.providers ?? [], false, options.remainingCooldownSecs),
      isCooling: true,
      command: 'rstrans.resetCircuitBreakers',
    };
  }

  const label = activeProvider || 'none';
  return {
    text: `$(globe) ${label}${flagSuffix}`,
    tooltip: buildProviderTooltip(options.status?.providers ?? [], false, null),
    isCooling: false,
    command: 'rstrans.manageProviders',
  };
}

function buildProviderTooltip(
  providers: readonly ProviderStatus[],
  allCooling: boolean,
  remainingSecs: number | null,
): string {
  const lines: string[] = ['RsTrans 翻译服务状态'];
  if (allCooling) {
    lines.push(
      remainingSecs !== null
        ? `所有启用 Provider 均处于冷却状态（${remainingSecs}s 后重试），点击重置熔断器`
        : '所有启用 Provider 均处于冷却状态，点击重置熔断器',
    );
  }
  if (providers.length === 0) {
    lines.push('点击管理翻译 Provider');
    return lines.join('\n');
  }
  for (const p of providers) {
    const enabledTag = p.enabled ? '' : ' (已禁用)';
    const stateLabel =
      p.state === 'open'
        ? `熔断冷却${p.retryAfterSecs ? ` ${p.retryAfterSecs}s` : ''}`
        : p.state === 'halfOpen'
          ? '半开探测'
          : '正常';
    const err = p.lastError ? ` — ${p.lastError}` : '';
    lines.push(`• ${p.id} [${p.type}]${enabledTag}: ${stateLabel}${err}`);
  }
  lines.push(allCooling ? '点击：立即重置熔断器' : '点击：管理翻译 Provider');
  return lines.join('\n');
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
