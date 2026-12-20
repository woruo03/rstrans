import * as vscode from 'vscode';
import { getShortTargetLanguageLabel, getTargetLanguageLabel } from './config';
import { formatProviderDisplayName, formatStatusBar } from './helpers';
import { getUiLocale } from './i18n';
import type { StatusNotification } from './types';

export class StatusBarController implements vscode.Disposable {
  private readonly item: vscode.StatusBarItem;
  private hoverEnabled = false;
  private browseActive = false;
  private daemonConnected = false;
  private primaryProviderId = 'google';
  private targetLanguage = 'en';
  private status: StatusNotification | null = null;
  private cooldownEndsAtMs: number | null = null;
  private countdownTimer: NodeJS.Timeout | null = null;
  private onCooldownExpired?: () => void;

  constructor() {
    this.item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 95);
    this.item.command = 'rstrans.openControlCenter';
    this.item.show();
    this.render();
  }

  setHoverEnabled(enabled: boolean): void {
    this.hoverEnabled = enabled;
    this.render();
  }

  setBrowseActive(active: boolean): void {
    this.browseActive = active;
    this.render();
  }

  setTargetLanguage(lang: string): void {
    this.targetLanguage = lang;
    this.render();
  }

  refresh(): void {
    this.render();
  }

  setDaemonConnected(connected: boolean): void {
    this.daemonConnected = connected;
    if (!connected) {
      this.stopTimer();
      this.cooldownEndsAtMs = null;
    }
    this.render();
  }

  setPrimaryProviderId(id: string): void {
    this.primaryProviderId = id;
    this.render();
  }

  setOnCooldownExpired(cb: () => void): void {
    this.onCooldownExpired = cb;
  }

  getActiveProviderDisplay(): string {
    const activeId = this.status?.activeProviderId ?? this.primaryProviderId;
    const providerStatus = this.status?.providers.find((p) => p.id === activeId);
    return formatProviderDisplayName(activeId || 'none', providerStatus?.type);
  }

  updateStatus(status: StatusNotification): void {
    this.status = status;

    let minRetrySecs: number | null = null;
    if (typeof status.nextRetryAfterSecs === 'number' && status.nextRetryAfterSecs > 0) {
      minRetrySecs = status.nextRetryAfterSecs;
    } else {
      for (const p of status.providers) {
        if (
          p.enabled &&
          p.state === 'open' &&
          typeof p.retryAfterSecs === 'number' &&
          p.retryAfterSecs > 0
        ) {
          minRetrySecs =
            minRetrySecs === null ? p.retryAfterSecs : Math.min(minRetrySecs, p.retryAfterSecs);
        }
      }
    }

    if (minRetrySecs !== null) {
      this.cooldownEndsAtMs = Date.now() + minRetrySecs * 1000;
      this.startTimer();
    } else {
      this.cooldownEndsAtMs = null;
      this.stopTimer();
    }

    this.render();
  }

  getRemainingCooldownSecs(): number | null {
    if (this.cooldownEndsAtMs === null) {
      return null;
    }
    const diff = Math.ceil((this.cooldownEndsAtMs - Date.now()) / 1000);
    return diff > 0 ? diff : 0;
  }

  isAllCooling(): boolean {
    if (!this.status?.allCooling) {
      return false;
    }
    const remaining = this.getRemainingCooldownSecs();
    return remaining !== null && remaining > 0;
  }

  private startTimer(): void {
    if (this.countdownTimer !== null) {
      return;
    }
    this.countdownTimer = setInterval(() => {
      const remaining = this.getRemainingCooldownSecs();
      if (remaining === null || remaining <= 0) {
        this.cooldownEndsAtMs = null;
        this.stopTimer();
        const wasAllCooling = Boolean(this.status?.allCooling);
        if (this.status?.allCooling) {
          this.status = {
            ...this.status,
            allCooling: false,
            nextRetryAfterSecs: undefined,
          };
        }
        this.render();
        if (wasAllCooling) {
          this.onCooldownExpired?.();
        }
        return;
      }
      this.render();
    }, 1000);
  }

  private stopTimer(): void {
    if (this.countdownTimer !== null) {
      clearInterval(this.countdownTimer);
      this.countdownTimer = null;
    }
  }

  private render(): void {
    const remaining = this.getRemainingCooldownSecs();
    const display = formatStatusBar({
      locale: getUiLocale(),
      targetLang: this.targetLanguage,
      targetLangLabel: getTargetLanguageLabel(this.targetLanguage),
      targetLangShort: getShortTargetLanguageLabel(this.targetLanguage),
      hoverEnabled: this.hoverEnabled,
      browseActive: this.browseActive,
      status: this.status,
      primaryProviderId: this.primaryProviderId,
      remainingCooldownSecs: remaining !== null && remaining > 0 ? remaining : null,
      daemonConnected: this.daemonConnected,
    });

    this.item.text = display.text;
    this.item.command = display.command;

    const md = new vscode.MarkdownString(display.tooltipMarkdown, true);
    md.isTrusted = {
      enabledCommands: [
        'rstrans.openControlCenter',
        'rstrans.openSidebarTab',
        'rstrans.toggleBrowse',
        'rstrans.toggleHover',
        'rstrans.changeTargetLanguage',
        'rstrans.resetCircuitBreakers',
        'rstrans.restartDaemon',
        'rstrans.openSettings',
      ],
    };
    md.supportHtml = true;
    this.item.tooltip = md;

    this.item.backgroundColor = display.isCooling
      ? new vscode.ThemeColor('statusBarItem.warningBackground')
      : undefined;
  }

  dispose(): void {
    this.stopTimer();
    this.item.dispose();
  }
}
