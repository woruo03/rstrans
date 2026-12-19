import * as vscode from 'vscode';

export interface CodeLensLineItem {
  line: number;
  text: string;
}

/**
 * Provides native VS Code CodeLens entries directly above target lines (`line + 1`)
 * so below-line comment translations render cleanly beneath each original comment
 * without relying on fragile CSS `::before` negative offsets.
 */
export class PlaceholderCodeLensProvider implements vscode.CodeLensProvider, vscode.Disposable {
  private readonly itemsByUri = new Map<string, CodeLensLineItem[]>();
  private readonly emitter = new vscode.EventEmitter<void>();
  public readonly onDidChangeCodeLenses: vscode.Event<void> = this.emitter.event;

  provideCodeLenses(document: vscode.TextDocument): vscode.CodeLens[] {
    const items = this.itemsByUri.get(document.uri.toString());
    if (!items || items.length === 0) {
      return [];
    }
    const result: vscode.CodeLens[] = [];
    for (const item of items) {
      if (item.line >= 0 && item.line < document.lineCount) {
        result.push(
          new vscode.CodeLens(new vscode.Range(item.line, 0, item.line, 0), {
            title: item.text,
            command: '',
          }),
        );
      }
    }
    return result;
  }

  /**
   * Updates CodeLens items for `uri`. Returns `true` only if the items actually
   * changed and triggered a CodeLens refresh.
   */
  setItems(uri: string, items: readonly CodeLensLineItem[]): boolean {
    const prev = this.itemsByUri.get(uri);
    if (
      prev &&
      prev.length === items.length &&
      prev.every((p, idx) => p.line === items[idx].line && p.text === items[idx].text)
    ) {
      return false;
    }
    if (items.length === 0) {
      if (!this.itemsByUri.delete(uri)) {
        return false;
      }
    } else {
      this.itemsByUri.set(uri, [...items]);
    }
    this.emitter.fire();
    return true;
  }

  clear(uri: string): boolean {
    if (this.itemsByUri.delete(uri)) {
      this.emitter.fire();
      return true;
    }
    return false;
  }

  clearAll(): void {
    if (this.itemsByUri.size > 0) {
      this.itemsByUri.clear();
      this.emitter.fire();
    }
  }

  dispose(): void {
    this.itemsByUri.clear();
    this.emitter.dispose();
  }
}
