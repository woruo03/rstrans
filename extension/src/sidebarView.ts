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

interface SidebarMessage {
  type: 'ready' | 'translate' | 'copy' | 'searchHistory' | 'clearHistory';
  text?: string;
  sourceLang?: string;
  targetLang?: string;
  query?: string;
}

export class SidebarViewProvider implements vscode.WebviewViewProvider {
  public static readonly viewId = 'rstrans.sidebarView';
  private view: vscode.WebviewView | null = null;
  private activeTranslateCancel: (() => void) | null = null;
  private translateSeq = 0;
  private historySeq = 0;

  constructor(
    private readonly rpc: RpcClient,
    private readonly logger: Logger,
  ) {}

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
      void this.view?.webview.postMessage({
        type: 'initLangs',
        sourceLang: cfg.get<string>('languages.source', 'auto'),
        targetLang: cfg.get<string>('languages.target', 'zh-CN'),
      });
      await this.refreshHistory();
      return;
    }

    if (msg.type === 'copy' && typeof msg.text === 'string') {
      await vscode.env.clipboard.writeText(msg.text);
      vscode.window.setStatusBarMessage('RsTrans: 已复制译文。', 2000);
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
    * { box-sizing: border-box; }
    body {
      margin: 0;
      padding: 10px;
      font-family: var(--vscode-font-family, sans-serif);
      font-size: var(--vscode-font-size, 13px);
      color: var(--vscode-sideBar-foreground, var(--vscode-foreground));
      background: var(--vscode-sideBar-background, var(--vscode-editor-background));
    }
    .lang-row {
      display: flex;
      align-items: center;
      gap: 6px;
      margin-bottom: 8px;
    }
    select, input, textarea {
      background: var(--vscode-input-background);
      color: var(--vscode-input-foreground);
      border: 1px solid var(--vscode-input-border, rgba(127,127,127,0.35));
      border-radius: 3px;
      font-family: inherit;
      font-size: inherit;
    }
    select {
      flex: 1;
      min-width: 0;
      padding: 4px;
    }
    textarea {
      width: 100%;
      min-height: 82px;
      resize: vertical;
      padding: 6px 8px;
      line-height: 1.45;
    }
    button {
      border: none;
      border-radius: 3px;
      padding: 5px 10px;
      cursor: pointer;
      font-size: 12px;
      background: var(--vscode-button-secondaryBackground, rgba(127,127,127,0.22));
      color: var(--vscode-button-secondaryForeground, var(--vscode-foreground));
    }
    button:hover {
      background: var(--vscode-button-secondaryHoverBackground, rgba(127,127,127,0.32));
    }
    button.primary {
      background: var(--vscode-button-background);
      color: var(--vscode-button-foreground);
    }
    button.primary:hover {
      background: var(--vscode-button-hoverBackground);
    }
    .actions {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 6px;
      margin: 6px 0 10px;
    }
    .result-box {
      padding: 8px;
      border-radius: 3px;
      border: 1px solid var(--vscode-panel-border, rgba(127,127,127,0.25));
      background: var(--vscode-editor-background);
      margin-bottom: 12px;
      min-height: 44px;
      white-space: pre-wrap;
      word-break: break-word;
    }
    .result-meta {
      margin-top: 4px;
      font-size: 11px;
      color: var(--vscode-descriptionForeground);
      display: flex;
      justify-content: space-between;
      align-items: center;
    }
    .error {
      color: var(--vscode-errorForeground);
    }
    .section-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      margin: 12px 0 6px;
      font-weight: 600;
      font-size: 12px;
      text-transform: uppercase;
      color: var(--vscode-descriptionForeground);
    }
    .search-input {
      width: 100%;
      padding: 4px 8px;
      margin-bottom: 8px;
    }
    .history-list {
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .history-item {
      padding: 6px 8px;
      border-radius: 3px;
      border: 1px solid var(--vscode-panel-border, rgba(127,127,127,0.2));
      background: var(--vscode-editor-background);
      cursor: pointer;
    }
    .history-item:hover {
      border-color: var(--vscode-focusBorder);
    }
    .history-src {
      font-size: 12px;
      color: var(--vscode-descriptionForeground);
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .history-dst {
      font-size: 12px;
      margin-top: 2px;
      word-break: break-word;
    }
    .history-meta {
      font-size: 10px;
      color: var(--vscode-descriptionForeground);
      margin-top: 3px;
    }
    .empty {
      font-size: 12px;
      color: var(--vscode-descriptionForeground);
      text-align: center;
      padding: 12px 0;
    }
  </style>
</head>
<body>
  <div class="lang-row">
    <select id="srcLang" aria-label="源语言">
      <option value="auto">自动检测</option>
      <option value="en">English</option>
      <option value="zh-CN">简体中文</option>
      <option value="zh-TW">繁體中文</option>
      <option value="ja">日本語</option>
      <option value="ko">한국어</option>
      <option value="fr">Français</option>
      <option value="de">Deutsch</option>
    </select>
    <button id="btnSwap" type="button" title="互换语言">⇄</button>
    <select id="dstLang" aria-label="目标语言">
      <option value="zh-CN">简体中文</option>
      <option value="en">English</option>
      <option value="zh-TW">繁體中文</option>
      <option value="ja">日本語</option>
      <option value="ko">한국어</option>
      <option value="fr">Français</option>
      <option value="de">Deutsch</option>
    </select>
  </div>

  <textarea id="inputText" placeholder="输入要翻译的文本（Ctrl+Enter 快捷翻译）..."></textarea>
  <div class="actions">
    <button id="btnTranslate" class="primary" type="button">翻译</button>
    <button id="btnCopy" type="button">复制译文</button>
  </div>

  <div class="result-box">
    <div id="resultText" class="empty">译文将显示在这里</div>
    <div class="result-meta">
      <span id="resultMeta"></span>
    </div>
  </div>

  <div class="section-header">
    <span>历史记录</span>
    <button id="btnClearHistory" type="button">清空</button>
  </div>
  <input id="historySearch" class="search-input" type="search" placeholder="搜索历史..." />
  <div id="historyList" class="history-list">
    <div class="empty">暂无历史记录</div>
  </div>

  <script nonce="${nonce}">
    (() => {
      const vscode = acquireVsCodeApi();
      const srcLang = document.getElementById('srcLang');
      const dstLang = document.getElementById('dstLang');
      const btnSwap = document.getElementById('btnSwap');
      const inputText = document.getElementById('inputText');
      const btnTranslate = document.getElementById('btnTranslate');
      const btnCopy = document.getElementById('btnCopy');
      const resultText = document.getElementById('resultText');
      const resultMeta = document.getElementById('resultMeta');
      const historySearch = document.getElementById('historySearch');
      const btnClearHistory = document.getElementById('btnClearHistory');
      const historyList = document.getElementById('historyList');

      let lastTranslated = '';
      let searchTimer = null;

      function doTranslate() {
        const text = inputText.value.trim();
        if (!text) return;
        resultText.className = '';
        resultText.textContent = '翻译中...';
        resultMeta.textContent = '';
        vscode.postMessage({
          type: 'translate',
          text,
          sourceLang: srcLang.value,
          targetLang: dstLang.value,
        });
      }

      btnTranslate.addEventListener('click', doTranslate);
      inputText.addEventListener('keydown', (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
          e.preventDefault();
          doTranslate();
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
        srcLang.value = prevDst;
        dstLang.value = nextDst;
        if (lastTranslated) {
          inputText.value = lastTranslated;
        }
      });

      btnCopy.addEventListener('click', () => {
        if (lastTranslated) {
          vscode.postMessage({ type: 'copy', text: lastTranslated });
        }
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
        historyList.replaceChildren();
        if (!Array.isArray(entries) || entries.length === 0) {
          const empty = document.createElement('div');
          empty.className = 'empty';
          empty.textContent = '暂无匹配的历史记录';
          historyList.appendChild(empty);
          return;
        }
        for (const item of entries) {
          const card = document.createElement('div');
          card.className = 'history-item';

          const src = document.createElement('div');
          src.className = 'history-src';
          src.textContent = item.sourceText;

          const dst = document.createElement('div');
          dst.className = 'history-dst';
          dst.textContent = item.translatedText;

          const meta = document.createElement('div');
          meta.className = 'history-meta';
          meta.textContent = item.sourceLang + ' → ' + item.targetLang + ' · ' + item.providerId;

          card.appendChild(src);
          card.appendChild(dst);
          card.appendChild(meta);
          card.addEventListener('click', () => {
            inputText.value = item.sourceText;
            lastTranslated = item.translatedText;
            resultText.className = '';
            resultText.textContent = item.translatedText;
            resultMeta.textContent = item.sourceLang + ' → ' + item.targetLang + ' · ' + item.providerId;
          });
          historyList.appendChild(card);
        }
      }

      window.addEventListener('message', (event) => {
        const msg = event.data;
        if (!msg || typeof msg !== 'object') return;
        if (msg.type === 'initLangs') {
          if (msg.sourceLang) srcLang.value = msg.sourceLang;
          if (msg.targetLang) dstLang.value = msg.targetLang;
          return;
        }
        if (msg.type === 'translateResult' && msg.result) {
          lastTranslated = msg.result.translatedText;
          resultText.className = '';
          resultText.textContent = lastTranslated;
          const cacheTag = msg.result.fromCache ? ' · 缓存' : '';
          resultMeta.textContent =
            msg.result.detectedSourceLang + ' → ' + msg.result.targetLang + ' · ' + msg.result.providerId + cacheTag;
          return;
        }
        if (msg.type === 'translateError') {
          lastTranslated = '';
          resultText.className = 'error';
          resultText.textContent = msg.error || '翻译失败';
          resultMeta.textContent = '';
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
