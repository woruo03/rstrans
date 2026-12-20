import * as vscode from 'vscode';
import type { DocSyncManager } from './docSync';
import {
  formatMarkdownHardBreaks,
  formatProviderDisplayName,
  HoverReplaceStore,
  isSupportedDocumentScheme,
  isUnchangedTranslation,
  makeHoverLockKey,
  normalizeHoverDisplayMode,
} from './helpers';
import { getMessages } from './i18n';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import {
  RpcErrorCodes,
  RpcMethods,
  type HoverDisplayMode,
  type HoverRequest,
  type HoverResponse,
  type Range,
} from './types';

function toProtoRange(r: vscode.Range): Range {
  return {
    start: { line: r.start.line, character: r.start.character },
    end: { line: r.end.line, character: r.end.character },
  };
}

function extractHoverMarkdown(hovers: readonly vscode.Hover[]): string {
  const parts: string[] = [];
  for (const hover of hovers) {
    for (const content of hover.contents) {
      if (typeof content === 'string') {
        if (content.trim().length > 0) {
          parts.push(content.trim());
        }
      } else if (content instanceof vscode.MarkdownString) {
        if (content.value.trim().length > 0) {
          parts.push(content.value.trim());
        }
      } else if (content && typeof content === 'object' && 'value' in content) {
        const value = String(content.value).trim();
        if (value.length > 0) {
          parts.push(value);
        }
      }
    }
  }
  return parts.join('\n\n').trim();
}

function delayWithToken(ms: number, token: vscode.CancellationToken): Promise<boolean> {
  if (ms <= 0) {
    return Promise.resolve(!token.isCancellationRequested);
  }
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      sub.dispose();
      resolve(!token.isCancellationRequested);
    }, ms);
    const sub = token.onCancellationRequested(() => {
      clearTimeout(timer);
      sub.dispose();
      resolve(false);
    });
  });
}

interface CachedHoverConfig {
  enabled: boolean;
  debounceMs: number;
  contentMode: HoverDisplayMode;
  translateLsp: boolean;
  translateDiagnostics: boolean;
  showReplaceAction: boolean;
}

function readHoverConfig(): CachedHoverConfig {
  const cfg = vscode.workspace.getConfiguration('rstrans');
  return {
    enabled: cfg.get<boolean>('hover.enabled', false),
    debounceMs: Math.max(0, cfg.get<number>('hover.debounceMs', 100)),
    contentMode: normalizeHoverDisplayMode(cfg.get<unknown>('hover.contentMode', 'replace')),
    translateLsp: cfg.get<boolean>('hover.translateLsp', true),
    translateDiagnostics: cfg.get<boolean>('hover.translateDiagnostics', true),
    showReplaceAction: cfg.get<boolean>('hover.showReplaceAction', true),
  };
}

export class RsTransHoverProvider implements vscode.HoverProvider, vscode.Disposable {
  private readonly reentrancyLocks = new Set<string>();
  private activeRequestCancel: (() => void) | null = null;
  private hoverCfg: CachedHoverConfig = readHoverConfig();

  constructor(
    private readonly rpc: RpcClient,
    private readonly docSync: DocSyncManager,
    private readonly replaceStore: HoverReplaceStore,
    private readonly logger: Logger,
  ) {}

  refreshConfig(): void {
    this.hoverCfg = readHoverConfig();
  }

  async provideHover(
    document: vscode.TextDocument,
    position: vscode.Position,
    token: vscode.CancellationToken,
  ): Promise<vscode.Hover | undefined> {
    // 1. Default OFF: zero UI, zero requests.
    if (!this.hoverCfg.enabled) {
      return undefined;
    }

    const lockKey = makeHoverLockKey(document.uri.toString(), position.line, position.character);
    if (this.reentrancyLocks.has(lockKey)) {
      return undefined;
    }

    if (!this.rpc.isConnected() || !isSupportedDocumentScheme(document.uri.scheme)) {
      return undefined;
    }

    // 2. Debounce delay (0 disables extra delay beyond editor.hover.delay).
    const ok = await delayWithToken(this.hoverCfg.debounceMs, token);
    if (!ok || token.isCancellationRequested || !this.hoverCfg.enabled) {
      return undefined;
    }

    // 3. Attempt document sync; unsynced (>2MB) docs can still translate LSP/diagnostics.
    const isSynced = this.docSync.ensureSynced(document);

    const { translateLsp, translateDiagnostics, showReplaceAction } = this.hoverCfg;

    // 4. Gather active selection if cursor sits inside it.
    let selection: Range | undefined;
    const editor = vscode.window.activeTextEditor;
    if (
      editor &&
      editor.document.uri.toString() === document.uri.toString() &&
      !editor.selection.isEmpty &&
      editor.selection.contains(position)
    ) {
      selection = toProtoRange(editor.selection);
    }

    // 5. Gather diagnostics directly at hover position.
    const diagnostics: string[] = [];
    if (translateDiagnostics) {
      const allDiags = vscode.languages.getDiagnostics(document.uri);
      for (const diag of allDiags) {
        if (diag.range.contains(position) && diag.message.trim().length > 0) {
          diagnostics.push(diag.message.trim());
        }
      }
    }

    // 6. Gather LSP hover documentation (skip when hovering an explicit selection).
    let lspMarkdown: string | undefined;
    if (translateLsp && !selection) {
      this.reentrancyLocks.add(lockKey);
      try {
        const rawHovers = await vscode.commands.executeCommand<vscode.Hover[]>(
          'vscode.executeHoverProvider',
          document.uri,
          position,
        );
        if (Array.isArray(rawHovers) && rawHovers.length > 0) {
          const combined = extractHoverMarkdown(rawHovers);
          if (combined.length > 0) {
            lspMarkdown = combined;
          }
        }
      } catch (err) {
        this.logger.debug('hover', `executeHoverProvider failed: ${String(err)}`);
      } finally {
        this.reentrancyLocks.delete(lockKey);
      }
    }

    if (!isSynced && !lspMarkdown && diagnostics.length === 0) {
      return undefined;
    }

    if (token.isCancellationRequested) {
      return undefined;
    }

    // 7. Cancel any previous stale hover RPC and issue new request.
    if (this.activeRequestCancel) {
      this.activeRequestCancel();
      this.activeRequestCancel = null;
    }

    const startVersion = document.version;
    const params: HoverRequest = {
      uri: document.uri.toString(),
      version: startVersion,
      position: { line: position.line, character: position.character },
      ...(selection ? { selection } : {}),
      ...(lspMarkdown ? { lspMarkdown } : {}),
      ...(diagnostics.length > 0 ? { diagnostics } : {}),
    };

    const handle = this.rpc.requestWithHandle<HoverResponse>(
      RpcMethods.TRANSLATE_HOVER,
      params,
      15_000,
    );
    this.activeRequestCancel = handle.cancel;

    const cancelSub = token.onCancellationRequested(() => {
      handle.cancel();
      if (this.activeRequestCancel === handle.cancel) {
        this.activeRequestCancel = null;
      }
    });

    let response: HoverResponse;
    try {
      response = await handle.promise;
    } catch (err) {
      if (err instanceof JsonRpcError && err.code === RpcErrorCodes.REQUEST_CANCELLED) {
        return undefined;
      }
      if (err instanceof JsonRpcError && err.code === RpcErrorCodes.ALL_PROVIDERS_RATE_LIMITED) {
        return undefined;
      }
      this.logger.debug('hover', `Hover translation failed: ${String(err)}`);
      return undefined;
    } finally {
      cancelSub.dispose();
      if (this.activeRequestCancel === handle.cancel) {
        this.activeRequestCancel = null;
      }
    }

    if (
      document.version !== startVersion ||
      response.skipped ||
      response.translatedText.trim().length === 0 ||
      isUnchangedTranslation(response.originalText, response.translatedText)
    ) {
      return undefined;
    }

    // 8. Build MarkdownString according to targetKind & displayMode.
    const md = new vscode.MarkdownString(undefined, true);
    const hoverMsg = getMessages().hover;
    const cacheTag = response.fromCache ? hoverMsg.cacheSuffix : '';
    const safeProviderName = formatProviderDisplayName(response.providerId).replace(
      /([\\*_[\]()~`])/g,
      '\\$1',
    );
    const translated = formatMarkdownHardBreaks(response.translatedText.trim());

    if (response.targetKind === 'lsp' || response.targetKind === 'diagnostic') {
      // Render ONLY translated prose so VS Code displays it cleanly below the original LSP hover.
      md.appendMarkdown(translated);
      md.appendMarkdown(`\n\n---\n*RsTrans · ${safeProviderName}${cacheTag}*`);
    } else {
      const displayMode = this.hoverCfg.contentMode;
      if (displayMode === 'appendBelow') {
        md.appendMarkdown(formatMarkdownHardBreaks(response.originalText.trim()));
        md.appendMarkdown('\n\n---\n\n');
        md.appendMarkdown(translated);
      } else if (displayMode === 'prependAbove') {
        md.appendMarkdown(translated);
        md.appendMarkdown('\n\n---\n\n');
        md.appendMarkdown(formatMarkdownHardBreaks(response.originalText.trim()));
      } else {
        md.appendMarkdown(translated);
      }

      const footerParts: string[] = [`*RsTrans · ${safeProviderName}${cacheTag}*`];
      if (
        showReplaceAction &&
        response.replacementText &&
        response.range &&
        (response.targetKind === 'comment' ||
          response.targetKind === 'stringLiteral' ||
          response.targetKind === 'selection')
      ) {
        const replaceHandle = this.replaceStore.put({
          uri: document.uri.toString(),
          range: response.range,
          replacementText: response.replacementText,
          version: startVersion,
        });
        const args = encodeURIComponent(JSON.stringify([replaceHandle]));
        footerParts.push(`[${hoverMsg.replaceAction}](command:rstrans.replaceFromHover?${args})`);
        md.isTrusted = { enabledCommands: ['rstrans.replaceFromHover'] };
      }
      md.appendMarkdown(`\n\n---\n${footerParts.join(' · ')}`);
    }

    const hoverRange = response.range
      ? new vscode.Range(
          response.range.start.line,
          response.range.start.character,
          response.range.end.line,
          response.range.end.character,
        )
      : undefined;

    return new vscode.Hover(md, hoverRange);
  }

  dispose(): void {
    if (this.activeRequestCancel) {
      this.activeRequestCancel();
      this.activeRequestCancel = null;
    }
    this.reentrancyLocks.clear();
  }
}
