import * as vscode from 'vscode';
import { cloneProvider, sanitizeProviders } from './helpers';
import {
  DEFAULT_VAR_NAME_STYLES,
  type BrowseViewMode,
  type HoverDisplayMode,
  type LogLevel,
  type MarkdownViewMode,
  type NamingStyle,
  type ProviderConfig,
  type RuntimeConfig,
} from './types';

const SECTION = 'rstrans';

export function getRawProviders(): ProviderConfig[] {
  const cfg = vscode.workspace.getConfiguration(SECTION);
  return sanitizeProviders(cfg.get<unknown>('providers'));
}

/**
 * Read complete `RuntimeConfig` from VS Code `settings.json`, resolving API keys
 * ONLY in memory (SecretStorage first, then `process.env[apiKeyEnv]`).
 */
export async function readRuntimeConfig(secrets: vscode.SecretStorage): Promise<RuntimeConfig> {
  const cfg = vscode.workspace.getConfiguration(SECTION);
  const rawProviders = sanitizeProviders(cfg.get<unknown>('providers'));

  const providers: ProviderConfig[] = [];
  for (const p of rawProviders) {
    const resolved = cloneProvider(p);
    let apiKey: string | undefined;
    if (resolved.apiKeySecret) {
      const fromSecret = await secrets.get(resolved.apiKeySecret);
      if (fromSecret && fromSecret.trim().length > 0) {
        apiKey = fromSecret.trim();
      }
    }
    if (!apiKey && resolved.apiKeyEnv) {
      const fromEnv = process.env[resolved.apiKeyEnv];
      if (fromEnv && fromEnv.trim().length > 0) {
        apiKey = fromEnv.trim();
      }
    }
    if (apiKey) {
      resolved.apiKey = apiKey;
    }
    providers.push(resolved);
  }

  const proxyRaw = cfg.get<string | null>('network.proxy', null);
  const proxy =
    typeof proxyRaw === 'string' && proxyRaw.trim().length > 0 ? proxyRaw.trim() : null;

  const varNameStylesRaw = cfg.get<NamingStyle[]>('editAssist.varNameStyles');
  const varNameStyles =
    Array.isArray(varNameStylesRaw) && varNameStylesRaw.length > 0
      ? varNameStylesRaw
      : [...DEFAULT_VAR_NAME_STYLES];

  const termsRaw = cfg.get<Record<string, string>>('glossary.terms', {});
  const terms: Record<string, string> = {};
  if (termsRaw && typeof termsRaw === 'object') {
    for (const [k, v] of Object.entries(termsRaw)) {
      if (typeof v === 'string') {
        terms[k] = v;
      }
    }
  }

  const doNotTranslateRaw = cfg.get<string[]>('glossary.doNotTranslate', []);
  const doNotTranslate = Array.isArray(doNotTranslateRaw)
    ? doNotTranslateRaw.filter((s) => typeof s === 'string')
    : [];

  const rememberedRaw = cfg.get<string[]>('browse.rememberedUris', []);
  const rememberedUris = Array.isArray(rememberedRaw)
    ? rememberedRaw.filter((s) => typeof s === 'string')
    : [];

  return {
    providers,
    languages: {
      source: cfg.get<string>('languages.source', 'auto'),
      target: cfg.get<string>('languages.target', 'zh-CN'),
      secondary: cfg.get<string>('languages.secondary', 'en'),
      skipIfTargetLang: cfg.get<boolean>('languages.skipIfTargetLang', true),
    },
    network: {
      proxy,
      timeoutMs: Math.max(500, cfg.get<number>('network.timeoutMs', 15000)),
    },
    circuitBreaker: {
      baseCooldownSecs: Math.max(1, cfg.get<number>('circuitBreaker.baseCooldownSecs', 30)),
      captchaBaseCooldownSecs: Math.max(
        1,
        cfg.get<number>('circuitBreaker.captchaBaseCooldownSecs', 60),
      ),
      maxCooldownSecs: Math.max(1, cfg.get<number>('circuitBreaker.maxCooldownSecs', 300)),
      failureThreshold: Math.max(1, cfg.get<number>('circuitBreaker.failureThreshold', 3)),
      jitterRatio: Math.min(1, Math.max(0, cfg.get<number>('circuitBreaker.jitterRatio', 0.1))),
    },
    cache: {
      enabled: cfg.get<boolean>('cache.enabled', true),
      maxMemoryEntries: Math.max(100, cfg.get<number>('cache.maxMemoryEntries', 5000)),
      maxDiskEntries: Math.max(100, cfg.get<number>('cache.maxDiskEntries', 100000)),
      ttlDays: Math.max(1, cfg.get<number>('cache.ttlDays', 30)),
    },
    extract: {
      maxFileSizeBytes: Math.max(1024, cfg.get<number>('extract.maxFileSizeBytes', 2097152)),
      mergeAdjacentLineComments: cfg.get<boolean>('extract.mergeAdjacentLineComments', true),
      filterTrivialStrings: cfg.get<boolean>('extract.filterTrivialStrings', true),
    },
    hover: {
      enabled: cfg.get<boolean>('hover.enabled', false),
      debounceMs: Math.max(0, cfg.get<number>('hover.debounceMs', 100)),
      contentMode: cfg.get<HoverDisplayMode>('hover.contentMode', 'replace'),
      translateComments: cfg.get<boolean>('hover.translateComments', true),
      translateStrings: cfg.get<boolean>('hover.translateStrings', true),
      translateLsp: cfg.get<boolean>('hover.translateLsp', true),
      translateDiagnostics: cfg.get<boolean>('hover.translateDiagnostics', true),
      showReplaceAction: cfg.get<boolean>('hover.showReplaceAction', true),
    },
    browse: {
      defaultViewMode: cfg.get<BrowseViewMode>('browse.defaultViewMode', 'sideBySide'),
      viewportBufferLines: Math.max(0, cfg.get<number>('browse.viewportBufferLines', 15)),
      scrollDebounceMs: Math.max(0, cfg.get<number>('browse.scrollDebounceMs', 300)),
      maxLineWidth: Math.max(20, cfg.get<number>('browse.maxLineWidth', 80)),
      autoRevealOnCursor: cfg.get<boolean>('browse.autoRevealOnCursor', true),
      rememberPerWorkspace: cfg.get<boolean>('browse.rememberPerWorkspace', false),
      rememberedUris,
    },
    editAssist: {
      bidirectionalReplace: cfg.get<boolean>('editAssist.bidirectionalReplace', true),
      preserveCommentPrefix: cfg.get<boolean>('editAssist.preserveCommentPrefix', true),
      varNameStyles,
    },
    markdown: {
      defaultViewMode: cfg.get<MarkdownViewMode>('markdown.defaultViewMode', 'bilingual'),
      editDebounceMs: Math.max(0, cfg.get<number>('markdown.editDebounceMs', 400)),
      syncScroll: cfg.get<boolean>('markdown.syncScroll', true),
    },
    glossary: {
      enabled: cfg.get<boolean>('glossary.enabled', true),
      useBuiltinTechTerms: cfg.get<boolean>('glossary.useBuiltinTechTerms', true),
      doNotTranslate,
      terms,
    },
    sidebar: {
      historyEnabled: cfg.get<boolean>('sidebar.historyEnabled', true),
      maxHistoryEntries: Math.max(1, cfg.get<number>('sidebar.maxHistoryEntries', 200)),
    },
    logging: {
      level: cfg.get<LogLevel>('logging.level', 'info'),
    },
  };
}

export function getWorkspaceRoots(): string[] {
  return (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
}

// ---------------------------------------------------------------------------
// Typed setters persisting directly to VS Code global settings.json
// ---------------------------------------------------------------------------

async function updateSetting<T>(key: string, value: T): Promise<void> {
  await vscode.workspace
    .getConfiguration(SECTION)
    .update(key, value, vscode.ConfigurationTarget.Global);
}

export async function updateProviders(providers: readonly ProviderConfig[]): Promise<void> {
  // Always strip resolved plaintext `apiKey` before persisting to settings.json
  const clean = providers.map(cloneProvider);
  await updateSetting('providers', clean);
}

export async function updateHoverEnabled(enabled: boolean): Promise<void> {
  await updateSetting('hover.enabled', enabled);
}

export async function updateBrowseDefaultViewMode(mode: BrowseViewMode): Promise<void> {
  await updateSetting('browse.defaultViewMode', mode);
}

export async function updateBrowseRememberedUris(uris: string[]): Promise<void> {
  await updateSetting('browse.rememberedUris', Array.from(new Set(uris)));
}

export async function updateMarkdownDefaultViewMode(mode: MarkdownViewMode): Promise<void> {
  await updateSetting('markdown.defaultViewMode', mode);
}

export function getHoverEnabled(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('hover.enabled', false);
}

export function getHoverDebounceMs(): number {
  return Math.max(
    0,
    vscode.workspace.getConfiguration(SECTION).get<number>('hover.debounceMs', 100),
  );
}

export function getBrowseDefaultViewMode(): BrowseViewMode {
  return vscode.workspace
    .getConfiguration(SECTION)
    .get<BrowseViewMode>('browse.defaultViewMode', 'sideBySide');
}

export function getMarkdownDefaultViewMode(): MarkdownViewMode {
  return vscode.workspace
    .getConfiguration(SECTION)
    .get<MarkdownViewMode>('markdown.defaultViewMode', 'bilingual');
}

export function getMaxFileSizeBytes(): number {
  return Math.max(
    1024,
    vscode.workspace.getConfiguration(SECTION).get<number>('extract.maxFileSizeBytes', 2097152),
  );
}

export function getLogLevel(): LogLevel {
  return vscode.workspace.getConfiguration(SECTION).get<LogLevel>('logging.level', 'info');
}
