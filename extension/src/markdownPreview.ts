import { randomBytes } from 'node:crypto';
import * as vscode from 'vscode';
import {
  getMarkdownDefaultViewMode,
  updateMarkdownDefaultViewMode,
} from './config';
import type { DocSyncManager } from './docSync';
import { sanitizeNonceBytes, ScrollSyncLock } from './helpers';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import {
  RpcErrorCodes,
  RpcMethods,
  type MarkdownRenderRequest,
  type MarkdownRenderResponse,
  type MarkdownViewMode,
} from './types';

function createNonce(): string {
  return sanitizeNonceBytes(randomBytes(24).toString('base64'));
}

interface PreviewWebviewMessage {
  type: 'ready' | 'toggleViewMode' | 'scroll' | 'refresh';
  mode?: MarkdownViewMode;
  line?: number;
}

export class MarkdownPreviewManager implements vscode.Disposable {
  private panel: vscode.WebviewPanel | null = null;
  private activeUri: string | null = null;
  private viewMode: MarkdownViewMode = getMarkdownDefaultViewMode();
  private knownBlockHashes: string[] = [];
  private debounceTimer: NodeJS.Timeout | null = null;
  private readonly scrollLock = new ScrollSyncLock(300);
  private readonly disposables: vscode.Disposable[] = [];
  private webviewReady = false;
  private inFlightCancel: (() => void) | null = null;
  private renderSeq = 0;

  constructor(
    private readonly rpc: RpcClient,
    private readonly docSync: DocSyncManager,
    private readonly logger: Logger,
  ) {
    this.disposables.push(
      vscode.workspace.onDidChangeTextDocument((event) => {
        if (this.panel && this.activeUri === event.document.uri.toString()) {
          this.scheduleRender(false);
        }
      }),
      vscode.window.onDidChangeTextEditorVisibleRanges((event) => {
        if (!this.panel || !this.webviewReady) {
          return;
        }
        if (event.textEditor.document.uri.toString() !== this.activeUri) {
          return;
        }
        const cfg = vscode.workspace.getConfiguration('rstrans');
        if (!cfg.get<boolean>('markdown.syncScroll', true)) {
          return;
        }
        if (!this.scrollLock.tryAcquire('editor')) {
          return;
        }
        const topLine = event.visibleRanges[0]?.start.line ?? 0;
        void this.panel.webview.postMessage({ type: 'scrollToLine', line: topLine });
      }),
      vscode.window.onDidChangeActiveTextEditor((editor) => {
        if (
          this.panel &&
          editor &&
          editor.document.languageId === 'markdown' &&
          editor.document.uri.toString() !== this.activeUri
        ) {
          this.cancelPending();
          this.activeUri = editor.document.uri.toString();
          this.knownBlockHashes = [];
          this.panel.title = `RsTrans 预览: ${getBaseName(editor.document.fileName)}`;
          this.scheduleRender(true);
        }
      }),
    );
  }

  async open(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor || editor.document.languageId !== 'markdown') {
      vscode.window.showWarningMessage('RsTrans: 请先打开一个 Markdown 文件。');
      return;
    }

    this.activeUri = editor.document.uri.toString();
    this.viewMode = getMarkdownDefaultViewMode();
    this.knownBlockHashes = [];

    if (this.panel) {
      this.panel.title = `RsTrans 预览: ${getBaseName(editor.document.fileName)}`;
      this.panel.reveal(vscode.ViewColumn.Beside, true);
      void this.panel.webview.postMessage({ type: 'setMode', mode: this.viewMode });
      this.scheduleRender(true);
      return;
    }

    this.webviewReady = false;
    this.panel = vscode.window.createWebviewPanel(
      'rstransMarkdownPreview',
      `RsTrans 预览: ${getBaseName(editor.document.fileName)}`,
      vscode.ViewColumn.Beside,
      {
        enableScripts: true,
        retainContextWhenHidden: true,
        localResourceRoots: [],
      },
    );

    const nonce = createNonce();
    this.panel.webview.html = this.buildHtml(this.panel.webview, nonce);

    const msgSub = this.panel.webview.onDidReceiveMessage((msg: PreviewWebviewMessage) => {
      void this.handleMessage(msg);
    });
    const disposeSub = this.panel.onDidDispose(() => {
      msgSub.dispose();
      disposeSub.dispose();
      this.cancelPending();
      this.panel = null;
      this.webviewReady = false;
      this.knownBlockHashes = [];
    });
  }

  syncViewModeFromConfig(): void {
    const mode = getMarkdownDefaultViewMode();
    if (mode !== this.viewMode) {
      this.viewMode = mode;
      this.knownBlockHashes = [];
      if (this.panel && this.webviewReady) {
        void this.panel.webview.postMessage({ type: 'setMode', mode });
        this.scheduleRender(true);
      }
    }
  }

  private async handleMessage(msg: PreviewWebviewMessage): Promise<void> {
    if (!msg || typeof msg !== 'object') {
      return;
    }

    if (msg.type === 'ready') {
      this.webviewReady = true;
      void this.panel?.webview.postMessage({ type: 'setMode', mode: this.viewMode });
      this.scheduleRender(true);
      return;
    }

    if (msg.type === 'refresh') {
      this.cancelPending();
      this.knownBlockHashes = [];
      this.scheduleRender(true);
      return;
    }

    if (msg.type === 'toggleViewMode') {
      const next: MarkdownViewMode =
        msg.mode === 'bilingual' || msg.mode === 'replace'
          ? msg.mode
          : this.viewMode === 'bilingual'
            ? 'replace'
            : 'bilingual';
      this.cancelPending();
      this.viewMode = next;
      this.knownBlockHashes = [];
      await updateMarkdownDefaultViewMode(next);
      void this.panel?.webview.postMessage({ type: 'setMode', mode: next });
      this.scheduleRender(true);
      return;
    }

    if (msg.type === 'scroll' && typeof msg.line === 'number') {
      const cfg = vscode.workspace.getConfiguration('rstrans');
      if (!cfg.get<boolean>('markdown.syncScroll', true)) {
        return;
      }
      if (!this.scrollLock.tryAcquire('preview')) {
        return;
      }
      const editor = vscode.window.visibleTextEditors.find(
        (e) => e.document.uri.toString() === this.activeUri,
      );
      if (editor) {
        const clamped = Math.max(0, Math.min(editor.document.lineCount - 1, Math.floor(msg.line)));
        const range = new vscode.Range(clamped, 0, clamped, 0);
        editor.revealRange(range, vscode.TextEditorRevealType.AtTop);
      }
    }
  }

  private scheduleRender(immediate: boolean): void {
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    const cfg = vscode.workspace.getConfiguration('rstrans');
    const delay = immediate ? 0 : Math.max(0, cfg.get<number>('markdown.editDebounceMs', 400));
    this.debounceTimer = setTimeout(() => {
      this.debounceTimer = null;
      void this.renderNow();
    }, delay);
  }

  private async renderNow(): Promise<void> {
    if (!this.panel || !this.webviewReady || !this.activeUri) {
      return;
    }
    if (!this.rpc.isConnected()) {
      void this.panel.webview.postMessage({
        type: 'status',
        text: '守护进程未连接，请稍候或执行“重启守护进程”。',
      });
      return;
    }

    const doc = vscode.workspace.textDocuments.find(
      (d) => d.uri.toString() === this.activeUri,
    );
    if (!doc) {
      return;
    }
    if (!this.docSync.ensureSynced(doc)) {
      return;
    }

    if (this.inFlightCancel) {
      this.inFlightCancel();
      this.inFlightCancel = null;
    }

    const seq = ++this.renderSeq;
    const requestedUri = this.activeUri;
    const requestedViewMode = this.viewMode;
    const params: MarkdownRenderRequest = {
      uri: requestedUri,
      version: doc.version,
      viewMode: requestedViewMode,
      knownBlockHashes: this.knownBlockHashes,
    };

    void this.panel.webview.postMessage({ type: 'status', text: '正在渲染...' });
    const handle = this.rpc.requestWithHandle<MarkdownRenderResponse>(
      RpcMethods.MARKDOWN_RENDER,
      params,
      30_000,
    );
    this.inFlightCancel = handle.cancel;

    try {
      const res = await handle.promise;
      if (
        seq !== this.renderSeq ||
        this.activeUri !== requestedUri ||
        this.viewMode !== requestedViewMode
      ) {
        return;
      }
      this.knownBlockHashes = res.blockOrder;
      void this.panel?.webview.postMessage({
        type: 'patch',
        payload: res,
      });
    } catch (err) {
      if (
        seq !== this.renderSeq ||
        (err instanceof JsonRpcError && err.code === RpcErrorCodes.REQUEST_CANCELLED)
      ) {
        return;
      }
      this.logger.warn('markdown', `Markdown render failed: ${String(err)}`);
      void this.panel?.webview.postMessage({
        type: 'status',
        text: `渲染失败: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      if (this.inFlightCancel === handle.cancel) {
        this.inFlightCancel = null;
      }
    }
  }

  private cancelPending(): void {
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    if (this.inFlightCancel) {
      this.inFlightCancel();
      this.inFlightCancel = null;
    }
  }

  private buildHtml(webview: vscode.Webview, nonce: string): string {
    const csp = `default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src 'nonce-${nonce}'; img-src ${webview.cspSource} data: https:;`;

    return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="${csp}" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>RsTrans Markdown 预览</title>
  <style>
    :root {
      color-scheme: light dark;
    }
    * {
      box-sizing: border-box;
    }
    body {
      margin: 0;
      padding: 0;
      font-family: var(--vscode-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
      font-size: var(--vscode-font-size, 14px);
      line-height: 1.65;
      color: var(--vscode-editor-foreground);
      background: var(--vscode-editor-background);
    }
    .toolbar {
      position: sticky;
      top: 0;
      z-index: 10;
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 8px 16px;
      background: var(--vscode-editorWidget-background, var(--vscode-editor-background));
      border-bottom: 1px solid var(--vscode-panel-border, var(--vscode-widget-border, rgba(127,127,127,0.25)));
    }
    .toolbar-actions {
      display: flex;
      align-items: center;
      gap: 6px;
    }
    button {
      border: 1px solid var(--vscode-button-border, transparent);
      background: var(--vscode-button-secondaryBackground, rgba(127,127,127,0.18));
      color: var(--vscode-button-secondaryForeground, var(--vscode-editor-foreground));
      padding: 4px 10px;
      border-radius: 3px;
      cursor: pointer;
      font-size: 12px;
    }
    button:hover {
      background: var(--vscode-button-secondaryHoverBackground, rgba(127,127,127,0.3));
    }
    button.active {
      background: var(--vscode-button-background);
      color: var(--vscode-button-foreground);
    }
    .status {
      font-size: 12px;
      color: var(--vscode-descriptionForeground);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    main {
      max-width: 920px;
      margin: 0 auto;
      padding: 16px 24px 64px;
    }
    .rst-block {
      margin-bottom: 0.9em;
    }
    .rst-block h1, .rst-block h2, .rst-block h3, .rst-block h4, .rst-block h5, .rst-block h6 {
      margin: 1.2em 0 0.5em;
      font-weight: 600;
      line-height: 1.3;
    }
    .rst-block h1 {
      font-size: 1.8em;
      padding-bottom: 0.3em;
      border-bottom: 1px solid var(--vscode-panel-border, rgba(127,127,127,0.25));
    }
    .rst-block h2 {
      font-size: 1.45em;
      padding-bottom: 0.2em;
      border-bottom: 1px solid var(--vscode-panel-border, rgba(127,127,127,0.2));
    }
    .rst-tr {
      margin-top: 0.35em;
      padding: 6px 10px;
      border-left: 3px solid var(--vscode-textLink-foreground, #3794ff);
      background: var(--vscode-textBlockQuote-background, rgba(127,127,127,0.08));
      border-radius: 0 3px 3px 0;
      color: var(--vscode-editor-foreground);
    }
    blockquote {
      margin: 0.6em 0;
      padding: 4px 12px;
      border-left: 3px solid var(--vscode-textBlockQuote-border, rgba(127,127,127,0.45));
      background: var(--vscode-textBlockQuote-background, rgba(127,127,127,0.08));
      color: var(--vscode-descriptionForeground);
    }
    pre {
      padding: 12px;
      border-radius: 4px;
      overflow-x: auto;
      background: var(--vscode-textCodeBlock-background, rgba(127,127,127,0.12));
      font-family: var(--vscode-editor-font-family, monospace);
      font-size: 0.92em;
      line-height: 1.5;
    }
    code {
      font-family: var(--vscode-editor-font-family, monospace);
      background: var(--vscode-textCodeBlock-background, rgba(127,127,127,0.12));
      padding: 0.1em 0.35em;
      border-radius: 3px;
      font-size: 0.92em;
    }
    pre code {
      background: transparent;
      padding: 0;
    }
    table {
      border-collapse: collapse;
      width: 100%;
      margin: 0.8em 0;
    }
    th, td {
      border: 1px solid var(--vscode-panel-border, rgba(127,127,127,0.3));
      padding: 6px 10px;
      text-align: left;
    }
    th {
      background: var(--vscode-editorWidget-background, rgba(127,127,127,0.12));
      font-weight: 600;
    }
    a {
      color: var(--vscode-textLink-foreground);
    }
    .math-inline {
      font-family: "Cambria Math", "STIX Two Math", Georgia, serif;
      padding: 0 3px;
      border-radius: 3px;
      background: var(--vscode-textCodeBlock-background, rgba(127,127,127,0.1));
    }
    .math-block {
      display: block;
      margin: 0.8em 0;
      padding: 10px 14px;
      text-align: center;
      overflow-x: auto;
      font-family: "Cambria Math", "STIX Two Math", Georgia, serif;
      background: var(--vscode-textCodeBlock-background, rgba(127,127,127,0.1));
      border-left: 3px solid var(--vscode-symbolIcon-numberForeground, rgba(127,127,127,0.5));
      border-radius: 0 4px 4px 0;
      white-space: pre-wrap;
    }
    .empty {
      color: var(--vscode-descriptionForeground);
      font-style: italic;
      padding: 24px 0;
    }
  </style>
</head>
<body>
  <header class="toolbar">
    <div class="toolbar-actions">
      <button id="btnBilingual" type="button">双语对照</button>
      <button id="btnReplace" type="button">仅看译文</button>
      <button id="btnRefresh" type="button">刷新</button>
    </div>
    <span id="status" class="status">准备就绪</span>
  </header>
  <main id="content">
    <p class="empty">正在等待 RsTrans 守护进程渲染 Markdown...</p>
  </main>
  <script nonce="${nonce}">
    (() => {
      const vscode = acquireVsCodeApi();
      const contentEl = document.getElementById('content');
      const statusEl = document.getElementById('status');
      const btnBilingual = document.getElementById('btnBilingual');
      const btnReplace = document.getElementById('btnReplace');
      const btnRefresh = document.getElementById('btnRefresh');

      const htmlByHash = new Map();
      let suppressScrollUntil = 0;

      function setModeButtons(mode) {
        btnBilingual.classList.toggle('active', mode === 'bilingual');
        btnReplace.classList.toggle('active', mode === 'replace');
      }

      btnBilingual.addEventListener('click', () => {
        vscode.postMessage({ type: 'toggleViewMode', mode: 'bilingual' });
      });
      btnReplace.addEventListener('click', () => {
        vscode.postMessage({ type: 'toggleViewMode', mode: 'replace' });
      });
      btnRefresh.addEventListener('click', () => {
        htmlByHash.clear();
        vscode.postMessage({ type: 'refresh' });
      });

      function applyPatch(payload) {
        setModeButtons(payload.viewMode);
        const patches = Array.isArray(payload.patches) ? payload.patches : [];
        const emptyEl = contentEl.querySelector(':scope > p.empty');
        if (emptyEl) {
          emptyEl.remove();
        }

        for (const p of patches) {
          if (!p.unchanged) {
            htmlByHash.set(p.hash, p.html);
          }
        }

        for (let i = 0; i < patches.length; i++) {
          const p = patches[i];
          const existing = contentEl.children[i];
          if (
            existing &&
            existing.tagName === 'SECTION' &&
            existing.dataset.hash === p.hash &&
            p.unchanged
          ) {
            existing.dataset.sourceLine = String(p.startLine);
            existing.dataset.endLine = String(p.endLine);
            continue;
          }
          const wrapper = document.createElement('section');
          wrapper.className = 'rst-block';
          wrapper.dataset.hash = p.hash;
          wrapper.dataset.sourceLine = String(p.startLine);
          wrapper.dataset.endLine = String(p.endLine);
          wrapper.innerHTML = p.unchanged ? (htmlByHash.get(p.hash) || '') : p.html;
          if (existing) {
            contentEl.replaceChild(wrapper, existing);
          } else {
            contentEl.appendChild(wrapper);
          }
        }

        while (contentEl.children.length > patches.length) {
          contentEl.lastElementChild.remove();
        }

        const validHashes = new Set(payload.blockOrder);
        for (const key of Array.from(htmlByHash.keys())) {
          if (!validHashes.has(key)) {
            htmlByHash.delete(key);
          }
        }

        if (patches.length === 0) {
          const empty = document.createElement('p');
          empty.className = 'empty';
          empty.textContent = '当前文档为空。';
          contentEl.appendChild(empty);
        }
        statusEl.textContent = '缓存 ' + payload.cacheHits + ' · 翻译 ' + payload.networkTranslated;
      }

      let scrollTimer = null;
      window.addEventListener('scroll', () => {
        if (Date.now() < suppressScrollUntil) {
          return;
        }
        if (scrollTimer) {
          clearTimeout(scrollTimer);
        }
        scrollTimer = setTimeout(() => {
          const blocks = contentEl.querySelectorAll(':scope > section.rst-block[data-source-line]');
          const threshold = window.scrollY + 60;
          let currentLine = 0;
          for (const el of blocks) {
            const top = el.getBoundingClientRect().top + window.scrollY;
            if (top <= threshold) {
              currentLine = Number(el.getAttribute('data-source-line') || '0');
            } else {
              break;
            }
          }
          vscode.postMessage({ type: 'scroll', line: currentLine });
        }, 50);
      }, { passive: true });

      window.addEventListener('message', (event) => {
        const msg = event.data;
        if (!msg || typeof msg !== 'object') {
          return;
        }
        if (msg.type === 'setMode') {
          setModeButtons(msg.mode);
          return;
        }
        if (msg.type === 'status') {
          statusEl.textContent = msg.text || '';
          return;
        }
        if (msg.type === 'patch' && msg.payload) {
          applyPatch(msg.payload);
          return;
        }
        if (msg.type === 'scrollToLine' && typeof msg.line === 'number') {
          const blocks = contentEl.querySelectorAll(':scope > section.rst-block[data-source-line]');
          let target = null;
          for (const el of blocks) {
            const line = Number(el.getAttribute('data-source-line') || '0');
            if (line >= msg.line) {
              target = el;
              break;
            }
            target = el;
          }
          if (target) {
            suppressScrollUntil = Date.now() + 300;
            target.scrollIntoView({ block: 'start', behavior: 'auto' });
          }
        }
      });

      vscode.postMessage({ type: 'ready' });
    })();
  </script>
</body>
</html>`;
  }

  dispose(): void {
    this.cancelPending();
    if (this.panel) {
      this.panel.dispose();
      this.panel = null;
    }
    for (const d of this.disposables) {
      d.dispose();
    }
    this.disposables.length = 0;
  }
}

function getBaseName(filePath: string): string {
  const parts = filePath.split(/[/\\]/);
  return parts[parts.length - 1] || filePath;
}
