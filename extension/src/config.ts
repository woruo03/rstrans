import * as vscode from 'vscode';
import { cloneProvider, normalizeBrowseDisplayMode, normalizeHoverDisplayMode, sanitizeProviders } from './helpers';
import { getMessages, getUiLocale } from './i18n';
import { getShortTargetLanguageLabelForLocale, SUPPORTED_LANGUAGES } from './i18nCore';
import {
  DEFAULT_VAR_NAME_STYLES,
  type BrowseDisplayMode,
  type HoverDisplayMode,
  type LogLevel,
  type MarkdownViewMode,
  type NamingStyle,
  type ProviderConfig,
  type RuntimeConfig,
} from './types';

const SECTION = 'rstrans';

const TARGET_LANGUAGE_MAP = new Map<string, string>(
  SUPPORTED_LANGUAGES.map((entry) => [entry.code, entry.label]),
);

export function getTargetLanguageLabel(code: string): string {
  return TARGET_LANGUAGE_MAP.get(code) ?? code;
}

export function getShortTargetLanguageLabel(code: string): string {
  return getShortTargetLanguageLabelForLocale(code, getUiLocale());
}

export async function selectTargetLanguageInteractive(): Promise<string | undefined> {
  const current = getTargetLanguage();
  const msg = getMessages().targetLangPicker;
  const items: vscode.QuickPickItem[] = SUPPORTED_LANGUAGES.map((entry) => ({
    label: entry.label,
    description: entry.code,
    detail: entry.code === current ? msg.currentDetail : undefined,
  }));

  const currentIdx = items.findIndex((i) => i.description === current);
  if (currentIdx > 0) {
    const [picked] = items.splice(currentIdx, 1);
    items.unshift(picked);
  }

  return await new Promise<string | undefined>((resolve) => {
    const qp = vscode.window.createQuickPick();
    qp.items = items;
    qp.placeholder = msg.placeholder;

    const switchProviderBtn: vscode.QuickInputButton = {
      iconPath: new vscode.ThemeIcon('sync'),
      tooltip: msg.manageProvidersTooltip,
    };
    const settingsBtn: vscode.QuickInputButton = {
      iconPath: new vscode.ThemeIcon('settings-gear'),
      tooltip: msg.openSettingsTooltip,
    };
    qp.buttons = [switchProviderBtn, settingsBtn];

    let resolved = false;
    const finish = (val: string | undefined): void => {
      if (resolved) {
        return;
      }
      resolved = true;
      qp.dispose();
      resolve(val);
    };

    qp.onDidTriggerButton(async (btn) => {
      if (btn === switchProviderBtn) {
        finish(undefined);
        await vscode.commands.executeCommand('rstrans.manageProviders');
      } else if (btn === settingsBtn) {
        finish(undefined);
        await vscode.commands.executeCommand('rstrans.openSettings');
      }
    });

    qp.onDidAccept(() => {
      const selected = qp.selectedItems[0];
      finish(selected?.description);
    });

    qp.onDidHide(() => {
      finish(undefined);
    });

    qp.show();
  });
}

export function getRawProviders(): ProviderConfig[] {
  const cfg = vscode.workspace.getConfiguration(SECTION);
  return sanitizeProviders(cfg.get<unknown>('providers'));
}

/**
 * Read complete `RuntimeConfig` from VS Code `settings.json`, resolving API keys
 * ONLY in memory (SecretStorage first, then `process.env[apiKeyEnv]`).
 */
export async function readRuntimeConfig(
  secrets: Pick<vscode.SecretStorage, 'get'>,
): Promise<RuntimeConfig> {
  const cfg = vscode.workspace.getConfiguration(SECTION);
  const rawProviders = sanitizeProviders(cfg.get<unknown>('providers'));

  const providers: ProviderConfig[] = await Promise.all(
    rawProviders.map(async (p) => {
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
      return resolved;
    }),
  );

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

  const baseCooldownSecs = Math.max(1, cfg.get<number>('circuitBreaker.baseCooldownSecs', 30));
  const captchaBaseCooldownSecs = Math.max(
    1,
    cfg.get<number>('circuitBreaker.captchaBaseCooldownSecs', 60),
  );
  const maxCooldownSecs = Math.max(
    baseCooldownSecs,
    captchaBaseCooldownSecs,
    cfg.get<number>('circuitBreaker.maxCooldownSecs', 300),
  );

  return {
    providers,
    languages: {
      source: cfg.get<string>('languages.source', 'auto'),
      target: cfg.get<string>('languages.target', 'en'),
      secondary: cfg.get<string>('languages.secondary', 'zh-CN'),
      skipIfTargetLang: cfg.get<boolean>('languages.skipIfTargetLang', true),
    },
    network: {
      proxy,
      timeoutMs: Math.max(500, cfg.get<number>('network.timeoutMs', 15000)),
    },
    circuitBreaker: {
      baseCooldownSecs,
      captchaBaseCooldownSecs,
      maxCooldownSecs,
      failureThreshold: Math.max(1, cfg.get<number>('circuitBreaker.failureThreshold', 3)),
      jitterRatio: Math.min(0.5, Math.max(0, cfg.get<number>('circuitBreaker.jitterRatio', 0.1))),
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
      // Hover layout (`prependAbove`) is rendered purely in TS; map to `appendBelow`
      // on the wire so config sync never fails if an older daemon binary is still running.
      contentMode:
        normalizeHoverDisplayMode(cfg.get<unknown>('hover.contentMode', 'replace')) === 'replace'
          ? 'replace'
          : 'appendBelow',
      translateComments: cfg.get<boolean>('hover.translateComments', true),
      translateStrings: cfg.get<boolean>('hover.translateStrings', true),
      translateLsp: cfg.get<boolean>('hover.translateLsp', true),
      translateDiagnostics: cfg.get<boolean>('hover.translateDiagnostics', true),
      showReplaceAction: cfg.get<boolean>('hover.showReplaceAction', true),
    },
    browse: {
      enabled: cfg.get<boolean>('browse.enabled', false),
      viewportBufferLines: Math.max(0, cfg.get<number>('browse.viewportBufferLines', 15)),
      scrollDebounceMs: Math.max(0, cfg.get<number>('browse.scrollDebounceMs', 300)),
      maxLineWidth: Math.max(20, cfg.get<number>('browse.maxLineWidth', 80)),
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
      historyEnabled: false,
      maxHistoryEntries: 200,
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

export async function updateTargetLanguage(target: string): Promise<void> {
  await updateSetting('languages.target', target);
}

export async function updateBrowseEnabled(enabled: boolean): Promise<void> {
  await updateSetting('browse.enabled', enabled);
}

export async function updateHoverEnabled(enabled: boolean): Promise<void> {
  await updateSetting('hover.enabled', enabled);
}

export async function updateSecondaryLanguage(secondary: string): Promise<void> {
  await updateSetting('languages.secondary', secondary);
}

export async function updateSkipIfTargetLang(skip: boolean): Promise<void> {
  await updateSetting('languages.skipIfTargetLang', skip);
}

export async function updateMergeAdjacentLineComments(merge: boolean): Promise<void> {
  await updateSetting('extract.mergeAdjacentLineComments', merge);
}

export async function updateHoverContentMode(mode: HoverDisplayMode): Promise<void> {
  await updateSetting('hover.contentMode', mode);
}

export async function updateUiLanguageSetting(lang: 'auto' | 'en' | 'zh-CN'): Promise<void> {
  await updateSetting('uiLanguage', lang);
}

export function getBrowseEnabled(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('browse.enabled', false);
}

export function getBrowseDisplayMode(): BrowseDisplayMode {
  return normalizeBrowseDisplayMode(
    vscode.workspace.getConfiguration(SECTION).get<unknown>('browse.displayMode', 'belowLine'),
  );
}

export async function updateBrowseDisplayMode(mode: BrowseDisplayMode): Promise<void> {
  await updateSetting('browse.displayMode', mode);
}

export function getSkipIfTargetLang(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('languages.skipIfTargetLang', true);
}

export function getMergeAdjacentLineComments(): boolean {
  return vscode.workspace
    .getConfiguration(SECTION)
    .get<boolean>('extract.mergeAdjacentLineComments', true);
}

export function getHoverContentMode(): HoverDisplayMode {
  return normalizeHoverDisplayMode(
    vscode.workspace.getConfiguration(SECTION).get<unknown>('hover.contentMode', 'replace'),
  );
}

export async function updateMarkdownDefaultViewMode(mode: MarkdownViewMode): Promise<void> {
  await updateSetting('markdown.defaultViewMode', mode);
}

export function getTargetLanguage(): string {
  return vscode.workspace.getConfiguration(SECTION).get<string>('languages.target', 'en');
}

export function getSecondaryLanguage(): string {
  return vscode.workspace.getConfiguration(SECTION).get<string>('languages.secondary', 'zh-CN');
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

export function getHoverTranslateComments(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('hover.translateComments', true);
}

export async function updateHoverTranslateComments(enabled: boolean): Promise<void> {
  await updateSetting('hover.translateComments', enabled);
}

export function getHoverTranslateStrings(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('hover.translateStrings', true);
}

export async function updateHoverTranslateStrings(enabled: boolean): Promise<void> {
  await updateSetting('hover.translateStrings', enabled);
}

export function getHoverTranslateDiagnostics(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('hover.translateDiagnostics', true);
}

export async function updateHoverTranslateDiagnostics(enabled: boolean): Promise<void> {
  await updateSetting('hover.translateDiagnostics', enabled);
}

export function getGlossaryEnabled(): boolean {
  return vscode.workspace.getConfiguration(SECTION).get<boolean>('glossary.enabled', true);
}

export async function updateGlossaryEnabled(enabled: boolean): Promise<void> {
  await updateSetting('glossary.enabled', enabled);
}

export function getNetworkProxy(): string {
  const val = vscode.workspace.getConfiguration(SECTION).get<string | null>('network.proxy', null);
  return typeof val === 'string' ? val.trim() : '';
}

export async function updateNetworkProxy(proxy: string | null): Promise<void> {
  await updateSetting('network.proxy', proxy && proxy.trim().length > 0 ? proxy.trim() : null);
}
