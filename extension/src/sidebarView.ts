import * as vscode from 'vscode';
import { getSecondaryLanguage } from './config';
import { formatShortProviderName } from './helpers';
import { getMessages, getUiLocale } from './i18n';
import { buildSidebarWebviewStrings, SUPPORTED_LANGUAGES } from './i18nCore';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import {
  RpcErrorCodes,
  RpcMethods,
  type HistoryListRequest,
  type HistoryListResponse,
  type TextTranslateRequest,
  type TextTranslateResponse,
} from './types';
import { createNonce, escapeHtml, serializeForInlineScript } from './webviewUtils';

const ALLOWED_SIDEBAR_COMMANDS = new Set([
  'rstrans.openControlCenter',
  'rstrans.manageProviders',
]);

export interface SidebarStatusUpdate {
  providerId?: string;
  allCooling?: boolean;
  connected?: boolean;
  sourceLang?: string;
  targetLang?: string;
  secondaryLang?: string;
}

interface SidebarMessage {
  type:
    | 'ready'
    | 'translate'
    | 'cancelTranslate'
    | 'copy'
    | 'searchHistory'
    | 'clearHistory'
    | 'pullSelection'
    | 'insertResult'
    | 'runCommand';
  text?: string;
  sourceLang?: string;
  targetLang?: string;
  query?: string;
  command?: string;
}

export class SidebarViewProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  public static readonly viewId = 'rstrans.sidebarView';
  private view: vscode.WebviewView | null = null;
  private viewDisposables: vscode.Disposable[] = [];
  private activeTranslateCancel: (() => void) | null = null;
  private activeHistoryQuery = '';
  private translateSeq = 0;
  private historySeq = 0;
  private statusState: {
    providerId: string;
    allCooling: boolean;
    connected: boolean;
    sourceLang: string;
    targetLang: string;
    secondaryLang: string;
  } = {
    providerId: 'google2',
    allCooling: false,
    connected: false,
    sourceLang: 'auto',
    targetLang: 'en',
    secondaryLang: 'zh-CN',
  };

  constructor(
    private readonly rpc: RpcClient,
    private readonly logger: Logger,
  ) {}

  updateStatus(update: SidebarStatusUpdate): void {
    if (update.providerId !== undefined && update.providerId.trim().length > 0) {
      this.statusState.providerId = update.providerId.trim();
    }
    if (update.allCooling !== undefined) {
      this.statusState.allCooling = update.allCooling;
    }
    if (update.connected !== undefined) {
      this.statusState.connected = update.connected;
    }
    if (update.sourceLang !== undefined && update.sourceLang.trim().length > 0) {
      this.statusState.sourceLang = update.sourceLang.trim();
    }
    if (update.targetLang !== undefined && update.targetLang.trim().length > 0) {
      this.statusState.targetLang = update.targetLang.trim();
    }
    if (update.secondaryLang !== undefined && update.secondaryLang.trim().length > 0) {
      this.statusState.secondaryLang = update.secondaryLang.trim();
    }
    this.postStatus();
  }

  refreshLocale(): void {
    if (!this.view) {
      return;
    }
    const locale = getUiLocale();
    void this.view.webview.postMessage({
      type: 'locale',
      locale,
      strings: buildSidebarWebviewStrings(locale),
    });
  }

  private postStatus(): void {
    if (!this.view) {
      return;
    }
    void this.view.webview.postMessage({
      type: 'status',
      ...this.statusState,
      providerShortName: formatShortProviderName(this.statusState.providerId, undefined, 8),
    });
  }

  private disposeViewListeners(): void {
    for (const d of this.viewDisposables) {
      d.dispose();
    }
    this.viewDisposables = [];
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.disposeViewListeners();
    this.view = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [],
    };
    const nonce = createNonce();
    webviewView.webview.html = this.buildHtml(webviewView.webview, nonce);

    this.viewDisposables.push(
      webviewView.webview.onDidReceiveMessage((msg: SidebarMessage) => {
        void this.handleMessage(msg);
      }),
      webviewView.onDidDispose(() => {
        if (this.activeTranslateCancel) {
          this.activeTranslateCancel();
          this.activeTranslateCancel = null;
        }
        this.disposeViewListeners();
        if (this.view === webviewView) {
          this.view = null;
        }
      }),
    );
  }

  dispose(): void {
    if (this.activeTranslateCancel) {
      this.activeTranslateCancel();
      this.activeTranslateCancel = null;
    }
    this.disposeViewListeners();
    this.view = null;
  }

  async refreshHistory(query?: string): Promise<void> {
    if (query !== undefined) {
      this.activeHistoryQuery = query.trim();
    }
    if (!this.view || !this.rpc.isConnected()) {
      return;
    }
    const cfg = vscode.workspace.getConfiguration('rstrans');
    const maxEntries = Math.max(1, cfg.get<number>('sidebar.maxHistoryEntries', 200));
    const effectiveQuery = query !== undefined ? query.trim() : this.activeHistoryQuery;
    const params: HistoryListRequest = {
      limit: maxEntries,
      ...(effectiveQuery.length > 0 ? { query: effectiveQuery } : {}),
    };
    const seq = ++this.historySeq;
    try {
      const res = await this.rpc.request<HistoryListResponse>(
        RpcMethods.HISTORY_LIST,
        params,
        10_000,
      );
      if (seq !== this.historySeq || !this.view) {
        return;
      }
      void this.view.webview.postMessage({
        type: 'history',
        entries: res.entries.map((entry) => ({
          ...entry,
          providerShortName: formatShortProviderName(entry.providerId, undefined, 8),
        })),
      });
    } catch (err) {
      if (seq !== this.historySeq) {
        return;
      }
      this.logger.debug('sidebar', `history/list failed: ${String(err)}`);
    }
  }

  private async handleMessage(msg: SidebarMessage): Promise<void> {
    if (!msg || typeof msg !== 'object') {
      return;
    }

    if (msg.type === 'ready') {
      const cfg = vscode.workspace.getConfiguration('rstrans');
      const sourceLang = cfg.get<string>('languages.source', 'auto');
      const targetLang = cfg.get<string>('languages.target', 'en');
      const secondaryLang = getSecondaryLanguage();
      this.activeHistoryQuery = '';
      this.statusState.connected = this.rpc.isConnected();
      this.statusState.sourceLang = sourceLang;
      this.statusState.targetLang = targetLang;
      this.statusState.secondaryLang = secondaryLang;
      void this.view?.webview.postMessage({
        type: 'initLangs',
        sourceLang,
        targetLang,
        secondaryLang,
      });
      this.postStatus();
      await this.refreshHistory();
      return;
    }

    if (msg.type === 'copy' && typeof msg.text === 'string') {
      await vscode.env.clipboard.writeText(msg.text);
      vscode.window.setStatusBarMessage(getMessages().sidebar.copied, 2000);
      return;
    }

    if (msg.type === 'pullSelection') {
      const editor = vscode.window.activeTextEditor;
      const selected =
        editor && !editor.selection.isEmpty
          ? editor.document.getText(editor.selection).trim()
          : '';
      if (selected.length === 0) {
        vscode.window.setStatusBarMessage(getMessages().sidebar.noSelection, 2000);
        void this.view?.webview.postMessage({ type: 'selectionEmpty' });
        return;
      }
      void this.view?.webview.postMessage({
        type: 'selectionText',
        text: selected,
        autoTranslate: true,
      });
      return;
    }

    if (msg.type === 'insertResult' && typeof msg.text === 'string') {
      const text = msg.text;
      if (text.length === 0) {
        return;
      }
      const editor = vscode.window.activeTextEditor;
      if (!editor) {
        vscode.window.showWarningMessage(getMessages().sidebar.noActiveEditor);
        return;
      }
      const applied = await editor.edit((builder) => {
        if (editor.selection.isEmpty) {
          builder.insert(editor.selection.active, text);
        } else {
          builder.replace(editor.selection, text);
        }
      });
      if (applied) {
        vscode.window.setStatusBarMessage(getMessages().sidebar.inserted, 2000);
      }
      return;
    }

    if (msg.type === 'runCommand' && typeof msg.command === 'string') {
      if (ALLOWED_SIDEBAR_COMMANDS.has(msg.command)) {
        await vscode.commands.executeCommand(msg.command);
      }
      return;
    }

    if (msg.type === 'searchHistory') {
      await this.refreshHistory(typeof msg.query === 'string' ? msg.query : '');
      return;
    }

    if (msg.type === 'clearHistory') {
      if (!this.rpc.isConnected()) {
        return;
      }
      try {
        await this.rpc.request(RpcMethods.HISTORY_CLEAR, {}, 10_000);
        await this.refreshHistory();
        vscode.window.setStatusBarMessage(getMessages().sidebar.historyCleared, 2500);
      } catch (err) {
        vscode.window.showErrorMessage(
          getMessages().sidebar.historyClearFailed(
            err instanceof Error ? err.message : String(err),
          ),
        );
      }
      return;
    }

    if (msg.type === 'cancelTranslate') {
      this.translateSeq++;
      if (this.activeTranslateCancel) {
        this.activeTranslateCancel();
        this.activeTranslateCancel = null;
      }
      void this.view?.webview.postMessage({ type: 'translateCancelled' });
      return;
    }

    if (msg.type === 'translate' && typeof msg.text === 'string') {
      const text = msg.text.trim();
      if (text.length === 0) {
        return;
      }
      if (!this.rpc.isConnected()) {
        void this.view?.webview.postMessage({
          type: 'translateError',
          error: getMessages().sidebar.daemonNotReady,
        });
        return;
      }
      if (this.activeTranslateCancel) {
        this.activeTranslateCancel();
        this.activeTranslateCancel = null;
      }
      const seq = ++this.translateSeq;
      const params: TextTranslateRequest = {
        text,
        sourceLang: msg.sourceLang || 'auto',
        targetLang: msg.targetLang || 'en',
        recordHistory: true,
      };
      const handle = this.rpc.requestWithHandle<TextTranslateResponse>(
        RpcMethods.TRANSLATE_TEXT,
        params,
        25_000,
      );
      this.activeTranslateCancel = handle.cancel;
      try {
        const res = await handle.promise;
        if (seq !== this.translateSeq) {
          return;
        }
        void this.view?.webview.postMessage({
          type: 'translateResult',
          result: {
            ...res,
            providerShortName: formatShortProviderName(res.providerId, undefined, 8),
          },
        });
        await this.refreshHistory();
      } catch (err) {
        if (
          seq !== this.translateSeq ||
          (err instanceof JsonRpcError && err.code === RpcErrorCodes.REQUEST_CANCELLED)
        ) {
          return;
        }
        void this.view?.webview.postMessage({
          type: 'translateError',
          error: err instanceof Error ? err.message : String(err),
        });
      } finally {
        if (this.activeTranslateCancel === handle.cancel) {
          this.activeTranslateCancel = null;
        }
      }
    }
  }

  private buildHtml(webview: vscode.Webview, nonce: string): string {
    const csp = `default-src 'none'; style-src ${webview.cspSource} 'nonce-${nonce}'; script-src 'nonce-${nonce}';`;
    const locale = getUiLocale();
    const strings = buildSidebarWebviewStrings(locale);
    const serializedStrings = serializeForInlineScript(strings);
    const languageOptionsHtml = SUPPORTED_LANGUAGES.map(
      (lang) => `          <option value="${escapeHtml(lang.code)}">${escapeHtml(lang.label)}</option>`,
    ).join('\n');

    return `<!DOCTYPE html>
<html lang="${escapeHtml(locale)}">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="${csp}" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>${escapeHtml(strings.pageTitle)}</title>
  <style nonce="${nonce}">
    :root {
      --rs-field: var(--vscode-input-background, color-mix(in srgb, var(--vscode-editor-background) 88%, transparent));
      --rs-field-fg: var(--vscode-input-foreground, var(--vscode-foreground));
      --rs-fg: var(--vscode-sideBar-foreground, var(--vscode-foreground));
      --rs-muted: var(--vscode-descriptionForeground);
      --rs-border: var(--vscode-widget-border, color-mix(in srgb, var(--vscode-foreground) 14%, transparent));
      --rs-hover: var(--vscode-toolbar-hoverBackground, color-mix(in srgb, var(--vscode-foreground) 9%, transparent));
      --rs-accent: var(--vscode-button-background);
      --rs-accent-hover: var(--vscode-button-hoverBackground);
      --rs-accent-fg: var(--vscode-button-foreground);
      --rs-focus: var(--vscode-focusBorder);
      --rs-ok: var(--vscode-testing-iconPassed, #3fb950);
      --rs-warn: var(--vscode-editorWarning-foreground, #d29922);
      --rs-err: var(--vscode-editorError-foreground, #f85149);
    }

    * {
      box-sizing: border-box;
    }

    html, body {
      height: 100%;
      margin: 0;
      padding: 0;
      background: transparent;
    }

    body {
      display: flex;
      flex-direction: column;
      font-family: var(--vscode-font-family, sans-serif);
      font-size: 13px;
      line-height: 1.45;
      color: var(--rs-fg);
      background: transparent;
      overflow: hidden;
    }

    button:focus-visible,
    select:focus-visible,
    textarea:focus-visible,
    input:focus-visible {
      outline: 1px solid var(--rs-focus);
      outline-offset: -2px;
    }

    /* Header */
    .top-bar {
      flex-shrink: 0;
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 8px 12px;
      border-bottom: 1px solid var(--rs-border);
      background: transparent;
    }

    .brand {
      font-size: 13px;
      font-weight: 600;
      color: var(--rs-fg);
      letter-spacing: -0.01em;
      white-space: nowrap;
    }

    .status-pill {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      min-inline-size: 0;
      max-inline-size: 60%;
      padding: 2px 8px;
      border: 1px solid var(--rs-border);
      border-radius: 999px;
      background: transparent;
      color: var(--rs-fg);
      font-family: inherit;
      font-size: 11px;
      font-weight: 500;
      line-height: 1.5;
      cursor: pointer;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .status-pill:hover {
      background: var(--rs-hover);
    }

    .status-dot {
      width: 6px;
      height: 6px;
      border-radius: 50%;
      flex-shrink: 0;
      background: var(--rs-err);
    }

    .status-dot.online {
      background: var(--rs-ok);
    }

    .status-dot.cooling {
      background: var(--rs-warn);
    }

    .status-label {
      min-inline-size: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }

    /* Main scrollable workbench */
    .workbench {
      flex: 1;
      min-height: 0;
      overflow-y: auto;
      padding: 10px 12px 14px;
      display: flex;
      flex-direction: column;
      gap: 12px;
    }

    /* Translator Form (container query host) */
    .translator {
      container-type: inline-size;
      display: flex;
      flex-direction: column;
      gap: 10px;
      flex-shrink: 0;
    }

    .lang-bar {
      display: grid;
      grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
      align-items: center;
      gap: 4px;
    }

    select {
      width: 100%;
      min-inline-size: 0;
      height: 26px;
      padding: 2px 6px;
      border: 1px solid var(--rs-border);
      border-radius: 4px;
      background: var(--rs-field);
      color: var(--rs-field-fg);
      font-family: inherit;
      font-size: 12px;
      cursor: pointer;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    select:hover {
      border-color: var(--rs-focus);
    }

    option {
      background: var(--vscode-dropdown-background, var(--vscode-input-background));
      color: var(--vscode-dropdown-foreground, var(--vscode-input-foreground));
    }

    .swap-btn {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 24px;
      height: 26px;
      padding: 0;
      border: 1px solid transparent;
      border-radius: 4px;
      background: transparent;
      color: var(--rs-muted);
      font-family: inherit;
      font-size: 12px;
      line-height: 1;
      cursor: pointer;
      flex-shrink: 0;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .swap-btn:hover {
      background: var(--rs-hover);
      color: var(--rs-fg);
    }

    @container (max-width: 240px) {
      .lang-bar {
        grid-template-columns: minmax(0, 1fr) auto;
        grid-template-rows: auto auto;
        gap: 4px;
      }
      #srcLang {
        grid-column: 1;
        grid-row: 1;
      }
      #dstLang {
        grid-column: 1;
        grid-row: 2;
      }
      .swap-btn {
        grid-column: 2;
        grid-row: 1 / span 2;
        align-self: stretch;
        height: auto;
        min-height: 26px;
      }
    }

    /* Field blocks */
    .field-block {
      display: flex;
      flex-direction: column;
      gap: 5px;
    }

    .result-block {
      display: flex;
      flex-direction: column;
      gap: 5px;
      padding-top: 10px;
      border-top: 1px solid var(--rs-border);
    }

    .section-row {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      min-inline-size: 0;
    }

    .section-label {
      font-size: 12px;
      font-weight: 500;
      color: var(--rs-muted);
      white-space: nowrap;
    }

    .section-actions {
      display: inline-flex;
      align-items: center;
      gap: 8px;
      flex-shrink: 0;
    }

    .text-action {
      border: none;
      background: transparent;
      padding: 1px 3px;
      border-radius: 3px;
      color: var(--rs-muted);
      font-family: inherit;
      font-size: 11px;
      line-height: 1.4;
      cursor: pointer;
      white-space: nowrap;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .text-action:hover {
      background: var(--rs-hover);
      color: var(--rs-fg);
    }

    .text-action:disabled {
      opacity: 0.45;
      cursor: default;
      background: transparent;
      color: var(--rs-muted);
    }

    .text-action.copied {
      color: var(--rs-ok);
    }

    textarea {
      display: block;
      width: 100%;
      height: auto;
      min-height: 64px;
      max-height: 196px;
      min-block-size: 3.5lh;
      max-block-size: 10lh;
      field-sizing: content;
      resize: vertical;
      padding: 7px 9px;
      border: 1px solid var(--rs-border);
      border-radius: 4px;
      background: var(--rs-field);
      color: var(--rs-field-fg);
      font-family: inherit;
      font-size: 13px;
      line-height: 1.48;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    textarea::placeholder {
      color: var(--rs-muted);
      opacity: 0.72;
    }

    .submit-row {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding-top: 2px;
    }

    .shortcut-hint {
      font-size: 11px;
      color: var(--rs-muted);
      opacity: 0.8;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      min-inline-size: 0;
    }

    .btn-primary {
      flex-shrink: 0;
      min-width: 64px;
      height: 26px;
      padding: 0 12px;
      border: 1px solid var(--vscode-button-border, transparent);
      border-radius: 4px;
      background: var(--rs-accent);
      color: var(--rs-accent-fg);
      font-family: inherit;
      font-size: 12px;
      font-weight: 500;
      cursor: pointer;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .btn-primary:hover {
      background: var(--rs-accent-hover);
    }

    .btn-primary.is-cancelling {
      background: var(--vscode-button-secondaryBackground, var(--rs-hover));
      color: var(--vscode-button-secondaryForeground, var(--rs-fg));
      border-color: var(--rs-border);
    }

    .btn-primary.is-cancelling:hover {
      background: var(--vscode-button-secondaryHoverBackground, var(--rs-hover));
    }

    .result-text {
      min-height: 24px;
      font-size: 13px;
      line-height: 1.5;
      color: var(--rs-fg);
      white-space: pre-wrap;
      word-break: break-word;
      overflow-wrap: anywhere;
      user-select: text;
    }

    .result-text.empty {
      color: var(--rs-muted);
      font-size: 12px;
      opacity: 0.78;
    }

    .result-text.error {
      color: var(--rs-err);
      font-size: 12px;
    }

    .result-meta {
      min-inline-size: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 11px;
      color: var(--rs-muted);
      font-variant-numeric: tabular-nums;
    }

    .result-meta:empty {
      display: none;
    }

    /* Inline History Section */
    .history-section {
      flex: 1;
      display: flex;
      flex-direction: column;
      gap: 8px;
      padding-top: 10px;
      border-top: 1px solid var(--rs-border);
      min-height: 0;
    }

    .history-title-group {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      min-inline-size: 0;
    }

    .history-count {
      font-size: 11px;
      color: var(--rs-muted);
      font-variant-numeric: tabular-nums;
    }

    .icon-action {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 22px;
      height: 22px;
      padding: 0;
      border: none;
      border-radius: 3px;
      background: transparent;
      color: var(--rs-muted);
      cursor: pointer;
      flex-shrink: 0;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .icon-action:hover {
      background: var(--rs-hover);
      color: var(--rs-err);
    }

    .icon-action[hidden] {
      display: none;
    }

    .search-input {
      width: 100%;
      height: 26px;
      padding: 3px 8px;
      border: 1px solid var(--rs-border);
      border-radius: 4px;
      background: var(--rs-field);
      color: var(--rs-field-fg);
      font-family: inherit;
      font-size: 12px;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .search-input::placeholder {
      color: var(--rs-muted);
      opacity: 0.72;
    }

    .history-list {
      display: flex;
      flex-direction: column;
      min-height: 0;
    }

    .history-item {
      display: flex;
      align-items: flex-start;
      gap: 6px;
      padding: 7px 4px;
      border-bottom: 1px solid var(--rs-border);
      border-radius: 3px;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }

    .history-item:last-child {
      border-bottom: none;
    }

    .history-item:hover {
      background: var(--rs-hover);
    }

    .history-load {
      flex: 1;
      min-inline-size: 0;
      display: flex;
      flex-direction: column;
      gap: 2px;
      padding: 0;
      border: none;
      border-radius: 3px;
      background: transparent;
      color: inherit;
      font-family: inherit;
      text-align: left;
      cursor: pointer;
    }

    .history-src {
      min-inline-size: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 12px;
      color: var(--rs-muted);
    }

    .history-dst {
      font-size: 13px;
      line-height: 1.42;
      color: var(--rs-fg);
      word-break: break-word;
      overflow-wrap: anywhere;
    }

    .history-meta {
      min-inline-size: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 11px;
      color: var(--rs-muted);
      font-variant-numeric: tabular-nums;
      opacity: 0.85;
    }

    .history-copy {
      flex-shrink: 0;
    }

    .empty-tip {
      padding: 16px 0;
      text-align: center;
      font-size: 12px;
      color: var(--rs-muted);
      opacity: 0.78;
    }

    @media (prefers-reduced-motion: reduce) {
      *, *::before, *::after {
        transition-duration: 0.01ms !important;
        animation-duration: 0.01ms !important;
      }
    }
  </style>
</head>
<body>
  <header class="top-bar">
    <span class="brand">RsTrans</span>
    <button id="btnProviderPill" class="status-pill" type="button" title="${escapeHtml(strings.providerPillTitle)}">
      <span id="statusDot" class="status-dot"></span>
      <span id="providerLabel" class="status-label">G2</span>
    </button>
  </header>

  <main class="workbench">
    <form id="translateForm" class="translator">
      <div class="lang-bar">
        <select id="srcLang" aria-label="${escapeHtml(strings.sourceLangAria)}">
          <option id="srcAutoOption" value="auto">${escapeHtml(strings.autoDetect)}</option>
${languageOptionsHtml}
        </select>
        <button id="btnSwap" class="swap-btn" type="button" title="${escapeHtml(strings.swapTitle)}" aria-label="${escapeHtml(strings.swapAria)}">⇄</button>
        <select id="dstLang" aria-label="${escapeHtml(strings.targetLangAria)}">
${languageOptionsHtml}
        </select>
      </div>

      <div class="field-block">
        <div class="section-row">
          <label id="sourceLabel" class="section-label" for="inputText">${escapeHtml(strings.sourceLabel)}</label>
          <div class="section-actions">
            <button id="btnPullSelection" class="text-action" type="button">${escapeHtml(strings.pullSelection)}</button>
            <button id="btnClearInput" class="text-action" type="button">${escapeHtml(strings.clearInput)}</button>
          </div>
        </div>
        <textarea id="inputText" rows="3" placeholder="${escapeHtml(strings.inputPlaceholder)}"></textarea>
        <div class="submit-row">
          <span class="shortcut-hint">Ctrl+Enter</span>
          <button id="btnTranslate" class="btn-primary" type="submit">${escapeHtml(strings.translate)}</button>
        </div>
      </div>

      <div class="result-block">
        <div class="section-row">
          <span id="resultLabel" class="section-label">${escapeHtml(strings.resultLabel)}</span>
          <div class="section-actions">
            <button id="btnInsert" class="text-action" type="button" title="${escapeHtml(strings.writeBackTitle)}" disabled>${escapeHtml(strings.writeBack)}</button>
            <button id="btnCopy" class="text-action" type="button" disabled>${escapeHtml(strings.copy)}</button>
          </div>
        </div>
        <div id="resultText" class="result-text empty">${escapeHtml(strings.resultPlaceholder)}</div>
        <div id="resultMeta" class="result-meta"></div>
      </div>
    </form>

    <section id="historySection" class="history-section" aria-label="${escapeHtml(strings.historyAria)}">
      <div class="section-row">
        <div class="history-title-group">
          <span id="historyLabel" class="section-label">${escapeHtml(strings.historyLabel)}</span>
          <span id="historyCount" class="history-count">0</span>
        </div>
        <button id="btnClearHistory" class="icon-action" type="button" title="${escapeHtml(strings.clearHistoryTitle)}" aria-label="${escapeHtml(strings.clearHistoryAria)}" hidden>
          <svg width="13" height="13" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M5.5 5.5A.5.5 0 0 1 6 6v6a.5.5 0 0 1-1 0V6a.5.5 0 0 1 .5-.5zm2.5 0a.5.5 0 0 1 .5.5v6a.5.5 0 0 1-1 0V6a.5.5 0 0 1 .5-.5zm3 .5a.5.5 0 0 0-1 0v6a.5.5 0 0 0 1 0V6z"/><path d="M14.5 3a1 1 0 0 1-1 1H13v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V4h-.5a1 1 0 0 1-1-1V2a1 1 0 0 1 1-1H6a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1h3.5a1 1 0 0 1 1 1v1zM4.118 4 4 4.059V13a1 1 0 0 0 1 1h6a1 1 0 0 0 1-1V4.059L11.882 4H4.118zM2.5 3V2h11v1h-11z"/></svg>
        </button>
      </div>
      <input id="historySearch" class="search-input" type="search" placeholder="${escapeHtml(strings.historySearchPlaceholder)}" aria-label="${escapeHtml(strings.historySearchAria)}" />
      <div id="historyList" class="history-list">
        <div class="empty-tip">${escapeHtml(strings.historyEmpty)}</div>
      </div>
    </section>
  </main>

  <script nonce="${nonce}">
    (() => {
      const vscode = acquireVsCodeApi();
      let I18N = ${serializedStrings};
      const btnProviderPill = document.getElementById('btnProviderPill');
      const statusDot = document.getElementById('statusDot');
      const providerLabel = document.getElementById('providerLabel');
      const translateForm = document.getElementById('translateForm');
      const srcLang = document.getElementById('srcLang');
      const srcAutoOption = document.getElementById('srcAutoOption');
      const dstLang = document.getElementById('dstLang');
      const btnSwap = document.getElementById('btnSwap');
      const sourceLabel = document.getElementById('sourceLabel');
      const inputText = document.getElementById('inputText');
      const btnPullSelection = document.getElementById('btnPullSelection');
      const btnClearInput = document.getElementById('btnClearInput');
      const btnTranslate = document.getElementById('btnTranslate');
      const resultLabel = document.getElementById('resultLabel');
      const btnInsert = document.getElementById('btnInsert');
      const btnCopy = document.getElementById('btnCopy');
      const resultText = document.getElementById('resultText');
      const resultMeta = document.getElementById('resultMeta');
      const historySection = document.getElementById('historySection');
      const historyLabel = document.getElementById('historyLabel');
      const historyCount = document.getElementById('historyCount');
      const btnClearHistory = document.getElementById('btnClearHistory');
      const historySearch = document.getElementById('historySearch');
      const historyList = document.getElementById('historyList');

      let lastTranslated = '';
      let lastProviderId = '';
      let lastResultState = 'placeholder';
      let lastResultMetaInfo = null;
      let secondaryLang = 'zh-CN';
      let isTranslating = false;
      let searchTimer = null;
      const copyTimers = new WeakMap();

      function applyLocale(nextLocale, nextStrings) {
        I18N = nextStrings;
        document.documentElement.lang = nextLocale;
        document.title = I18N.pageTitle;
        btnProviderPill.title = lastProviderId
          ? I18N.providerPillTitleTemplate.replace('{id}', lastProviderId)
          : I18N.providerPillTitle;
        srcLang.setAttribute('aria-label', I18N.sourceLangAria);
        srcAutoOption.textContent = I18N.autoDetect;
        btnSwap.title = I18N.swapTitle;
        btnSwap.setAttribute('aria-label', I18N.swapAria);
        dstLang.setAttribute('aria-label', I18N.targetLangAria);
        sourceLabel.textContent = I18N.sourceLabel;
        btnPullSelection.textContent = I18N.pullSelection;
        btnClearInput.textContent = I18N.clearInput;
        inputText.placeholder = I18N.inputPlaceholder;
        setTranslating(isTranslating);
        resultLabel.textContent = I18N.resultLabel;
        btnInsert.textContent = I18N.writeBack;
        btnInsert.title = I18N.writeBackTitle;
        if (!btnCopy.classList.contains('copied')) {
          btnCopy.textContent = I18N.copy;
        }
        if (lastResultState === 'placeholder') {
          resultText.textContent = I18N.resultPlaceholder;
        } else if (lastResultState === 'translating') {
          resultText.textContent = I18N.translating;
        } else if (lastResultState === 'cancelled') {
          resultText.textContent = I18N.cancelled;
        }
        if (lastResultMetaInfo) {
          const cacheTag = lastResultMetaInfo.fromCache ? I18N.cacheSuffix : '';
          setResultMeta(
            lastResultMetaInfo.sourceLang +
              ' → ' +
              lastResultMetaInfo.targetLang +
              ' · ' +
              (lastResultMetaInfo.providerShortName || '—') +
              cacheTag,
          );
        }
        historySection.setAttribute('aria-label', I18N.historyAria);
        historyLabel.textContent = I18N.historyLabel;
        btnClearHistory.title = I18N.clearHistoryTitle;
        btnClearHistory.setAttribute('aria-label', I18N.clearHistoryAria);
        historySearch.placeholder = I18N.historySearchPlaceholder;
        historySearch.setAttribute('aria-label', I18N.historySearchAria);
        const emptyTip = historyList.querySelector(':scope > .empty-tip');
        if (emptyTip) {
          emptyTip.textContent = historySearch.value.trim()
            ? I18N.historyNoMatches
            : I18N.historyEmpty;
        }
        for (const copyBtn of historyList.querySelectorAll('.history-copy')) {
          if (!copyBtn.classList.contains('copied')) {
            copyBtn.textContent = I18N.copy;
          }
        }
      }

      function hasOption(selectEl, value) {
        if (typeof value !== 'string' || !value) return false;
        for (const opt of selectEl.options) {
          if (opt.value === value) {
            return true;
          }
        }
        return false;
      }

      function setSelectIfValid(selectEl, value) {
        if (hasOption(selectEl, value)) {
          selectEl.value = value;
        }
      }

      function setResultActionsEnabled(enabled) {
        btnCopy.disabled = !enabled;
        btnInsert.disabled = !enabled;
      }

      function setTranslating(active) {
        isTranslating = active;
        btnTranslate.classList.toggle('is-cancelling', active);
        btnTranslate.textContent = active ? I18N.cancel : I18N.translate;
        btnTranslate.setAttribute('aria-label', active ? I18N.cancelAria : I18N.translate);
      }

      function setResultMeta(text) {
        resultMeta.textContent = text;
        if (text) {
          resultMeta.title = text;
        } else {
          resultMeta.removeAttribute('title');
        }
      }

      function flashCopied(btn) {
        const prevTimer = copyTimers.get(btn);
        if (prevTimer) {
          clearTimeout(prevTimer);
        }
        btn.textContent = I18N.copied;
        btn.classList.add('copied');
        const timer = setTimeout(() => {
          btn.textContent = I18N.copy;
          btn.classList.remove('copied');
          copyTimers.delete(btn);
        }, 1400);
        copyTimers.set(btn, timer);
      }

      function doTranslate() {
        const text = inputText.value.trim();
        if (!text) return;
        setTranslating(true);
        lastResultState = 'translating';
        lastResultMetaInfo = null;
        resultText.className = 'result-text empty';
        resultText.textContent = I18N.translating;
        setResultMeta('');
        setResultActionsEnabled(false);
        vscode.postMessage({
          type: 'translate',
          text,
          sourceLang: srcLang.value,
          targetLang: dstLang.value,
        });
      }

      function cancelTranslate() {
        vscode.postMessage({ type: 'cancelTranslate' });
      }

      translateForm.addEventListener('submit', (e) => {
        e.preventDefault();
        if (isTranslating) {
          cancelTranslate();
          return;
        }
        doTranslate();
      });

      inputText.addEventListener('keydown', (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
          if (e.isComposing || e.keyCode === 229) return;
          e.preventDefault();
          if (!isTranslating) {
            translateForm.requestSubmit();
          }
        }
      });

      btnSwap.addEventListener('click', () => {
        const prevDst = dstLang.value;
        const nextDst =
          srcLang.value === 'auto'
            ? secondaryLang && secondaryLang !== prevDst && hasOption(dstLang, secondaryLang)
              ? secondaryLang
              : prevDst === 'en'
                ? 'zh-CN'
                : 'en'
            : srcLang.value;
        setSelectIfValid(srcLang, prevDst);
        setSelectIfValid(dstLang, nextDst);
        if (lastTranslated) {
          inputText.value = lastTranslated;
        }
      });

      btnPullSelection.addEventListener('click', () => {
        vscode.postMessage({ type: 'pullSelection' });
      });

      btnClearInput.addEventListener('click', () => {
        if (isTranslating) {
          cancelTranslate();
        }
        inputText.value = '';
        lastTranslated = '';
        lastResultState = 'placeholder';
        lastResultMetaInfo = null;
        resultText.className = 'result-text empty';
        resultText.textContent = I18N.resultPlaceholder;
        setResultMeta('');
        setResultActionsEnabled(false);
        inputText.focus();
      });

      btnCopy.addEventListener('click', () => {
        if (!lastTranslated) return;
        vscode.postMessage({ type: 'copy', text: lastTranslated });
        flashCopied(btnCopy);
      });

      btnInsert.addEventListener('click', () => {
        if (!lastTranslated) return;
        vscode.postMessage({ type: 'insertResult', text: lastTranslated });
      });

      btnProviderPill.addEventListener('click', () => {
        vscode.postMessage({ type: 'runCommand', command: 'rstrans.openControlCenter' });
      });

      btnClearHistory.addEventListener('click', () => {
        vscode.postMessage({ type: 'clearHistory' });
      });

      historySearch.addEventListener('input', () => {
        if (searchTimer) clearTimeout(searchTimer);
        searchTimer = setTimeout(() => {
          vscode.postMessage({ type: 'searchHistory', query: historySearch.value });
        }, 200);
      });

      function renderHistory(entries) {
        const list = Array.isArray(entries) ? entries : [];
        historyCount.textContent = String(list.length);
        btnClearHistory.hidden = list.length === 0;
        historyList.replaceChildren();

        if (list.length === 0) {
          const empty = document.createElement('div');
          empty.className = 'empty-tip';
          empty.textContent = historySearch.value.trim() ? I18N.historyNoMatches : I18N.historyEmpty;
          historyList.appendChild(empty);
          return;
        }

        for (const item of list) {
          const row = document.createElement('article');
          row.className = 'history-item';

          const loadBtn = document.createElement('button');
          loadBtn.className = 'history-load';
          loadBtn.type = 'button';

          const src = document.createElement('div');
          src.className = 'history-src';
          src.textContent = item.sourceText;

          const dst = document.createElement('div');
          dst.className = 'history-dst';
          dst.textContent = item.translatedText;

          const meta = document.createElement('div');
          meta.className = 'history-meta';
          const metaLine =
            item.sourceLang + ' → ' + item.targetLang + ' · ' + (item.providerShortName || '—');
          meta.textContent = metaLine;
          meta.title = item.sourceLang + ' → ' + item.targetLang + ' · ' + item.providerId;

          loadBtn.appendChild(src);
          loadBtn.appendChild(dst);
          loadBtn.appendChild(meta);
          loadBtn.addEventListener('click', () => {
            if (isTranslating) {
              cancelTranslate();
            }
            inputText.value = item.sourceText;
            lastTranslated = item.translatedText;
            lastResultState = 'result';
            lastResultMetaInfo = null;
            resultText.className = 'result-text';
            resultText.textContent = item.translatedText;
            setResultMeta(metaLine);
            setResultActionsEnabled(true);
          });

          const copyBtn = document.createElement('button');
          copyBtn.className = 'text-action history-copy';
          copyBtn.type = 'button';
          copyBtn.textContent = I18N.copy;
          copyBtn.addEventListener('click', (e) => {
            e.stopPropagation();
            vscode.postMessage({ type: 'copy', text: item.translatedText });
            flashCopied(copyBtn);
          });

          row.appendChild(loadBtn);
          row.appendChild(copyBtn);
          historyList.appendChild(row);
        }
      }

      window.addEventListener('message', (event) => {
        const msg = event.data;
        if (!msg || typeof msg !== 'object') return;

        if (msg.type === 'locale' && msg.strings) {
          applyLocale(msg.locale || 'en', msg.strings);
          return;
        }

        if (msg.type === 'initLangs') {
          setSelectIfValid(srcLang, msg.sourceLang);
          setSelectIfValid(dstLang, msg.targetLang);
          if (typeof msg.secondaryLang === 'string' && msg.secondaryLang) {
            secondaryLang = msg.secondaryLang;
          }
          return;
        }

        if (msg.type === 'status') {
          if (msg.providerId) {
            lastProviderId = msg.providerId;
            providerLabel.textContent = msg.providerShortName || '—';
            btnProviderPill.title = I18N.providerPillTitleTemplate.replace('{id}', msg.providerId);
          }
          if (!msg.connected) {
            statusDot.className = 'status-dot';
          } else if (msg.allCooling) {
            statusDot.className = 'status-dot cooling';
          } else {
            statusDot.className = 'status-dot online';
          }
          setSelectIfValid(srcLang, msg.sourceLang);
          setSelectIfValid(dstLang, msg.targetLang);
          if (typeof msg.secondaryLang === 'string' && msg.secondaryLang) {
            secondaryLang = msg.secondaryLang;
          }
          return;
        }

        if (msg.type === 'selectionText' && typeof msg.text === 'string') {
          inputText.value = msg.text;
          if (msg.autoTranslate) {
            doTranslate();
          }
          return;
        }

        if (msg.type === 'selectionEmpty') {
          inputText.focus();
          return;
        }

        if (msg.type === 'translateCancelled') {
          setTranslating(false);
          if (lastTranslated) {
            lastResultState = 'result';
            resultText.className = 'result-text';
            resultText.textContent = lastTranslated;
            setResultActionsEnabled(true);
          } else {
            lastResultState = 'cancelled';
            lastResultMetaInfo = null;
            resultText.className = 'result-text empty';
            resultText.textContent = I18N.cancelled;
            setResultMeta('');
            setResultActionsEnabled(false);
          }
          return;
        }

        if (msg.type === 'translateResult' && msg.result) {
          setTranslating(false);
          lastTranslated = msg.result.translatedText;
          lastResultState = 'result';
          lastResultMetaInfo = {
            sourceLang: msg.result.detectedSourceLang,
            targetLang: msg.result.targetLang,
            providerShortName: msg.result.providerShortName || '—',
            fromCache: Boolean(msg.result.fromCache),
          };
          resultText.className = 'result-text';
          resultText.textContent = lastTranslated;
          const cacheTag = msg.result.fromCache ? I18N.cacheSuffix : '';
          setResultMeta(
            msg.result.detectedSourceLang +
              ' → ' +
              msg.result.targetLang +
              ' · ' +
              (msg.result.providerShortName || '—') +
              cacheTag,
          );
          setResultActionsEnabled(lastTranslated.length > 0);
          return;
        }

        if (msg.type === 'translateError') {
          setTranslating(false);
          lastTranslated = '';
          lastResultState = 'error';
          lastResultMetaInfo = null;
          resultText.className = 'result-text error';
          resultText.textContent = msg.error || I18N.translationFailed;
          setResultMeta('');
          setResultActionsEnabled(false);
          return;
        }

        if (msg.type === 'history') {
          renderHistory(msg.entries || []);
        }
      });

      vscode.postMessage({ type: 'ready' });
    })();
  </script>
</body>
</html>`;
  }
}
