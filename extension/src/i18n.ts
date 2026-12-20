import * as vscode from 'vscode';
import {
  MESSAGES,
  normalizeUiLanguageSetting,
  resolveUiLocale,
  type UiLanguageSetting,
  type UiLocale,
  type UiMessages,
} from './i18nCore';

export type { UiLanguageSetting, UiLocale, UiMessages };

const SECTION = 'rstrans';

export function getUiLanguageSetting(): UiLanguageSetting {
  const raw = vscode.workspace.getConfiguration(SECTION).get<unknown>('uiLanguage', 'auto');
  return normalizeUiLanguageSetting(raw);
}

export function getUiLocale(): UiLocale {
  return resolveUiLocale(getUiLanguageSetting(), vscode.env.language);
}

export function getMessages(): UiMessages {
  return MESSAGES[getUiLocale()];
}

export function getUiLanguageDisplayLabel(setting?: UiLanguageSetting): string {
  const effective = setting ?? getUiLanguageSetting();
  const locale = resolveUiLocale(effective, vscode.env.language);
  const msg = MESSAGES[locale].uiLangPicker;
  if (effective === 'en') {
    return msg.enLabel;
  }
  if (effective === 'zh-CN') {
    return msg.zhCNLabel;
  }
  return msg.displayAuto(MESSAGES[locale].localeName);
}

export async function updateUiLanguageSetting(value: UiLanguageSetting): Promise<void> {
  await vscode.workspace
    .getConfiguration(SECTION)
    .update('uiLanguage', value, vscode.ConfigurationTarget.Global);
}

export async function selectUiLanguageInteractive(): Promise<UiLanguageSetting | undefined> {
  const current = getUiLanguageSetting();
  const autoResolved = resolveUiLocale('auto', vscode.env.language);
  const msg = getMessages().uiLangPicker;

  const items: Array<vscode.QuickPickItem & { value: UiLanguageSetting }> = [
    {
      value: 'auto',
      label: msg.autoLabel,
      description: msg.autoDesc(MESSAGES[autoResolved].localeName),
      detail: current === 'auto' ? msg.currentDetail : undefined,
    },
    {
      value: 'en',
      label: msg.enLabel,
      description: 'en',
      detail: current === 'en' ? msg.currentDetail : undefined,
    },
    {
      value: 'zh-CN',
      label: msg.zhCNLabel,
      description: 'zh-CN',
      detail: current === 'zh-CN' ? msg.currentDetail : undefined,
    },
  ];

  const currentIdx = items.findIndex((item) => item.value === current);
  if (currentIdx > 0) {
    const [active] = items.splice(currentIdx, 1);
    items.unshift(active);
  }

  const picked = await vscode.window.showQuickPick(items, {
    placeHolder: msg.placeholder,
  });
  return picked?.value;
}
