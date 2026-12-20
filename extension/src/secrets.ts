import * as vscode from 'vscode';
import { getRawProviders } from './config';
import { getMessages } from './i18n';

interface SecretPickItem extends vscode.QuickPickItem {
  isCustom?: boolean;
}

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

  const msg = getMessages().secrets;
  const items: SecretPickItem[] = Array.from(referenced).map((name) => ({
    label: name,
    description: msg.referencedDesc,
  }));

  if (items.length === 0 && !allowCustom) {
    return undefined;
  }

  if (allowCustom) {
    items.push({
      label: msg.customSecretLabel,
      description: msg.customSecretDesc,
      alwaysShow: true,
      isCustom: true,
    });
  }

  if (items.length === 1 && allowCustom) {
    return vscode.window.showInputBox({
      prompt: msg.customSecretPrompt,
      value: 'rstrans.deepseek',
      placeHolder: msg.customSecretPlaceholder,
      validateInput: (val) => (val.trim().length === 0 ? msg.emptyNameError : null),
    });
  }

  const picked = await vscode.window.showQuickPick(items, { placeHolder });
  if (!picked) {
    return undefined;
  }
  if (picked.isCustom) {
    return vscode.window.showInputBox({
      prompt: msg.promptSecretName,
      placeHolder: msg.promptSecretPlaceholder,
      validateInput: (val) => (val.trim().length === 0 ? msg.emptyNameError : null),
    });
  }
  return picked.label;
}

export async function setApiKeyInteractive(
  secrets: vscode.SecretStorage,
  onChanged: () => Promise<void>,
  preselectedSecretName?: string,
): Promise<string | undefined> {
  const msg = getMessages().secrets;
  const secretName =
    preselectedSecretName?.trim() || (await pickSecretName(msg.pickSetTitle, true));
  if (!secretName) {
    return undefined;
  }

  const key = await vscode.window.showInputBox({
    prompt: msg.apiKeyPrompt(secretName),
    password: true,
    ignoreFocusOut: true,
    validateInput: (val) => (val.trim().length === 0 ? msg.emptyApiKeyError : null),
  });
  if (!key) {
    return undefined;
  }

  await secrets.store(secretName, key.trim());
  vscode.window.showInformationMessage(msg.saved(secretName));
  await onChanged();
  return secretName;
}

export async function clearApiKeyInteractive(
  secrets: vscode.SecretStorage,
  onChanged: () => Promise<void>,
): Promise<void> {
  const msg = getMessages().secrets;
  const secretName = await pickSecretName(msg.pickClearTitle, true);
  if (!secretName) {
    return;
  }
  await secrets.delete(secretName);
  vscode.window.showInformationMessage(msg.cleared(secretName));
  await onChanged();
}
