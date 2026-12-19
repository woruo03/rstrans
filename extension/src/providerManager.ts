import * as vscode from 'vscode';
import { getRawProviders, updateProviders } from './config';
import {
  addProvider,
  formatProviderDisplayName,
  moveProvider,
  removeProvider,
  toggleProviderEnabled,
} from './helpers';
import type { RpcClient } from './rpcClient';
import { setApiKeyInteractive } from './secrets';
import {
  RpcMethods,
  type ProviderConfig,
  type ProviderTestResponse,
} from './types';

interface ProviderPreset {
  label: string;
  description: string;
  create: () => Promise<ProviderConfig | undefined>;
}

const PRESETS: readonly ProviderPreset[] = [
  {
    label: 'Google2',
    description: 'Google 翻译 v2（免费，无需 API Key）',
    create: async () => ({ id: 'google2', type: 'google2', enabled: true }),
  },
  {
    label: 'Google',
    description: 'Google 翻译标准接口（免费，无需 API Key）',
    create: async () => ({ id: 'google', type: 'google', enabled: true }),
  },
  {
    label: 'Bing',
    description: 'Microsoft Bing 翻译（免费，无需 API Key）',
    create: async () => ({ id: 'bing', type: 'bing', enabled: true }),
  },
  {
    label: 'DeepSeek',
    description: 'DeepSeek API（OpenAI 兼容，使用 SecretStorage 保存 Key）',
    create: async () => {
      const model = await vscode.window.showInputBox({
        prompt: 'DeepSeek 模型名称',
        value: 'deepseek-chat',
        validateInput: (v) => (v.trim().length === 0 ? '不能为空' : null),
      });
      if (!model) {
        return undefined;
      }
      return {
        id: 'deepseek',
        type: 'openaiCompatible',
        enabled: true,
        baseUrl: 'https://api.deepseek.com/v1',
        model: model.trim(),
        apiKeySecret: 'rstrans.deepseek',
      };
    },
  },
  {
    label: 'OpenAI-Compatible',
    description: '自定义 OpenAI 兼容接口（Base URL / 模型 / SecretStorage Key）',
    create: async () => {
      const id = await vscode.window.showInputBox({
        prompt: 'Provider 实例 ID',
        value: 'openai',
        validateInput: (v) => (v.trim().length === 0 ? '不能为空' : null),
      });
      if (!id) {
        return undefined;
      }
      const baseUrl = await vscode.window.showInputBox({
        prompt: 'OpenAI 兼容 Base URL',
        value: 'https://api.openai.com/v1',
        validateInput: (v) => (v.trim().length === 0 ? '不能为空' : null),
      });
      if (!baseUrl) {
        return undefined;
      }
      const model = await vscode.window.showInputBox({
        prompt: '模型名称',
        value: 'gpt-4o-mini',
        validateInput: (v) => (v.trim().length === 0 ? '不能为空' : null),
      });
      if (!model) {
        return undefined;
      }
      const secretName = `rstrans.${id.trim()}`;
      return {
        id: id.trim(),
        type: 'openaiCompatible',
        enabled: true,
        baseUrl: baseUrl.trim(),
        model: model.trim(),
        apiKeySecret: secretName,
      };
    },
  },
];

export async function manageProviders(
  secrets: vscode.SecretStorage,
  rpc: RpcClient,
  syncConfig: () => Promise<void>,
): Promise<void> {
  while (true) {
    const providers = getRawProviders();
    const items: (vscode.QuickPickItem & { action: string; id?: string })[] = providers.map(
      (p, idx) => {
        const displayName = formatProviderDisplayName(p.id, p.type);
        const showRawId = displayName.toLowerCase() !== p.id.toLowerCase();
        const descParts = [
          showRawId ? p.id : undefined,
          p.type !== 'google2' && p.type !== 'google' && p.type !== 'bing' ? p.type : undefined,
          p.model,
          p.baseUrl,
        ].filter((part): part is string => Boolean(part));
        return {
          label: `${idx + 1}. ${p.enabled ? '$(check)' : '$(circle-slash)'} ${displayName}`,
          description: descParts.join(' · '),
          detail: p.apiKeySecret
            ? `SecretStorage: ${p.apiKeySecret}`
            : p.apiKeyEnv
              ? `Env: ${p.apiKeyEnv}`
              : '无需 API Key',
          action: 'edit',
          id: p.id,
        };
      },
    );

    items.push(
      {
        label: '$(add) 添加引擎（预设）',
        description: 'Google2 / Google / Bing / DeepSeek / OpenAI-Compatible',
        action: 'add',
        alwaysShow: true,
      },
      {
        label: '$(plug) 测试所有已启用 Provider 连通性',
        action: 'test',
        alwaysShow: true,
      },
      {
        label: '$(json) 在 settings.json 中编辑 rstrans.providers',
        action: 'openSettings',
        alwaysShow: true,
      },
    );

    const picked = await vscode.window.showQuickPick(items, {
      title: 'RsTrans: 管理翻译 Provider（严格按顺序路由与降级）',
      placeHolder: '选择 Provider 进行调整，或添加新预设',
    });
    if (!picked) {
      return;
    }

    if (picked.action === 'add') {
      const presetPick = await vscode.window.showQuickPick(
        PRESETS.map((p) => ({ label: p.label, description: p.description, preset: p })),
        { title: '选择要添加的 Provider 预设' },
      );
      if (!presetPick) {
        continue;
      }
      const created = await presetPick.preset.create();
      if (!created) {
        continue;
      }
      const updated = addProvider(providers, created);
      await updateProviders(updated);
      const addedEntry = updated[updated.length - 1];
      if (addedEntry.apiKeySecret) {
        const answer = await vscode.window.showInformationMessage(
          `已添加 Provider "${addedEntry.id}"。是否现在设置其 API Key (${addedEntry.apiKeySecret})？`,
          '立即设置',
          '稍后',
        );
        if (answer === '立即设置') {
          await setApiKeyInteractive(secrets, syncConfig, addedEntry.apiKeySecret);
          continue;
        }
      }
      await syncConfig();
      continue;
    }

    if (picked.action === 'test') {
      await testProviders(rpc);
      continue;
    }

    if (picked.action === 'openSettings') {
      await vscode.commands.executeCommand('workbench.action.openSettings', 'rstrans.providers');
      return;
    }

    if (picked.action === 'edit' && picked.id) {
      const target = providers.find((p) => p.id === picked.id);
      if (!target) {
        continue;
      }
      const idx = providers.findIndex((p) => p.id === picked.id);
      const actions: (vscode.QuickPickItem & { op: string })[] = [
        {
          label: target.enabled ? '$(circle-slash) 禁用' : '$(check) 启用',
          op: 'toggle',
        },
      ];
      if (idx > 0) {
        actions.push({ label: '$(arrow-up) 上移（提高优先级）', op: 'up' });
      }
      if (idx < providers.length - 1) {
        actions.push({ label: '$(arrow-down) 下移（降低优先级）', op: 'down' });
      }
      if (target.apiKeySecret) {
        actions.push({
          label: `$(key) 设置 API Key (${target.apiKeySecret})`,
          op: 'setKey',
        });
      }
      actions.push({ label: '$(trash) 移除此 Provider', op: 'remove' });

      const displayName = formatProviderDisplayName(target.id, target.type);
      const opPick = await vscode.window.showQuickPick(actions, {
        title: `管理翻译引擎: ${displayName}${displayName.toLowerCase() !== target.id.toLowerCase() ? ` (${target.id})` : ''}`,
      });
      if (!opPick) {
        continue;
      }

      if (opPick.op === 'toggle') {
        await updateProviders(toggleProviderEnabled(providers, target.id));
        await syncConfig();
      } else if (opPick.op === 'up') {
        await updateProviders(moveProvider(providers, target.id, 'up'));
        await syncConfig();
      } else if (opPick.op === 'down') {
        await updateProviders(moveProvider(providers, target.id, 'down'));
        await syncConfig();
      } else if (opPick.op === 'remove') {
        const next = removeProvider(providers, target.id);
        await updateProviders(next);
        if (next.length === 0) {
          vscode.window.showInformationMessage(
            'RsTrans: 翻译引擎列表已清空；默认将回退为单个 Google2。',
          );
        }
        await syncConfig();
      } else if (opPick.op === 'setKey' && target.apiKeySecret) {
        await setApiKeyInteractive(secrets, syncConfig, target.apiKeySecret);
      }
    }
  }
}

export async function testProviders(rpc: RpcClient): Promise<void> {
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
    return;
  }

  try {
    const res = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: 'RsTrans: 正在测试翻译 Provider 连通性...',
      },
      () => rpc.request<ProviderTestResponse>(RpcMethods.PROVIDER_TEST, {}, 30_000),
    );

    if (res.results.length === 0) {
      vscode.window.showInformationMessage('RsTrans: 当前没有可测试的已启用 Provider。');
      return;
    }

    const items = res.results.map((r) => ({
      label: `${r.ok ? '$(check)' : '$(error)'} ${r.id} (${r.latencyMs}ms)`,
      description: r.ok ? r.sampleTranslation ?? '连接正常' : r.error ?? '请求失败',
    }));

    await vscode.window.showQuickPick(items, {
      title: 'RsTrans: Provider 连通性测试结果',
      placeHolder: '按 Esc 关闭',
    });
  } catch (err) {
    vscode.window.showErrorMessage(
      `RsTrans Provider 测试失败: ${err instanceof Error ? err.message : String(err)}`,
    );
  }
}
