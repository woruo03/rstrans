import * as vscode from 'vscode';
import { getRawProviders, updateProviders } from './config';
import {
  addProvider,
  formatProviderDisplayName,
  moveProvider,
  providerRequiresApiKey,
  removeProvider,
  resolveProviderHealthState,
  toggleProviderEnabled,
  type ProviderHealthResolution,
} from './helpers';
import { getUiLocale } from './i18n';
import type { Logger } from './logger';
import type { RpcClient } from './rpcClient';
import type { SecretCache } from './secretCache';
import { setApiKeyInteractive } from './secrets';
import {
  RpcMethods,
  type ProviderConfig,
  type ProviderStatus,
  type ProviderTestResponse,
  type ProviderTestResult,
  type StatusNotification,
} from './types';

export interface ProviderTreeItemNode {
  readonly kind: 'provider';
  readonly provider: ProviderConfig;
  readonly index: number;
  readonly total: number;
  readonly hasSecret: boolean;
  readonly hasEnv: boolean;
  readonly needsKey: boolean;
  readonly health: ProviderHealthResolution;
}

export interface ProviderDetailNode {
  readonly kind: 'detail';
  readonly providerId: string;
  readonly key: string;
  readonly label: string;
  readonly description: string;
  readonly icon: vscode.ThemeIcon;
  readonly command?: vscode.Command;
}

export type ProviderTreeNode = ProviderTreeItemNode | ProviderDetailNode;

function isZh(): boolean {
  return getUiLocale() === 'zh-CN';
}

export class ProvidersTreeViewProvider
  implements vscode.TreeDataProvider<ProviderTreeNode>, vscode.Disposable
{
  public static readonly viewId = 'rstrans.providersView';

  private readonly emitter = new vscode.EventEmitter<ProviderTreeNode | undefined>();
  public readonly onDidChangeTreeData = this.emitter.event;

  private lastStatus: StatusNotification | null = null;
  private readonly testResults = new Map<string, ProviderTestResult>();
  private readonly checkingIds = new Set<string>();
  private daemonConnected = false;
  private testingInFlight = false;
  private treeView: vscode.TreeView<ProviderTreeNode> | undefined;

  constructor(
    private readonly rpc: RpcClient,
    private readonly secrets: vscode.SecretStorage,
    private readonly secretCache: SecretCache,
    private readonly logger: Logger,
    private readonly syncConfig: () => Promise<void>,
  ) {}

  setTreeView(view: vscode.TreeView<ProviderTreeNode>): void {
    this.treeView = view;
  }

  private updateViewBadge(nodes: readonly ProviderTreeItemNode[]): void {
    if (!this.treeView) {
      return;
    }
    const enabled = nodes.filter((n) => n.provider.enabled);
    if (!this.daemonConnected || enabled.length === 0) {
      this.treeView.badge = undefined;
      return;
    }
    const hasHealthyOrChecking = enabled.some(
      (n) => n.health.state === 'healthy' || n.health.state === 'checking' || n.health.state === 'untested',
    );
    if (hasHealthyOrChecking) {
      this.treeView.badge = undefined;
      return;
    }
    const problemCount = enabled.filter(
      (n) =>
        n.health.state === 'unconfigured' ||
        n.health.state === 'error' ||
        n.health.state === 'cooling',
    ).length;
    if (problemCount > 0) {
      this.treeView.badge = {
        value: problemCount,
        tooltip: isZh()
          ? `${problemCount} 个已启用引擎不可用或缺少密钥`
          : `${problemCount} enabled provider(s) unavailable or missing API key`,
      };
    } else {
      this.treeView.badge = undefined;
    }
  }

  refresh(): void {
    this.emitter.fire(undefined);
  }

  setDaemonConnected(connected: boolean): void {
    this.daemonConnected = connected;
    if (!connected) {
      this.checkingIds.clear();
    }
    this.refresh();
  }

  updateStatusNotification(status: StatusNotification): void {
    this.lastStatus = status;
    this.refresh();
  }

  clearTestResult(providerId?: string): void {
    if (providerId) {
      this.testResults.delete(providerId);
    } else {
      this.testResults.clear();
    }
    this.refresh();
  }

  private async hasConfiguredSecret(provider: ProviderConfig): Promise<boolean> {
    if (!provider.apiKeySecret) {
      return false;
    }
    const val = await this.secretCache.get(provider.apiKeySecret);
    return Boolean(val?.trim());
  }

  private hasConfiguredEnv(provider: ProviderConfig): boolean {
    const envName = provider.apiKeyEnv?.trim();
    if (!envName) {
      return false;
    }
    return Boolean(process.env[envName]?.trim());
  }

  /**
   * Run connectivity probes against enabled & properly configured providers.
   * Disabled or missing-key providers are skipped without triggering false errors.
   */
  async runConnectivityTest(options: { silent?: boolean } = {}): Promise<void> {
    const silent = options.silent ?? false;
    if (!this.rpc.isConnected()) {
      if (!silent) {
        vscode.window.showWarningMessage(
          isZh() ? 'RsTrans 守护进程尚未就绪。' : 'RsTrans daemon is not ready yet.',
        );
      }
      return;
    }
    if (this.testingInFlight) {
      return;
    }

    const raw = getRawProviders();
    const testableIds: string[] = [];
    for (const p of raw) {
      if (!p.enabled) {
        this.testResults.delete(p.id);
        continue;
      }
      const needsKey =
        providerRequiresApiKey(p.type) &&
        !(await this.hasConfiguredSecret(p)) &&
        !this.hasConfiguredEnv(p);
      if (needsKey) {
        this.testResults.delete(p.id);
        continue;
      }
      testableIds.push(p.id);
    }

    if (testableIds.length === 0) {
      this.refresh();
      if (!silent) {
        vscode.window.showInformationMessage(
          isZh()
            ? '没有可测试的引擎：请先启用引擎或配置所需密钥。'
            : 'No testable providers: enable a provider or configure its API key first.',
        );
      }
      return;
    }

    const testableSet = new Set(testableIds);
    this.testingInFlight = true;
    for (const id of testableIds) {
      this.checkingIds.add(id);
    }
    this.refresh();

    try {
      const resp = await this.rpc.request<ProviderTestResponse>(
        RpcMethods.PROVIDER_TEST,
        {},
        30_000,
      );
      for (const r of resp.results) {
        if (testableSet.has(r.id)) {
          this.testResults.set(r.id, r);
        }
      }
      if (!silent) {
        const tested = resp.results.filter((r) => testableSet.has(r.id));
        const okCount = tested.filter((r) => r.ok).length;
        const summary = isZh()
          ? `连通性测试完成：${okCount}/${tested.length} 个引擎可用`
          : `Connectivity test finished: ${okCount}/${tested.length} providers healthy`;
        vscode.window.setStatusBarMessage(summary, 3500);
      }
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : String(err);
      this.logger.warn('providersTree', `Connectivity test failed: ${errMsg}`);
      if (!silent) {
        vscode.window.showErrorMessage(
          isZh() ? `连通性测试失败：${errMsg}` : `Connectivity test failed: ${errMsg}`,
        );
      }
    } finally {
      this.testingInFlight = false;
      this.checkingIds.clear();
      this.refresh();
    }
  }

  async toggleProvider(nodeOrId: ProviderTreeItemNode | string): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const raw = getRawProviders();
    const updated = toggleProviderEnabled(raw, id);
    await updateProviders(updated);
    this.testResults.delete(id);
    await this.syncConfig();
    this.refresh();
    const target = updated.find((p) => p.id === id);
    if (target?.enabled) {
      void this.runConnectivityTest({ silent: true });
    }
  }

  async moveProviderItem(
    nodeOrId: ProviderTreeItemNode | string,
    direction: 'up' | 'down',
  ): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const updated = moveProvider(getRawProviders(), id, direction);
    await updateProviders(updated);
    await this.syncConfig();
    this.refresh();
  }

  async configureApiKey(nodeOrId: ProviderTreeItemNode | string): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const raw = getRawProviders();
    const target = raw.find((p) => p.id === id);
    if (!target) {
      return;
    }
    let secretName = target.apiKeySecret;
    if (!secretName) {
      secretName = `rstrans.${target.id}`;
      const updated = raw.map((p) => (p.id === id ? { ...p, apiKeySecret: secretName } : p));
      await updateProviders(updated);
    }
    await setApiKeyInteractive(this.secrets, this.syncConfig, secretName);
    this.testResults.delete(id);
    this.refresh();
    void this.runConnectivityTest({ silent: true });
  }

  async editModel(nodeOrId: ProviderTreeItemNode | string): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const raw = getRawProviders();
    const target = raw.find((p) => p.id === id);
    if (!target) {
      return;
    }
    const zh = isZh();
    const model = await vscode.window.showInputBox({
      title: zh ? `编辑 ${target.id} — 模型名称` : `Edit ${target.id} — Model`,
      value: target.model ?? 'gpt-4o-mini',
      prompt: zh ? '输入模型名称（如 deepseek-chat / gpt-4o-mini）' : 'Enter model name',
      validateInput: (v) => (v.trim().length === 0 ? (zh ? '模型名称不能为空' : 'Required') : null),
    });
    if (model === undefined) {
      return;
    }
    const updated = raw.map((p) => (p.id === id ? { ...p, model: model.trim() } : p));
    await updateProviders(updated);
    this.testResults.delete(id);
    await this.syncConfig();
    this.refresh();
    void this.runConnectivityTest({ silent: true });
  }

  async editBaseUrl(nodeOrId: ProviderTreeItemNode | string): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const raw = getRawProviders();
    const target = raw.find((p) => p.id === id);
    if (!target) {
      return;
    }
    const zh = isZh();
    const isCustom = target.type === 'openaiCompatible';
    const baseUrl = await vscode.window.showInputBox({
      title: zh ? `编辑 ${target.id} — Base URL / 端点` : `Edit ${target.id} — Base URL / Endpoint`,
      value: target.baseUrl ?? (isCustom ? 'https://api.openai.com/v1' : ''),
      prompt: isCustom
        ? zh
          ? 'OpenAI 兼容接口地址'
          : 'OpenAI-compatible base URL'
        : zh
          ? '自定义端点或镜像地址（留空恢复官方默认）'
          : 'Custom endpoint / mirror (leave empty for official default)',
      validateInput: isCustom
        ? (v) => (v.trim().length === 0 ? (zh ? 'Base URL 不能为空' : 'Required') : null)
        : undefined,
    });
    if (baseUrl === undefined) {
      return;
    }
    const trimmed = baseUrl.trim();
    const updated = raw.map((p) =>
      p.id === id ? { ...p, baseUrl: trimmed.length > 0 ? trimmed : undefined } : p,
    );
    await updateProviders(updated);
    this.testResults.delete(id);
    await this.syncConfig();
    this.refresh();
    void this.runConnectivityTest({ silent: true });
  }

  async removeProviderItem(nodeOrId: ProviderTreeItemNode | string): Promise<void> {
    const id = typeof nodeOrId === 'string' ? nodeOrId : nodeOrId.provider.id;
    const zh = isZh();
    const confirmLabel = zh ? '删除' : 'Remove';
    const picked = await vscode.window.showWarningMessage(
      zh ? `确定移除翻译引擎 "${id}" 吗？` : `Remove translation provider "${id}"?`,
      { modal: true },
      confirmLabel,
    );
    if (picked !== confirmLabel) {
      return;
    }
    const updated = removeProvider(getRawProviders(), id);
    await updateProviders(updated);
    this.testResults.delete(id);
    await this.syncConfig();
    this.refresh();
  }

  async addProviderInteractive(): Promise<void> {
    const zh = isZh();
    const presets: { label: string; description: string; id: string }[] = [
      {
        label: 'Google',
        description: zh ? '免费内置，无需密钥' : 'Free built-in, no API key required',
        id: 'google',
      },
      {
        label: 'Bing',
        description: zh ? '微软免费翻译，无需密钥' : 'Microsoft free endpoint, no API key',
        id: 'bing',
      },
      {
        label: 'Google2',
        description: zh ? 'Google Translate API（需配置密钥）' : 'Google Translate API (API key required)',
        id: 'google2',
      },
      {
        label: 'DeepSeek',
        description: zh ? 'DeepSeek Chat（OpenAI 兼容，需密钥）' : 'DeepSeek Chat (API key required)',
        id: 'deepseek',
      },
      {
        label: 'OpenAI-Compatible',
        description: zh ? '自定义 LLM 接口（需密钥）' : 'Custom OpenAI-compatible endpoint',
        id: 'custom',
      },
    ];

    const pick = await vscode.window.showQuickPick(presets, {
      title: zh ? '添加翻译引擎' : 'Add Translation Provider',
      placeHolder: zh ? '选择预设引擎类型' : 'Choose a provider preset',
    });
    if (!pick) {
      return;
    }

    let created: ProviderConfig | undefined;
    if (pick.id === 'google') {
      created = { id: 'google', type: 'google', enabled: true };
    } else if (pick.id === 'bing') {
      created = { id: 'bing', type: 'bing', enabled: true };
    } else if (pick.id === 'google2') {
      created = { id: 'google2', type: 'google2', enabled: true, apiKeySecret: 'rstrans.google2' };
    } else if (pick.id === 'deepseek') {
      const model = await vscode.window.showInputBox({
        prompt: zh ? 'DeepSeek 模型名' : 'DeepSeek model name',
        value: 'deepseek-chat',
        validateInput: (v) => (v.trim().length === 0 ? (zh ? '不能为空' : 'Required') : null),
      });
      if (!model) {
        return;
      }
      created = {
        id: 'deepseek',
        type: 'openaiCompatible',
        enabled: true,
        baseUrl: 'https://api.deepseek.com/v1',
        model: model.trim(),
        apiKeySecret: 'rstrans.deepseek',
      };
    } else {
      const id = await vscode.window.showInputBox({
        prompt: zh ? '自定义引擎 ID（如 openai / siliconflow）' : 'Provider ID',
        value: 'openai',
        validateInput: (v) => (v.trim().length === 0 ? (zh ? '不能为空' : 'Required') : null),
      });
      if (!id) {
        return;
      }
      const baseUrl = await vscode.window.showInputBox({
        prompt: zh ? 'API Base URL' : 'API Base URL',
        value: 'https://api.openai.com/v1',
        validateInput: (v) => (v.trim().length === 0 ? (zh ? '不能为空' : 'Required') : null),
      });
      if (!baseUrl) {
        return;
      }
      const model = await vscode.window.showInputBox({
        prompt: zh ? '模型名称' : 'Model name',
        value: 'gpt-4o-mini',
        validateInput: (v) => (v.trim().length === 0 ? (zh ? '不能为空' : 'Required') : null),
      });
      if (!model) {
        return;
      }
      created = {
        id: id.trim(),
        type: 'openaiCompatible',
        enabled: true,
        baseUrl: baseUrl.trim(),
        model: model.trim(),
        apiKeySecret: `rstrans.${id.trim()}`,
      };
    }

    const updated = addProvider(getRawProviders(), created);
    await updateProviders(updated);
    const added = updated[updated.length - 1];
    if (added.apiKeySecret) {
      const setNow = zh ? '立即配置密钥' : 'Set API Key Now';
      const later = zh ? '稍后' : 'Later';
      const ans = await vscode.window.showInformationMessage(
        zh
          ? `已添加 "${added.id}"，是否立即配置密钥？`
          : `Added "${added.id}". Configure its API key now?`,
        setNow,
        later,
      );
      if (ans === setNow) {
        await setApiKeyInteractive(this.secrets, this.syncConfig, added.apiKeySecret);
      } else {
        await this.syncConfig();
      }
    } else {
      await this.syncConfig();
    }
    this.refresh();
    void this.runConnectivityTest({ silent: true });
  }

  getTreeItem(element: ProviderTreeNode): vscode.TreeItem {
    if (element.kind === 'detail') {
      const item = new vscode.TreeItem(element.label, vscode.TreeItemCollapsibleState.None);
      item.id = `detail:${element.providerId}:${element.key}`;
      item.description = element.description;
      item.iconPath = element.icon;
      item.command = element.command;
      item.tooltip = `${element.label}: ${element.description}`;
      return item;
    }

    const { provider, index, total, needsKey, health } = element;
    const zh = isZh();
    const displayName = formatProviderDisplayName(provider.id, provider.type);
    const item = new vscode.TreeItem(
      `#${index + 1} ${displayName}`,
      vscode.TreeItemCollapsibleState.Collapsed,
    );
    item.id = `provider:${provider.id}`;

    // Semantic icon + status description
    switch (health.state) {
      case 'disabled':
        item.iconPath = new vscode.ThemeIcon(
          'circle-slash',
          new vscode.ThemeColor('disabledForeground'),
        );
        item.description = zh ? '已禁用' : 'Disabled';
        break;
      case 'unconfigured':
        item.iconPath = new vscode.ThemeIcon(
          'warning',
          new vscode.ThemeColor('problemsWarningIcon.foreground'),
        );
        item.description = zh ? '需配置密钥' : 'API Key Needed';
        break;
      case 'checking':
        item.iconPath = new vscode.ThemeIcon('sync~spin');
        item.description = zh ? '检测中…' : 'Checking…';
        break;
      case 'cooling':
        item.iconPath = new vscode.ThemeIcon(
          'clock',
          new vscode.ThemeColor('problemsWarningIcon.foreground'),
        );
        item.description = health.retryAfterSecs
          ? zh
            ? `冷却中 ${health.retryAfterSecs}s`
            : `Cooling ${health.retryAfterSecs}s`
          : zh
            ? '冷却中'
            : 'Cooling';
        break;
      case 'error':
        item.iconPath = new vscode.ThemeIcon(
          'error',
          new vscode.ThemeColor('testing.iconFailed'),
        );
        item.description = zh ? '不可用' : 'Unavailable';
        break;
      case 'healthy':
        item.iconPath = new vscode.ThemeIcon(
          'pass-filled',
          new vscode.ThemeColor('testing.iconPassed'),
        );
        item.description =
          typeof health.latencyMs === 'number'
            ? zh
              ? `正常 · ${health.latencyMs}ms`
              : `OK · ${health.latencyMs}ms`
            : zh
              ? '正常'
              : 'OK';
        break;
      case 'untested':
      default:
        item.iconPath = new vscode.ThemeIcon(
          'circle-outline',
          new vscode.ThemeColor('descriptionForeground'),
        );
        item.description = zh ? '待检测' : 'Pending';
        break;
    }

    const flags = ['provider'];
    flags.push(provider.enabled ? 'enabled' : 'disabled');
    if (providerRequiresApiKey(provider.type) || provider.apiKeySecret) {
      flags.push('keyable');
    }
    if (needsKey) {
      flags.push('needsKey');
    }
    if (index > 0) {
      flags.push('canUp');
    }
    if (index < total - 1) {
      flags.push('canDown');
    }
    item.contextValue = flags.join('.');

    const tipLines = [
      `**${displayName}** (\`${provider.type}\`)`,
      `${zh ? '状态' : 'Status'}: ${item.description}`,
    ];
    if (provider.model) {
      tipLines.push(`${zh ? '模型' : 'Model'}: \`${provider.model}\``);
    }
    if (provider.baseUrl) {
      tipLines.push(`URL: \`${provider.baseUrl}\``);
    }
    if (health.error) {
      tipLines.push(`${zh ? '错误' : 'Error'}: ${health.error}`);
    }
    item.tooltip = new vscode.MarkdownString(tipLines.join('\n\n'));
    return item;
  }

  async getChildren(element?: ProviderTreeNode): Promise<ProviderTreeNode[]> {
    if (!element) {
      const raw = getRawProviders();
      const statusMap = new Map<string, ProviderStatus>();
      for (const s of this.lastStatus?.providers ?? []) {
        statusMap.set(s.id, s);
      }

      const nodes = await Promise.all(
        raw.map(async (provider, index): Promise<ProviderTreeItemNode> => {
          const hasSecret = await this.hasConfiguredSecret(provider);
          const hasEnv = this.hasConfiguredEnv(provider);
          const needsKey = providerRequiresApiKey(provider.type) && !hasSecret && !hasEnv;
          const health = resolveProviderHealthState({
            enabled: provider.enabled,
            needsKey,
            isChecking: this.checkingIds.has(provider.id),
            daemonConnected: this.daemonConnected,
            runtime: statusMap.get(provider.id),
            testResult: this.testResults.get(provider.id),
          });
          return {
            kind: 'provider',
            provider,
            index,
            total: raw.length,
            hasSecret,
            hasEnv,
            needsKey,
            health,
          };
        }),
      );
      this.updateViewBadge(nodes);
      return nodes;
    }

    if (element.kind === 'detail') {
      return [];
    }

    const zh = isZh();
    const { provider, hasSecret, hasEnv, needsKey, health } = element;
    const details: ProviderDetailNode[] = [
      {
        kind: 'detail',
        providerId: provider.id,
        key: 'type',
        label: zh ? '类型' : 'Type',
        description: provider.type,
        icon: new vscode.ThemeIcon('symbol-interface'),
      },
    ];

    if (providerRequiresApiKey(provider.type) || provider.apiKeySecret || provider.apiKeyEnv) {
      const keyDesc = hasSecret
        ? zh
          ? '已保存 (SecretStorage)'
          : 'Saved (SecretStorage)'
        : hasEnv
          ? `${zh ? '环境变量' : 'Env'}: ${provider.apiKeyEnv}`
          : zh
            ? '未配置（点击配置）'
            : 'Missing (Click to set)';
      details.push({
        kind: 'detail',
        providerId: provider.id,
        key: 'apiKey',
        label: zh ? '密钥' : 'API Key',
        description: keyDesc,
        icon: needsKey
          ? new vscode.ThemeIcon('key', new vscode.ThemeColor('problemsWarningIcon.foreground'))
          : new vscode.ThemeIcon('key', new vscode.ThemeColor('testing.iconPassed')),
        command: {
          command: 'rstrans.providers.configureKey',
          title: zh ? '配置密钥' : 'Configure API Key',
          arguments: [provider.id],
        },
      });
    } else {
      details.push({
        kind: 'detail',
        providerId: provider.id,
        key: 'apiKey',
        label: zh ? '密钥' : 'API Key',
        description: zh ? '无需密钥' : 'Not required',
        icon: new vscode.ThemeIcon('unlock'),
      });
    }

    if (provider.type === 'openaiCompatible' || provider.model) {
      details.push({
        kind: 'detail',
        providerId: provider.id,
        key: 'model',
        label: zh ? '模型' : 'Model',
        description: provider.model || (zh ? '未设置（点击编辑）' : 'Unset (Click to edit)'),
        icon: new vscode.ThemeIcon('hubot'),
        command: {
          command: 'rstrans.providers.editModel',
          title: zh ? '编辑模型' : 'Edit Model',
          arguments: [provider.id],
        },
      });
    }

    details.push({
      kind: 'detail',
      providerId: provider.id,
      key: 'baseUrl',
      label: provider.type === 'openaiCompatible' ? 'Base URL' : zh ? '端点' : 'Endpoint',
      description:
        provider.baseUrl || (zh ? '官方默认（点击自定义）' : 'Default (Click to customize)'),
      icon: new vscode.ThemeIcon('link'),
      command: {
        command: 'rstrans.providers.editBaseUrl',
        title: zh ? '编辑端点' : 'Edit Endpoint',
        arguments: [provider.id],
      },
    });

    if (health.error) {
      details.push({
        kind: 'detail',
        providerId: provider.id,
        key: 'error',
        label: zh ? '最近错误' : 'Last Error',
        description: health.error,
        icon: new vscode.ThemeIcon('error', new vscode.ThemeColor('testing.iconFailed')),
      });
    }

    return details;
  }

  dispose(): void {
    this.emitter.dispose();
  }
}
