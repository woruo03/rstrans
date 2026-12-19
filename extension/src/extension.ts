import * as vscode from 'vscode';
import { BrowseModeController } from './browseMode';
import {
  getHoverEnabled,
  getLogLevel,
  getWorkspaceRoots,
  readRuntimeConfig,
  updateHoverEnabled,
} from './config';
import { DocSyncManager } from './docSync';
import { replaceFromHover, toVariableName, translateAndReplace } from './editAssist';
import { HoverReplaceStore } from './helpers';
import { RsTransHoverProvider } from './hoverProvider';
import { Logger } from './logger';
import { MarkdownPreviewManager } from './markdownPreview';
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

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const logger = new Logger(getLogLevel());
  const statusBar = new StatusBarController();
  const hoverReplaceStore = new HoverReplaceStore();

  statusBar.setHoverEnabled(getHoverEnabled());

  let docSync!: DocSyncManager;
  let browseMode!: BrowseModeController;
  let markdownPreview!: MarkdownPreviewManager;
  let sidebarView!: SidebarViewProvider;

  const syncConfig = async (): Promise<void> => {
    const config = await readRuntimeConfig(context.secrets);
    logger.setLevel(config.logging.level);
    statusBar.setHoverEnabled(config.hover.enabled);
    const firstEnabled = config.providers.find((p) => p.enabled) ?? config.providers[0];
    if (firstEnabled) {
      statusBar.setPrimaryProviderId(firstEnabled.id);
    }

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
    },
    onConnectionChange: (connected) => {
      statusBar.setDaemonConnected(connected);
    },
    onRestart: async () => {
      await syncConfig();
      docSync?.resyncAllOpenDocuments();
      browseMode?.rescanActiveEditors();
    },
  });
  activeRpc = rpc;

  docSync = new DocSyncManager(rpc, logger);
  browseMode = new BrowseModeController(rpc, docSync, statusBar, logger);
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
    browseMode,
    markdownPreview,
    hoverProvider,
    vscode.languages.registerHoverProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }],
      hoverProvider,
    ),
    vscode.window.registerWebviewViewProvider(SidebarViewProvider.viewId, sidebarView),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (!event.affectsConfiguration('rstrans')) {
        return;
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
    vscode.commands.registerCommand('rstrans.toggleHover', async () => {
      const next = !getHoverEnabled();
      await updateHoverEnabled(next);
      statusBar.setHoverEnabled(next);
      vscode.window.setStatusBarMessage(
        `RsTrans: 悬停翻译已${next ? '开启' : '关闭'}`,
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
    vscode.commands.registerCommand('rstrans.toggleBrowseViewMode', async () => {
      await browseMode.toggleViewMode();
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
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
        return;
      }
      try {
        await rpc.request(RpcMethods.PROVIDER_RESET_BREAKERS, {}, 10_000);
        vscode.window.setStatusBarMessage('RsTrans: 已重置所有 Provider 熔断器。', 2500);
        browseMode.rescanActiveEditors();
      } catch (err) {
        vscode.window.showErrorMessage(
          `RsTrans 重置熔断器失败: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.clearCache', async () => {
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
        return;
      }
      try {
        await rpc.request(RpcMethods.CACHE_CLEAR, {}, 15_000);
        vscode.window.showInformationMessage('RsTrans: 已清除翻译缓存。');
      } catch (err) {
        vscode.window.showErrorMessage(
          `RsTrans 清除缓存失败: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.clearHistory', async () => {
      if (!rpc.isConnected()) {
        vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
        return;
      }
      try {
        await rpc.request(RpcMethods.HISTORY_CLEAR, {}, 10_000);
        await sidebarView.refreshHistory();
        vscode.window.showInformationMessage('RsTrans: 已清空翻译历史。');
      } catch (err) {
        vscode.window.showErrorMessage(
          `RsTrans 清空历史失败: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }),
    vscode.commands.registerCommand('rstrans.restartDaemon', async () => {
      await rpc.restart();
      vscode.window.setStatusBarMessage('RsTrans: 守护进程已重启。', 2500);
    }),
  );

  // Start daemon and send initial config + open documents
  await rpc.start();
  if (rpc.isConnected()) {
    await syncConfig();
    docSync.resyncAllOpenDocuments();
    browseMode.rescanActiveEditors();
  }
}

export async function deactivate(): Promise<void> {
  if (activeRpc) {
    await activeRpc.stopGracefully();
    activeRpc = undefined;
  }
}
