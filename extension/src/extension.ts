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
      const hoverOn = getHoverEnabled();
      const browseOn = browseMode.isActiveForActiveEditor();
      const targetCode = getTargetLanguage();
      const targetLabel = getTargetLanguageLabel(targetCode);
      const activeDisplay = statusBar.getActiveProviderDisplay();

      const items: ControlCenterItem[] = [];
      if (statusBar.isAllCooling()) {
        const secs = statusBar.getRemainingCooldownSecs() ?? 0;
        items.push({
          label: `$(debug-restart) 立即重置熔断器（冷却中 ${secs}s）`,
          description: '清除所有冷却状态并重试',
          command: 'rstrans.resetCircuitBreakers',
        });
      }

      items.push(
        { label: '常用开关', kind: vscode.QuickPickItemKind.Separator },
        {
          label: '$(split-vertical) 注释下行对照',
          description: browseOn ? '已开启' : '已关闭',
          detail: 'Alt+Shift+Z',
          command: 'rstrans.toggleBrowse',
        },
        {
          label: '$(comment) 鼠标悬停翻译',
          description: hoverOn ? '已开启' : '已关闭',
          detail: 'Alt+Shift+H',
          command: 'rstrans.toggleHover',
        },
        {
          label: '$(globe) 切换目标语言',
          description: `${targetLabel} (${targetCode})`,
          command: 'rstrans.changeTargetLanguage',
        },
        { label: '翻译引擎', kind: vscode.QuickPickItemKind.Separator },
        {
          label: '$(list-ordered) 管理翻译引擎',
          description: `当前：${activeDisplay}`,
          command: 'rstrans.manageProviders',
        },
        {
          label: '$(plug) 连通性测试',
          command: 'rstrans.testProviders',
        },
        {
          label: '$(debug-restart) 重置熔断冷却',
          command: 'rstrans.resetCircuitBreakers',
        },
        { label: '编辑与预览', kind: vscode.QuickPickItemKind.Separator },
        {
          label: '$(symbol-variable) 翻译为变量名',
          description: 'Alt+Shift+N',
          command: 'rstrans.toVariableName',
        },
        {
          label: '$(open-preview) Markdown 双语预览',
          command: 'rstrans.openMarkdownPreview',
        },
        { label: '维护与设置', kind: vscode.QuickPickItemKind.Separator },
        {
          label: '$(clear-all) 清除翻译缓存',
          command: 'rstrans.clearCache',
        },
        {
          label: '$(sync) 重启守护进程',
          command: 'rstrans.restartDaemon',
        },
        {
          label: '$(gear) 打开 RsTrans 设置',
          command: 'rstrans.openSettings',
        },
      );

      const picked = await vscode.window.showQuickPick(items, {
        title: 'RsTrans 控制中心',
        placeHolder: `${targetLabel} · ${activeDisplay} — 选择操作`,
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
          `RsTrans: 目标语言已切换为 ${getTargetLanguageLabel(target)}`,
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

  // Start the Rust daemon and push initial config
  try {
    await rpc.start();
    await syncConfig();
    docSync.resyncAllOpenDocuments();
    browseMode.rescanActiveEditors();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    logger.error('extension', `Failed to start rstrans-daemon: ${msg}`);
    vscode.window.showErrorMessage(
      `RsTrans 守护进程启动失败: ${msg}。请检查 rstrans-daemon 二进制是否存在。`,
    );
  }
}

export async function deactivate(): Promise<void> {
  if (activeRpc) {
    activeRpc.dispose();
    activeRpc = undefined;
  }
}
