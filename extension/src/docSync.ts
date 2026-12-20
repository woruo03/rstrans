import * as vscode from 'vscode';
import { getMaxFileSizeBytes } from './config';
import { isSupportedDocumentScheme } from './helpers';
import type { Logger } from './logger';
import type { RpcClient } from './rpcClient';
import { RpcMethods, type DocCloseParams, type DocSyncParams } from './types';

const CHANGE_DEBOUNCE_MS = 150;

export class DocSyncManager implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private readonly debounceTimers = new Map<string, NodeJS.Timeout>();
  private readonly syncedVersions = new Map<string, number>();
  private readonly oversizedUris = new Set<string>();

  constructor(
    private readonly rpc: RpcClient,
    private readonly logger: Logger,
    private readonly shouldAutoSync: (uri: string) => boolean = () => true,
  ) {
    this.disposables.push(
      vscode.workspace.onDidOpenTextDocument((doc) => {
        if (!this.shouldAutoSync(doc.uri.toString())) {
          return;
        }
        this.syncDocument(doc, true);
      }),
      vscode.workspace.onDidChangeTextDocument((event) => {
        if (!this.shouldAutoSync(event.document.uri.toString())) {
          return;
        }
        this.scheduleSync(event.document);
      }),
      vscode.workspace.onDidCloseTextDocument((doc) => {
        this.closeDocument(doc);
      }),
    );
  }

  resyncAllOpenDocuments(): void {
    this.syncedVersions.clear();
    this.oversizedUris.clear();
    for (const doc of vscode.workspace.textDocuments) {
      if (this.shouldAutoSync(doc.uri.toString())) {
        this.syncDocument(doc, true);
      }
    }
  }

  isOversized(uri: string): boolean {
    return this.oversizedUris.has(uri);
  }

  ensureSynced(doc: vscode.TextDocument): boolean {
    if (!isSupportedDocumentScheme(doc.uri.scheme)) {
      return false;
    }
    const key = doc.uri.toString();
    if (this.syncedVersions.get(key) === doc.version) {
      return true;
    }
    return this.syncDocument(doc, true);
  }

  private scheduleSync(doc: vscode.TextDocument): void {
    if (!isSupportedDocumentScheme(doc.uri.scheme)) {
      return;
    }
    const key = doc.uri.toString();
    const existing = this.debounceTimers.get(key);
    if (existing) {
      clearTimeout(existing);
    }
    const timer = setTimeout(() => {
      this.debounceTimers.delete(key);
      if (!this.shouldAutoSync(key)) {
        return;
      }
      this.syncDocument(doc, false);
    }, CHANGE_DEBOUNCE_MS);
    this.debounceTimers.set(key, timer);
  }

  private syncDocument(doc: vscode.TextDocument, force: boolean): boolean {
    if (!this.rpc.isConnected() || !isSupportedDocumentScheme(doc.uri.scheme)) {
      return false;
    }
    const key = doc.uri.toString();
    if (!force && this.syncedVersions.get(key) === doc.version) {
      return true;
    }

    const text = doc.getText();
    const maxBytes = getMaxFileSizeBytes();
    if (Buffer.byteLength(text, 'utf8') > maxBytes) {
      this.oversizedUris.add(key);
      this.logger.debug(
        'docSync',
        `Skipping ${key} (exceeds maxFileSizeBytes=${maxBytes})`,
      );
      return false;
    }

    const params: DocSyncParams = {
      uri: key,
      version: doc.version,
      languageId: doc.languageId,
      text,
    };
    this.rpc.notify(RpcMethods.DOC_SYNC, params);
    this.syncedVersions.set(key, doc.version);
    this.oversizedUris.delete(key);
    return true;
  }

  private closeDocument(doc: vscode.TextDocument): void {
    const key = doc.uri.toString();
    const timer = this.debounceTimers.get(key);
    if (timer) {
      clearTimeout(timer);
      this.debounceTimers.delete(key);
    }
    this.oversizedUris.delete(key);
    if (!this.syncedVersions.delete(key)) {
      return;
    }
    if (this.rpc.isConnected()) {
      const params: DocCloseParams = { uri: key };
      this.rpc.notify(RpcMethods.DOC_CLOSE, params);
    }
  }

  dispose(): void {
    for (const timer of this.debounceTimers.values()) {
      clearTimeout(timer);
    }
    this.debounceTimers.clear();
    this.oversizedUris.clear();
    for (const d of this.disposables) {
      d.dispose();
    }
    this.disposables.length = 0;
  }
}
