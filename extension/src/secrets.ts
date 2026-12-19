import * as vscode from 'vscode';
import { getRawProviders } from './config';

async function pickSecretName(
  placeHolder: string,
  allowCustom: boolean,
): Promise<string | undefined> {
  const providers = getRawProviders();
  const referenced = new Set<string>();
  for (const p of providers) {
    if (p.apiKeySecret) {
      referenced.add(p.apiKeySecret);
    }
  }

  const items: vscode.QuickPickItem[] = Array.from(referenced).map((name) => ({
    label: name,
    description: '当前 rstrans.providers 已引用',
  }));

  if (items.length === 0 && !allowCustom) {
    return undefined;
  }

  if (allowCustom) {
    items.push({
      label: '$(add) 输入自定义 Secret 名称...',
      description: '例如 rstrans.deepseek 或 rstrans.openai',
      alwaysShow: true,
    });
  }

  if (items.length === 1 && allowCustom) {
    return vscode.window.showInputBox({
      prompt: '请输入要保存的 Secret 名称（对应 provider.apiKeySecret）',
      value: 'rstrans.deepseek',
      placeHolder: '例如 rstrans.deepseek',
      validateInput: (val) => (val.trim().length === 0 ? '名称不能为空' : null),
    });
  }

  const picked = await vscode.window.showQuickPick(items, { placeHolder });
  if (!picked) {
    return undefined;
  }
  if (picked.label.startsWith('$(add)')) {
    return vscode.window.showInputBox({
      prompt: '请输入 Secret 名称（对应 provider.apiKeySecret）',
      placeHolder: '例如 rstrans.openai',
      validateInput: (val) => (val.trim().length === 0 ? '名称不能为空' : null),
    });
  }
  return picked.label;
}

export async function setApiKeyInteractive(
  secrets: vscode.SecretStorage,
  onChanged: () => Promise<void>,
  preselectedSecretName?: string,
): Promise<string | undefined> {
  const secretName =
    preselectedSecretName?.trim() ||
    (await pickSecretName('选择要设置 API Key 的 Secret 名称', true));
  if (!secretName) {
    return undefined;
  }

  const key = await vscode.window.showInputBox({
    prompt: `为 "${secretName}" 输入 API Key（将加密存储在 VS Code SecretStorage）`,
    password: true,
    ignoreFocusOut: true,
    validateInput: (val) => (val.trim().length === 0 ? 'API Key 不能为空' : null),
  });
  if (!key) {
    return undefined;
  }

  await secrets.store(secretName, key.trim());
  vscode.window.showInformationMessage(`RsTrans: 已安全保存 API Key (${secretName})。`);
  await onChanged();
  return secretName;
}

export async function clearApiKeyInteractive(
  secrets: vscode.SecretStorage,
  onChanged: () => Promise<void>,
): Promise<void> {
  const secretName = await pickSecretName('选择要清除的 API Key Secret 名称', true);
  if (!secretName) {
    return;
  }
  await secrets.delete(secretName);
  vscode.window.showInformationMessage(`RsTrans: 已清除 API Key (${secretName})。`);
  await onChanged();
}
