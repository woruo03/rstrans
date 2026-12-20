import * as vscode from 'vscode';
import {
  getBrowseDisplayMode,
  getGlossaryEnabled,
  getHoverContentMode,
  getHoverTranslateComments,
  getHoverTranslateDiagnostics,
  getHoverTranslateStrings,
  getMarkdownDefaultViewMode,
  getMergeAdjacentLineComments,
  getNetworkProxy,
  getSecondaryLanguage,
  getSkipIfTargetLang,
  getTargetLanguageLabel,
  updateBrowseDisplayMode,
  updateGlossaryEnabled,
  updateHoverContentMode,
  updateHoverTranslateComments,
  updateHoverTranslateDiagnostics,
  updateHoverTranslateStrings,
  updateMarkdownDefaultViewMode,
  updateMergeAdjacentLineComments,
  updateNetworkProxy,
  updateSecondaryLanguage,
  updateSkipIfTargetLang,
} from './config';
import {
  cycleBrowseDisplayMode,
  cycleHoverDisplayMode,
  cycleMarkdownViewMode,
  cycleUiLanguageSetting,
  normalizeBrowseDisplayMode,
  normalizeHoverDisplayMode,
} from './helpers';
import {
  getUiLanguageDisplayLabel,
  getUiLanguageSetting,
  getUiLocale,
  updateUiLanguageSetting,
} from './i18n';
import { SUPPORTED_LANGUAGES } from './i18nCore';
import type { BrowseDisplayMode, HoverDisplayMode, MarkdownViewMode } from './types';

export type SettingGroupId = 'core' | 'hoverScope' | 'preferences';

export interface SettingGroupNode {
  readonly kind: 'group';
  readonly id: SettingGroupId;
  readonly label: string;
  readonly description?: string;
  readonly icon: vscode.ThemeIcon;
  readonly collapsibleState: vscode.TreeItemCollapsibleState;
}

export interface SettingLeafNode {
  readonly kind: 'setting';
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly tooltip: string;
  readonly icon: vscode.ThemeIcon;
  readonly command: vscode.Command;
}

export type SettingTreeNode = SettingGroupNode | SettingLeafNode;

function isZh(): boolean {
  return getUiLocale() === 'zh-CN';
}

function toggleIcon(enabled: boolean): vscode.ThemeIcon {
  return enabled
    ? new vscode.ThemeIcon('pass-filled', new vscode.ThemeColor('testing.iconPassed'))
    : new vscode.ThemeIcon('circle-outline', new vscode.ThemeColor('disabledForeground'));
}

function formatBrowseModeLabel(mode: BrowseDisplayMode, zh: boolean): string {
  switch (mode) {
    case 'belowLine':
      return zh ? '正下方（对齐）' : 'Below Line (Aligned)';
    case 'belowLineRaw':
      return zh ? '正下方（原生）' : 'Below Line (Native)';
    case 'inlineEnd':
      return zh ? '行尾内联' : 'Inline End';
  }
}

function formatHoverModeLabel(mode: HoverDisplayMode, zh: boolean): string {
  switch (mode) {
    case 'replace':
      return zh ? '仅译文' : 'Translation Only';
    case 'appendBelow':
      return zh ? '原文 + 下方译文' : 'Original + Translation Below';
    case 'prependAbove':
      return zh ? '原文 + 上方译文' : 'Translation Above + Original';
  }
}

function formatMarkdownModeLabel(mode: MarkdownViewMode, zh: boolean): string {
  switch (mode) {
    case 'bilingual':
      return zh ? '双语对照' : 'Bilingual';
    case 'replace':
      return zh ? '仅译文' : 'Translation Only';
  }
}

export class SettingsTreeViewProvider
  implements vscode.TreeDataProvider<SettingTreeNode>, vscode.Disposable
{
  public static readonly viewId = 'rstrans.settingsView';

  private readonly emitter = new vscode.EventEmitter<SettingTreeNode | undefined>();
  public readonly onDidChangeTreeData = this.emitter.event;

  refresh(): void {
    this.emitter.fire(undefined);
  }

  async toggleSkipTargetLang(): Promise<void> {
    await updateSkipIfTargetLang(!getSkipIfTargetLang());
  }

  async toggleMergeComments(): Promise<void> {
    await updateMergeAdjacentLineComments(!getMergeAdjacentLineComments());
  }

  async toggleHoverComments(): Promise<void> {
    await updateHoverTranslateComments(!getHoverTranslateComments());
  }

  async toggleHoverStrings(): Promise<void> {
    await updateHoverTranslateStrings(!getHoverTranslateStrings());
  }

  async toggleHoverDiagnostics(): Promise<void> {
    await updateHoverTranslateDiagnostics(!getHoverTranslateDiagnostics());
  }

  async toggleGlossary(): Promise<void> {
    await updateGlossaryEnabled(!getGlossaryEnabled());
  }

  async editProxy(): Promise<void> {
    const zh = isZh();
    const current = getNetworkProxy();
    const value = await vscode.window.showInputBox({
      title: zh ? '网络代理设置' : 'Network Proxy',
      value: current,
      prompt: zh
        ? '输入 HTTP / SOCKS5 代理地址（如 http://127.0.0.1:7890），留空关闭代理'
        : 'Enter HTTP / SOCKS5 proxy URL (leave empty to disable)',
    });
    if (value === undefined) {
      return;
    }
    await updateNetworkProxy(value);
  }

  async pickSecondaryLanguage(): Promise<void> {
    const zh = isZh();
    const current = getSecondaryLanguage();
    const items = SUPPORTED_LANGUAGES.map((l) => ({
      label: l.label,
      description: l.code,
      detail: l.code === current ? (zh ? '当前' : 'Current') : undefined,
    }));
    const picked = await vscode.window.showQuickPick(items, {
      title: zh ? '选择副目标语言（双向翻译替换用）' : 'Select Secondary Language',
      placeHolder: zh ? '选择目标语言' : 'Choose a language',
    });
    if (picked?.description) {
      await updateSecondaryLanguage(picked.description);
    }
  }

  async cycleBrowseDisplayMode(): Promise<void> {
    const next = cycleBrowseDisplayMode(getBrowseDisplayMode());
    await updateBrowseDisplayMode(next);
  }

  async cycleHoverContentMode(): Promise<void> {
    const next = cycleHoverDisplayMode(getHoverContentMode());
    await updateHoverContentMode(next);
  }

  async cycleMarkdownViewMode(): Promise<void> {
    const next = cycleMarkdownViewMode(getMarkdownDefaultViewMode());
    await updateMarkdownDefaultViewMode(next);
  }

  async cycleUiLanguage(): Promise<void> {
    const next = cycleUiLanguageSetting(getUiLanguageSetting());
    await updateUiLanguageSetting(next);
  }

  getTreeItem(element: SettingTreeNode): vscode.TreeItem {
    if (element.kind === 'group') {
      const item = new vscode.TreeItem(element.label, element.collapsibleState);
      item.id = `group:${element.id}`;
      item.description = element.description;
      item.iconPath = element.icon;
      return item;
    }

    const item = new vscode.TreeItem(element.label, vscode.TreeItemCollapsibleState.None);
    item.id = `setting:${element.id}`;
    item.description = element.description;
    item.tooltip = element.tooltip;
    item.iconPath = element.icon;
    item.command = element.command;
    return item;
  }

  getChildren(element?: SettingTreeNode): SettingTreeNode[] {
    const zh = isZh();
    const cfg = vscode.workspace.getConfiguration('rstrans');

    if (!element) {
      const hoverOn = cfg.get<boolean>('hover.enabled', false);
      const hoverDiagOn = cfg.get<boolean>('hover.translateDiagnostics', true);
      const hoverCommentsOn = cfg.get<boolean>('hover.translateComments', true);
      const hoverStringsOn = cfg.get<boolean>('hover.translateStrings', true);
      const activeScopeCount =
        Number(hoverDiagOn) + Number(hoverCommentsOn) + Number(hoverStringsOn);

      const scopeSummary = hoverOn
        ? zh
          ? `${activeScopeCount}/3 已开启`
          : `${activeScopeCount}/3 on`
        : zh
          ? '悬停已关闭'
          : 'Hover off';

      return [
        {
          kind: 'group',
          id: 'core',
          label: zh ? '核心开关' : 'Core Toggles',
          icon: new vscode.ThemeIcon('settings'),
          collapsibleState: vscode.TreeItemCollapsibleState.Expanded,
        },
        {
          kind: 'group',
          id: 'hoverScope',
          label: zh ? '悬停范围' : 'Hover Scope',
          description: scopeSummary,
          icon: new vscode.ThemeIcon('comment-discussion'),
          collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
        },
        {
          kind: 'group',
          id: 'preferences',
          label: zh ? '语言与偏好' : 'Language & Display',
          icon: new vscode.ThemeIcon('sliders'),
          collapsibleState: vscode.TreeItemCollapsibleState.Expanded,
        },
      ];
    }

    if (element.kind === 'setting') {
      return [];
    }

    const onText = zh ? '已开启' : 'On';
    const offText = zh ? '已关闭' : 'Off';

    if (element.id === 'core') {
      const browseOn = cfg.get<boolean>('browse.enabled', false);
      const hoverOn = cfg.get<boolean>('hover.enabled', false);
      const skipOn = cfg.get<boolean>('languages.skipIfTargetLang', true);
      const mergeOn = cfg.get<boolean>('extract.mergeAdjacentLineComments', true);
      const glossaryOn = cfg.get<boolean>('glossary.enabled', true);

      return [
        {
          kind: 'setting',
          id: 'browse',
          label: zh ? '全局下行对照' : 'Global Below-Line',
          description: browseOn ? onText : offText,
          tooltip: zh
            ? '切换文件自动生效，无需逐个开启（Alt+Shift+Z）'
            : 'Stays active across all files (Alt+Shift+Z)',
          icon: toggleIcon(browseOn),
          command: {
            command: 'rstrans.toggleBrowse',
            title: zh ? '切换全局下行对照' : 'Toggle Global Below-Line',
          },
        },
        {
          kind: 'setting',
          id: 'hover',
          label: zh ? '鼠标悬停翻译' : 'Hover Translation',
          description: hoverOn ? onText : offText,
          tooltip: zh
            ? '悬停翻译注释、字符串与报错（Alt+Shift+H）'
            : 'Translate comments, strings & diagnostics on hover (Alt+Shift+H)',
          icon: toggleIcon(hoverOn),
          command: {
            command: 'rstrans.toggleHover',
            title: zh ? '切换鼠标悬停翻译' : 'Toggle Hover Translation',
          },
        },
        {
          kind: 'setting',
          id: 'skipIfTargetLang',
          label: zh ? '跳过目标语言' : 'Skip Target Language',
          description: skipOn ? onText : offText,
          tooltip: zh
            ? '源文本已属于目标语言时自动跳过翻译'
            : 'Automatically skip text already in the target language',
          icon: toggleIcon(skipOn),
          command: {
            command: 'rstrans.settings.toggleSkipTargetLang',
            title: zh ? '切换跳过目标语言' : 'Toggle Skip Target Language',
          },
        },
        {
          kind: 'setting',
          id: 'mergeComments',
          label: zh ? '合并相邻行注释' : 'Merge Line Comments',
          description: mergeOn ? onText : offText,
          tooltip: zh
            ? '将连续单行注释合并为逻辑块整体翻译'
            : 'Merge adjacent single-line comments into one block',
          icon: toggleIcon(mergeOn),
          command: {
            command: 'rstrans.settings.toggleMergeComments',
            title: zh ? '切换合并相邻行注释' : 'Toggle Merge Line Comments',
          },
        },
        {
          kind: 'setting',
          id: 'glossary',
          label: zh ? '术语表保护' : 'Glossary Protection',
          description: glossaryOn ? onText : offText,
          tooltip: zh
            ? '启用内置技术词库与自定义术语保护'
            : 'Enable built-in tech terms and custom glossary',
          icon: toggleIcon(glossaryOn),
          command: {
            command: 'rstrans.settings.toggleGlossary',
            title: zh ? '切换术语表保护' : 'Toggle Glossary Protection',
          },
        },
      ];
    }

    if (element.id === 'hoverScope') {
      const hoverDiagOn = cfg.get<boolean>('hover.translateDiagnostics', true);
      const hoverCommentsOn = cfg.get<boolean>('hover.translateComments', true);
      const hoverStringsOn = cfg.get<boolean>('hover.translateStrings', true);

      return [
        {
          kind: 'setting',
          id: 'hoverDiagnostics',
          label: zh ? '悬停翻译报错诊断' : 'Hover Diagnostics',
          description: hoverDiagOn ? onText : offText,
          tooltip: zh
            ? '悬停时自动翻译编译器/LSP 报错与警告信息'
            : 'Translate compiler / LSP diagnostic errors on hover',
          icon: toggleIcon(hoverDiagOn),
          command: {
            command: 'rstrans.settings.toggleHoverDiagnostics',
            title: zh ? '切换悬停翻译报错诊断' : 'Toggle Hover Diagnostics',
          },
        },
        {
          kind: 'setting',
          id: 'hoverComments',
          label: zh ? '悬停翻译代码注释' : 'Hover Comments',
          description: hoverCommentsOn ? onText : offText,
          tooltip: zh ? '悬停在代码注释上时触发翻译' : 'Translate code comments on hover',
          icon: toggleIcon(hoverCommentsOn),
          command: {
            command: 'rstrans.settings.toggleHoverComments',
            title: zh ? '切换悬停翻译代码注释' : 'Toggle Hover Comments',
          },
        },
        {
          kind: 'setting',
          id: 'hoverStrings',
          label: zh ? '悬停翻译字符串' : 'Hover Strings',
          description: hoverStringsOn ? onText : offText,
          tooltip: zh ? '悬停在字符串字面量上时触发翻译' : 'Translate string literals on hover',
          icon: toggleIcon(hoverStringsOn),
          command: {
            command: 'rstrans.settings.toggleHoverStrings',
            title: zh ? '切换悬停翻译字符串' : 'Toggle Hover Strings',
          },
        },
      ];
    }

    // preferences group
    const targetLang = cfg.get<string>('languages.target', 'en');
    const secondaryLang = cfg.get<string>('languages.secondary', 'zh-CN');
    const browseMode = normalizeBrowseDisplayMode(
      cfg.get<unknown>('browse.displayMode', 'belowLine'),
    );
    const hoverMode = normalizeHoverDisplayMode(cfg.get<unknown>('hover.contentMode', 'replace'));
    const mdMode = cfg.get<MarkdownViewMode>('markdown.defaultViewMode', 'bilingual');
    const proxyRaw = cfg.get<string | null>('network.proxy', null);
    const proxy = typeof proxyRaw === 'string' ? proxyRaw.trim() : '';

    return [
      {
        kind: 'setting',
        id: 'targetLang',
        label: zh ? '主目标语言' : 'Target Language',
        description: getTargetLanguageLabel(targetLang),
        tooltip: zh ? '点击选择主目标语言' : 'Click to select primary target language',
        icon: new vscode.ThemeIcon('globe'),
        command: {
          command: 'rstrans.changeTargetLanguage',
          title: zh ? '切换主目标语言' : 'Change Target Language',
        },
      },
      {
        kind: 'setting',
        id: 'secondaryLang',
        label: zh ? '副目标语言' : 'Secondary Language',
        description: getTargetLanguageLabel(secondaryLang),
        tooltip: zh ? '双向翻译替换时使用的副目标语言' : 'Secondary language for bidirectional replace',
        icon: new vscode.ThemeIcon('arrow-swap'),
        command: {
          command: 'rstrans.settings.pickSecondaryLang',
          title: zh ? '切换副目标语言' : 'Change Secondary Language',
        },
      },
      {
        kind: 'setting',
        id: 'uiLang',
        label: zh ? '界面语言' : 'UI Language',
        description: getUiLanguageDisplayLabel(),
        tooltip: zh
          ? '点击直接切换：自动 → 简体中文 → English'
          : 'Click to cycle: Auto → 简体中文 → English',
        icon: new vscode.ThemeIcon('symbol-string'),
        command: {
          command: 'rstrans.settings.cycleUiLanguage',
          title: zh ? '切换界面语言' : 'Cycle UI Language',
        },
      },
      {
        kind: 'setting',
        id: 'browseMode',
        label: zh ? '注释对照模式' : 'Comment Contrast Mode',
        description: formatBrowseModeLabel(browseMode, zh),
        tooltip: zh
          ? '点击直接切换：正下方（对齐） → 正下方（原生） → 行尾内联'
          : 'Click to cycle: Below Line (Aligned) → Below Line (Native) → Inline End',
        icon: new vscode.ThemeIcon('list-flat'),
        command: {
          command: 'rstrans.settings.cycleBrowseDisplayMode',
          title: zh ? '切换注释对照模式' : 'Cycle Comment Contrast Mode',
        },
      },
      {
        kind: 'setting',
        id: 'hoverMode',
        label: zh ? '悬停显示模式' : 'Hover Display Mode',
        description: formatHoverModeLabel(hoverMode, zh),
        tooltip: zh
          ? '点击直接切换：仅译文 → 原文 + 下方译文 → 原文 + 上方译文'
          : 'Click to cycle: Translation Only → Below → Above',
        icon: new vscode.ThemeIcon('eye'),
        command: {
          command: 'rstrans.settings.pickHoverMode',
          title: zh ? '切换悬停显示模式' : 'Cycle Hover Display Mode',
        },
      },
      {
        kind: 'setting',
        id: 'markdownMode',
        label: zh ? 'Markdown 预览模式' : 'Markdown Preview Mode',
        description: formatMarkdownModeLabel(mdMode, zh),
        tooltip: zh ? '点击直接切换：双语对照 ⇄ 仅译文' : 'Click to toggle: Bilingual ⇄ Translation Only',
        icon: new vscode.ThemeIcon('open-preview'),
        command: {
          command: 'rstrans.settings.pickMarkdownMode',
          title: zh ? '切换 Markdown 预览模式' : 'Toggle Markdown Preview Mode',
        },
      },
      {
        kind: 'setting',
        id: 'proxy',
        label: zh ? '网络代理' : 'Network Proxy',
        description: proxy || (zh ? '未配置' : 'Direct'),
        tooltip: zh ? '点击配置或清空 HTTP / SOCKS5 代理地址' : 'Click to configure or clear proxy',
        icon: new vscode.ThemeIcon('radio-tower'),
        command: {
          command: 'rstrans.settings.editProxy',
          title: zh ? '配置网络代理' : 'Configure Network Proxy',
        },
      },
    ];
  }

  dispose(): void {
    this.emitter.dispose();
  }
}
