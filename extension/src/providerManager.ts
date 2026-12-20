import * as vscode from 'vscode';
import { getRawProviders, updateProviders } from './config';
import {
  addProvider,
  formatProviderDisplayName,
  moveProvider,
  removeProvider,
  toggleProviderEnabled,
} from './helpers';
import { getMessages, type UiMessages } from './i18n';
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

function getProviderPresets(msg: UiMessages['providerManager']): readonly ProviderPreset[] {
  return [
    {
      label: 'Google',
      description: msg.presetGoogleDesc,
      create: async () => ({ id: 'google', type: 'google', enabled: true }),
    },
    {
      label: 'Google2',
      description: msg.presetGoogle2Desc,
      create: async () => ({
        id: 'google2',
        type: 'google2',
        enabled: true,
        apiKeySecret: 'rstrans.google2',
      }),
    },
    {
      label: 'Bing',
      description: msg.presetBingDesc,
      create: async () => ({ id: 'bing', type: 'bing', enabled: true }),
    },
    {
      label: 'DeepSeek',
      description: msg.presetDeepSeekDesc,
      create: async () => {
        const model = await vscode.window.showInputBox({
          prompt: msg.presetDeepSeekModelPrompt,
          value: 'deepseek-chat',
          validateInput: (v) => (v.trim().length === 0 ? msg.emptyError : null),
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
      description: msg.presetCustomDesc,
      create: async () => {
        const id = await vscode.window.showInputBox({
          prompt: msg.presetCustomIdPrompt,
          value: 'openai',
          validateInput: (v) => (v.trim().length === 0 ? msg.emptyError : null),
        });
        if (!id) {
          return undefined;
        }
        const baseUrl = await vscode.window.showInputBox({
          prompt: msg.presetCustomBaseUrlPrompt,
          value: 'https://api.openai.com/v1',
          validateInput: (v) => (v.trim().length === 0 ? msg.emptyError : null),
        });
        if (!baseUrl) {
          return undefined;
        }
        const model = await vscode.window.showInputBox({
          prompt: msg.presetCustomModelPrompt,
          value: 'gpt-4o-mini',
          validateInput: (v) => (v.trim().length === 0 ? msg.emptyError : null),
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
}

export async function manageProviders(
  secrets: vscode.SecretStorage,
  rpc: RpcClient,
  syncConfig: () => Promise<void>,
): Promise<void> {
  while (true) {
    const msg = getMessages().providerManager;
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
              : msg.noApiKeyNeeded,
          action: 'edit',
          id: p.id,
        };
      },
    );

    items.push(
      {
        label: msg.addPresetLabel,
        description: 'Google2 / Google / Bing / DeepSeek / OpenAI-Compatible',
        action: 'add',
        alwaysShow: true,
      },
      {
        label: msg.testAllLabel,
        action: 'test',
        alwaysShow: true,
      },
      {
        label: msg.editSettingsJsonLabel,
        action: 'openSettings',
        alwaysShow: true,
      },
    );

    const picked = await vscode.window.showQuickPick(items, {
      title: msg.manageTitle,
      placeHolder: msg.managePlaceholder,
    });
    if (!picked) {
      return;
    }

    if (picked.action === 'add') {
      const presets = getProviderPresets(msg);
      const presetPick = await vscode.window.showQuickPick(
        presets.map((p) => ({ label: p.label, description: p.description, preset: p })),
        { title: msg.choosePresetTitle },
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
          msg.promptSetApiKey(addedEntry.id, addedEntry.apiKeySecret),
          msg.setNow,
          msg.later,
        );
        if (answer === msg.setNow) {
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
          label: target.enabled ? msg.disableLabel : msg.enableLabel,
          op: 'toggle',
        },
      ];
      if (idx > 0) {
        actions.push({ label: msg.moveUpLabel, op: 'up' });
      }
      if (idx < providers.length - 1) {
        actions.push({ label: msg.moveDownLabel, op: 'down' });
      }
      if (target.apiKeySecret) {
        actions.push({
          label: msg.setApiKeyLabel(target.apiKeySecret),
          op: 'setKey',
        });
      }
      actions.push({ label: msg.removeLabel, op: 'remove' });

      const displayName = formatProviderDisplayName(target.id, target.type);
      const displayWithId = `${displayName}${displayName.toLowerCase() !== target.id.toLowerCase() ? ` (${target.id})` : ''}`;
      const opPick = await vscode.window.showQuickPick(actions, {
        title: msg.itemTitle(displayWithId),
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
          vscode.window.showInformationMessage(msg.emptyListFallback);
        }
        await syncConfig();
      } else if (opPick.op === 'setKey' && target.apiKeySecret) {
        await setApiKeyInteractive(secrets, syncConfig, target.apiKeySecret);
      }
    }
  }
}

export async function testProviders(rpc: RpcClient): Promise<void> {
  const msg = getMessages().providerManager;
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage(msg.daemonNotReady);
    return;
  }

  try {
    const res = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: msg.testingTitle,
      },
      () => rpc.request<ProviderTestResponse>(RpcMethods.PROVIDER_TEST, {}, 30_000),
    );

    if (res.results.length === 0) {
      vscode.window.showInformationMessage(msg.noEnabledProviders);
      return;
    }

    const items = res.results.map((r) => ({
      label: `${r.ok ? '$(check)' : '$(error)'} ${r.id} (${r.latencyMs}ms)`,
      description: r.ok ? r.sampleTranslation ?? msg.okFallback : r.error ?? msg.failedFallback,
    }));

    await vscode.window.showQuickPick(items, {
      title: msg.testResultTitle,
      placeHolder: msg.escToClose,
    });
  } catch (err) {
    vscode.window.showErrorMessage(
      msg.testFailed(err instanceof Error ? err.message : String(err)),
    );
  }
}
