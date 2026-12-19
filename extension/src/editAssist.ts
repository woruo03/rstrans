import * as vscode from 'vscode';
import type { DocSyncManager } from './docSync';
import type { HoverReplaceStore } from './helpers';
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
    vscode.window.setStatusBarMessage(`RsTrans: 所有翻译 Provider 正在冷却中，请稍后重试。`, 4000);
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
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
    return;
  }
  if (!docSync.ensureSynced(editor.document)) {
    vscode.window.showWarningMessage('RsTrans: 当前文档不支持翻译替换（可能超出大小限制或非本地文件）。');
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
        title: 'RsTrans: 正在翻译并替换...',
      },
      () => rpc.request<ReplaceResponse>(RpcMethods.TRANSLATE_REPLACE, params, 20_000),
    );

    if (editor.document.version !== startVersion) {
      vscode.window.setStatusBarMessage(
        'RsTrans: 文档在翻译期间已被修改，已取消替换。',
        3500,
      );
      return;
    }

    const range = new vscode.Range(
      res.range.start.line,
      res.range.start.character,
      res.range.end.line,
      res.range.end.character,
    );
    await editor.edit((editBuilder) => {
      editBuilder.replace(range, res.replacementText);
    });
    vscode.window.setStatusBarMessage(
      `RsTrans: 已替换 (${res.targetLang} · ${res.providerId}${res.fromCache ? ' · 缓存' : ''})`,
      3000,
    );
  } catch (err) {
    logger.warn('editAssist', `translateAndReplace failed: ${String(err)}`);
    showRpcError('RsTrans 翻译替换失败', err);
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
  const payload = replaceStore.take(handle);
  if (!payload) {
    vscode.window.setStatusBarMessage('RsTrans: 悬停替换操作已过期，请重新悬停后再试。', 3500);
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
  if (editor.document.version !== payload.version) {
    vscode.window.setStatusBarMessage('RsTrans: 文档已修改，请重新悬停后再替换。', 3500);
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
  if (!rpc.isConnected()) {
    vscode.window.showWarningMessage('RsTrans: 守护进程尚未就绪。');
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
      prompt: '输入要转换为英文变量名的描述短语',
      placeHolder: '例如：用户登录失败次数',
      validateInput: (val) => (val.trim().length === 0 ? '内容不能为空' : null),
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
        title: 'RsTrans: 正在生成变量名候选...',
      },
      () => rpc.request<VarNameResponse>(RpcMethods.TRANSLATE_VAR_NAME, params, 20_000),
    );
  } catch (err) {
    logger.warn('editAssist', `toVariableName failed: ${String(err)}`);
    showRpcError('RsTrans 生成变量名失败', err);
    return;
  }

  if (res.candidates.length === 0) {
    vscode.window.showInformationMessage('RsTrans: 未能生成可用的变量名候选。');
    return;
  }

  const items = res.candidates.map((c) => ({
    label: c.name,
    description: c.style,
    detail: `英文短语: ${res.englishPhrase} · ${res.providerId}${res.fromCache ? ' · 缓存' : ''}`,
  }));

  const picked = await vscode.window.showQuickPick(items, {
    placeHolder: '选择要插入的变量名',
    matchOnDescription: true,
  });
  if (!picked) {
    return;
  }

  if (editor) {
    if (replaceRange && replaceStartVersion !== undefined && editor.document.version !== replaceStartVersion) {
      vscode.window.setStatusBarMessage(
        'RsTrans: 文档已修改，已取消变量名替换。',
        3500,
      );
      return;
    }
    await editor.edit((editBuilder) => {
      if (replaceRange) {
        editBuilder.replace(replaceRange, picked.label);
      } else {
        editBuilder.insert(editor.selection.active, picked.label);
      }
    });
  } else {
    await vscode.env.clipboard.writeText(picked.label);
    vscode.window.showInformationMessage(`RsTrans: 已复制变量名 "${picked.label}"。`);
  }
}
