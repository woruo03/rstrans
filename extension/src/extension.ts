import * as vscode from 'vscode';
import { BrowseModeController } from './browseMode';
import {
  getHoverEnabled,
  getLogLevel,
  getRawProviders,
  getTargetLanguageLabel,
  getWorkspaceRoots,
  readRuntimeConfig,
  selectTargetLanguageInteractive,
  updateHoverEnabled,
  updateTargetLanguage,
} from './config';
import { CooldownTracker } from './cooldownTracker';
import { DocSyncManager } from './docSync';
import { replaceFromHover, toVariableName, translateAndReplace } from './editAssist';
import { HoverReplaceStore } from './helpers';
import { RsTransHoverProvider } from './hoverProvider';
import {
  getMessages,
  getUiLanguageDisplayLabel,
  selectUiLanguageInteractive,
  updateUiLanguageSetting,
} from './i18n';
import { Logger } from './logger';
import { MarkdownPreviewManager } from './markdownPreview';
import { PlaceholderCodeLensProvider } from './placeholderCodeLens';
import { manageProviders } from './providerManager';
import { ProvidersTreeViewProvider, type ProviderTreeItemNode } from './providersTreeView';
import { RpcClient } from './rpcClient';
import { SecretCache } from './secretCache';
import { clearApiKeyInteractive, setApiKeyInteractive } from './secrets';
import { SettingsTreeViewProvider } from './settingsTreeView';
import {
  RpcMethods,
  type ConfigUpdateParams,
  type ConfigUpdateResponse,
} from './types';

let activeRpc: RpcClient | undefined;

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const logger = new Logger(getLogLevel());
  const cooldown = new CooldownTracker();
  const hoverReplaceStore = new HoverReplaceStore();
  const secretCache = new SecretCache(context.secrets);

  let docSync!: DocSyncManager;
  let browseMode!: BrowseModeController;
  let markdownPreview!: MarkdownPreviewManager;
  let providersTreeView!: ProvidersTreeViewProvider;
  let settingsTreeView!: SettingsTreeViewProvider;

  let syncTimer: ReturnType<typeof setTimeout> | undefined;
  let pendingBrowseRescan = false;

  const syncConfig = async (rescanBrowse = false): Promise<void> => {
    if (syncTimer !== undefined) {
      clearTimeout(syncTimer);
      syncTimer = undefined;
    }
    const shouldRescan = rescanBrowse || pendingBrowseRescan;
    pendingBrowseRescan = false;

    const config = await readRuntimeConfig(secretCache);
    logger.setLevel(config.logging.level);

    if (!rpc.isConnected()) {
      return;
    }

    const params: ConfigUpdateParams = {
      config,
      workspaceRoots: getWorkspaceRoots(),
    };
    try {
      const res = await rpc.request<ConfigUpdateResponse>(
        RpcMethods.CONFIG_UPDATE,
        params,
        10_000,
      );
      logger.debug(
        'config',
        `Config synced (activeProviders=${res.activeProviders.join(',')})`,
      );
      if (shouldRescan) {
        browseMode.rescanActiveEditors();
      }
    } catch (err) {
      logger.warn('config', `Failed to sync config to daemon: ${String(err)}`);
    }
  };

  const scheduleSyncConfig = (rescanBrowse = false): void => {
    if (rescanBrowse) {
      pendingBrowseRescan = true;
    }
    if (syncTimer !== undefined) {
      clearTimeout(syncTimer);
    }
    syncTimer = setTimeout(() => {
      syncTimer = undefined;
      void syncConfig();
    }, 80);
  };

  const rpc = new RpcClient({
    extensionPath: context.extensionPath,
    cacheDir: context.globalStorageUri.fsPath,
    logLevel: getLogLevel(),
    logger,
    onStatus: (status) => {
      cooldown.updateStatus(status);
      browseMode?.handleStatusNotification(status);
      providersTreeView?.updateStatusNotification(status);
    },
    onConnectionChange: (connected) => {
      cooldown.setDaemonConnected(connected);
      providersTreeView?.setDaemonConnected(connected);
    },
    onRestart: async () => {
      await syncConfig();
      docSync?.resyncAllOpenDocuments();
      browseMode?.rescanActiveEditors();
      void providersTreeView?.runConnectivityTest({ silent: true });
    },
  });
  activeRpc = rpc;

  const placeholderCodeLens = new PlaceholderCodeLensProvider();
  docSync = new DocSyncManager(
    rpc,
    logger,
    (uri) => getHoverEnabled() || browseMode.isActiveFor(uri) || markdownPreview.isTracking(uri),
  );
  browseMode = new BrowseModeController(
    rpc,
    docSync,
    cooldown,
    placeholderCodeLens,
    logger,
    context.asAbsolutePath('media/loading.svg'),
  );
  cooldown.setOnCooldownExpired(() => {
    browseMode.resumePausedAfterCooldown();
  });
  markdownPreview = new MarkdownPreviewManager(rpc, docSync, logger);
  providersTreeView = new ProvidersTreeViewProvider(
    rpc,
    context.secrets,
    secretCache,
    logger,
    syncConfig,
  );
  settingsTreeView = new SettingsTreeViewProvider();

  browseMode.setOnGlobalStateChanged(() => {
    settingsTreeView.refresh();
  });

  const hoverProvider = new RsTransHoverProvider(rpc, docSync, hoverReplaceStore, logger);

  const providersTree = vscode.window.createTreeView(ProvidersTreeViewProvider.viewId, {
    treeDataProvider: providersTreeView,
    showCollapseAll: true,
  });
  providersTreeView.setTreeView(providersTree);

  const settingsTree = vscode.window.createTreeView(SettingsTreeViewProvider.viewId, {
    treeDataProvider: settingsTreeView,
    showCollapseAll: true,
  });

  context.subscriptions.push(
    logger,
    cooldown,
    secretCache,
    new vscode.Disposable(() => {
      if (syncTimer !== undefined) {
        clearTimeout(syncTimer);
        syncTimer = undefined;
      }
    }),
    rpc,
    docSync,
    placeholderCodeLens,
    browseMode,
    markdownPreview,
    providersTreeView,
    settingsTreeView,
    providersTree,
    settingsTree,
    vscode.languages.registerCodeLensProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }],
      placeholderCodeLens,
    ),
    hoverProvider,
    vscode.languages.registerHoverProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }],
      hoverProvider,
    ),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (!event.affectsConfiguration('rstrans')) {
        return;
      }
      let providersRefreshed = false;
      if (event.affectsConfiguration('rstrans.uiLanguage')) {
        markdownPreview.refreshLocale();
        providersTreeView.refresh();
        providersRefreshed = true;
        settingsTreeView.refresh();
        const daemonSections = [
          'rstrans.providers',
          'rstrans.languages',
          'rstrans.network',
          'rstrans.circuitBreaker',
          'rstrans.cache',
          'rstrans.extract',
          'rstrans.hover',
          'rstrans.browse',
          'rstrans.editAssist',
          'rstrans.markdown',
          'rstrans.glossary',
          'rstrans.logging',
        ];
        if (!daemonSections.some((section) => event.affectsConfiguration(section))) {
          return;
        }
      } else {
        settingsTreeView.refresh();
      }
      if (event.affectsConfiguration('rstrans.hover')) {
        hoverProvider.refreshConfig();
      }
      if (event.affectsConfiguration('rstrans.browse')) {
        browseMode.refreshConfig();
      }
      if (event.affectsConfiguration('rstrans.markdown.defaultViewMode')) {
        markdownPreview.syncViewModeFromConfig();
      }
      if (event.affectsConfiguration('rstrans.extract.maxFileSizeBytes')) {
        docSync.resyncAllOpenDocuments();
      }
      if (!providersRefreshed && event.affectsConfiguration('rstrans.providers')) {
        providersTreeView.refresh();
      }
      const affectsBrowseOutput =
        event.affectsConfiguration('rstrans.languages.target') ||
        event.affectsConfiguration('rstrans.languages.source') ||
        event.affectsConfiguration('rstrans.languages.skipIfTargetLang') ||
        event.affectsConfiguration('rstrans.extract.mergeAdjacentLineComments') ||
        event.affectsConfiguration('rstrans.glossary') ||
        event.affectsConfiguration('rstrans.browse.maxLineWidth');
      scheduleSyncConfig(affectsBrowseOutput);
    }),
    context.secrets.onDidChange(() => {
      void syncConfig().then(() => {
        providersTreeView.clearTestResult();
        void providersTreeView.runConnectivityTest({ silent: true });
      });
    }),
  );

  // Watch workspace glossary files (.vscode/.rstrans-glossary.json and root fallback)
  const glossaryWatcher = vscode.workspace.createFileSystemWatcher('**/.rstrans-glossary.json');
  context.subscriptions.push(
    glossaryWatcher,
    glossaryWatcher.onDidCreate(() => scheduleSyncConfig(true)),
    glossaryWatcher.onDidChange(() => scheduleSyncConfig(true)),
    glossaryWatcher.onDidDelete(() => scheduleSyncConfig(true)),
  );

  // Register commands
  context.subscriptions.push(
    vscode.commands.registerCommand('rstrans.showLogs', () => {
      logger.show(false);
    }),
    vscode.commands.registerCommand('rstrans.providers.add', async () => {
      await providersTreeView.addProviderInteractive();
    }),
    vscode.commands.registerCommand(
      'rstrans.providers.enable',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.toggleProvider(node);
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.disable',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.toggleProvider(node);
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.moveUp',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.moveProviderItem(node, 'up');
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.moveDown',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.moveProviderItem(node, 'down');
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.configureKey',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.configureApiKey(node);
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.editModel',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.editModel(node);
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.editBaseUrl',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.editBaseUrl(node);
        }
      },
    ),
    vscode.commands.registerCommand(
      'rstrans.providers.remove',
      async (node: ProviderTreeItemNode | string) => {
        if (node) {
          await providersTreeView.removeProviderItem(node);
        }
      },
    ),
    vscode.commands.registerCommand('rstrans.settings.toggleHoverDiagnostics', async () => {
      await settingsTreeView.toggleHoverDiagnostics();
    }),
    vscode.commands.registerCommand('rstrans.settings.toggleHoverComments', async () => {
      await settingsTreeView.toggleHoverComments();
    }),
    vscode.commands.registerCommand('rstrans.settings.toggleHoverStrings', async () => {
      await settingsTreeView.toggleHoverStrings();
    }),
    vscode.commands.registerCommand('rstrans.settings.toggleSkipTargetLang', async () => {
      await settingsTreeView.toggleSkipTargetLang();
    }),
    vscode.commands.registerCommand('rstrans.settings.toggleMergeComments', async () => {
      await settingsTreeView.toggleMergeComments();
    }),
    vscode.commands.registerCommand('rstrans.settings.toggleGlossary', async () => {
      await settingsTreeView.toggleGlossary();
    }),
    vscode.commands.registerCommand('rstrans.settings.pickSecondaryLang', async () => {
      await settingsTreeView.pickSecondaryLanguage();
    }),
    vscode.commands.registerCommand('rstrans.settings.cycleBrowseDisplayMode', async () => {
      await settingsTreeView.cycleBrowseDisplayMode();
    }),
    vscode.commands.registerCommand('rstrans.settings.pickHoverMode', async () => {
      await settingsTreeView.cycleHoverContentMode();
    }),
    vscode.commands.registerCommand('rstrans.settings.pickMarkdownMode', async () => {
      await settingsTreeView.cycleMarkdownViewMode();
    }),
    vscode.commands.registerCommand('rstrans.settings.cycleUiLanguage', async () => {
      await settingsTreeView.cycleUiLanguage();
    }),
    vscode.commands.registerCommand('rstrans.settings.editProxy', async () => {
      await settingsTreeView.editProxy();
    }),
    vscode.commands.registerCommand('rstrans.changeTargetLanguage', async () => {
      const target = await selectTargetLanguageInteractive();
      if (target) {
        await updateTargetLanguage(target);
        await syncConfig(true);
        vscode.window.setStatusBarMessage(
          getMessages().targetLangPicker.switched(getTargetLanguageLabel(target)),
          2500,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.changeUiLanguage', async () => {
      const picked = await selectUiLanguageInteractive();
      if (picked) {
        await updateUiLanguageSetting(picked);
        vscode.window.setStatusBarMessage(
          getMessages().uiLangPicker.switched(getUiLanguageDisplayLabel(picked)),
          2500,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.toggleHover', async () => {
      const next = !getHoverEnabled();
      await updateHoverEnabled(next);
      if (next && vscode.window.activeTextEditor) {
        docSync.ensureSynced(vscode.window.activeTextEditor.document);
      }
      vscode.window.setStatusBarMessage(
        getMessages().notifications.hoverToggled(next),
        2500,
      );
    }),
    vscode.commands.registerCommand('rstrans.toggleBrowse', async () => {
      await browseMode.toggle();
    }),
    vscode.commands.registerCommand('rstrans.enableBrowse', async () => {
      await browseMode.enable();
    }),
    vscode.commands.registerCommand('rstrans.disableBrowse', async () => {
      await browseMode.disable();
    }),
    vscode.commands.registerCommand('rstrans.translateAndReplace', async () => {
      await translateAndReplace(rpc, docSync, logger);
    }),
    vscode.commands.registerCommand('rstrans.replaceFromHover', async (handle: string) => {
      await replaceFromHover(handle, hoverReplaceStore, logger);
    }),
    vscode.commands.registerCommand('rstrans.toVariableName', async () => {
      await toVariableName(rpc, logger);
    }),
    vscode.commands.registerCommand('rstrans.openMarkdownPreview', async () => {
      await markdownPreview.open();
    }),
    vscode.commands.registerCommand('rstrans.openSettings', async () => {
      await vscode.commands.executeCommand('workbench.action.openSettings', '@ext:woruo03.rstrans');
    }),
    vscode.commands.registerCommand('rstrans.manageProviders', async () => {
      await manageProviders(context.secrets, rpc, syncConfig);
    }),
    vscode.commands.registerCommand('rstrans.testProviders', async () => {
      await providersTreeView.runConnectivityTest({ silent: false });
    }),
    vscode.commands.registerCommand('rstrans.setApiKey', async () => {
      await setApiKeyInteractive(context.secrets, syncConfig);
    }),
    vscode.commands.registerCommand('rstrans.clearApiKey', async () => {
      await clearApiKeyInteractive(context.secrets, syncConfig);
    }),
    vscode.commands.registerCommand('rstrans.resetCircuitBreakers', async () => {
      const msg = getMessages().notifications;
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage(msg.daemonNotReady);
        return;
      }
      try {
        await rpc.request(RpcMethods.PROVIDER_RESET_BREAKERS, {}, 10_000);
        vscode.window.setStatusBarMessage(msg.breakersReset, 2500);
        browseMode.rescanActiveEditors();
        void providersTreeView.runConnectivityTest({ silent: true });
      } catch (err) {
        vscode.window.showErrorMessage(
          msg.breakersResetFailed(err instanceof Error ? err.message : String(err)),
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.clearCache', async () => {
      const msg = getMessages().notifications;
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage(msg.daemonNotReady);
        return;
      }
      try {
        await rpc.request(RpcMethods.CACHE_CLEAR, {}, 15_000);
        browseMode.rescanActiveEditors();
        vscode.window.showInformationMessage(msg.cacheCleared);
      } catch (err) {
        vscode.window.showErrorMessage(
          msg.cacheClearFailed(err instanceof Error ? err.message : String(err)),
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.restartDaemon', async () => {
      try {
        await rpc.restart();
        vscode.window.setStatusBarMessage(getMessages().notifications.daemonRestarted, 2500);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        logger.error('extension', `Failed to restart rstrans-daemon: ${msg}`);
        vscode.window.showErrorMessage(getMessages().notifications.daemonStartFailed(msg));
      }
    }),
  );

  // Preload configured API key secrets in parallel to avoid keychain IPC stalls
  const initialSecretKeys = getRawProviders()
    .map((p) => p.apiKeySecret)
    .filter((k): k is string => Boolean(k));
  await secretCache.preload(initialSecretKeys);

  // Start the Rust daemon, push initial config, and run silent connectivity check
  try {
    await rpc.start();
    await syncConfig();
    docSync.resyncAllOpenDocuments();
    browseMode.rescanActiveEditors();
    void providersTreeView.runConnectivityTest({ silent: true });
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    logger.error('extension', `Failed to start rstrans-daemon: ${msg}`);
    vscode.window.showErrorMessage(getMessages().notifications.daemonStartFailed(msg));
  }
}

export async function deactivate(): Promise<void> {
  if (activeRpc) {
    const rpc = activeRpc;
    activeRpc = undefined;
    await rpc.disposeAsync();
  }
}
