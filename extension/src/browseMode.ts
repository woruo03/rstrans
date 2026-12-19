import * as vscode from 'vscode';
import {
  getBrowseDefaultViewMode,
  updateBrowseDefaultViewMode,
  updateBrowseRememberedUris,
} from './config';
import type { DocSyncManager } from './docSync';
import { isSupportedDocumentScheme, selectionIntersectsBlockLines } from './helpers';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import type { StatusBarController } from './statusBar';
import {
  RpcErrorCodes,
  RpcMethods,
  type BrowseViewMode,
  type RenderedComment,
  type StatusNotification,
  type ViewportRequest,
  type ViewportResponse,
} from './types';

interface ActiveBrowseState {
  uri: string;
  viewMode: BrowseViewMode;
  comments: RenderedComment[];
  lastRenderedVersion: number;
  pausedByCooldown: boolean;
}

export class BrowseModeController implements vscode.Disposable {
  private readonly states = new Map<string, ActiveBrowseState>();
  private readonly scrollTimers = new Map<string, NodeJS.Timeout>();
  private readonly inFlightCancels = new Map<string, () => void>();
  private readonly disposables: vscode.Disposable[] = [];

  private readonly sideBySideDecoration: vscode.TextEditorDecorationType;
  private readonly replaceHiddenDecoration: vscode.TextEditorDecorationType;
  private readonly replaceTextDecoration: vscode.TextEditorDecorationType;

  private wasAllCooling = false;

  constructor(
    private readonly rpc: RpcClient,
    private readonly docSync: DocSyncManager,
    private readonly statusBar: StatusBarController,
    private readonly logger: Logger,
  ) {
    this.sideBySideDecoration = vscode.window.createTextEditorDecorationType({
      after: {
        color: new vscode.ThemeColor('editorCodeLens.foreground'),
        fontStyle: 'italic',
        margin: '0 0 0 1.5em',
      },
    });

    this.replaceHiddenDecoration = vscode.window.createTextEditorDecorationType({
      opacity: '0',
      letterSpacing: '-1000em',
      textDecoration: 'none; display: inline-block; width: 0; overflow: hidden;',
    });

    this.replaceTextDecoration = vscode.window.createTextEditorDecorationType({
      before: {
        color: new vscode.ThemeColor('editor.foreground'),
        backgroundColor: new vscode.ThemeColor('editor.inactiveSelectionBackground'),
        margin: '0 0.25em 0 0',
      },
    });

    this.disposables.push(
      vscode.window.onDidChangeActiveTextEditor((editor) => {
        this.updateContextKeys(editor);
        if (editor) {
          this.maybeRestoreRemembered(editor);
          if (this.states.has(editor.document.uri.toString())) {
            this.applyDecorations(editor);
            this.scheduleViewportScan(editor, false);
          }
        }
      }),
      vscode.window.onDidChangeTextEditorVisibleRanges((event) => {
        if (this.states.has(event.textEditor.document.uri.toString())) {
          this.scheduleViewportScan(event.textEditor, false);
        }
      }),
      vscode.window.onDidChangeTextEditorSelection((event) => {
        const uri = event.textEditor.document.uri.toString();
        const state = this.states.get(uri);
        if (state && state.viewMode === 'replace') {
          this.applyDecorations(event.textEditor);
        }
      }),
      vscode.workspace.onDidChangeTextDocument((event) => {
        const uri = event.document.uri.toString();
        if (!this.states.has(uri)) {
          return;
        }
        const editor = vscode.window.visibleTextEditors.find(
          (e) => e.document.uri.toString() === uri,
        );
        if (editor) {
          this.scheduleViewportScan(editor, false);
        }
      }),
      vscode.workspace.onDidCloseTextDocument((doc) => {
        const uri = doc.uri.toString();
        this.cancelPending(uri);
        this.states.delete(uri);
        this.updateContextKeys(vscode.window.activeTextEditor);
      }),
    );

    // Restore remembered URIs for currently visible editors on startup
    for (const editor of vscode.window.visibleTextEditors) {
      this.maybeRestoreRemembered(editor);
    }
    this.updateContextKeys(vscode.window.activeTextEditor);
  }

  isActiveFor(uri: string): boolean {
    return this.states.has(uri);
  }

  hasAnyActive(): boolean {
    return this.states.size > 0;
  }

  handleStatusNotification(status: StatusNotification): void {
    const isCoolingNow = status.allCooling;
    if (this.wasAllCooling && !isCoolingNow) {
      this.resumePausedAfterCooldown();
      return;
    }
    this.wasAllCooling = isCoolingNow;
  }

  resumePausedAfterCooldown(): void {
    this.wasAllCooling = false;
    this.logger.info('browse', 'Provider cooldown expired; resuming viewport scans');
    for (const editor of vscode.window.visibleTextEditors) {
      const state = this.states.get(editor.document.uri.toString());
      if (state && state.pausedByCooldown) {
        state.pausedByCooldown = false;
        this.scheduleViewportScan(editor, true);
      }
    }
  }

  async enable(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();
    if (!isSupportedDocumentScheme(editor.document.uri.scheme)) {
      vscode.window.showWarningMessage('RsTrans: 注释浏览模式仅支持本地文件或未保存文档。');
      return;
    }
    if (!this.states.has(uri)) {
      this.enableForEditor(editor);
      await this.persistRememberedUri(uri, true);
    }
  }

  async disable(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();
    if (this.states.has(uri)) {
      this.disableForEditor(editor);
      await this.persistRememberedUri(uri, false);
    }
  }

  async toggle(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();
    if (!isSupportedDocumentScheme(editor.document.uri.scheme)) {
      vscode.window.showWarningMessage('RsTrans: 注释浏览模式仅支持本地文件或未保存文档。');
      return;
    }

    if (this.states.has(uri)) {
      this.disableForEditor(editor);
      await this.persistRememberedUri(uri, false);
    } else {
      this.enableForEditor(editor);
      await this.persistRememberedUri(uri, true);
    }
  }

  async toggleViewMode(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();
    const state = this.states.get(uri);
    const currentMode = state?.viewMode ?? getBrowseDefaultViewMode();
    const nextMode: BrowseViewMode = currentMode === 'sideBySide' ? 'replace' : 'sideBySide';

    await updateBrowseDefaultViewMode(nextMode);

    if (state) {
      state.viewMode = nextMode;
      this.applyDecorations(editor);
      this.scheduleViewportScan(editor, true);
    } else {
      this.enableForEditor(editor, nextMode);
    }

    vscode.window.setStatusBarMessage(
      `RsTrans: 注释浏览视图已切换为 ${nextMode === 'sideBySide' ? '并排对照' : '原位替换'}`,
      2500,
    );
  }

  rescanActiveEditors(): void {
    for (const editor of vscode.window.visibleTextEditors) {
      if (this.states.has(editor.document.uri.toString())) {
        this.scheduleViewportScan(editor, true);
      }
    }
  }

  private enableForEditor(editor: vscode.TextEditor, viewMode?: BrowseViewMode): void {
    const uri = editor.document.uri.toString();
    const state: ActiveBrowseState = {
      uri,
      viewMode: viewMode ?? getBrowseDefaultViewMode(),
      comments: [],
      lastRenderedVersion: -1,
      pausedByCooldown: false,
    };
    this.states.set(uri, state);
    this.updateContextKeys(editor);
    this.scheduleViewportScan(editor, true);
  }

  private disableForEditor(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    this.cancelPending(uri);
    this.states.delete(uri);
    editor.setDecorations(this.sideBySideDecoration, []);
    editor.setDecorations(this.replaceHiddenDecoration, []);
    editor.setDecorations(this.replaceTextDecoration, []);
    this.updateContextKeys(vscode.window.activeTextEditor);
  }

  private maybeRestoreRemembered(editor: vscode.TextEditor): void {
    const cfg = vscode.workspace.getConfiguration('rstrans');
    if (!cfg.get<boolean>('browse.rememberPerWorkspace', false)) {
      return;
    }
    const remembered = cfg.get<string[]>('browse.rememberedUris', []);
    const uri = editor.document.uri.toString();
    if (remembered.includes(uri) && !this.states.has(uri)) {
      this.enableForEditor(editor);
    }
  }

  private async persistRememberedUri(uri: string, active: boolean): Promise<void> {
    const cfg = vscode.workspace.getConfiguration('rstrans');
    if (!cfg.get<boolean>('browse.rememberPerWorkspace', false)) {
      return;
    }
    const current = new Set(cfg.get<string[]>('browse.rememberedUris', []));
    if (active) {
      current.add(uri);
    } else {
      current.delete(uri);
    }
    await updateBrowseRememberedUris(Array.from(current));
  }

  private updateContextKeys(editor?: vscode.TextEditor): void {
    const active = editor ? this.states.has(editor.document.uri.toString()) : false;
    void vscode.commands.executeCommand('setContext', 'rstrans.browseModeActive', active);
    this.statusBar.setBrowseActive(active || this.states.size > 0);
  }

  private scheduleViewportScan(editor: vscode.TextEditor, immediate: boolean): void {
    const uri = editor.document.uri.toString();
    const existing = this.scrollTimers.get(uri);
    if (existing) {
      clearTimeout(existing);
      this.scrollTimers.delete(uri);
    }

    const cfg = vscode.workspace.getConfiguration('rstrans');
    const debounceMs = immediate
      ? 0
      : Math.max(0, cfg.get<number>('browse.scrollDebounceMs', 300));

    const timer = setTimeout(() => {
      this.scrollTimers.delete(uri);
      void this.runViewportScan(editor);
    }, debounceMs);
    this.scrollTimers.set(uri, timer);
  }

  private async runViewportScan(editor: vscode.TextEditor): Promise<void> {
    const uri = editor.document.uri.toString();
    const state = this.states.get(uri);
    if (!state || !this.rpc.isConnected()) {
      return;
    }

    // Auto-pause scroll-triggered network requests when all providers are cooling down.
    if (this.statusBar.isAllCooling()) {
      state.pausedByCooldown = true;
      const secs = this.statusBar.getRemainingCooldownSecs();
      this.logger.debug(
        'browse',
        `Paused viewport scan for ${uri} (all providers cooling, retry in ${String(secs)}s)`,
      );
      return;
    }
    state.pausedByCooldown = false;

    if (!this.docSync.ensureSynced(editor.document)) {
      return;
    }

    const prevCancel = this.inFlightCancels.get(uri);
    if (prevCancel) {
      prevCancel();
      this.inFlightCancels.delete(uri);
    }

    const cfg = vscode.workspace.getConfiguration('rstrans');
    const bufferLines = Math.max(0, cfg.get<number>('browse.viewportBufferLines', 15));
    const maxLineWidth = Math.max(20, cfg.get<number>('browse.maxLineWidth', 80));

    const params: ViewportRequest = {
      uri,
      version: editor.document.version,
      visibleRanges: editor.visibleRanges.map((r) => ({
        start: { line: r.start.line, character: r.start.character },
        end: { line: r.end.line, character: r.end.character },
      })),
      bufferLines,
      maxLineWidth,
    };

    const handle = this.rpc.requestWithHandle<ViewportResponse>(
      RpcMethods.TRANSLATE_VIEWPORT,
      params,
      25_000,
    );
    this.inFlightCancels.set(uri, handle.cancel);

    let response: ViewportResponse;
    try {
      response = await handle.promise;
    } catch (err) {
      if (err instanceof JsonRpcError && err.code === RpcErrorCodes.REQUEST_CANCELLED) {
        return;
      }
      if (err instanceof JsonRpcError && err.code === RpcErrorCodes.ALL_PROVIDERS_RATE_LIMITED) {
        state.pausedByCooldown = true;
        return;
      }
      if (
        err instanceof JsonRpcError &&
        err.code === RpcErrorCodes.INVALID_PARAMS &&
        err.message.includes('document version mismatch')
      ) {
        this.logger.debug('browse', `Viewport skipped due to version mismatch for ${uri}`);
        return;
      }
      this.logger.warn('browse', `Viewport translation failed: ${String(err)}`);
      return;
    } finally {
      if (this.inFlightCancels.get(uri) === handle.cancel) {
        this.inFlightCancels.delete(uri);
      }
    }

    // Re-check state after async call
    const currentState = this.states.get(uri);
    if (!currentState) {
      return;
    }
    if (response.allProvidersCooling) {
      currentState.pausedByCooldown = true;
    }
    currentState.comments = response.comments;
    currentState.lastRenderedVersion = editor.document.version;

    const liveEditor = vscode.window.visibleTextEditors.find(
      (e) => e.document.uri.toString() === uri,
    );
    if (liveEditor) {
      this.applyDecorations(liveEditor);
    }
  }

  private applyDecorations(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    const state = this.states.get(uri);
    if (!state) {
      return;
    }

    const cfg = vscode.workspace.getConfiguration('rstrans');
    const autoRevealOnCursor = cfg.get<boolean>('browse.autoRevealOnCursor', true);

    if (state.viewMode === 'sideBySide') {
      const options: vscode.DecorationOptions[] = [];
      for (const comment of state.comments) {
        const hover = new vscode.MarkdownString(
          `**原文 / 译文** (*${comment.providerId}${comment.fromCache ? ' · 缓存' : ''}*)\n\n${comment.fullTranslation}`,
        );
        for (const line of comment.lines) {
          if (line.line >= editor.document.lineCount || line.text.trim().length === 0) {
            continue;
          }
          const docLine = editor.document.lineAt(line.line);
          const pos = docLine.range.end;
          options.push({
            range: new vscode.Range(pos, pos),
            hoverMessage: hover,
            renderOptions: {
              after: {
                contentText: `// ${line.text}`,
              },
            },
          });
        }
      }
      editor.setDecorations(this.replaceHiddenDecoration, []);
      editor.setDecorations(this.replaceTextDecoration, []);
      editor.setDecorations(this.sideBySideDecoration, options);
      return;
    }

    // Replace view mode: mask original comment spans with translated text,
    // lifting the mask when cursor/selection overlaps the comment block.
    const hiddenOptions: vscode.DecorationOptions[] = [];
    const textOptions: vscode.DecorationOptions[] = [];

    const selections = editor.selections.map((s) => ({
      start: { line: s.start.line, character: s.start.character },
      end: { line: s.end.line, character: s.end.character },
    }));

    for (const comment of state.comments) {
      const isCursorInside =
        autoRevealOnCursor &&
        selections.some((sel) => selectionIntersectsBlockLines(sel, comment.blockRange));

      if (isCursorInside) {
        // Lift mask so the user can read/edit the original comment directly.
        continue;
      }

      const hover = new vscode.MarkdownString(
        `**译文** (*${comment.providerId}${comment.fromCache ? ' · 缓存' : ''}*)\n\n${comment.fullTranslation}\n\n*将光标移入此注释块可还原原文编辑*`,
      );

      for (const line of comment.lines) {
        const range = new vscode.Range(
          line.originalRange.start.line,
          line.originalRange.start.character,
          line.originalRange.end.line,
          line.originalRange.end.character,
        );
        if (!range.isEmpty) {
          hiddenOptions.push({ range, hoverMessage: hover });
        }
        if (line.text.trim().length > 0) {
          textOptions.push({
            range: new vscode.Range(range.start, range.start),
            hoverMessage: hover,
            renderOptions: {
              before: {
                contentText: line.text,
              },
            },
          });
        }
      }
    }

    editor.setDecorations(this.sideBySideDecoration, []);
    editor.setDecorations(this.replaceHiddenDecoration, hiddenOptions);
    editor.setDecorations(this.replaceTextDecoration, textOptions);
  }

  private cancelPending(uri: string): void {
    const timer = this.scrollTimers.get(uri);
    if (timer) {
      clearTimeout(timer);
      this.scrollTimers.delete(uri);
    }
    const cancel = this.inFlightCancels.get(uri);
    if (cancel) {
      cancel();
      this.inFlightCancels.delete(uri);
    }
  }

  dispose(): void {
    for (const timer of this.scrollTimers.values()) {
      clearTimeout(timer);
    }
    this.scrollTimers.clear();
    for (const cancel of this.inFlightCancels.values()) {
      cancel();
    }
    this.inFlightCancels.clear();
    this.sideBySideDecoration.dispose();
    this.replaceHiddenDecoration.dispose();
    this.replaceTextDecoration.dispose();
    for (const d of this.disposables) {
      d.dispose();
    }
    this.disposables.length = 0;
  }
}
