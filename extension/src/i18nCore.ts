export type UiLanguageSetting = 'auto' | 'en' | 'zh-CN';
export type UiLocale = 'en' | 'zh-CN';

export function normalizeUiLanguageSetting(raw: unknown): UiLanguageSetting {
  if (raw === 'en' || raw === 'zh-CN' || raw === 'auto') {
    return raw;
  }
  return 'auto';
}

export function resolveUiLocale(setting: UiLanguageSetting, vscodeLanguage: string): UiLocale {
  if (setting === 'en' || setting === 'zh-CN') {
    return setting;
  }
  return vscodeLanguage.trim().toLowerCase().startsWith('zh') ? 'zh-CN' : 'en';
}

export interface SupportedLanguageEntry {
  code: string;
  label: string;
  shortEn: string;
  shortZh: string;
}

export const SUPPORTED_LANGUAGES: readonly SupportedLanguageEntry[] = [
  { code: 'zh-CN', label: '简体中文', shortEn: 'ZH', shortZh: '中' },
  { code: 'zh-TW', label: '繁體中文', shortEn: 'TW', shortZh: '繁' },
  { code: 'en', label: 'English', shortEn: 'EN', shortZh: 'EN' },
  { code: 'ja', label: '日本語', shortEn: 'JA', shortZh: '日' },
  { code: 'ko', label: '한국어', shortEn: 'KO', shortZh: '韩' },
  { code: 'fr', label: 'Français', shortEn: 'FR', shortZh: 'FR' },
  { code: 'de', label: 'Deutsch', shortEn: 'DE', shortZh: 'DE' },
  { code: 'es', label: 'Español', shortEn: 'ES', shortZh: 'ES' },
  { code: 'ru', label: 'Русский', shortEn: 'RU', shortZh: 'RU' },
];

const SHORT_TARGET_LANGUAGE_EN = new Map<string, string>(
  SUPPORTED_LANGUAGES.map((entry) => [entry.code, entry.shortEn]),
);

const SHORT_TARGET_LANGUAGE_ZH = new Map<string, string>(
  SUPPORTED_LANGUAGES.map((entry) => [entry.code, entry.shortZh]),
);

export function getShortTargetLanguageLabelForLocale(code: string, locale: UiLocale): string {
  const table = locale === 'zh-CN' ? SHORT_TARGET_LANGUAGE_ZH : SHORT_TARGET_LANGUAGE_EN;
  return table.get(code) ?? code.toUpperCase();
}

export interface SidebarWebviewStrings {
  pageTitle: string;
  providerPillTitle: string;
  providerPillTitleTemplate: string;
  sourceLangAria: string;
  autoDetect: string;
  swapTitle: string;
  swapAria: string;
  targetLangAria: string;
  sourceLabel: string;
  pullSelection: string;
  clearInput: string;
  inputPlaceholder: string;
  translate: string;
  cancel: string;
  cancelAria: string;
  resultLabel: string;
  writeBack: string;
  writeBackTitle: string;
  copy: string;
  copied: string;
  resultPlaceholder: string;
  translating: string;
  cancelled: string;
  translationFailed: string;
  cacheSuffix: string;
  historyAria: string;
  historyLabel: string;
  clearHistoryTitle: string;
  clearHistoryAria: string;
  historySearchPlaceholder: string;
  historySearchAria: string;
  historyEmpty: string;
  historyNoMatches: string;
}

export interface MarkdownWebviewStrings {
  pageTitle: string;
  toolbarAria: string;
  bilingual: string;
  translationOnly: string;
  refresh: string;
  refreshTitle: string;
  ready: string;
  rendering: string;
  waiting: string;
  emptyDoc: string;
  cacheStatsPrefix: string;
  translatedStatsPrefix: string;
}

export interface UiMessages {
  localeName: string;
  statusBar: {
    hoverLabel: string;
    browseLabel: string;
    on: string;
    off: string;
    connecting: string;
    cooling: string;
    allCoolingWithSecs: (secs: number) => string;
    allCooling: string;
    noProviders: string;
    disabled: string;
    probing: string;
    healthy: string;
    linkControlCenter: string;
    linkTargetLang: string;
    linkProviders: string;
    linkResetBreakers: string;
    linkRestartDaemon: string;
    linkSettings: string;
  };
  controlCenter: {
    title: string;
    placeHolder: (targetLabel: string, activeDisplay: string) => string;
    resetBreakersCooling: (secs: number) => string;
    resetBreakersCoolingDesc: string;
    sectionToggles: string;
    browseLabel: string;
    hoverLabel: string;
    stateOn: string;
    stateOff: string;
    switchTargetLang: string;
    switchUiLang: string;
    sectionProviders: string;
    manageProviders: string;
    currentPrefix: (value: string) => string;
    testProviders: string;
    resetBreakers: string;
    sectionEditPreview: string;
    toVariableName: string;
    markdownPreview: string;
    sectionMaintenance: string;
    clearCache: string;
    restartDaemon: string;
    openSettings: string;
  };
  uiLangPicker: {
    placeholder: string;
    autoLabel: string;
    autoDesc: (resolvedName: string) => string;
    enLabel: string;
    zhCNLabel: string;
    currentDetail: string;
    switched: (label: string) => string;
    displayAuto: (resolvedName: string) => string;
  };
  targetLangPicker: {
    placeholder: string;
    currentDetail: string;
    manageProvidersTooltip: string;
    openSettingsTooltip: string;
    switched: (label: string) => string;
  };
  notifications: {
    hoverToggled: (enabled: boolean) => string;
    daemonNotReady: string;
    breakersReset: string;
    breakersResetFailed: (err: string) => string;
    cacheCleared: string;
    cacheClearFailed: (err: string) => string;
    historyCleared: string;
    historyClearFailed: (err: string) => string;
    daemonRestarted: string;
    daemonStartFailed: (msg: string) => string;
    daemonBinaryMissing: string;
    daemonCrashedGiveUp: (maxAttempts: number) => string;
  };
  browseMode: {
    unsupportedScheme: string;
    oversizedFile: string;
    tooltipHeader: string;
    cacheSuffix: string;
  };
  hover: {
    cacheSuffix: string;
    replaceAction: string;
  };
  editAssist: {
    allCooling: string;
    daemonNotReady: string;
    unsupportedDoc: string;
    translatingReplace: string;
    docModifiedCancelReplace: string;
    replaced: (targetLang: string, providerId: string, fromCache: boolean) => string;
    replaceFailedTitle: string;
    hoverReplaceExpired: string;
    hoverDocModified: string;
    varNamePrompt: string;
    varNamePlaceholder: string;
    emptyInputError: string;
    generatingVarNames: string;
    varNameFailedTitle: string;
    noVarNameCandidates: string;
    varNameDetail: (englishPhrase: string, providerId: string, fromCache: boolean) => string;
    varNamePlaceholderPick: string;
    docModifiedCancelVarName: string;
    varNameCopied: (label: string) => string;
  };
  secrets: {
    referencedDesc: string;
    customSecretLabel: string;
    customSecretDesc: string;
    customSecretPrompt: string;
    customSecretPlaceholder: string;
    emptyNameError: string;
    promptSecretName: string;
    promptSecretPlaceholder: string;
    pickSetTitle: string;
    pickClearTitle: string;
    apiKeyPrompt: (secretName: string) => string;
    emptyApiKeyError: string;
    saved: (secretName: string) => string;
    cleared: (secretName: string) => string;
  };
  providerManager: {
    presetGoogle2Desc: string;
    presetGoogleDesc: string;
    presetBingDesc: string;
    presetDeepSeekDesc: string;
    presetDeepSeekModelPrompt: string;
    presetCustomDesc: string;
    presetCustomIdPrompt: string;
    presetCustomBaseUrlPrompt: string;
    presetCustomModelPrompt: string;
    emptyError: string;
    noApiKeyNeeded: string;
    addPresetLabel: string;
    testAllLabel: string;
    editSettingsJsonLabel: string;
    manageTitle: string;
    managePlaceholder: string;
    choosePresetTitle: string;
    promptSetApiKey: (id: string, secretName: string) => string;
    setNow: string;
    later: string;
    disableLabel: string;
    enableLabel: string;
    moveUpLabel: string;
    moveDownLabel: string;
    setApiKeyLabel: (secretName: string) => string;
    removeLabel: string;
    itemTitle: (display: string) => string;
    emptyListFallback: string;
    daemonNotReady: string;
    testingTitle: string;
    noEnabledProviders: string;
    okFallback: string;
    failedFallback: string;
    testResultTitle: string;
    escToClose: string;
    testFailed: (err: string) => string;
  };
  sidebar: {
    copied: string;
    noSelection: string;
    noActiveEditor: string;
    inserted: string;
    historyCleared: string;
    historyClearFailed: (err: string) => string;
    daemonNotReady: string;
    webview: SidebarWebviewStrings;
  };
  markdownPreview: {
    panelTitle: (fileName: string) => string;
    openMarkdownFirst: string;
    daemonDisconnected: string;
    rendering: string;
    renderFailed: (err: string) => string;
    webview: MarkdownWebviewStrings;
  };
}

export const MESSAGES: Record<UiLocale, UiMessages> = {
  en: {
    localeName: 'English',
    statusBar: {
      hoverLabel: 'Hover',
      browseLabel: 'Below-line',
      on: 'On',
      off: 'Off',
      connecting: 'Connecting daemon…',
      cooling: 'Cooling',
      allCoolingWithSecs: (secs) => `$(warning) All enabled providers are cooling, retrying in ~${secs}s`,
      allCooling: '$(warning) All enabled providers are cooling',
      noProviders: 'No registered providers',
      disabled: 'Disabled',
      probing: 'Probing',
      healthy: 'Healthy',
      linkControlCenter: 'Control Center',
      linkTargetLang: 'Target Language',
      linkProviders: 'Providers',
      linkResetBreakers: 'Reset Breakers',
      linkRestartDaemon: 'Restart Daemon',
      linkSettings: 'Settings',
    },
    controlCenter: {
      title: 'RsTrans Control Center',
      placeHolder: (targetLabel, activeDisplay) => `${targetLabel} · ${activeDisplay} — Choose an action`,
      resetBreakersCooling: (secs) => `$(debug-restart) Reset Circuit Breakers (${secs}s left)`,
      resetBreakersCoolingDesc: 'Clear cooldown state and retry immediately',
      sectionToggles: 'Quick Toggles',
      browseLabel: '$(split-vertical) Below-Line Comment Contrast',
      hoverLabel: '$(comment) Hover Translation',
      stateOn: 'On',
      stateOff: 'Off',
      switchTargetLang: '$(globe) Switch Target Language',
      switchUiLang: '$(symbol-keyword) Switch UI Language',
      sectionProviders: 'Translation Providers',
      manageProviders: '$(list-ordered) Manage Providers',
      currentPrefix: (value) => `Current: ${value}`,
      testProviders: '$(plug) Test Connectivity',
      resetBreakers: '$(debug-restart) Reset Circuit Breakers',
      sectionEditPreview: 'Edit & Preview',
      toVariableName: '$(symbol-variable) Translate to Variable Name',
      markdownPreview: '$(open-preview) Markdown Bilingual Preview',
      sectionMaintenance: 'Maintenance & Settings',
      clearCache: '$(clear-all) Clear Translation Cache',
      restartDaemon: '$(sync) Restart Daemon',
      openSettings: '$(gear) Open RsTrans Settings',
    },
    uiLangPicker: {
      placeholder: 'Select RsTrans UI language',
      autoLabel: 'Auto',
      autoDesc: (resolvedName) => `Follow VS Code (${resolvedName})`,
      enLabel: 'English',
      zhCNLabel: '简体中文',
      currentDetail: 'Current UI language',
      switched: (label) => `RsTrans: UI language switched to ${label}`,
      displayAuto: (resolvedName) => `Auto (${resolvedName})`,
    },
    targetLangPicker: {
      placeholder: 'Select target translation language',
      currentDetail: 'Current target language',
      manageProvidersTooltip: 'Manage / switch translation providers',
      openSettingsTooltip: 'Open RsTrans settings',
      switched: (label) => `RsTrans: Target language switched to ${label}`,
    },
    notifications: {
      hoverToggled: (enabled) => `RsTrans: Hover translation ${enabled ? 'enabled' : 'disabled'}`,
      daemonNotReady: 'RsTrans: Daemon is not ready yet.',
      breakersReset: 'RsTrans: Reset all provider circuit breakers.',
      breakersResetFailed: (err) => `RsTrans failed to reset circuit breakers: ${err}`,
      cacheCleared: 'RsTrans: Translation cache cleared.',
      cacheClearFailed: (err) => `RsTrans failed to clear cache: ${err}`,
      historyCleared: 'RsTrans: Translation history cleared.',
      historyClearFailed: (err) => `RsTrans failed to clear history: ${err}`,
      daemonRestarted: 'RsTrans: Daemon restarted.',
      daemonStartFailed: (msg) =>
        `RsTrans failed to start daemon: ${msg}. Please check that the rstrans-daemon binary exists.`,
      daemonBinaryMissing:
        'rstrans-daemon executable not found (checked bin/<platform>-<arch>/ and ../target/{release,debug}/).',
      daemonCrashedGiveUp: (maxAttempts) =>
        `Daemon crashed ${maxAttempts} times; giving up auto-restart. Use "RsTrans: Restart Daemon" to retry.`,
    },
    browseMode: {
      unsupportedScheme: 'RsTrans: Below-line comment contrast only supports local or untitled files.',
      oversizedFile: 'RsTrans: Below-line comment contrast skipped this file because it exceeds the maximum file size limit.',
      tooltipHeader: 'Original / Translation',
      cacheSuffix: ' · cached',
    },
    hover: {
      cacheSuffix: ' · cached',
      replaceAction: 'Replace',
    },
    editAssist: {
      allCooling: 'RsTrans: All translation providers are cooling down. Please try again later.',
      daemonNotReady: 'RsTrans: Daemon is not ready yet.',
      unsupportedDoc:
        'RsTrans: Current document does not support translation replace (may exceed size limit or be non-local).',
      translatingReplace: 'RsTrans: Translating and replacing...',
      docModifiedCancelReplace: 'RsTrans: Document changed during translation; replace cancelled.',
      replaced: (targetLang, providerId, fromCache) =>
        `RsTrans: Replaced (${targetLang} · ${providerId}${fromCache ? ' · cached' : ''})`,
      replaceFailedTitle: 'RsTrans translate and replace failed',
      hoverReplaceExpired: 'RsTrans: Hover replace action expired. Please hover again.',
      hoverDocModified: 'RsTrans: Document changed. Please hover again before replacing.',
      varNamePrompt: 'Enter a description phrase to convert into an English variable name',
      varNamePlaceholder: 'e.g. user login failure count',
      emptyInputError: 'Input cannot be empty',
      generatingVarNames: 'RsTrans: Generating variable name candidates...',
      varNameFailedTitle: 'RsTrans variable name generation failed',
      noVarNameCandidates: 'RsTrans: Could not generate any variable name candidates.',
      varNameDetail: (englishPhrase, providerId, fromCache) =>
        `English phrase: ${englishPhrase} · ${providerId}${fromCache ? ' · cached' : ''}`,
      varNamePlaceholderPick: 'Select a variable name to insert',
      docModifiedCancelVarName: 'RsTrans: Document changed; variable name insertion cancelled.',
      varNameCopied: (label) => `RsTrans: Copied variable name "${label}".`,
    },
    secrets: {
      referencedDesc: 'Referenced by rstrans.providers',
      customSecretLabel: '$(add) Enter custom Secret name...',
      customSecretDesc: 'e.g. rstrans.deepseek or rstrans.openai',
      customSecretPrompt: 'Enter the Secret name to store (matches provider.apiKeySecret)',
      customSecretPlaceholder: 'e.g. rstrans.deepseek',
      emptyNameError: 'Name cannot be empty',
      promptSecretName: 'Enter Secret name (matches provider.apiKeySecret)',
      promptSecretPlaceholder: 'e.g. rstrans.openai',
      pickSetTitle: 'Select Secret name to store API Key',
      pickClearTitle: 'Select Secret name to clear API Key',
      apiKeyPrompt: (secretName) =>
        `Enter API Key for "${secretName}" (stored encrypted in VS Code SecretStorage)`,
      emptyApiKeyError: 'API Key cannot be empty',
      saved: (secretName) => `RsTrans: Securely saved API Key (${secretName}).`,
      cleared: (secretName) => `RsTrans: Cleared API Key (${secretName}).`,
    },
    providerManager: {
      presetGoogle2Desc: 'Google Translate v2 (free, no API key required)',
      presetGoogleDesc: 'Google Translate standard endpoint (free, no API key required)',
      presetBingDesc: 'Microsoft Bing Translate (free, no API key required)',
      presetDeepSeekDesc: 'DeepSeek API (OpenAI-compatible, key stored in SecretStorage)',
      presetDeepSeekModelPrompt: 'DeepSeek model name',
      presetCustomDesc: 'Custom OpenAI-compatible endpoint (Base URL / Model / SecretStorage key)',
      presetCustomIdPrompt: 'Provider instance ID',
      presetCustomBaseUrlPrompt: 'OpenAI-compatible Base URL',
      presetCustomModelPrompt: 'Model name',
      emptyError: 'Cannot be empty',
      noApiKeyNeeded: 'No API Key needed',
      addPresetLabel: '$(add) Add provider (preset)',
      testAllLabel: '$(plug) Test all enabled providers',
      editSettingsJsonLabel: '$(json) Edit rstrans.providers in settings.json',
      manageTitle: 'RsTrans: Manage Translation Providers (ordered routing & failover)',
      managePlaceholder: 'Select a provider to configure, or add a new preset',
      choosePresetTitle: 'Select a provider preset to add',
      promptSetApiKey: (id, secretName) =>
        `Added provider "${id}". Set its API Key (${secretName}) now?`,
      setNow: 'Set Now',
      later: 'Later',
      disableLabel: '$(circle-slash) Disable',
      enableLabel: '$(check) Enable',
      moveUpLabel: '$(arrow-up) Move Up (higher priority)',
      moveDownLabel: '$(arrow-down) Move Down (lower priority)',
      setApiKeyLabel: (secretName) => `$(key) Set API Key (${secretName})`,
      removeLabel: '$(trash) Remove Provider',
      itemTitle: (display) => `Manage Provider: ${display}`,
      emptyListFallback: 'RsTrans: Provider list is empty; falling back to a single Google2.',
      daemonNotReady: 'RsTrans: Daemon is not ready yet.',
      testingTitle: 'RsTrans: Testing provider connectivity...',
      noEnabledProviders: 'RsTrans: No enabled providers to test.',
      okFallback: 'Connected',
      failedFallback: 'Request failed',
      testResultTitle: 'RsTrans: Provider Connectivity Test Results',
      escToClose: 'Press Esc to close',
      testFailed: (err) => `RsTrans provider test failed: ${err}`,
    },
    sidebar: {
      copied: 'RsTrans: Translation copied.',
      noSelection: 'RsTrans: No text selected in the active editor.',
      noActiveEditor: 'RsTrans: No active editor found.',
      inserted: 'RsTrans: Translation inserted into the editor.',
      historyCleared: 'RsTrans: Translation history cleared.',
      historyClearFailed: (err) => `RsTrans failed to clear history: ${err}`,
      daemonNotReady: 'Daemon is not ready. Please try again shortly.',
      webview: {
        pageTitle: 'RsTrans Quick Translate & History',
        providerPillTitle: 'Open RsTrans Control Center',
        providerPillTitleTemplate: 'Open RsTrans Control Center (current: {id})',
        sourceLangAria: 'Source language',
        autoDetect: 'Auto detect',
        swapTitle: 'Swap source and target languages',
        swapAria: 'Swap languages',
        targetLangAria: 'Target language',
        sourceLabel: 'Source',
        pullSelection: 'Use Selection',
        clearInput: 'Clear',
        inputPlaceholder: 'Enter text or pull selection from editor...',
        translate: 'Translate',
        cancel: 'Cancel',
        cancelAria: 'Cancel translation',
        resultLabel: 'Translation',
        writeBack: 'Insert',
        writeBackTitle: 'Insert into the active editor selection',
        copy: 'Copy',
        copied: 'Copied',
        resultPlaceholder: 'Translation will appear here',
        translating: 'Translating...',
        cancelled: 'Translation cancelled',
        translationFailed: 'Translation failed',
        cacheSuffix: ' · cached',
        historyAria: 'Translation history',
        historyLabel: 'History',
        clearHistoryTitle: 'Clear history',
        clearHistoryAria: 'Clear translation history',
        historySearchPlaceholder: 'Search history...',
        historySearchAria: 'Search translation history',
        historyEmpty: 'No history yet',
        historyNoMatches: 'No matching history entries',
      },
    },
    markdownPreview: {
      panelTitle: (fileName) => `RsTrans Preview: ${fileName}`,
      openMarkdownFirst: 'RsTrans: Please open a Markdown file first.',
      daemonDisconnected: 'Daemon is disconnected. Wait a moment or run "Restart Daemon".',
      rendering: 'Rendering...',
      renderFailed: (err) => `Render failed: ${err}`,
      webview: {
        pageTitle: 'RsTrans Markdown Preview',
        toolbarAria: 'Preview view mode',
        bilingual: 'Bilingual',
        translationOnly: 'Translation only',
        refresh: 'Refresh',
        refreshTitle: 'Force re-render',
        ready: 'Ready',
        rendering: 'Rendering...',
        waiting: 'Waiting for RsTrans daemon to render Markdown...',
        emptyDoc: 'Document is empty.',
        cacheStatsPrefix: 'Cache ',
        translatedStatsPrefix: ' · Translated ',
      },
    },
  },
  'zh-CN': {
    localeName: '简体中文',
    statusBar: {
      hoverLabel: '悬停',
      browseLabel: '下行对照',
      on: '开',
      off: '关',
      connecting: '守护进程连接中…',
      cooling: '冷却',
      allCoolingWithSecs: (secs) => `$(warning) 所有启用引擎均处于冷却中，约 ${secs}s 后重试`,
      allCooling: '$(warning) 所有启用引擎均处于冷却中',
      noProviders: '暂无已注册引擎',
      disabled: '已禁用',
      probing: '探测中',
      healthy: '正常',
      linkControlCenter: '控制中心',
      linkTargetLang: '目标语言',
      linkProviders: '引擎管理',
      linkResetBreakers: '立即重置熔断',
      linkRestartDaemon: '重启守护进程',
      linkSettings: '设置',
    },
    controlCenter: {
      title: 'RsTrans 控制中心',
      placeHolder: (targetLabel, activeDisplay) => `${targetLabel} · ${activeDisplay} — 选择操作`,
      resetBreakersCooling: (secs) => `$(debug-restart) 立即重置熔断器（冷却中 ${secs}s）`,
      resetBreakersCoolingDesc: '清除所有冷却状态并重试',
      sectionToggles: '常用开关',
      browseLabel: '$(split-vertical) 注释下行对照',
      hoverLabel: '$(comment) 鼠标悬停翻译',
      stateOn: '已开启',
      stateOff: '已关闭',
      switchTargetLang: '$(globe) 切换目标语言',
      switchUiLang: '$(symbol-keyword) 切换界面语言',
      sectionProviders: '翻译引擎',
      manageProviders: '$(list-ordered) 管理翻译引擎',
      currentPrefix: (value) => `当前：${value}`,
      testProviders: '$(plug) 连通性测试',
      resetBreakers: '$(debug-restart) 重置熔断冷却',
      sectionEditPreview: '编辑与预览',
      toVariableName: '$(symbol-variable) 翻译为变量名',
      markdownPreview: '$(open-preview) Markdown 双语预览',
      sectionMaintenance: '维护与设置',
      clearCache: '$(clear-all) 清除翻译缓存',
      restartDaemon: '$(sync) 重启守护进程',
      openSettings: '$(gear) 打开 RsTrans 设置',
    },
    uiLangPicker: {
      placeholder: '选择 RsTrans 界面语言',
      autoLabel: '自动',
      autoDesc: (resolvedName) => `跟随 VS Code（${resolvedName}）`,
      enLabel: 'English',
      zhCNLabel: '简体中文',
      currentDetail: '当前界面语言',
      switched: (label) => `RsTrans: 界面语言已切换为 ${label}`,
      displayAuto: (resolvedName) => `自动 (${resolvedName})`,
    },
    targetLangPicker: {
      placeholder: '选择翻译目标语言',
      currentDetail: '当前目标语言',
      manageProvidersTooltip: '管理 / 切换翻译引擎',
      openSettingsTooltip: '打开 RsTrans 设置',
      switched: (label) => `RsTrans: 目标语言已切换为 ${label}`,
    },
    notifications: {
      hoverToggled: (enabled) => `RsTrans: 悬停翻译已${enabled ? '开启' : '关闭'}`,
      daemonNotReady: 'RsTrans: 守护进程尚未就绪。',
      breakersReset: 'RsTrans: 已重置所有 Provider 熔断器。',
      breakersResetFailed: (err) => `RsTrans 重置熔断器失败: ${err}`,
      cacheCleared: 'RsTrans: 已清除翻译缓存。',
      cacheClearFailed: (err) => `RsTrans 清除缓存失败: ${err}`,
      historyCleared: 'RsTrans: 已清空翻译历史。',
      historyClearFailed: (err) => `RsTrans 清空历史失败: ${err}`,
      daemonRestarted: 'RsTrans: 守护进程已重启。',
      daemonStartFailed: (msg) =>
        `RsTrans 守护进程启动失败: ${msg}。请检查 rstrans-daemon 二进制是否存在。`,
      daemonBinaryMissing:
        '未找到 rstrans-daemon 可执行文件（已检查 bin/<platform>-<arch>/ 及 ../target/{release,debug}/）。',
      daemonCrashedGiveUp: (maxAttempts) =>
        `守护进程连续崩溃 ${maxAttempts} 次，已停止自动重启。请执行“RsTrans: 重启守护进程”重试。`,
    },
    browseMode: {
      unsupportedScheme: 'RsTrans: 注释下行对照仅支持本地文件或未保存文档。',
      oversizedFile: 'RsTrans: 当前文件超出大小限制，已跳过注释下行对照。',
      tooltipHeader: '原文 / 译文',
      cacheSuffix: ' · 缓存',
    },
    hover: {
      cacheSuffix: ' · 缓存',
      replaceAction: '一键替换',
    },
    editAssist: {
      allCooling: 'RsTrans: 所有翻译 Provider 正在冷却中，请稍后重试。',
      daemonNotReady: 'RsTrans: 守护进程尚未就绪。',
      unsupportedDoc: 'RsTrans: 当前文档不支持翻译替换（可能超出大小限制或非本地文件）。',
      translatingReplace: 'RsTrans: 正在翻译并替换...',
      docModifiedCancelReplace: 'RsTrans: 文档在翻译期间已被修改，已取消替换。',
      replaced: (targetLang, providerId, fromCache) =>
        `RsTrans: 已替换 (${targetLang} · ${providerId}${fromCache ? ' · 缓存' : ''})`,
      replaceFailedTitle: 'RsTrans 翻译替换失败',
      hoverReplaceExpired: 'RsTrans: 悬停替换操作已过期，请重新悬停后再试。',
      hoverDocModified: 'RsTrans: 文档已修改，请重新悬停后再替换。',
      varNamePrompt: '输入要转换为英文变量名的描述短语',
      varNamePlaceholder: '例如：用户登录失败次数',
      emptyInputError: '内容不能为空',
      generatingVarNames: 'RsTrans: 正在生成变量名候选...',
      varNameFailedTitle: 'RsTrans 生成变量名失败',
      noVarNameCandidates: 'RsTrans: 未能生成可用的变量名候选。',
      varNameDetail: (englishPhrase, providerId, fromCache) =>
        `英文短语: ${englishPhrase} · ${providerId}${fromCache ? ' · 缓存' : ''}`,
      varNamePlaceholderPick: '选择要插入的变量名',
      docModifiedCancelVarName: 'RsTrans: 文档已修改，已取消变量名替换。',
      varNameCopied: (label) => `RsTrans: 已复制变量名 "${label}"。`,
    },
    secrets: {
      referencedDesc: '当前 rstrans.providers 已引用',
      customSecretLabel: '$(add) 输入自定义 Secret 名称...',
      customSecretDesc: '例如 rstrans.deepseek 或 rstrans.openai',
      customSecretPrompt: '请输入要保存的 Secret 名称（对应 provider.apiKeySecret）',
      customSecretPlaceholder: '例如 rstrans.deepseek',
      emptyNameError: '名称不能为空',
      promptSecretName: '请输入 Secret 名称（对应 provider.apiKeySecret）',
      promptSecretPlaceholder: '例如 rstrans.openai',
      pickSetTitle: '选择要设置 API Key 的 Secret 名称',
      pickClearTitle: '选择要清除的 API Key Secret 名称',
      apiKeyPrompt: (secretName) =>
        `为 "${secretName}" 输入 API Key（将加密存储在 VS Code SecretStorage）`,
      emptyApiKeyError: 'API Key 不能为空',
      saved: (secretName) => `RsTrans: 已安全保存 API Key (${secretName})。`,
      cleared: (secretName) => `RsTrans: 已清除 API Key (${secretName})。`,
    },
    providerManager: {
      presetGoogle2Desc: 'Google 翻译 v2（免费，无需 API Key）',
      presetGoogleDesc: 'Google 翻译标准接口（免费，无需 API Key）',
      presetBingDesc: 'Microsoft Bing 翻译（免费，无需 API Key）',
      presetDeepSeekDesc: 'DeepSeek API（OpenAI 兼容，使用 SecretStorage 保存 Key）',
      presetDeepSeekModelPrompt: 'DeepSeek 模型名称',
      presetCustomDesc: '自定义 OpenAI 兼容接口（Base URL / 模型 / SecretStorage Key）',
      presetCustomIdPrompt: 'Provider 实例 ID',
      presetCustomBaseUrlPrompt: 'OpenAI 兼容 Base URL',
      presetCustomModelPrompt: '模型名称',
      emptyError: '不能为空',
      noApiKeyNeeded: '无需 API Key',
      addPresetLabel: '$(add) 添加引擎（预设）',
      testAllLabel: '$(plug) 测试所有已启用 Provider 连通性',
      editSettingsJsonLabel: '$(json) 在 settings.json 中编辑 rstrans.providers',
      manageTitle: 'RsTrans: 管理翻译 Provider（严格按顺序路由与降级）',
      managePlaceholder: '选择 Provider 进行调整，或添加新预设',
      choosePresetTitle: '选择要添加的 Provider 预设',
      promptSetApiKey: (id, secretName) =>
        `已添加 Provider "${id}"。是否现在设置其 API Key (${secretName})？`,
      setNow: '立即设置',
      later: '稍后',
      disableLabel: '$(circle-slash) 禁用',
      enableLabel: '$(check) 启用',
      moveUpLabel: '$(arrow-up) 上移（提高优先级）',
      moveDownLabel: '$(arrow-down) 下移（降低优先级）',
      setApiKeyLabel: (secretName) => `$(key) 设置 API Key (${secretName})`,
      removeLabel: '$(trash) 移除此 Provider',
      itemTitle: (display) => `管理翻译引擎: ${display}`,
      emptyListFallback: 'RsTrans: 翻译引擎列表已清空；默认将回退为单个 Google2。',
      daemonNotReady: 'RsTrans: 守护进程尚未就绪。',
      testingTitle: 'RsTrans: 正在测试翻译 Provider 连通性...',
      noEnabledProviders: 'RsTrans: 当前没有可测试的已启用 Provider。',
      okFallback: '连接正常',
      failedFallback: '请求失败',
      testResultTitle: 'RsTrans: Provider 连通性测试结果',
      escToClose: '按 Esc 关闭',
      testFailed: (err) => `RsTrans Provider 测试失败: ${err}`,
    },
    sidebar: {
      copied: 'RsTrans: 已复制译文。',
      noSelection: 'RsTrans: 当前编辑器未选中文本。',
      noActiveEditor: 'RsTrans: 未找到活动的编辑器窗口。',
      inserted: 'RsTrans: 已将译文写回编辑器。',
      historyCleared: 'RsTrans: 已清空翻译历史。',
      historyClearFailed: (err) => `RsTrans 清空历史失败: ${err}`,
      daemonNotReady: '守护进程未就绪，请稍后重试。',
      webview: {
        pageTitle: 'RsTrans 快译与历史',
        providerPillTitle: '打开 RsTrans 控制中心',
        providerPillTitleTemplate: '打开 RsTrans 控制中心（当前: {id}）',
        sourceLangAria: '源语言',
        autoDetect: '自动检测',
        swapTitle: '互换源语言和目标语言',
        swapAria: '互换语言',
        targetLangAria: '目标语言',
        sourceLabel: '原文',
        pullSelection: '提取选中',
        clearInput: '清空',
        inputPlaceholder: '输入文本或从编辑器提取选中内容...',
        translate: '翻译',
        cancel: '取消',
        cancelAria: '取消翻译',
        resultLabel: '译文',
        writeBack: '写回',
        writeBackTitle: '写回当前编辑器选区',
        copy: '复制',
        copied: '已复制',
        resultPlaceholder: '译文将显示在这里',
        translating: '翻译中...',
        cancelled: '已取消翻译',
        translationFailed: '翻译失败',
        cacheSuffix: ' · 缓存',
        historyAria: '翻译历史',
        historyLabel: '历史',
        clearHistoryTitle: '清空历史记录',
        clearHistoryAria: '清空历史记录',
        historySearchPlaceholder: '搜索历史...',
        historySearchAria: '搜索翻译历史',
        historyEmpty: '暂无历史记录',
        historyNoMatches: '无匹配的历史记录',
      },
    },
    markdownPreview: {
      panelTitle: (fileName) => `RsTrans 预览: ${fileName}`,
      openMarkdownFirst: 'RsTrans: 请先打开一个 Markdown 文件。',
      daemonDisconnected: '守护进程未连接，请稍候或执行“重启守护进程”。',
      rendering: '正在渲染...',
      renderFailed: (err) => `渲染失败: ${err}`,
      webview: {
        pageTitle: 'RsTrans Markdown 预览',
        toolbarAria: '预览视图',
        bilingual: '双语对照',
        translationOnly: '仅看译文',
        refresh: '刷新',
        refreshTitle: '强制重新渲染',
        ready: '准备就绪',
        rendering: '正在渲染...',
        waiting: '正在等待 RsTrans 守护进程渲染 Markdown...',
        emptyDoc: '当前文档为空。',
        cacheStatsPrefix: '缓存 ',
        translatedStatsPrefix: ' · 翻译 ',
      },
    },
  },
};

export function buildSidebarWebviewStrings(locale: UiLocale): SidebarWebviewStrings {
  return { ...MESSAGES[locale].sidebar.webview };
}

export function buildMarkdownWebviewStrings(locale: UiLocale): MarkdownWebviewStrings {
  return { ...MESSAGES[locale].markdownPreview.webview };
}
