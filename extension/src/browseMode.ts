import * as vscode from 'vscode';
import { getBrowseEnabled, updateBrowseEnabled } from './config';
import type { DocSyncManager } from './docSync';
import { buildBrowseLinePresentation, formatMarkdownHardBreaks, isSupportedDocumentScheme, normalizeBrowseDisplayMode } from './helpers';
import { getMessages } from './i18n';
import type { Logger } from './logger';
import type { CodeLensLineItem, PlaceholderCodeLensProvider } from './placeholderCodeLens';
import { JsonRpcError, type RpcClient } from './rpcClient';
import type { CooldownTracker } from './cooldownTracker';
import {
  RpcErrorCodes,
  RpcMethods,
  type BrowseDisplayMode,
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

interface CachedBrowseConfig {
  viewportBufferLines: number;
  scrollDebounceMs: number;
  maxLineWidth: number;
  displayMode: BrowseDisplayMode;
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
    displayMode: 'belowLine',
  };
  private globalEnabled = false;
  private wasAllCooling = false;
  private onGlobalStateChanged?: (enabled: boolean) => void;

  constructor(
    private readonly rpc: RpcClient,
    private readonly docSync: DocSyncManager,
    private readonly cooldown: CooldownTracker,
    private readonly codeLens: PlaceholderCodeLensProvider,
    private readonly logger: Logger,
    loadingIconPath: string | undefined,
  ) {
    this.globalEnabled = getBrowseEnabled();
    this.refreshConfig();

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
        if (editor && this.globalEnabled && isSupportedDocumentScheme(editor.document.uri.scheme)) {
          this.ensureEnabledForEditor(editor);
        }
        this.updateContextKeys();
      }),
      vscode.window.onDidChangeVisibleTextEditors((editors) => {
        if (!this.globalEnabled) {
          return;
        }
        for (const editor of editors) {
          if (isSupportedDocumentScheme(editor.document.uri.scheme)) {
            this.ensureEnabledForEditor(editor);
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
        const editors = vscode.window.visibleTextEditors.filter(
          (e) => e.document.uri.toString() === uri,
        );
        for (const editor of editors) {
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
        this.updateContextKeys();
      }),
    );

    // Activate across all currently visible supported editors if globally enabled
    if (this.globalEnabled) {
      for (const editor of vscode.window.visibleTextEditors) {
        if (isSupportedDocumentScheme(editor.document.uri.scheme)) {
          this.ensureEnabledForEditor(editor);
        }
      }
    }
    this.updateContextKeys();
  }

  setOnGlobalStateChanged(cb: (enabled: boolean) => void): void {
    this.onGlobalStateChanged = cb;
  }

  refreshConfig(): void {
    const cfg = vscode.workspace.getConfiguration('rstrans');
    const prevDisplayMode = this.browseConfig.displayMode;
    const nextDisplayMode = normalizeBrowseDisplayMode(
      cfg.get<unknown>('browse.displayMode', 'belowLine'),
    );
    this.browseConfig = {
      viewportBufferLines: Math.max(0, cfg.get<number>('browse.viewportBufferLines', 15)),
      scrollDebounceMs: Math.max(0, cfg.get<number>('browse.scrollDebounceMs', 300)),
      maxLineWidth: Math.max(20, cfg.get<number>('browse.maxLineWidth', 80)),
      displayMode: nextDisplayMode,
    };
    const nextEnabled = cfg.get<boolean>('browse.enabled', false);
    if (nextEnabled !== this.globalEnabled) {
      this.applyGlobalEnabled(nextEnabled);
      return;
    }
    if (nextDisplayMode !== prevDisplayMode && this.globalEnabled) {
      for (const editor of vscode.window.visibleTextEditors) {
        if (this.states.has(editor.document.uri.toString())) {
          this.applyDecorations(editor);
        }
      }
    }
  }

  isGlobalEnabled(): boolean {
    return this.globalEnabled;
  }

  isActiveForActiveEditor(): boolean {
    return this.globalEnabled;
  }

  isActiveFor(uri: string): boolean {
    return this.globalEnabled || this.states.has(uri);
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

  async setGlobalEnabled(enabled: boolean): Promise<void> {
    if (this.globalEnabled === enabled) {
      return;
    }
    this.applyGlobalEnabled(enabled);
    await updateBrowseEnabled(enabled);
  }

  async enable(): Promise<void> {
    await this.setGlobalEnabled(true);
  }

  async disable(): Promise<void> {
    await this.setGlobalEnabled(false);
  }

  async toggle(): Promise<void> {
    await this.setGlobalEnabled(!this.globalEnabled);
  }

  private applyGlobalEnabled(enabled: boolean): void {
    this.globalEnabled = enabled;
    if (enabled) {
      for (const editor of vscode.window.visibleTextEditors) {
        if (isSupportedDocumentScheme(editor.document.uri.scheme)) {
          this.ensureEnabledForEditor(editor);
        }
      }
    } else {
      this.disableAllEditors();
    }
    this.updateContextKeys();
    this.onGlobalStateChanged?.(enabled);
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
        editor.setDecorations(this.fallbackAfterDecoration, []);
        this.scheduleViewportScan(editor, true);
      }
    }
  }

  private ensureEnabledForEditor(editor: vscode.TextEditor): void {
    const uri = editor.document.uri.toString();
    if (this.states.has(uri)) {
      this.applyDecorations(editor);
      this.scheduleViewportScan(editor, false);
      return;
    }
    const state: ActiveBrowseState = {
      uri,
      commentCache: new Map(),
      scannedIntervals: [],
      lastRenderedVersion: -1,
      pausedByCooldown: false,
      ignoreVisibleRangeUntil: 0,
    };
    this.states.set(uri, state);
    this.scheduleViewportScan(editor, true);
  }

  private disableAllEditors(): void {
    for (const uri of Array.from(this.states.keys())) {
      this.cancelPending(uri);
      this.codeLens.clear(uri);
    }
    this.oversizedWarnedUris.clear();
    this.states.clear();
    for (const editor of vscode.window.visibleTextEditors) {
      editor.setDecorations(this.loadingDecoration, []);
      editor.setDecorations(this.fallbackAfterDecoration, []);
    }
  }

  private updateContextKeys(): void {
    void vscode.commands.executeCommand('setContext', 'rstrans.browseModeActive', this.globalEnabled);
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

    if (this.cooldown.isAllCooling()) {
      state.pausedByCooldown = true;
      const secs = this.cooldown.getRemainingCooldownSecs();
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
      for (const e of vscode.window.visibleTextEditors) {
        if (e.document.uri.toString() === uri) {
          e.setDecorations(this.loadingDecoration, []);
        }
      }
    }

    const currentState = this.states.get(uri);
    if (!currentState) {
      return;
    }
    if (response.allProvidersCooling) {
      currentState.pausedByCooldown = true;
    }

    const liveEditors = vscode.window.visibleTextEditors.filter(
      (e) => e.document.uri.toString() === uri,
    );
    const liveEditor = liveEditors[0];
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
      for (const ed of liveEditors) {
        this.applyDecorations(ed);
      }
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

    const displayMode = this.browseConfig.displayMode;
    const tabSize = typeof editor.options.tabSize === 'number' ? editor.options.tabSize : 4;

    for (const comment of state.commentCache.values()) {
      let fallbackHover: vscode.MarkdownString | undefined;
      for (const line of comment.lines) {
        if (line.line >= editor.document.lineCount || line.text.trim().length === 0) {
          continue;
        }
        const commentLineText = editor.document.lineAt(line.line).text;
        const nextLine = line.line + 1;
        const nextLineText =
          nextLine < editor.document.lineCount ? editor.document.lineAt(nextLine).text : undefined;
        const rendered = buildBrowseLinePresentation({
          displayMode,
          commentLineText,
          nextLineText,
          translatedText: line.text,
          tabSize,
        });
        if (!rendered) {
          continue;
        }
        if (rendered.surface === 'codeLens') {
          codeLensItems.push({ line: nextLine, text: rendered.text });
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
                contentText: rendered.text,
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
