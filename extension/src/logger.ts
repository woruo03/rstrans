import * as vscode from 'vscode';
import { shouldLogLevel } from './helpers';
import type { LogLevel } from './types';

export class Logger implements vscode.Disposable {
  private readonly channel: vscode.OutputChannel;
  private level: LogLevel = 'info';

  constructor(initialLevel: LogLevel = 'info') {
    this.channel = vscode.window.createOutputChannel('RsTrans');
    this.level = initialLevel;
  }

  setLevel(level: LogLevel): void {
    this.level = level;
  }

  getLevel(): LogLevel {
    return this.level;
  }

  log(level: LogLevel, target: string, message: string): void {
    if (!shouldLogLevel(this.level, level)) {
      return;
    }
    const ts = new Date().toISOString();
    this.channel.appendLine(`[${ts}] [${level.toUpperCase()}] [${target}] ${message}`);
  }

  error(target: string, message: string): void {
    this.log('error', target, message);
  }

  warn(target: string, message: string): void {
    this.log('warn', target, message);
  }

  info(target: string, message: string): void {
    this.log('info', target, message);
  }

  debug(target: string, message: string): void {
    this.log('debug', target, message);
  }

  trace(target: string, message: string): void {
    this.log('trace', target, message);
  }

  show(preserveFocus = true): void {
    this.channel.show(preserveFocus);
  }

  dispose(): void {
    this.channel.dispose();
  }
}
