import type * as vscode from 'vscode';
import type { StatusNotification } from './types';

/**
 * Tracks daemon provider cooldown state and schedules an expiration callback
 * without rendering any status bar UI.
 */
export class CooldownTracker implements vscode.Disposable {
  private status: StatusNotification | null = null;
  private cooldownEndsAtMs: number | null = null;
  private countdownTimer: NodeJS.Timeout | null = null;
  private onCooldownExpired?: () => void;

  setOnCooldownExpired(cb: () => void): void {
    this.onCooldownExpired = cb;
  }

  setDaemonConnected(connected: boolean): void {
    if (!connected) {
      this.stopTimer();
      this.cooldownEndsAtMs = null;
    }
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
    this.stopTimer();
    const delayMs = this.cooldownEndsAtMs ? Math.max(250, this.cooldownEndsAtMs - Date.now() + 50) : 1000;
    this.countdownTimer = setTimeout(() => {
      this.countdownTimer = null;
      const remaining = this.getRemainingCooldownSecs();
      if (remaining === null || remaining <= 0) {
        this.cooldownEndsAtMs = null;
        const wasAllCooling = Boolean(this.status?.allCooling);
        if (this.status?.allCooling) {
          this.status = {
            ...this.status,
            allCooling: false,
            nextRetryAfterSecs: undefined,
          };
        }
        if (wasAllCooling) {
          this.onCooldownExpired?.();
        }
        return;
      }
      this.startTimer();
    }, delayMs);
  }

  private stopTimer(): void {
    if (this.countdownTimer !== null) {
      clearTimeout(this.countdownTimer);
      this.countdownTimer = null;
    }
  }

  dispose(): void {
    this.stopTimer();
  }
}
