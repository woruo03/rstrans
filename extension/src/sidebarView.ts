import { randomBytes } from 'node:crypto';
import * as vscode from 'vscode';
import { sanitizeNonceBytes } from './helpers';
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

function createNonce(): string {
  return sanitizeNonceBytes(randomBytes(24).toString('base64'));
}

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

export class SidebarViewProvider implements vscode.WebviewViewProvider {
  public static readonly viewId = 'rstrans.sidebarView';
  private view: vscode.WebviewView | null = null;
  private activeTranslateCancel: (() => void) | null = null;
  private translateSeq = 0;
  private historySeq = 0;
  private statusState: {
    providerId: string;
    allCooling: boolean;
    connected: boolean;
    sourceLang: string;
    targetLang: string;
  } = {
    providerId: 'google2',
    allCooling: false,
    connected: false,
    sourceLang: 'auto',
    targetLang: 'zh-CN',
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
    this.postStatus();
  }

  private postStatus(): void {
    if (!this.view) {
      return;
    }
    void this.view.webview.postMessage({
      type: 'status',
      ...this.statusState,
    });
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [],
    };
    const nonce = createNonce();
    webviewView.webview.html = this.buildHtml(webviewView.webview, nonce);

    webviewView.webview.onDidReceiveMessage((msg: SidebarMessage) => {
      void this.handleMessage(msg);
    });
    webviewView.onDidDispose(() => {
      if (this.activeTranslateCancel) {
        this.activeTranslateCancel();
        this.activeTranslateCancel = null;
      }
      if (this.view === webviewView) {
        this.view = null;
      }
    });
  }

  async refreshHistory(query?: string): Promise<void> {
    if (!this.view || !this.rpc.isConnected()) {
      return;
    }
    const cfg = vscode.workspace.getConfiguration('rstrans');
    const maxEntries = Math.max(1, cfg.get<number>('sidebar.maxHistoryEntries', 200));
    const params: HistoryListRequest = {
      limit: maxEntries,
      ...(query && query.trim().length > 0 ? { query: query.trim() } : {}),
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
        entries: res.entries,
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
      const targetLang = cfg.get<string>('languages.target', 'zh-CN');
      this.statusState.connected = this.rpc.isConnected();
      this.statusState.sourceLang = sourceLang;
      this.statusState.targetLang = targetLang;
      void this.view?.webview.postMessage({
        type: 'initLangs',
        sourceLang,
        targetLang,
      });
      this.postStatus();
      await this.refreshHistory();
      return;
    }

    if (msg.type === 'copy' && typeof msg.text === 'string') {
      await vscode.env.clipboard.writeText(msg.text);
      vscode.window.setStatusBarMessage('RsTrans: 已复制译文。', 2000);
      return;
    }

    if (msg.type === 'pullSelection') {
      const editor = vscode.window.activeTextEditor;
      const selected =
        editor && !editor.selection.isEmpty
          ? editor.document.getText(editor.selection).trim()
          : '';
      if (selected.length === 0) {
        vscode.window.setStatusBarMessage('RsTrans: 当前编辑器未选中文本。', 2000);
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
        vscode.window.showWarningMessage('RsTrans: 未找到活动的编辑器窗口。');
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
        vscode.window.setStatusBarMessage('RsTrans: 已将译文写回编辑器。', 2000);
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
      await this.refreshHistory(msg.query);
      return;
    }

    if (msg.type === 'clearHistory') {
      if (!this.rpc.isConnected()) {
        return;
      }
      try {
        await this.rpc.request(RpcMethods.HISTORY_CLEAR, {}, 10_000);
        await this.refreshHistory();
        vscode.window.setStatusBarMessage('RsTrans: 已清空翻译历史。', 2500);
      } catch (err) {
        vscode.window.showErrorMessage(
          `RsTrans 清空历史失败: ${err instanceof Error ? err.message : String(err)}`,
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
          error: '守护进程未就绪，请稍后重试。',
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
        targetLang: msg.targetLang || 'zh-CN',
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
          result: res,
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
    const csp = `default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src 'nonce-${nonce}';`;

    return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="${csp}" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>RsTrans 快译与历史</title>
  <style>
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
    <button id="btnProviderPill" class="status-pill" type="button" title="打开 RsTrans 控制中心">
      <span id="statusDot" class="status-dot"></span>
      <span id="providerLabel" class="status-label">G2</span>
    </button>
  </header>

  <main class="workbench">
    <form id="translateForm" class="translator">
      <div class="lang-bar">
        <select id="srcLang" aria-label="源语言">
          <option value="auto">自动检测</option>
          <option value="zh-CN">简体中文</option>
          <option value="zh-TW">繁體中文</option>
          <option value="en">English</option>
          <option value="ja">日本語</option>
          <option value="ko">한국어</option>
          <option value="fr">Français</option>
          <option value="de">Deutsch</option>
          <option value="es">Español</option>
          <option value="ru">Русский</option>
        </select>
        <button id="btnSwap" class="swap-btn" type="button" title="互换源语言和目标语言" aria-label="互换语言">⇄</button>
        <select id="dstLang" aria-label="目标语言">
          <option value="zh-CN">简体中文</option>
          <option value="zh-TW">繁體中文</option>
          <option value="en">English</option>
          <option value="ja">日本語</option>
          <option value="ko">한국어</option>
          <option value="fr">Français</option>
          <option value="de">Deutsch</option>
          <option value="es">Español</option>
          <option value="ru">Русский</option>
        </select>
      </div>

      <div class="field-block">
        <div class="section-row">
          <label class="section-label" for="inputText">原文</label>
          <div class="section-actions">
            <button id="btnPullSelection" class="text-action" type="button">提取选中</button>
            <button id="btnClearInput" class="text-action" type="button">清空</button>
          </div>
        </div>
        <textarea id="inputText" rows="3" placeholder="输入文本或从编辑器提取选中内容..."></textarea>
        <div class="submit-row">
          <span class="shortcut-hint">Ctrl+Enter</span>
          <button id="btnTranslate" class="btn-primary" type="submit">翻译</button>
        </div>
      </div>

      <div class="result-block">
        <div class="section-row">
          <span class="section-label">译文</span>
          <div class="section-actions">
            <button id="btnInsert" class="text-action" type="button" title="写回当前编辑器选区" disabled>写回</button>
            <button id="btnCopy" class="text-action" type="button" disabled>复制</button>
          </div>
        </div>
        <div id="resultText" class="result-text empty">译文将显示在这里</div>
        <div id="resultMeta" class="result-meta"></div>
      </div>
    </form>

    <section class="history-section" aria-label="翻译历史">
      <div class="section-row">
        <div class="history-title-group">
          <span class="section-label">历史</span>
          <span id="historyCount" class="history-count">0</span>
        </div>
        <button id="btnClearHistory" class="icon-action" type="button" title="清空历史记录" aria-label="清空历史记录" hidden>
          <svg width="13" height="13" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M5.5 5.5A.5.5 0 0 1 6 6v6a.5.5 0 0 1-1 0V6a.5.5 0 0 1 .5-.5zm2.5 0a.5.5 0 0 1 .5.5v6a.5.5 0 0 1-1 0V6a.5.5 0 0 1 .5-.5zm3 .5a.5.5 0 0 0-1 0v6a.5.5 0 0 0 1 0V6z"/><path d="M14.5 3a1 1 0 0 1-1 1H13v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V4h-.5a1 1 0 0 1-1-1V2a1 1 0 0 1 1-1H6a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1h3.5a1 1 0 0 1 1 1v1zM4.118 4 4 4.059V13a1 1 0 0 0 1 1h6a1 1 0 0 0 1-1V4.059L11.882 4H4.118zM2.5 3V2h11v1h-11z"/></svg>
        </button>
      </div>
      <input id="historySearch" class="search-input" type="search" placeholder="搜索历史..." aria-label="搜索翻译历史" />
      <div id="historyList" class="history-list">
        <div class="empty-tip">暂无历史记录</div>
      </div>
    </section>
  </main>

  <script nonce="${nonce}">
    (() => {
      const vscode = acquireVsCodeApi();
      const btnProviderPill = document.getElementById('btnProviderPill');
      const statusDot = document.getElementById('statusDot');
      const providerLabel = document.getElementById('providerLabel');
      const translateForm = document.getElementById('translateForm');
      const srcLang = document.getElementById('srcLang');
      const dstLang = document.getElementById('dstLang');
      const btnSwap = document.getElementById('btnSwap');
      const inputText = document.getElementById('inputText');
      const btnPullSelection = document.getElementById('btnPullSelection');
      const btnClearInput = document.getElementById('btnClearInput');
      const btnTranslate = document.getElementById('btnTranslate');
      const btnInsert = document.getElementById('btnInsert');
      const btnCopy = document.getElementById('btnCopy');
      const resultText = document.getElementById('resultText');
      const resultMeta = document.getElementById('resultMeta');
      const historyCount = document.getElementById('historyCount');
      const btnClearHistory = document.getElementById('btnClearHistory');
      const historySearch = document.getElementById('historySearch');
      const historyList = document.getElementById('historyList');

      let lastTranslated = '';
      let isTranslating = false;
      let searchTimer = null;
      const copyTimers = new WeakMap();

      function formatShortProvider(id) {
        const raw = typeof id === 'string' ? id.trim() : '';
        const lower = raw.toLowerCase();
        if (lower === 'google2') return 'G2';
        if (lower === 'google') return 'G';
        if (lower === 'bing') return 'Bing';
        if (lower === 'deepseek') return 'DS';
        if (!raw) return '—';
        return raw.length > 8 ? raw.slice(0, 7) + '…' : raw;
      }

      function setSelectIfValid(selectEl, value) {
        if (typeof value !== 'string' || !value) return;
        for (const opt of selectEl.options) {
          if (opt.value === value) {
            selectEl.value = value;
            return;
          }
        }
      }

      function setResultActionsEnabled(enabled) {
        btnCopy.disabled = !enabled;
        btnInsert.disabled = !enabled;
      }

      function setTranslating(active) {
        isTranslating = active;
        btnTranslate.classList.toggle('is-cancelling', active);
        btnTranslate.textContent = active ? '取消' : '翻译';
        btnTranslate.setAttribute('aria-label', active ? '取消翻译' : '翻译');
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
        btn.textContent = '已复制';
        btn.classList.add('copied');
        const timer = setTimeout(() => {
          btn.textContent = '复制';
          btn.classList.remove('copied');
          copyTimers.delete(btn);
        }, 1400);
        copyTimers.set(btn, timer);
      }

      function doTranslate() {
        const text = inputText.value.trim();
        if (!text) return;
        setTranslating(true);
        resultText.className = 'result-text empty';
        resultText.textContent = '翻译中...';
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
            ? prevDst === 'en'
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
        resultText.className = 'result-text empty';
        resultText.textContent = '译文将显示在这里';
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
          empty.textContent = historySearch.value.trim() ? '无匹配的历史记录' : '暂无历史记录';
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
            item.sourceLang + ' → ' + item.targetLang + ' · ' + formatShortProvider(item.providerId);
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
            resultText.className = 'result-text';
            resultText.textContent = item.translatedText;
            setResultMeta(metaLine);
            setResultActionsEnabled(true);
          });

          const copyBtn = document.createElement('button');
          copyBtn.className = 'text-action history-copy';
          copyBtn.type = 'button';
          copyBtn.textContent = '复制';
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

        if (msg.type === 'initLangs') {
          setSelectIfValid(srcLang, msg.sourceLang);
          setSelectIfValid(dstLang, msg.targetLang);
          return;
        }

        if (msg.type === 'status') {
          if (msg.providerId) {
            providerLabel.textContent = formatShortProvider(msg.providerId);
            btnProviderPill.title = '打开 RsTrans 控制中心（当前: ' + msg.providerId + '）';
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
            resultText.className = 'result-text';
            resultText.textContent = lastTranslated;
            setResultActionsEnabled(true);
          } else {
            resultText.className = 'result-text empty';
            resultText.textContent = '已取消翻译';
            setResultMeta('');
            setResultActionsEnabled(false);
          }
          return;
        }

        if (msg.type === 'translateResult' && msg.result) {
          setTranslating(false);
          lastTranslated = msg.result.translatedText;
          resultText.className = 'result-text';
          resultText.textContent = lastTranslated;
          const cacheTag = msg.result.fromCache ? ' · 缓存' : '';
          setResultMeta(
            msg.result.detectedSourceLang +
              ' → ' +
              msg.result.targetLang +
              ' · ' +
              formatShortProvider(msg.result.providerId) +
              cacheTag,
          );
          setResultActionsEnabled(lastTranslated.length > 0);
          return;
        }

        if (msg.type === 'translateError') {
          setTranslating(false);
          lastTranslated = '';
          resultText.className = 'result-text error';
          resultText.textContent = msg.error || '翻译失败';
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
