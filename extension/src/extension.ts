import * as vscode from 'vscode';
import { BrowseModeController } from './browseMode';
import {
  getHoverEnabled,
  getLogLevel,
  getTargetLanguage,
  getTargetLanguageLabel,
  getWorkspaceRoots,
  readRuntimeConfig,
  selectTargetLanguageInteractive,
  updateHoverEnabled,
  updateTargetLanguage,
} from './config';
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
import { manageProviders, testProviders } from './providerManager';
import { RpcClient } from './rpcClient';
import { clearApiKeyInteractive, setApiKeyInteractive } from './secrets';
import { SidebarViewProvider } from './sidebarView';
import { StatusBarController } from './statusBar';
import {
  RpcMethods,
  type ConfigUpdateParams,
  type ConfigUpdateResponse,
} from './types';

let activeRpc: RpcClient | undefined;

interface ControlCenterItem extends vscode.QuickPickItem {
  command?: string;
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const logger = new Logger(getLogLevel());
  const statusBar = new StatusBarController();
  const hoverReplaceStore = new HoverReplaceStore();

  statusBar.setHoverEnabled(getHoverEnabled());
  statusBar.setTargetLanguage(getTargetLanguage());

  let docSync!: DocSyncManager;
  let browseMode!: BrowseModeController;
  let markdownPreview!: MarkdownPreviewManager;
  let sidebarView!: SidebarViewProvider;

  const syncConfig = async (): Promise<void> => {
    const config = await readRuntimeConfig(context.secrets);
    logger.setLevel(config.logging.level);
    statusBar.setHoverEnabled(config.hover.enabled);
    statusBar.setTargetLanguage(config.languages.target);
    const firstEnabled = config.providers.find((p) => p.enabled) ?? config.providers[0];
    if (firstEnabled) {
      statusBar.setPrimaryProviderId(firstEnabled.id);
    }
    sidebarView?.updateStatus({
      providerId: firstEnabled?.id,
      connected: rpc.isConnected(),
      sourceLang: config.languages.source,
      targetLang: config.languages.target,
      secondaryLang: config.languages.secondary,
    });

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
      if (res.activeProviders.length > 0) {
        statusBar.setPrimaryProviderId(res.activeProviders[0]);
        sidebarView?.updateStatus({
          providerId: res.activeProviders[0],
          connected: true,
          sourceLang: config.languages.source,
          targetLang: config.languages.target,
          secondaryLang: config.languages.secondary,
        });
      }
      logger.debug(
        'config',
        `Config synced (activeProviders=${res.activeProviders.join(',')})`,
      );
    } catch (err) {
      logger.warn('config', `Failed to sync config to daemon: ${String(err)}`);
    }
  };

  const rpc = new RpcClient({
    extensionPath: context.extensionPath,
    cacheDir: context.globalStorageUri.fsPath,
    logLevel: getLogLevel(),
    logger,
    onStatus: (status) => {
      statusBar.updateStatus(status);
      browseMode?.handleStatusNotification(status);
      sidebarView?.updateStatus({
        providerId: status.activeProviderId,
        allCooling: status.allCooling,
        connected: rpc.isConnected(),
      });
    },
    onConnectionChange: (connected) => {
      statusBar.setDaemonConnected(connected);
      sidebarView?.updateStatus({ connected });
    },
    onRestart: async () => {
      await syncConfig();
      docSync?.resyncAllOpenDocuments();
      browseMode?.rescanActiveEditors();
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
    statusBar,
    placeholderCodeLens,
    logger,
    context.asAbsolutePath('media/loading.svg'),
    context.workspaceState,
  );
  statusBar.setOnCooldownExpired(() => {
    browseMode.resumePausedAfterCooldown();
  });
  markdownPreview = new MarkdownPreviewManager(rpc, docSync, logger);
  sidebarView = new SidebarViewProvider(rpc, logger);

  const hoverProvider = new RsTransHoverProvider(rpc, docSync, hoverReplaceStore, logger);

  context.subscriptions.push(
    logger,
    statusBar,
    rpc,
    docSync,
    placeholderCodeLens,
    browseMode,
    markdownPreview,
    sidebarView,
    vscode.languages.registerCodeLensProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }],
      placeholderCodeLens,
    ),
    hoverProvider,
    vscode.languages.registerHoverProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }],
      hoverProvider,
    ),
    vscode.window.registerWebviewViewProvider(SidebarViewProvider.viewId, sidebarView, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (!event.affectsConfiguration('rstrans')) {
        return;
      }
      if (event.affectsConfiguration('rstrans.uiLanguage')) {
        statusBar.refresh();
        sidebarView.refreshLocale();
        markdownPreview.refreshLocale();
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
          'rstrans.sidebar',
          'rstrans.logging',
        ];
        if (!daemonSections.some((section) => event.affectsConfiguration(section))) {
          return;
        }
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
      void syncConfig();
    }),
    context.secrets.onDidChange(() => {
      void syncConfig();
    }),
  );

  // Register all commands
  context.subscriptions.push(
    vscode.commands.registerCommand('rstrans.openControlCenter', async () => {
      const msg = getMessages().controlCenter;
      const hoverOn = getHoverEnabled();
      const browseOn = browseMode.isActiveForActiveEditor();
      const targetCode = getTargetLanguage();
      const targetLabel = getTargetLanguageLabel(targetCode);
      const activeDisplay = statusBar.getActiveProviderDisplay();
      const uiLangLabel = getUiLanguageDisplayLabel();

      const items: ControlCenterItem[] = [];
      if (statusBar.isAllCooling()) {
        const secs = statusBar.getRemainingCooldownSecs() ?? 0;
        items.push({
          label: msg.resetBreakersCooling(secs),
          description: msg.resetBreakersCoolingDesc,
          command: 'rstrans.resetCircuitBreakers',
        });
      }

      items.push(
        { label: msg.sectionToggles, kind: vscode.QuickPickItemKind.Separator },
        {
          label: msg.browseLabel,
          description: browseOn ? msg.stateOn : msg.stateOff,
          detail: 'Alt+Shift+Z',
          command: 'rstrans.toggleBrowse',
        },
        {
          label: msg.hoverLabel,
          description: hoverOn ? msg.stateOn : msg.stateOff,
          detail: 'Alt+Shift+H',
          command: 'rstrans.toggleHover',
        },
        {
          label: msg.switchTargetLang,
          description: `${targetLabel} (${targetCode})`,
          command: 'rstrans.changeTargetLanguage',
        },
        {
          label: msg.switchUiLang,
          description: uiLangLabel,
          command: 'rstrans.changeUiLanguage',
        },
        { label: msg.sectionProviders, kind: vscode.QuickPickItemKind.Separator },
        {
          label: msg.manageProviders,
          description: msg.currentPrefix(activeDisplay),
          command: 'rstrans.manageProviders',
        },
        {
          label: msg.testProviders,
          command: 'rstrans.testProviders',
        },
        {
          label: msg.resetBreakers,
          command: 'rstrans.resetCircuitBreakers',
        },
        { label: msg.sectionEditPreview, kind: vscode.QuickPickItemKind.Separator },
        {
          label: msg.toVariableName,
          description: 'Alt+Shift+N',
          command: 'rstrans.toVariableName',
        },
        {
          label: msg.markdownPreview,
          command: 'rstrans.openMarkdownPreview',
        },
        { label: msg.sectionMaintenance, kind: vscode.QuickPickItemKind.Separator },
        {
          label: msg.clearCache,
          command: 'rstrans.clearCache',
        },
        {
          label: msg.restartDaemon,
          command: 'rstrans.restartDaemon',
        },
        {
          label: msg.openSettings,
          command: 'rstrans.openSettings',
        },
      );

      const picked = await vscode.window.showQuickPick(items, {
        title: msg.title,
        placeHolder: msg.placeHolder(targetLabel, activeDisplay),
      });
      if (picked?.command) {
        await vscode.commands.executeCommand(picked.command);
      }
    }),
    vscode.commands.registerCommand('rstrans.changeTargetLanguage', async () => {
      const target = await selectTargetLanguageInteractive();
      if (target) {
        await updateTargetLanguage(target);
        statusBar.setTargetLanguage(target);
        sidebarView.updateStatus({ targetLang: target });
        await syncConfig();
        browseMode.rescanActiveEditors();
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
        statusBar.refresh();
        sidebarView.refreshLocale();
        markdownPreview.refreshLocale();
        vscode.window.setStatusBarMessage(
          getMessages().uiLangPicker.switched(getUiLanguageDisplayLabel(picked)),
          2500,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.toggleHover', async () => {
      const next = !getHoverEnabled();
      await updateHoverEnabled(next);
      statusBar.setHoverEnabled(next);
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
      await vscode.commands.executeCommand('workbench.action.openSettings', 'rstrans');
    }),
    vscode.commands.registerCommand('rstrans.manageProviders', async () => {
      await manageProviders(context.secrets, rpc, syncConfig);
    }),
    vscode.commands.registerCommand('rstrans.testProviders', async () => {
      await testProviders(rpc);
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
        vscode.window.showInformationMessage(msg.cacheCleared);
      } catch (err) {
        vscode.window.showErrorMessage(
          msg.cacheClearFailed(err instanceof Error ? err.message : String(err)),
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.clearHistory', async () => {
      const msg = getMessages().notifications;
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage(msg.daemonNotReady);
        return;
      }
      try {
        await rpc.request(RpcMethods.HISTORY_CLEAR, {}, 10_000);
        await sidebarView.refreshHistory();
        vscode.window.showInformationMessage(msg.historyCleared);
      } catch (err) {
        vscode.window.showErrorMessage(
          msg.historyClearFailed(err instanceof Error ? err.message : String(err)),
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

  // Start the Rust daemon and push initial config
  try {
    await rpc.start();
    await syncConfig();
    docSync.resyncAllOpenDocuments();
    browseMode.rescanActiveEditors();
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
