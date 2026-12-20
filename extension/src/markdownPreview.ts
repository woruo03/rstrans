import * as vscode from 'vscode';
import {
  getMarkdownDefaultViewMode,
  updateMarkdownDefaultViewMode,
} from './config';
import type { DocSyncManager } from './docSync';
import { ScrollSyncLock } from './helpers';
import { getMessages, getUiLocale } from './i18n';
import { buildMarkdownWebviewStrings } from './i18nCore';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import {
  RpcErrorCodes,
  RpcMethods,
  type MarkdownRenderRequest,
  type MarkdownRenderResponse,
  type MarkdownViewMode,
} from './types';
import { createNonce, escapeHtml, serializeForInlineScript } from './webviewUtils';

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
          this.panel.title = getMessages().markdownPreview.panelTitle(
            getBaseName(editor.document.fileName),
          );
          this.scheduleRender(true);
        }
      }),
    );
  }

  isTracking(uri: string): boolean {
    return this.panel !== null && this.activeUri === uri;
  }

  refreshLocale(): void {
    if (!this.panel) {
      return;
    }
    const locale = getUiLocale();
    if (this.activeUri) {
      const doc = vscode.workspace.textDocuments.find(
        (d) => d.uri.toString() === this.activeUri,
      );
      if (doc) {
        this.panel.title = getMessages().markdownPreview.panelTitle(getBaseName(doc.fileName));
      }
    }
    void this.panel.webview.postMessage({
      type: 'locale',
      locale,
      strings: buildMarkdownWebviewStrings(locale),
    });
  }

  async open(): Promise<void> {
    const msg = getMessages().markdownPreview;
    const editor = vscode.window.activeTextEditor;
    if (!editor || editor.document.languageId !== 'markdown') {
      vscode.window.showWarningMessage(msg.openMarkdownFirst);
      return;
    }

    this.activeUri = editor.document.uri.toString();
    this.viewMode = getMarkdownDefaultViewMode();
    this.knownBlockHashes = [];

    if (this.panel) {
      this.panel.title = msg.panelTitle(getBaseName(editor.document.fileName));
      this.panel.reveal(vscode.ViewColumn.Beside, true);
      void this.panel.webview.postMessage({ type: 'setMode', mode: this.viewMode });
      this.scheduleRender(true);
      return;
    }

    this.webviewReady = false;
    this.panel = vscode.window.createWebviewPanel(
      'rstransMarkdownPreview',
      msg.panelTitle(getBaseName(editor.document.fileName)),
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
      this.activeUri = null;
      this.webviewReady = false;
      this.knownBlockHashes = [];
      this.renderSeq += 1;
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

    if (msg.type === 'scroll' && typeof msg.line === 'number' && Number.isFinite(msg.line)) {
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
        text: getMessages().markdownPreview.daemonDisconnected,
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

    const seq = ++this.renderSeq;
    if (this.inFlightCancel) {
      this.inFlightCancel();
      this.inFlightCancel = null;
    }
    const requestedUri = this.activeUri;
    const requestedViewMode = this.viewMode;
    const params: MarkdownRenderRequest = {
      uri: requestedUri,
      version: doc.version,
      viewMode: requestedViewMode,
      knownBlockHashes: this.knownBlockHashes,
    };

    void this.panel.webview.postMessage({
      type: 'status',
      text: getMessages().markdownPreview.rendering,
    });
    const handle = this.rpc.requestWithHandle<MarkdownRenderResponse>(
      RpcMethods.MARKDOWN_RENDER,
      params,
      30_000,
    );
    this.inFlightCancel = handle.cancel;

    try {
      const res = await handle.promise;
      if (
        !this.panel ||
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
        text: getMessages().markdownPreview.renderFailed(
          err instanceof Error ? err.message : String(err),
        ),
      });
    } finally {
      if (this.inFlightCancel === handle.cancel) {
        this.inFlightCancel = null;
      }
    }
  }

  private cancelPending(): void {
    this.renderSeq += 1;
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
    const csp = `default-src 'none'; style-src ${webview.cspSource} 'nonce-${nonce}'; script-src 'nonce-${nonce}'; img-src ${webview.cspSource} https:;`;
    const locale = getUiLocale();
    const strings = buildMarkdownWebviewStrings(locale);
    const serializedStrings = serializeForInlineScript(strings);

    return `<!DOCTYPE html>
<html lang="${escapeHtml(locale)}">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="${csp}" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>${escapeHtml(strings.pageTitle)}</title>
  <style nonce="${nonce}">
    :root {
      color-scheme: light dark;
      --rs-surface: color-mix(in srgb, var(--vscode-editor-background) 82%, transparent);
      --rs-border: var(--vscode-widget-border, var(--vscode-panel-border, color-mix(in srgb, var(--vscode-foreground) 14%, transparent)));
      --rs-muted: var(--vscode-descriptionForeground);
      --rs-hover: var(--vscode-toolbar-hoverBackground, color-mix(in srgb, var(--vscode-foreground) 9%, transparent));
      --rs-accent: var(--vscode-button-background);
      --rs-accent-hover: var(--vscode-button-hoverBackground);
      --rs-accent-fg: var(--vscode-button-foreground);
      --rs-focus: var(--vscode-focusBorder);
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
    .toolbar-shell {
      position: sticky;
      top: 0;
      z-index: 10;
      container-type: inline-size;
      background: var(--rs-surface);
      backdrop-filter: blur(8px);
      border-bottom: 1px solid var(--rs-border);
    }
    .toolbar {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      padding: 8px 16px;
    }
    .toolbar-actions {
      display: flex;
      align-items: center;
      gap: 8px;
      flex-shrink: 0;
    }
    .segmented {
      display: inline-flex;
      align-items: stretch;
      border: 1px solid var(--rs-border);
      border-radius: 4px;
      overflow: hidden;
      background: transparent;
    }
    .seg-btn {
      border: none;
      border-radius: 0;
      background: transparent;
      color: var(--rs-muted);
      padding: 4px 10px;
      cursor: pointer;
      font-family: inherit;
      font-size: 12px;
      font-weight: 500;
      line-height: 1.4;
      white-space: nowrap;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .seg-btn + .seg-btn {
      border-left: 1px solid var(--rs-border);
    }
    .seg-btn:hover {
      background: var(--rs-hover);
      color: var(--vscode-editor-foreground);
    }
    .seg-btn.active,
    .seg-btn[aria-pressed="true"] {
      background: var(--rs-accent);
      color: var(--rs-accent-fg);
    }
    .seg-btn.active:hover,
    .seg-btn[aria-pressed="true"]:hover {
      background: var(--rs-accent-hover);
    }
    .toolbar-btn {
      border: 1px solid var(--rs-border);
      background: transparent;
      color: var(--vscode-editor-foreground);
      padding: 4px 10px;
      border-radius: 4px;
      cursor: pointer;
      font-family: inherit;
      font-size: 12px;
      font-weight: 500;
      line-height: 1.4;
      white-space: nowrap;
      transition: background-color 150ms cubic-bezier(0.22, 1, 0.36, 1), border-color 150ms cubic-bezier(0.22, 1, 0.36, 1), color 150ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .toolbar-btn:hover {
      background: var(--rs-hover);
    }
    .seg-btn:focus-visible,
    .toolbar-btn:focus-visible {
      outline: 1px solid var(--rs-focus);
      outline-offset: -2px;
    }
    .status {
      min-inline-size: 0;
      font-size: 12px;
      font-variant-numeric: tabular-nums;
      color: var(--rs-muted);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    @container (max-width: 360px) {
      .toolbar {
        flex-wrap: wrap;
        gap: 6px;
        padding: 7px 12px;
      }
      .status {
        flex-basis: 100%;
      }
    }
    @media (prefers-reduced-motion: reduce) {
      *, *::before, *::after {
        transition-duration: 0.01ms !important;
        animation-duration: 0.01ms !important;
      }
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
    .rst-align-left { text-align: left; }
    .rst-align-center { text-align: center; }
    .rst-align-right { text-align: right; }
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
  <header class="toolbar-shell">
    <div class="toolbar">
      <div class="toolbar-actions">
        <div id="toolbarGroup" class="segmented" role="group" aria-label="${escapeHtml(strings.toolbarAria)}">
          <button id="btnBilingual" class="seg-btn" type="button" aria-pressed="false">${escapeHtml(strings.bilingual)}</button>
          <button id="btnReplace" class="seg-btn" type="button" aria-pressed="false">${escapeHtml(strings.translationOnly)}</button>
        </div>
        <button id="btnRefresh" class="toolbar-btn" type="button" title="${escapeHtml(strings.refreshTitle)}">${escapeHtml(strings.refresh)}</button>
      </div>
      <span id="status" class="status">${escapeHtml(strings.ready)}</span>
    </div>
  </header>
  <main id="content">
    <p class="empty">${escapeHtml(strings.waiting)}</p>
  </main>
  <script nonce="${nonce}">
    (() => {
      const vscode = acquireVsCodeApi();
      let I18N = ${serializedStrings};
      const contentEl = document.getElementById('content');
      const statusEl = document.getElementById('status');
      const toolbarGroup = document.getElementById('toolbarGroup');
      const btnBilingual = document.getElementById('btnBilingual');
      const btnReplace = document.getElementById('btnReplace');
      const btnRefresh = document.getElementById('btnRefresh');

      const htmlByHash = new Map();
      let suppressScrollUntil = 0;
      let lastStats = null;
      let hasPatched = false;
      let hasBlocks = false;

      function applyLocale(nextLocale, nextStrings) {
        I18N = nextStrings;
        document.documentElement.lang = nextLocale;
        document.title = I18N.pageTitle;
        toolbarGroup.setAttribute('aria-label', I18N.toolbarAria);
        btnBilingual.textContent = I18N.bilingual;
        btnReplace.textContent = I18N.translationOnly;
        btnRefresh.textContent = I18N.refresh;
        btnRefresh.title = I18N.refreshTitle;
        const emptyEl = contentEl.querySelector(':scope > p.empty');
        if (emptyEl) {
          emptyEl.textContent = hasPatched && !hasBlocks ? I18N.emptyDoc : I18N.waiting;
        }
        if (lastStats) {
          statusEl.textContent =
            I18N.cacheStatsPrefix + lastStats.cacheHits + I18N.translatedStatsPrefix + lastStats.networkTranslated;
        } else {
          statusEl.textContent = I18N.ready;
        }
      }

      function setModeButtons(mode) {
        const isBilingual = mode === 'bilingual';
        const isReplace = mode === 'replace';
        btnBilingual.classList.toggle('active', isBilingual);
        btnBilingual.setAttribute('aria-pressed', String(isBilingual));
        btnReplace.classList.toggle('active', isReplace);
        btnReplace.setAttribute('aria-pressed', String(isReplace));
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
          // p.html is pre-sanitized by rstrans-markdown (HTML-escaped text/attrs,
          // no raw HTML, safe URL allowlist, no inline style) and guarded by a nonce-only CSP.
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

        hasPatched = true;
        hasBlocks = patches.length > 0;
        if (patches.length === 0) {
          const empty = document.createElement('p');
          empty.className = 'empty';
          empty.textContent = I18N.emptyDoc;
          contentEl.appendChild(empty);
        }
        lastStats = {
          cacheHits: payload.cacheHits,
          networkTranslated: payload.networkTranslated,
        };
        statusEl.textContent =
          I18N.cacheStatsPrefix + payload.cacheHits + I18N.translatedStatsPrefix + payload.networkTranslated;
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
        if (msg.type === 'locale' && msg.strings) {
          applyLocale(msg.locale || 'en', msg.strings);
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
    this.activeUri = null;
    this.webviewReady = false;
    this.knownBlockHashes = [];
    this.renderSeq += 1;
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
