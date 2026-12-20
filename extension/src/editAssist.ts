import * as vscode from 'vscode';
import type { DocSyncManager } from './docSync';
import type { HoverReplaceStore } from './helpers';
import { getMessages } from './i18n';
import type { Logger } from './logger';
import { JsonRpcError, type RpcClient } from './rpcClient';
import {
  RpcErrorCodes,
  RpcMethods,
  type ReplaceRequest,
  type ReplaceResponse,
  type VarNameRequest,
  type VarNameResponse,
} from './types';

function showRpcError(prefix: string, err: unknown): void {
  if (err instanceof JsonRpcError && err.code === RpcErrorCodes.ALL_PROVIDERS_RATE_LIMITED) {
    vscode.window.setStatusBarMessage(getMessages().editAssist.allCooling, 4000);
    return;
  }
  const msg = err instanceof Error ? err.message : String(err);
  vscode.window.showErrorMessage(`${prefix}: ${msg}`);
}

export async function translateAndReplace(
  rpc: RpcClient,
  docSync: DocSyncManager,
  logger: Logger,
): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  if (!editor) {
    return;
  }
  const msg = getMessages().editAssist;
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage(msg.daemonNotReady);
    return;
  }
  if (!docSync.ensureSynced(editor.document)) {
    vscode.window.showWarningMessage(msg.unsupportedDoc);
    return;
  }

  const sel = editor.selection;
  const startVersion = editor.document.version;
  const params: ReplaceRequest = {
    uri: editor.document.uri.toString(),
    version: startVersion,
    position: { line: sel.active.line, character: sel.active.character },
    ...(!sel.isEmpty
      ? {
          selection: {
            start: { line: sel.start.line, character: sel.start.character },
            end: { line: sel.end.line, character: sel.end.character },
          },
        }
      : {}),
  };

  try {
    const res = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Window,
        title: msg.translatingReplace,
      },
      () => rpc.request<ReplaceResponse>(RpcMethods.TRANSLATE_REPLACE, params, 20_000),
    );

    if (editor.document.isClosed || editor.document.version !== startVersion) {
      vscode.window.setStatusBarMessage(msg.docModifiedCancelReplace, 3500);
      return;
    }

    const range = new vscode.Range(
      res.range.start.line,
      res.range.start.character,
      res.range.end.line,
      res.range.end.character,
    );
    const applied = await editor.edit((editBuilder) => {
      editBuilder.replace(range, res.replacementText);
    });
    if (applied) {
      vscode.window.setStatusBarMessage(
        msg.replaced(res.targetLang, res.providerId, res.fromCache),
        3000,
      );
    }
  } catch (err) {
    logger.warn('editAssist', `translateAndReplace failed: ${String(err)}`);
    showRpcError(msg.replaceFailedTitle, err);
  }
}

export async function replaceFromHover(
  handle: string,
  replaceStore: HoverReplaceStore,
  logger: Logger,
): Promise<void> {
  if (typeof handle !== 'string' || handle.length === 0) {
    return;
  }
  const msg = getMessages().editAssist;
  const payload = replaceStore.take(handle);
  if (!payload) {
    vscode.window.setStatusBarMessage(msg.hoverReplaceExpired, 3500);
    return;
  }

  const targetUri = vscode.Uri.parse(payload.uri);
  const editor = vscode.window.visibleTextEditors.find(
    (e) => e.document.uri.toString() === targetUri.toString(),
  );
  if (!editor) {
    logger.warn('editAssist', `Target editor not visible for ${payload.uri}`);
    return;
  }
  if (editor.document.isClosed || editor.document.version !== payload.version) {
    vscode.window.setStatusBarMessage(msg.hoverDocModified, 3500);
    return;
  }

  const range = new vscode.Range(
    payload.range.start.line,
    payload.range.start.character,
    payload.range.end.line,
    payload.range.end.character,
  );
  await editor.edit((editBuilder) => {
    editBuilder.replace(range, payload.replacementText);
  });
}

export async function toVariableName(rpc: RpcClient, logger: Logger): Promise<void> {
  const editor = vscode.window.activeTextEditor;
  const msg = getMessages().editAssist;
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage(msg.daemonNotReady);
    return;
  }

  let inputText = '';
  let replaceRange: vscode.Range | undefined;
  let replaceStartVersion: number | undefined;
  if (editor && !editor.selection.isEmpty) {
    inputText = editor.document.getText(editor.selection).trim();
    replaceRange = editor.selection;
    replaceStartVersion = editor.document.version;
  }

  if (inputText.length === 0) {
    const prompted = await vscode.window.showInputBox({
      prompt: msg.varNamePrompt,
      placeHolder: msg.varNamePlaceholder,
      validateInput: (val) => (val.trim().length === 0 ? msg.emptyInputError : null),
    });
    if (!prompted) {
      return;
    }
    inputText = prompted.trim();
  }

  const params: VarNameRequest = { text: inputText };
  let res: VarNameResponse;
  try {
    res = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Window,
        title: msg.generatingVarNames,
      },
      () => rpc.request<VarNameResponse>(RpcMethods.TRANSLATE_VAR_NAME, params, 20_000),
    );
  } catch (err) {
    logger.warn('editAssist', `toVariableName failed: ${String(err)}`);
    showRpcError(msg.varNameFailedTitle, err);
    return;
  }

  if (res.candidates.length === 0) {
    vscode.window.showInformationMessage(msg.noVarNameCandidates);
    return;
  }

  const items = res.candidates.map((c) => ({
    label: c.name,
    description: c.style,
    detail: msg.varNameDetail(res.englishPhrase, res.providerId, res.fromCache),
  }));

  const picked = await vscode.window.showQuickPick(items, {
    placeHolder: msg.varNamePlaceholderPick,
    matchOnDescription: true,
  });
  if (!picked) {
    return;
  }

  if (editor && !editor.document.isClosed && vscode.window.visibleTextEditors.includes(editor)) {
    if (replaceRange && replaceStartVersion !== undefined && editor.document.version !== replaceStartVersion) {
      vscode.window.setStatusBarMessage(msg.docModifiedCancelVarName, 3500);
      return;
    }
    try {
      const applied = await editor.edit((editBuilder) => {
        if (replaceRange) {
          editBuilder.replace(replaceRange, picked.label);
        } else {
          editBuilder.insert(editor.selection.active, picked.label);
        }
      });
      if (applied) {
        return;
      }
    } catch (err) {
      logger.debug('editAssist', `toVariableName editor edit failed, falling back to clipboard: ${String(err)}`);
    }
  }
  await vscode.env.clipboard.writeText(picked.label);
  vscode.window.showInformationMessage(msg.varNameCopied(picked.label));
}
