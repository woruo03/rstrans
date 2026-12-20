import * as vscode from 'vscode';
import { getSecondaryLanguage, getTargetLanguage } from './config';
import { formatShortProviderName } from './helpers';
import { getMessages, getUiLocale } from './i18n';
import { buildSidebarWebviewStrings, SUPPORTED_LANGUAGES } from './i18nCore';
import type { Logger } from './logger';
import type { RpcClient } from './rpcClient';
import {
  RpcMethods,
  type HistoryEntry,
  type HistoryListResponse,
  type NamingStyle,
  type TextTranslateResponse,
  type VarNameResponse,
} from './types';
import { createNonce, serializeForInlineScript } from './webviewUtils';

interface SidebarToHostMessage {
  type:
    | 'ready'
    | 'translate'
    | 'cancelTranslate'
    | 'varName'
    | 'copy'
    | 'pullSelection'
    | 'replaceSelection'
    | 'searchHistory'
    | 'clearHistory';
  text?: string;
  sourceLang?: string;
  targetLang?: string;
  query?: string;
  styles?: NamingStyle[];
}

export class SidebarViewProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  public static readonly viewId = 'rstrans.translateView';

  private view?: vscode.WebviewView;
  private inFlightCancel?: () => void;
  private translateSeq = 0;
  private currentSourceLang = 'auto';
  private currentTargetLang = getTargetLanguage();
  private currentSecondaryLang = getSecondaryLanguage();
  private readonly viewDisposables: vscode.Disposable[] = [];

  constructor(
    private readonly rpc: RpcClient,
    private readonly logger: Logger,
  ) {}

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.disposeViewListeners();
    this.view = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
    };
    webviewView.webview.html = this.buildHtml(webviewView.webview);

    this.viewDisposables.push(
      webviewView.webview.onDidReceiveMessage((msg: SidebarToHostMessage) => {
        void this.handleMessage(msg);
      }),
      webviewView.onDidDispose(() => {
        this.cancelInFlight();
        this.disposeViewListeners();
        this.view = undefined;
      }),
    );
  }

  updateLanguages(update: {
    sourceLang?: string;
    targetLang?: string;
    secondaryLang?: string;
  }): void {
    if (update.sourceLang !== undefined) {
      this.currentSourceLang = update.sourceLang;
    }
    if (update.targetLang !== undefined) {
      this.currentTargetLang = update.targetLang;
    }
    if (update.secondaryLang !== undefined) {
      this.currentSecondaryLang = update.secondaryLang;
    }
    this.pushLangState();
  }

  refreshLocale(): void {
    if (!this.view) {
      return;
    }
    void this.view.webview.postMessage({
      type: 'localeUpdate',
      strings: buildSidebarWebviewStrings(getUiLocale()),
    });
  }

  pullEditorSelection(): void {
    const editor = vscode.window.activeTextEditor;
    if (!editor || editor.selection.isEmpty) {
      vscode.window.setStatusBarMessage(getMessages().sidebar.noSelection, 2500);
      return;
    }
    const text = editor.document.getText(editor.selection);
    void this.view?.webview.postMessage({
      type: 'pulledSelection',
      text,
    });
  }

  async refreshHistory(query = ''): Promise<void> {
    if (!this.view || !this.rpc.isConnected()) {
      return;
    }
    try {
      const resp = await this.rpc.request<HistoryListResponse>(RpcMethods.HISTORY_LIST, {
        query: query || undefined,
        limit: 50,
      });
      const entries = resp.entries.map((e: HistoryEntry) => ({
        ...e,
        providerShortName: formatShortProviderName(e.providerId),
      }));
      void this.view.webview.postMessage({
        type: 'history',
        entries,
      });
    } catch (err) {
      this.logger.debug('sidebar', `History fetch failed: ${String(err)}`);
    }
  }

  private pushLangState(): void {
    if (!this.view) {
      return;
    }
    void this.view.webview.postMessage({
      type: 'langState',
      sourceLang: this.currentSourceLang,
      targetLang: this.currentTargetLang,
      secondaryLang: this.currentSecondaryLang,
    });
  }

  private cancelInFlight(): void {
    if (this.inFlightCancel) {
      this.inFlightCancel();
      this.inFlightCancel = undefined;
    }
  }

  private disposeViewListeners(): void {
    for (const d of this.viewDisposables) {
      d.dispose();
    }
    this.viewDisposables.length = 0;
  }

  private async handleMessage(msg: SidebarToHostMessage): Promise<void> {
    switch (msg.type) {
      case 'ready':
        this.pushLangState();
        this.refreshLocale();
        await this.refreshHistory();
        break;
      case 'translate':
        await this.handleTranslate(msg.text ?? '', msg.sourceLang, msg.targetLang);
        break;
      case 'cancelTranslate':
        this.translateSeq += 1;
        this.cancelInFlight();
        void this.view?.webview.postMessage({ type: 'translateCancelled' });
        break;
      case 'varName':
        await this.handleVarName(msg.text ?? '', msg.styles);
        break;
      case 'copy':
        if (typeof msg.text === 'string' && msg.text.length > 0) {
          await vscode.env.clipboard.writeText(msg.text);
        }
        break;
      case 'pullSelection':
        this.pullEditorSelection();
        break;
      case 'replaceSelection':
        await this.handleReplaceSelection(msg.text ?? '');
        break;
      case 'searchHistory':
        await this.refreshHistory(msg.query ?? '');
        break;
      case 'clearHistory':
        if (this.rpc.isConnected()) {
          try {
            await this.rpc.request(RpcMethods.HISTORY_CLEAR, {}, 10_000);
            await this.refreshHistory();
          } catch (err) {
            this.logger.warn('sidebar', `Clear history failed: ${String(err)}`);
          }
        }
        break;
    }
  }

  private async handleTranslate(
    text: string,
    sourceLang?: string,
    targetLang?: string,
  ): Promise<void> {
    if (!this.view) {
      return;
    }
    const trimmed = text.trim();
    if (!trimmed) {
      return;
    }
    if (!this.rpc.isConnected()) {
      void this.view.webview.postMessage({
        type: 'translateError',
        error: getMessages().sidebar.daemonNotReady,
      });
      return;
    }

    const seq = ++this.translateSeq;
    this.cancelInFlight();
    const { promise, cancel } = this.rpc.requestWithHandle<TextTranslateResponse>(
      RpcMethods.TRANSLATE_TEXT,
      {
        text: trimmed,
        sourceLang: sourceLang || 'auto',
        targetLang: targetLang || getTargetLanguage(),
        recordHistory: true,
      },
      30_000,
    );
    this.inFlightCancel = cancel;

    try {
      const resp = await promise;
      if (seq !== this.translateSeq) {
        return;
      }
      void this.view.webview.postMessage({
        type: 'translateResult',
        translated: resp.translatedText,
        detectedSourceLang: resp.detectedSourceLang,
        targetLang: targetLang || getTargetLanguage(),
        providerId: resp.providerId,
        providerShortName: formatShortProviderName(resp.providerId),
        fromCache: resp.fromCache,
      });
      await this.refreshHistory();
    } catch (err) {
      if (seq !== this.translateSeq) {
        return;
      }
      const message = err instanceof Error ? err.message : String(err);
      void this.view.webview.postMessage({
        type: 'translateError',
        error: message,
      });
    } finally {
      if (this.inFlightCancel === cancel) {
        this.inFlightCancel = undefined;
      }
    }
  }

  private async handleVarName(text: string, styles?: NamingStyle[]): Promise<void> {
    if (!this.view || !text.trim() || !this.rpc.isConnected()) {
      return;
    }
    try {
      const resp = await this.rpc.request<VarNameResponse>(
        RpcMethods.TRANSLATE_VAR_NAME,
        {
          text: text.trim(),
          styles: styles ?? ['camelCase', 'snake_case', 'PascalCase', 'SCREAMING_SNAKE_CASE'],
        },
        20_000,
      );
      const formatted = resp.candidates.map((c) => `${c.style}: ${c.name}`).join('\n');
      void this.view.webview.postMessage({
        type: 'translateResult',
        translated: formatted,
        detectedSourceLang: 'auto',
        targetLang: 'var',
        providerId: resp.providerId,
        providerShortName: formatShortProviderName(resp.providerId),
        fromCache: false,
      });
    } catch (err) {
      void this.view.webview.postMessage({
        type: 'translateError',
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  private async handleReplaceSelection(translated: string): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor || editor.selection.isEmpty || !translated) {
      vscode.window.setStatusBarMessage(getMessages().sidebar.noActiveEditor, 2500);
      return;
    }
    const ok = await editor.edit((builder) => {
      builder.replace(editor.selection, translated);
    });
    if (ok) {
      vscode.window.setStatusBarMessage(getMessages().sidebar.inserted, 2000);
    }
  }

  private buildHtml(webview: vscode.Webview): string {
    const nonce = createNonce();
    const stringsJson = serializeForInlineScript(buildSidebarWebviewStrings(getUiLocale()));
    const langsJson = serializeForInlineScript(SUPPORTED_LANGUAGES);

    return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src 'nonce-${nonce}';" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <style>
    * { box-sizing: border-box; }
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      overflow-x: hidden;
      font-family: var(--vscode-font-family);
      font-size: var(--vscode-font-size, 13px);
      color: var(--vscode-foreground);
      background: transparent;
    }
    .wrap {
      display: flex;
      flex-direction: column;
      gap: 8px;
      padding: 6px 8px 10px;
      width: 100%;
      min-width: 0;
    }
    /* Language row: strictly bounded, never overflows narrow sidebars */
    .lang-row {
      display: grid;
      grid-template-columns: minmax(0, 1fr) 24px minmax(0, 1fr);
      align-items: center;
      gap: 4px;
      width: 100%;
      min-width: 0;
    }
    select {
      width: 100%;
      min-width: 0;
      height: 26px;
      padding: 0 4px;
      border-radius: 3px;
      border: 1px solid var(--vscode-dropdown-border, var(--vscode-widget-border, rgba(128,128,128,0.35)));
      background: var(--vscode-dropdown-background);
      color: var(--vscode-dropdown-foreground);
      font-family: inherit;
      font-size: 12px;
      text-overflow: ellipsis;
      outline: none;
    }
    select:focus {
      border-color: var(--vscode-focusBorder);
    }
    .swap-btn {
      width: 24px;
      height: 24px;
      padding: 0;
      border: none;
      border-radius: 3px;
      background: transparent;
      color: var(--vscode-descriptionForeground);
      cursor: pointer;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      font-size: 13px;
    }
    .swap-btn:hover {
      background: var(--vscode-toolbar-hoverBackground);
      color: var(--vscode-foreground);
    }
    /* CPH-inspired compact flat panels */
    .box {
      display: flex;
      flex-direction: column;
      gap: 6px;
      padding: 7px;
      border-radius: 3px;
      background: var(--vscode-sideBarSectionHeader-background, rgba(128,128,128,0.06));
      border: 1px solid var(--vscode-panel-border, rgba(128,128,128,0.22));
      min-width: 0;
    }
    .box-head {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 6px;
      min-width: 0;
    }
    .box-title {
      font-size: 11px;
      font-weight: 600;
      color: var(--vscode-descriptionForeground);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .link-group {
      display: flex;
      align-items: center;
      gap: 6px;
      flex-shrink: 0;
    }
    .link-btn {
      border: none;
      background: transparent;
      color: var(--vscode-textLink-foreground);
      font-size: 11px;
      padding: 1px 2px;
      cursor: pointer;
      white-space: nowrap;
    }
    .link-btn:hover {
      text-decoration: underline;
    }
    .link-btn:disabled {
      opacity: 0.45;
      cursor: default;
      text-decoration: none;
    }
    textarea {
      width: 100%;
      min-width: 0;
      min-height: 68px;
      max-height: 180px;
      resize: vertical;
      padding: 6px;
      border-radius: 3px;
      border: 1px solid var(--vscode-input-border, rgba(128,128,128,0.35));
      background: var(--vscode-input-background);
      color: var(--vscode-input-foreground);
      font-family: inherit;
      font-size: 12px;
      line-height: 1.45;
      outline: none;
    }
    textarea:focus {
      border-color: var(--vscode-focusBorder);
    }
    /* CPH-style flex action bar: wraps gracefully on ultra-narrow sidebars */
    .actions {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
      width: 100%;
      min-width: 0;
    }
    .btn {
      height: 26px;
      padding: 0 10px;
      border-radius: 3px;
      border: 1px solid transparent;
      font-family: inherit;
      font-size: 12px;
      cursor: pointer;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      display: inline-flex;
      align-items: center;
      justify-content: center;
    }
    .btn-primary {
      flex: 1 1 80px;
      background: var(--vscode-button-background);
      color: var(--vscode-button-foreground);
    }
    .btn-primary:hover {
      background: var(--vscode-button-hoverBackground);
    }
    .btn-secondary {
      flex: 0 1 auto;
      background: var(--vscode-button-secondaryBackground);
      color: var(--vscode-button-secondaryForeground);
    }
    .btn-secondary:hover {
      background: var(--vscode-button-secondaryHoverBackground);
    }
    .meta-line {
      font-size: 11px;
      color: var(--vscode-descriptionForeground);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      min-width: 0;
    }
    .meta-line:empty {
      display: none;
    }
    .result-body {
      font-size: 12px;
      line-height: 1.5;
      white-space: pre-wrap;
      word-break: break-word;
      user-select: text;
      min-height: 24px;
      min-width: 0;
    }
    .result-body.placeholder {
      color: var(--vscode-descriptionForeground);
      font-style: italic;
    }
    .result-body.error {
      color: var(--vscode-errorForeground);
    }
    .history-wrap {
      display: flex;
      flex-direction: column;
      gap: 6px;
      min-width: 0;
    }
    .history-head {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 6px;
      min-width: 0;
    }
    .count-pill {
      display: inline-block;
      padding: 0 5px;
      border-radius: 9px;
      font-size: 10px;
      background: var(--vscode-badge-background);
      color: var(--vscode-badge-foreground);
      margin-left: 4px;
    }
    .search-input {
      width: 100%;
      min-width: 0;
      height: 25px;
      padding: 0 7px;
      border-radius: 3px;
      border: 1px solid var(--vscode-input-border, rgba(128,128,128,0.35));
      background: var(--vscode-input-background);
      color: var(--vscode-input-foreground);
      font-family: inherit;
      font-size: 12px;
      outline: none;
    }
    .search-input:focus {
      border-color: var(--vscode-focusBorder);
    }
    .history-list {
      display: flex;
      flex-direction: column;
      gap: 4px;
      min-width: 0;
    }
    .history-item {
      padding: 5px 7px;
      border-radius: 3px;
      border: 1px solid var(--vscode-panel-border, rgba(128,128,128,0.2));
      background: var(--vscode-list-inactiveSelectionBackground, rgba(128,128,128,0.06));
      cursor: pointer;
      min-width: 0;
    }
    .history-item:hover {
      background: var(--vscode-list-hoverBackground);
    }
    .h-src, .h-dst {
      font-size: 11px;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .h-src {
      color: var(--vscode-descriptionForeground);
    }
    .h-dst {
      color: var(--vscode-foreground);
      margin-top: 2px;
    }
    .empty-tip {
      font-size: 11px;
      color: var(--vscode-descriptionForeground);
      text-align: center;
      padding: 8px 0;
    }
  </style>
</head>
<body>
  <div class="wrap">
    <div class="lang-row">
      <select id="sourceLang" aria-label="Source language"></select>
      <button id="swapBtn" class="swap-btn" type="button" title="Swap languages">⇄</button>
      <select id="targetLang" aria-label="Target language"></select>
    </div>

    <div class="box">
      <div class="box-head">
        <span id="labelSource" class="box-title"></span>
        <div class="link-group">
          <button id="pullBtn" class="link-btn" type="button"></button>
          <button id="clearBtn" class="link-btn" type="button"></button>
        </div>
      </div>
      <textarea id="inputText"></textarea>
      <div class="actions">
        <button id="translateBtn" class="btn btn-primary" type="button"></button>
        <button id="varNameBtn" class="btn btn-secondary" type="button"></button>
      </div>
    </div>

    <div class="box">
      <div class="box-head">
        <span id="labelResult" class="box-title"></span>
        <div class="link-group">
          <button id="replaceBtn" class="link-btn" type="button" disabled></button>
          <button id="copyBtn" class="link-btn" type="button" disabled></button>
        </div>
      </div>
      <div id="resultMeta" class="meta-line"></div>
      <div id="resultBody" class="result-body placeholder"></div>
    </div>

    <div class="history-wrap">
      <div class="history-head">
        <span class="box-title"><span id="labelHistory"></span><span id="historyCount" class="count-pill">0</span></span>
        <button id="clearHistoryBtn" class="link-btn" type="button"></button>
      </div>
      <input id="historySearch" class="search-input" type="search" />
      <div id="historyList" class="history-list"></div>
    </div>
  </div>

  <script nonce="${nonce}">
    (function () {
      const vscode = acquireVsCodeApi();
      let S = ${stringsJson};
      const LANGS = ${langsJson};

      let isTranslating = false;
      let currentResult = '';
      let secondaryLang = 'zh-CN';
      let historyTimer = null;
      let copyResetTimer = null;

      const $ = (id) => document.getElementById(id);

      function populateLangSelects() {
        const src = $('sourceLang');
        const dst = $('targetLang');
        const prevSrc = src.value || 'auto';
        const prevDst = dst.value || 'zh-CN';

        src.innerHTML = '';
        const autoOpt = document.createElement('option');
        autoOpt.value = 'auto';
        autoOpt.textContent = S.autoDetect;
        src.appendChild(autoOpt);

        dst.innerHTML = '';
        for (const l of LANGS) {
          const o1 = document.createElement('option');
          o1.value = l.code;
          o1.textContent = l.label;
          src.appendChild(o1);

          const o2 = document.createElement('option');
          o2.value = l.code;
          o2.textContent = l.label;
          dst.appendChild(o2);
        }
        src.value = prevSrc;
        dst.value = prevDst;
      }

      function applyStrings() {
        $('labelSource').textContent = S.sourceLabel;
        $('pullBtn').textContent = S.pullSelection;
        $('clearBtn').textContent = S.clearInput;
        $('inputText').placeholder = S.inputPlaceholder;
        $('translateBtn').textContent = isTranslating ? S.cancelBtn : S.translateBtn;
        $('translateBtn').title = S.shortcutHint;
        $('varNameBtn').textContent = S.varNameBtn;
        $('labelResult').textContent = S.resultLabel;
        $('replaceBtn').textContent = S.replaceSelection;
        $('copyBtn').textContent = S.copyBtn;
        if (!currentResult) {
          $('resultBody').textContent = S.resultPlaceholder;
        }
        $('labelHistory').textContent = S.historyTitle;
        $('clearHistoryBtn').textContent = S.clearHistory;
        $('historySearch').placeholder = S.searchHistoryPlaceholder;
        populateLangSelects();
      }

      function setTranslating(flag) {
        isTranslating = flag;
        $('translateBtn').textContent = flag ? S.cancelBtn : S.translateBtn;
      }

      function renderResult(text, meta, isError) {
        currentResult = isError ? '' : (text || '');
        const body = $('resultBody');
        body.classList.remove('placeholder', 'error');
        if (isError) {
          body.classList.add('error');
          body.textContent = text;
        } else if (currentResult) {
          body.textContent = currentResult;
        } else {
          body.classList.add('placeholder');
          body.textContent = S.resultPlaceholder;
        }
        $('resultMeta').textContent = meta || '';
        $('copyBtn').disabled = !currentResult;
        $('replaceBtn').disabled = !currentResult;
      }

      function triggerTranslate() {
        if (isTranslating) {
          vscode.postMessage({ type: 'cancelTranslate' });
          setTranslating(false);
          return;
        }
        const text = $('inputText').value.trim();
        if (!text) return;
        setTranslating(true);
        renderResult(S.translating, '', false);
        vscode.postMessage({
          type: 'translate',
          text,
          sourceLang: $('sourceLang').value,
          targetLang: $('targetLang').value,
        });
      }

      function renderHistory(entries) {
        const list = $('historyList');
        $('historyCount').textContent = String(entries.length);
        list.innerHTML = '';
        if (!entries.length) {
          const empty = document.createElement('div');
          empty.className = 'empty-tip';
          empty.textContent = S.noHistory;
          list.appendChild(empty);
          return;
        }
        for (const item of entries) {
          const el = document.createElement('div');
          el.className = 'history-item';
          const src = document.createElement('div');
          src.className = 'h-src';
          src.textContent = item.sourceText;
          const dst = document.createElement('div');
          dst.className = 'h-dst';
          dst.textContent = item.translatedText;
          el.appendChild(src);
          el.appendChild(dst);
          el.addEventListener('click', () => {
            $('inputText').value = item.sourceText;
            const meta = (item.sourceLang || 'auto') + ' → ' + (item.targetLang || '') +
              (item.providerShortName ? ' · ' + item.providerShortName : '');
            renderResult(item.translatedText, meta, false);
          });
          list.appendChild(el);
        }
      }

      $('translateBtn').addEventListener('click', triggerTranslate);
      $('varNameBtn').addEventListener('click', () => {
        const text = $('inputText').value.trim();
        if (!text) return;
        renderResult(S.translating, '', false);
        vscode.postMessage({ type: 'varName', text });
      });
      $('inputText').addEventListener('keydown', (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
          e.preventDefault();
          triggerTranslate();
        }
      });
      $('pullBtn').addEventListener('click', () => vscode.postMessage({ type: 'pullSelection' }));
      $('clearBtn').addEventListener('click', () => {
        $('inputText').value = '';
        renderResult('', '', false);
        $('inputText').focus();
      });
      $('copyBtn').addEventListener('click', () => {
        if (!currentResult) return;
        vscode.postMessage({ type: 'copy', text: currentResult });
        $('copyBtn').textContent = S.copiedBtn;
        clearTimeout(copyResetTimer);
        copyResetTimer = setTimeout(() => { $('copyBtn').textContent = S.copyBtn; }, 1400);
      });
      $('replaceBtn').addEventListener('click', () => {
        if (!currentResult) return;
        vscode.postMessage({ type: 'replaceSelection', text: currentResult });
      });
      $('swapBtn').addEventListener('click', () => {
        const src = $('sourceLang');
        const dst = $('targetLang');
        if (src.value === 'auto') {
          const prevDst = dst.value;
          dst.value = prevDst === secondaryLang ? 'en' : secondaryLang;
        } else {
          const tmp = src.value;
          src.value = dst.value;
          dst.value = tmp;
        }
      });
      $('clearHistoryBtn').addEventListener('click', () => {
        vscode.postMessage({ type: 'clearHistory' });
      });
      $('historySearch').addEventListener('input', (e) => {
        clearTimeout(historyTimer);
        const q = e.target.value;
        historyTimer = setTimeout(() => {
          vscode.postMessage({ type: 'searchHistory', query: q });
        }, 200);
      });

      window.addEventListener('message', (event) => {
        const msg = event.data;
        if (!msg) return;
        if (msg.type === 'localeUpdate') {
          S = msg.strings;
          applyStrings();
        } else if (msg.type === 'langState') {
          if (msg.secondaryLang) secondaryLang = msg.secondaryLang;
          if (msg.sourceLang) $('sourceLang').value = msg.sourceLang;
          if (msg.targetLang) $('targetLang').value = msg.targetLang;
        } else if (msg.type === 'pulledSelection') {
          $('inputText').value = msg.text || '';
          $('inputText').focus();
        } else if (msg.type === 'translateResult') {
          setTranslating(false);
          const meta = (msg.detectedSourceLang || 'auto') + ' → ' + (msg.targetLang || '') +
            ' · ' + (msg.providerShortName || msg.providerId || '') +
            (msg.fromCache ? ' · ' + S.cacheTag : '');
          renderResult(msg.translated || '', meta, false);
        } else if (msg.type === 'translateError') {
          setTranslating(false);
          renderResult(msg.error || 'Error', '', true);
        } else if (msg.type === 'translateCancelled') {
          setTranslating(false);
        } else if (msg.type === 'history') {
          renderHistory(msg.entries || []);
        }
      });

      applyStrings();
      vscode.postMessage({ type: 'ready' });
    })();
  </script>
</body>
</html>`;
  }

  dispose(): void {
    this.cancelInFlight();
    this.disposeViewListeners();
  }
}
