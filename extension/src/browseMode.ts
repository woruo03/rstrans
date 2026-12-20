import * as vscode from 'vscode';
import type { DocSyncManager } from './docSync';
import { formatMarkdownHardBreaks, isSupportedDocumentScheme } from './helpers';
import { getMessages } from './i18n';
import type { Logger } from './logger';
import type { CodeLensLineItem, PlaceholderCodeLensProvider } from './placeholderCodeLens';
import { JsonRpcError, type RpcClient } from './rpcClient';
import type { StatusBarController } from './statusBar';
import {
  RpcErrorCodes,
  RpcMethods,
  type RenderedComment,
  type StatusNotification,
  type ViewportRequest,
  type ViewportResponse,
} from './types';

interface LineInterval {
  start: number;
  end: number;
}

interface ActiveBrowseState {
  uri: string;
  /** Accumulated translated comments for the current document version, keyed by blockRange. */
  commentCache: Map<string, RenderedComment>;
  /** Line intervals already scanned for `lastRenderedVersion` to skip redundant RPCs on scroll. */
  scannedIntervals: LineInterval[];
  lastRenderedVersion: number;
  pausedByCooldown: boolean;
  /** Timestamp until which visibleRanges events caused by CodeLens insertion are ignored. */
  ignoreVisibleRangeUntil: number;
}

const REMEMBERED_URIS_STATE_KEY = 'rstrans.browse.rememberedUris';

interface CachedBrowseConfig {
  viewportBufferLines: number;
  scrollDebounceMs: number;
  maxLineWidth: number;
  rememberPerWorkspace: boolean;
}

function commentKey(c: RenderedComment): string {
  return `${c.blockRange.start.line}:${c.blockRange.start.character}-${c.blockRange.end.line}:${c.blockRange.end.character}`;
}

function isRangeCovered(intervals: readonly LineInterval[], start: number, end: number): boolean {
  for (const iv of intervals) {
    if (iv.start <= start && iv.end >= end) {
      return true;
    }
  }
  return false;
}

function mergeInterval(intervals: LineInterval[], start: number, end: number): LineInterval[] {
  const next = [...intervals, { start, end }].sort((a, b) => a.start - b.start);
  const merged: LineInterval[] = [];
  for (const iv of next) {
    const last = merged[merged.length - 1];
    if (last && iv.start <= last.end + 1) {
      last.end = Math.max(last.end, iv.end);
    } else {
      merged.push({ ...iv });
    }
  }
  return merged;
}

export class BrowseModeController implements vscode.Disposable {
  private readonly states = new Map<string, ActiveBrowseState>();
  private readonly scrollTimers = new Map<string, NodeJS.Timeout>();
  private readonly catchUpTimers = new Map<string, NodeJS.Timeout>();
  private readonly inFlightCancels = new Map<string, () => void>();
  private readonly oversizedWarnedUris = new Set<string>();
  private readonly disposables: vscode.Disposable[] = [];

  private readonly loadingDecoration: vscode.TextEditorDecorationType;
  private readonly fallbackAfterDecoration: vscode.TextEditorDecorationType;

  private browseConfig: CachedBrowseConfig = {
    viewportBufferLines: 15,
    scrollDebounceMs: 300,
    maxLineWidth: 80,
    rememberPerWorkspace: false,
  };
  private rememberedUris: string[] = [];
  private wasAllCooling = false;

  constructor(
    private readonly rpc: RpcClient,
    private readonly docSync: DocSyncManager,
    private readonly statusBar: StatusBarController,
    private readonly codeLens: PlaceholderCodeLensProvider,
    private readonly logger: Logger,
    loadingIconPath: string | undefined,
    private readonly workspaceState: vscode.Memento,
  ) {
    this.refreshConfig();
    this.rememberedUris = this.loadRememberedUris();

    this.loadingDecoration = vscode.window.createTextEditorDecorationType(
      loadingIconPath
        ? {
            after: {
              contentIconPath: loadingIconPath,
              margin: '0 0 0 0.5em',
            },
          }
        : {},
    );

    // Proven `after` decoration declared on the DecorationType itself (used for last-line fallback).
    this.fallbackAfterDecoration = vscode.window.createTextEditorDecorationType({
      after: {
        color: new vscode.ThemeColor('editorCodeLens.foreground'),
        fontStyle: 'italic',
        margin: '0 0 0 1.5em',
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
        const uri = event.textEditor.document.uri.toString();
        const state = this.states.get(uri);
        if (!state) {
          return;
        }
        // Ignore self-inflicted viewport shifts caused by CodeLens insertion/removal,
        // but schedule a trailing catch-up check so genuine rapid scrolling isn't lost.
        if (Date.now() < state.ignoreVisibleRangeUntil) {
          this.scheduleCatchUpCheck(uri, state.ignoreVisibleRangeUntil);
          return;
        }
        // Skip scanning if all currently visible lines are already covered in cache for this version.
        if (
          state.lastRenderedVersion === event.textEditor.document.version &&
          event.visibleRanges.length > 0 &&
          event.visibleRanges.every((r) =>
            isRangeCovered(state.scannedIntervals, r.start.line, r.end.line),
          )
        ) {
          return;
        }
        this.scheduleViewportScan(event.textEditor, false);
      }),
      vscode.workspace.onDidChangeTextDocument((event) => {
        const uri = event.document.uri.toString();
        const state = this.states.get(uri);
        if (!state || event.contentChanges.length === 0) {
          return;
        }
        // Document changed: invalidate scanned coverage and affected comment cache entries.
        state.scannedIntervals = [];
        const hasLineCountDelta = event.contentChanges.some(
          (c) => c.range.end.line - c.range.start.line !== c.text.split('\n').length - 1,
        );
        let cacheInvalidated = false;
        if (hasLineCountDelta) {
          const minStartLine = Math.min(...event.contentChanges.map((c) => c.range.start.line));
          for (const [key, comment] of state.commentCache) {
            if (comment.blockRange.end.line >= minStartLine - 1) {
              state.commentCache.delete(key);
              cacheInvalidated = true;
            }
          }
        } else {
          for (const [key, comment] of state.commentCache) {
            const affected = event.contentChanges.some(
              (c) =>
                comment.blockRange.end.line >= c.range.start.line - 1 &&
                comment.blockRange.start.line <= c.range.end.line + 1,
            );
            if (affected) {
              state.commentCache.delete(key);
              cacheInvalidated = true;
            }
          }
        }
        const editor = vscode.window.visibleTextEditors.find(
          (e) => e.document.uri.toString() === uri,
        );
        if (editor) {
          if (cacheInvalidated) {
            this.applyDecorations(editor);
          }
          this.scheduleViewportScan(editor, false);
        }
      }),
      vscode.workspace.onDidCloseTextDocument((doc) => {
        const uri = doc.uri.toString();
        this.cancelPending(uri);
        this.oversizedWarnedUris.delete(uri);
        this.states.delete(uri);
        this.codeLens.clear(uri);
        this.updateContextKeys(vscode.window.activeTextEditor);
      }),
    );

    // Restore remembered URIs for currently visible editors on startup
    for (const editor of vscode.window.visibleTextEditors) {
      this.maybeRestoreRemembered(editor);
    }
    this.updateContextKeys(vscode.window.activeTextEditor);
  }

  refreshConfig(): void {
    const cfg = vscode.workspace.getConfiguration('rstrans');
    this.browseConfig = {
      viewportBufferLines: Math.max(0, cfg.get<number>('browse.viewportBufferLines', 15)),
      scrollDebounceMs: Math.max(0, cfg.get<number>('browse.scrollDebounceMs', 300)),
      maxLineWidth: Math.max(20, cfg.get<number>('browse.maxLineWidth', 80)),
      rememberPerWorkspace: cfg.get<boolean>('browse.rememberPerWorkspace', false),
    };
  }

  isActiveForActiveEditor(): boolean {
    const editor = vscode.window.activeTextEditor;
    return editor ? this.states.has(editor.document.uri.toString()) : false;
  }

  isActiveFor(uri: string): boolean {
    return this.states.has(uri);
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
        state.scannedIntervals = [];
        this.scheduleViewportScan(editor, true);
      }
    }
  }

  private getSupportedActiveEditor(): vscode.TextEditor | undefined {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      return undefined;
    }
    if (!isSupportedDocumentScheme(editor.document.uri.scheme)) {
      vscode.window.showWarningMessage(getMessages().browseMode.unsupportedScheme);
      return undefined;
    }
    return editor;
  }

  async enable(): Promise<void> {
    const editor = this.getSupportedActiveEditor();
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();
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
    const editor = this.getSupportedActiveEditor();
    if (!editor) {
      return;
    }
    const uri = editor.document.uri.toString();

    if (this.states.has(uri)) {
      this.disableForEditor(editor);
      await this.persistRememberedUri(uri, false);
    } else {
      this.enableForEditor(editor);
      await this.persistRememberedUri(uri, true);
    }
  }

  rescanActiveEditors(): void {
    for (const state of this.states.values()) {
      state.commentCache.clear();
      state.scannedIntervals = [];
      state.lastRenderedVersion = -1;
      this.codeLens.clear(state.uri);
    }
    for (const editor of vscode.window.visibleTextEditors) {
      if (this.states.has(editor.document.uri.toString())) {
        this.scheduleViewportScan(editor, true);
      }
    }
  }

  private enableForEditor(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    const state: ActiveBrowseState = {
      uri,
      commentCache: new Map(),
      scannedIntervals: [],
      lastRenderedVersion: -1,
      pausedByCooldown: false,
      ignoreVisibleRangeUntil: 0,
    };
    this.states.set(uri, state);
    this.updateContextKeys(editor);
    this.scheduleViewportScan(editor, true);
  }

  private disableForEditor(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    this.cancelPending(uri);
    this.oversizedWarnedUris.delete(uri);
    this.states.delete(uri);
    this.codeLens.clear(uri);
    editor.setDecorations(this.loadingDecoration, []);
    editor.setDecorations(this.fallbackAfterDecoration, []);
    this.updateContextKeys(vscode.window.activeTextEditor);
  }

  private loadRememberedUris(): string[] {
    const stored = this.workspaceState.get<string[]>(REMEMBERED_URIS_STATE_KEY);
    if (Array.isArray(stored)) {
      return stored.filter((s) => typeof s === 'string');
    }

    // One-time migration from legacy settings.json `rstrans.browse.rememberedUris`.
    const cfg = vscode.workspace.getConfiguration('rstrans');
    const inspected = cfg.inspect<string[]>('browse.rememberedUris');
    const candidates = [
      ...(Array.isArray(inspected?.workspaceFolderValue) ? inspected.workspaceFolderValue : []),
      ...(Array.isArray(inspected?.workspaceValue) ? inspected.workspaceValue : []),
      ...(Array.isArray(inspected?.globalValue) ? inspected.globalValue : []),
    ];
    const migratedSet = new Set<string>();
    for (const raw of candidates) {
      if (typeof raw !== 'string') {
        continue;
      }
      try {
        if (isSupportedDocumentScheme(vscode.Uri.parse(raw).scheme)) {
          migratedSet.add(raw);
        }
      } catch {
        // Ignore malformed legacy URIs
      }
    }
    const migrated = Array.from(migratedSet);
    void this.workspaceState.update(REMEMBERED_URIS_STATE_KEY, migrated);
    if (inspected?.globalValue !== undefined) {
      void cfg.update('browse.rememberedUris', undefined, vscode.ConfigurationTarget.Global);
    }
    if (inspected?.workspaceValue !== undefined) {
      void cfg.update('browse.rememberedUris', undefined, vscode.ConfigurationTarget.Workspace);
    }
    return migrated;
  }

  private maybeRestoreRemembered(editor: vscode.TextEditor): void {
    if (!this.browseConfig.rememberPerWorkspace) {
      return;
    }
    if (!isSupportedDocumentScheme(editor.document.uri.scheme)) {
      return;
    }
    const uri = editor.document.uri.toString();
    if (this.rememberedUris.includes(uri) && !this.states.has(uri)) {
      this.enableForEditor(editor);
    }
  }

  private async persistRememberedUri(uri: string, active: boolean): Promise<void> {
    if (!this.browseConfig.rememberPerWorkspace) {
      return;
    }
    const current = new Set(this.rememberedUris);
    if (active) {
      current.add(uri);
    } else {
      current.delete(uri);
    }
    const next = Array.from(current);
    this.rememberedUris = next;
    await this.workspaceState.update(REMEMBERED_URIS_STATE_KEY, next);
  }

  private updateContextKeys(editor?: vscode.TextEditor): void {
    const active = editor ? this.states.has(editor.document.uri.toString()) : false;
    void vscode.commands.executeCommand('setContext', 'rstrans.browseModeActive', active);
    this.statusBar.setBrowseActive(active || this.states.size > 0);
  }

  private scheduleCatchUpCheck(uri: string, ignoreUntil: number): void {
    if (this.catchUpTimers.has(uri)) {
      return;
    }
    const delay = Math.max(20, ignoreUntil - Date.now() + 20);
    const timer = setTimeout(() => {
      this.catchUpTimers.delete(uri);
      const state = this.states.get(uri);
      if (!state) {
        return;
      }
      const liveEditor = vscode.window.visibleTextEditors.find(
        (e) => e.document.uri.toString() === uri,
      );
      if (!liveEditor) {
        return;
      }
      if (
        state.lastRenderedVersion === liveEditor.document.version &&
        liveEditor.visibleRanges.length > 0 &&
        liveEditor.visibleRanges.every((r) =>
          isRangeCovered(state.scannedIntervals, r.start.line, r.end.line),
        )
      ) {
        return;
      }
      this.scheduleViewportScan(liveEditor, false);
    }, delay);
    this.catchUpTimers.set(uri, timer);
  }

  private scheduleViewportScan(editor: vscode.TextEditor, immediate: boolean): void {
    const uri = editor.document.uri.toString();
    const existing = this.scrollTimers.get(uri);
    if (existing) {
      clearTimeout(existing);
      this.scrollTimers.delete(uri);
    }

    const debounceMs = immediate ? 0 : Math.max(0, this.browseConfig.scrollDebounceMs);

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
      if (this.docSync.isOversized(uri) && !this.oversizedWarnedUris.has(uri)) {
        this.oversizedWarnedUris.add(uri);
        vscode.window.showWarningMessage(getMessages().browseMode.oversizedFile);
      }
      return;
    }
    this.oversizedWarnedUris.delete(uri);

    const prevCancel = this.inFlightCancels.get(uri);
    if (prevCancel) {
      prevCancel();
      this.inFlightCancels.delete(uri);
    }

    if (state.commentCache.size === 0 && editor.visibleRanges.length > 0) {
      const topLine = editor.visibleRanges[0].start.line;
      const lineEnd = editor.document.lineAt(Math.min(topLine, editor.document.lineCount - 1)).range.end;
      editor.setDecorations(this.loadingDecoration, [new vscode.Range(lineEnd, lineEnd)]);
    }

    const bufferLines = this.browseConfig.viewportBufferLines;
    const maxLineWidth = this.browseConfig.maxLineWidth;

    const docVersion = editor.document.version;
    const requestedRanges = editor.visibleRanges.map((r) => ({
      start: { line: r.start.line, character: r.start.character },
      end: { line: r.end.line, character: r.end.character },
    }));

    const params: ViewportRequest = {
      uri,
      version: docVersion,
      visibleRanges: requestedRanges,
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
      const liveForLoading = vscode.window.visibleTextEditors.find(
        (e) => e.document.uri.toString() === uri,
      );
      liveForLoading?.setDecorations(this.loadingDecoration, []);
    }

    const currentState = this.states.get(uri);
    if (!currentState) {
      return;
    }
    if (response.allProvidersCooling) {
      currentState.pausedByCooldown = true;
    }

    const liveEditor = vscode.window.visibleTextEditors.find(
      (e) => e.document.uri.toString() === uri,
    );
    if (
      !liveEditor ||
      docVersion < currentState.lastRenderedVersion ||
      liveEditor.document.version !== docVersion
    ) {
      return;
    }

    // If document version changed since last render, replace cache cleanly; otherwise merge
    // so scrolling never drops already-translated CodeLenses or causes layout thrashing.
    if (currentState.lastRenderedVersion !== docVersion) {
      currentState.commentCache.clear();
      currentState.scannedIntervals = [];
      currentState.lastRenderedVersion = docVersion;
    }

    let cacheChanged = false;
    for (const c of response.comments) {
      const key = commentKey(c);
      const prev = currentState.commentCache.get(key);
      if (!prev || prev.fullTranslation !== c.fullTranslation || prev.lines.length !== c.lines.length) {
        currentState.commentCache.set(key, c);
        cacheChanged = true;
      }
    }

    const maxLine = Math.max(0, liveEditor.document.lineCount - 1);
    for (const r of requestedRanges) {
      const covStart = Math.max(0, r.start.line - bufferLines);
      const covEnd = Math.min(maxLine, r.end.line + bufferLines);
      currentState.scannedIntervals = mergeInterval(currentState.scannedIntervals, covStart, covEnd);
    }

    if (cacheChanged || currentState.commentCache.size === 0) {
      this.applyDecorations(liveEditor);
    }
  }

  private applyDecorations(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    const state = this.states.get(uri);
    if (!state) {
      return;
    }

    // Below-line contrast mode: render each translated line as a native CodeLens
    // directly above `line + 1` (i.e., right underneath the comment line).
    const codeLensItems: CodeLensLineItem[] = [];
    const fallbackOptions: vscode.DecorationOptions[] = [];

    for (const comment of state.commentCache.values()) {
      let fallbackHover: vscode.MarkdownString | undefined;
      for (const line of comment.lines) {
        if (line.line >= editor.document.lineCount || line.text.trim().length === 0) {
          continue;
        }
        const nextLine = line.line + 1;
        if (nextLine < editor.document.lineCount) {
          codeLensItems.push({ line: nextLine, text: line.text });
        } else {
          if (!fallbackHover) {
            const formattedFull = formatMarkdownHardBreaks(comment.fullTranslation);
            const browseMsg = getMessages().browseMode;
            fallbackHover = new vscode.MarkdownString(
              `**${browseMsg.tooltipHeader}** (*${comment.providerId}${comment.fromCache ? browseMsg.cacheSuffix : ''}*)\n\n${formattedFull}`,
            );
          }
          const docLine = editor.document.lineAt(line.line);
          const pos = docLine.range.end;
          fallbackOptions.push({
            range: new vscode.Range(pos, pos),
            hoverMessage: fallbackHover,
            renderOptions: {
              after: {
                contentText: line.text,
              },
            },
          });
        }
      }
    }

    // Sort by line number for stable diff comparison inside PlaceholderCodeLensProvider.
    codeLensItems.sort((a, b) => a.line - b.line);
    const changed = this.codeLens.setItems(uri, codeLensItems);
    if (changed) {
      state.ignoreVisibleRangeUntil = Date.now() + 450;
    }
    editor.setDecorations(this.fallbackAfterDecoration, fallbackOptions);
  }

  private cancelPending(uri: string): void {
    const timer = this.scrollTimers.get(uri);
    if (timer) {
      clearTimeout(timer);
      this.scrollTimers.delete(uri);
    }
    const catchUpTimer = this.catchUpTimers.get(uri);
    if (catchUpTimer) {
      clearTimeout(catchUpTimer);
      this.catchUpTimers.delete(uri);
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
    for (const timer of this.catchUpTimers.values()) {
      clearTimeout(timer);
    }
    this.catchUpTimers.clear();
    for (const cancel of this.inFlightCancels.values()) {
      cancel();
    }
    this.inFlightCancels.clear();
    this.oversizedWarnedUris.clear();
    this.states.clear();
    this.loadingDecoration.dispose();
    this.fallbackAfterDecoration.dispose();
    this.codeLens.clearAll();
    for (const d of this.disposables) {
      d.dispose();
    }
    this.disposables.length = 0;
  }
}
