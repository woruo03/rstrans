import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { NdjsonLineBuffer } from './helpers';
import { getMessages } from './i18n';
import type { Logger } from './logger';
import {
  JSONRPC_VERSION,
  RpcErrorCodes,
  RpcMethods,
  type CancelParams,
  type LogLevel,
  type LogNotification,
  type PingResponse,
  type RequestId,
  type RpcError,
  type RpcNotification,
  type RpcRequest,
  type RpcResponse,
  type StatusNotification,
} from './types';

export class JsonRpcError extends Error {
  readonly code: number;
  readonly data?: unknown;

  constructor(err: RpcError) {
    super(err.message);
    this.name = 'JsonRpcError';
    this.code = err.code;
    this.data = err.data;
  }
}

interface PendingRequest {
  method: string;
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
  timer?: NodeJS.Timeout;
}

const RESTART_BACKOFF_MS = [1000, 2000, 5000] as const;
const MAX_RESTART_ATTEMPTS = 5;
const IDLE_PING_INTERVAL_MS = 30_000;
const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

export interface RpcClientOptions {
  extensionPath: string;
  cacheDir: string;
  logLevel: LogLevel;
  logger: Logger;
  onStatus: (status: StatusNotification) => void;
  onConnectionChange: (connected: boolean) => void;
  onRestart: () => Promise<void>;
}

export class RpcClient implements vscode.Disposable {
  private process: ChildProcessWithoutNullStreams | null = null;
  private readonly lineBuffer = new NdjsonLineBuffer();
  private readonly stderrBuffer = new NdjsonLineBuffer();
  private readonly pending = new Map<RequestId, PendingRequest>();
  private nextId = 1;
  private disposed = false;
  private shuttingDown = false;
  private restartCount = 0;
  private restartTimer: NodeJS.Timeout | null = null;
  private pingTimer: NodeJS.Timeout | null = null;
  private lastActivityMs = Date.now();
  private connected = false;

  constructor(private readonly options: RpcClientOptions) {}

  isConnected(): boolean {
    return this.connected;
  }

  resolveBinaryPath(): string | undefined {
    const exeName = process.platform === 'win32' ? 'rstrans-daemon.exe' : 'rstrans-daemon';
    const platformKey = `${process.platform}-${process.arch}`;
    const candidates = [
      path.join(this.options.extensionPath, 'bin', platformKey, exeName),
      path.join(this.options.extensionPath, '..', 'target', 'release', exeName),
      path.join(this.options.extensionPath, '..', 'target', 'debug', exeName),
    ];

    let bestPath: string | undefined;
    let bestMtimeMs = -1;
    for (const candidate of candidates) {
      try {
        const stat = fs.statSync(candidate);
        if (stat.isFile() && stat.mtimeMs > bestMtimeMs) {
          bestMtimeMs = stat.mtimeMs;
          bestPath = candidate;
        }
      } catch {
        // Candidate does not exist or is unreadable.
      }
    }
    return bestPath;
  }

  async start(): Promise<void> {
    if (this.disposed) {
      return;
    }
    if (this.process) {
      await this.stopGracefully();
    }
    this.shuttingDown = false;
    this.clearRestartTimer();

    const binary = this.resolveBinaryPath();
    if (!binary) {
      const msg = getMessages().notifications.daemonBinaryMissing;
      this.options.logger.error('rpc', msg);
      this.setConnected(false);
      throw new Error(msg);
    }

    fs.mkdirSync(this.options.cacheDir, { recursive: true });
    const args = ['--cache-dir', this.options.cacheDir, '--log-level', this.options.logLevel];
    this.options.logger.info('rpc', `Spawning daemon: ${binary} ${args.join(' ')}`);

    this.lineBuffer.reset();
    this.stderrBuffer.reset();

    let child: ChildProcessWithoutNullStreams;
    try {
      child = spawn(binary, args, {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
      });
    } catch (err) {
      this.options.logger.error('rpc', `Failed to spawn daemon: ${String(err)}`);
      this.setConnected(false);
      this.scheduleRestart();
      throw err instanceof Error ? err : new Error(String(err));
    }

    this.process = child;

    child.stdout.on('data', (chunk: Buffer) => {
      this.lastActivityMs = Date.now();
      const lines = this.lineBuffer.push(chunk);
      for (const line of lines) {
        this.handleLine(line);
      }
    });

    child.stderr.on('data', (chunk: Buffer) => {
      const lines = this.stderrBuffer.push(chunk);
      for (const line of lines) {
        this.options.logger.warn('daemon-stderr', line);
      }
    });

    child.stdin.on('error', (err) => {
      this.options.logger.debug('rpc', `stdin error: ${err.message}`);
    });

    child.on('error', (err) => {
      this.options.logger.error('rpc', `Daemon process error: ${err.message}`);
      if (this.process !== child) {
        return;
      }
      this.process = null;
      this.stopPingTimer();
      this.setConnected(false);
      this.rejectAllPending(new Error(`Daemon process error: ${err.message}`));
      if (!this.disposed && !this.shuttingDown) {
        this.scheduleRestart();
      }
    });

    child.on('exit', (code, signal) => {
      if (this.process !== child) {
        return;
      }
      const trailing = this.lineBuffer.flush();
      for (const line of trailing) {
        this.handleLine(line);
      }
      for (const errLine of this.stderrBuffer.flush()) {
        this.options.logger.warn('daemon-stderr', errLine);
      }
      this.process = null;
      this.stopPingTimer();
      this.setConnected(false);
      this.rejectAllPending(new Error(`Daemon exited (code=${String(code)}, signal=${String(signal)})`));

      if (!this.disposed && !this.shuttingDown) {
        this.options.logger.warn(
          'rpc',
          `Daemon exited unexpectedly (code=${String(code)}, signal=${String(signal)}), scheduling restart`,
        );
        this.scheduleRestart();
      }
    });

    // Only transition to connected after SYSTEM_PING succeeds.
    try {
      await this.request<PingResponse>(RpcMethods.SYSTEM_PING, {}, 5000);
      this.restartCount = 0;
      this.setConnected(true);
      this.startPingTimer();
    } catch (err) {
      this.options.logger.warn('rpc', `Initial ping failed: ${String(err)}`);
      if (this.process === child) {
        await this.stopGracefully();
      }
      this.setConnected(false);
      if (!this.disposed) {
        this.shuttingDown = false;
        if (this.restartTimer === null) {
          this.scheduleRestart();
        }
      }
      throw err instanceof Error ? err : new Error(String(err));
    }
  }

  async restart(): Promise<void> {
    this.restartCount = 0;
    await this.stopGracefully();
    await this.start();
    if (this.connected) {
      await this.options.onRestart();
    }
  }

  async stopGracefully(): Promise<void> {
    this.shuttingDown = true;
    this.clearRestartTimer();
    this.stopPingTimer();

    const child = this.process;
    if (!child) {
      this.setConnected(false);
      return;
    }

    try {
      await this.request(RpcMethods.SYSTEM_SHUTDOWN, {}, 1500);
    } catch {
      // Ignore shutdown errors if daemon is already exiting
    }

    await new Promise<void>((resolve) => {
      if (this.process !== child || child.killed || child.exitCode !== null) {
        resolve();
        return;
      }
      let killTimer: NodeJS.Timeout | undefined;
      const timeout = setTimeout(() => {
        try {
          child.kill('SIGTERM');
        } catch {
          // ignore
        }
        killTimer = setTimeout(() => {
          killTimer = undefined;
          try {
            if (child.exitCode === null) {
              child.kill('SIGKILL');
            }
          } catch {
            // ignore
          }
          resolve();
        }, 500);
      }, 1500);

      child.once('exit', () => {
        clearTimeout(timeout);
        if (killTimer) {
          clearTimeout(killTimer);
          killTimer = undefined;
        }
        resolve();
      });
    });

    if (this.process === child) {
      this.process = null;
    }
    this.setConnected(false);
  }

  /**
   * Send a JSON-RPC 2.0 request and await its typed result.
   * Returns `{ id, promise }` via `requestWithHandle` if caller needs cancellation.
   */
  request<T>(method: string, params: unknown = {}, timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS): Promise<T> {
    return this.requestWithHandle<T>(method, params, timeoutMs).promise;
  }

  requestWithHandle<T>(
    method: string,
    params: unknown = {},
    timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  ): { id: RequestId; promise: Promise<T>; cancel: () => void } {
    const id = this.nextId++;
    const child = this.process;
    if (!child || !child.stdin.writable) {
      return {
        id,
        promise: Promise.reject(new Error(`RsTrans daemon not running (method=${method})`)),
        cancel: () => {},
      };
    }

    const payload: RpcRequest = {
      jsonrpc: JSONRPC_VERSION,
      id,
      method,
      params,
    };

    const promise = new Promise<T>((resolve, reject) => {
      const pending: PendingRequest = {
        method,
        resolve: (val) => resolve(val as T),
        reject,
      };
      if (timeoutMs > 0) {
        pending.timer = setTimeout(() => {
          if (this.pending.delete(id)) {
            const cancelParams: CancelParams = { id };
            this.notify(RpcMethods.CANCEL_REQUEST, cancelParams);
            reject(new Error(`RPC request timed out: ${method} (${timeoutMs}ms)`));
          }
        }, timeoutMs);
      }
      this.pending.set(id, pending);
      if (!this.writeLine(payload)) {
        if (this.pending.delete(id)) {
          if (pending.timer) {
            clearTimeout(pending.timer);
          }
          reject(new Error(`Failed to send RPC request: ${method}`));
        }
      }
    });

    return {
      id,
      promise,
      cancel: () => {
        const pending = this.pending.get(id);
        if (!pending) {
          return;
        }
        this.pending.delete(id);
        if (pending.timer) {
          clearTimeout(pending.timer);
        }
        const cancelParams: CancelParams = { id };
        this.notify(RpcMethods.CANCEL_REQUEST, cancelParams);
        pending.reject(
          new JsonRpcError({
            code: RpcErrorCodes.REQUEST_CANCELLED,
            message: 'request cancelled',
          }),
        );
      },
    };
  }

  notify(method: string, params: unknown = {}): void {
    const child = this.process;
    if (!child || !child.stdin.writable) {
      return;
    }
    const payload: RpcNotification = {
      jsonrpc: JSONRPC_VERSION,
      method,
      params,
    };
    this.writeLine(payload);
  }

  private writeLine(message: RpcRequest | RpcNotification): boolean {
    const child = this.process;
    if (!child || !child.stdin.writable) {
      return false;
    }
    this.lastActivityMs = Date.now();
    try {
      child.stdin.write(`${JSON.stringify(message)}\n`, 'utf8');
      return true;
    } catch (err) {
      this.options.logger.error('rpc', `Failed to write to daemon stdin: ${String(err)}`);
      return false;
    }
  }

  private handleLine(line: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch (err) {
      this.options.logger.warn('rpc', `Failed to parse daemon JSON line: ${String(err)}`);
      return;
    }

    if (!parsed || typeof parsed !== 'object') {
      return;
    }
    const obj = parsed as Record<string, unknown>;

    // Notification (method present, no id)
    if (typeof obj.method === 'string' && (obj.id === undefined || obj.id === null)) {
      this.handleNotification(obj.method, obj.params);
      return;
    }

    // Response (id present)
    const response = parsed as RpcResponse;
    if (response.id === undefined || response.id === null) {
      if (response.error) {
        this.options.logger.error('rpc', `Daemon protocol error: ${response.error.message}`);
      }
      return;
    }

    const pending = this.pending.get(response.id);
    if (!pending) {
      return;
    }
    this.pending.delete(response.id);
    if (pending.timer) {
      clearTimeout(pending.timer);
    }

    if (response.error) {
      pending.reject(new JsonRpcError(response.error));
    } else {
      pending.resolve(response.result);
    }
  }

  private handleNotification(method: string, params: unknown): void {
    if (method === RpcMethods.STATUS && params && typeof params === 'object') {
      this.options.onStatus(params as StatusNotification);
      return;
    }
    if (method === RpcMethods.LOG && params && typeof params === 'object') {
      const log = params as LogNotification;
      this.options.logger.log(log.level, log.target, log.message);
      return;
    }
    this.options.logger.debug('rpc', `Unhandled notification: ${method}`);
  }

  private scheduleRestart(): void {
    if (this.disposed || this.shuttingDown) {
      return;
    }
    if (this.restartCount >= MAX_RESTART_ATTEMPTS) {
      this.options.logger.error(
        'rpc',
        getMessages().notifications.daemonCrashedGiveUp(MAX_RESTART_ATTEMPTS),
      );
      return;
    }

    const delay =
      RESTART_BACKOFF_MS[Math.min(this.restartCount, RESTART_BACKOFF_MS.length - 1)];
    this.restartCount += 1;
    this.options.logger.info('rpc', `Restarting daemon in ${delay}ms (attempt ${this.restartCount}/${MAX_RESTART_ATTEMPTS})`);

    this.clearRestartTimer();
    this.restartTimer = setTimeout(() => {
      this.restartTimer = null;
      void (async () => {
        try {
          await this.start();
        } catch (err) {
          this.options.logger.error('rpc', `Daemon restart attempt failed: ${String(err)}`);
          return;
        }
        if (this.connected) {
          try {
            await this.options.onRestart();
          } catch (err) {
            this.options.logger.error('rpc', `onRestart sync failed: ${String(err)}`);
          }
        }
      })();
    }, delay);
  }

  private startPingTimer(): void {
    this.stopPingTimer();
    this.pingTimer = setInterval(() => {
      if (!this.connected || this.disposed) {
        return;
      }
      if (Date.now() - this.lastActivityMs >= IDLE_PING_INTERVAL_MS) {
        void this.request(RpcMethods.SYSTEM_PING, {}, 5000).catch((err) => {
          this.options.logger.debug('rpc', `Idle ping failed: ${String(err)}`);
        });
      }
    }, IDLE_PING_INTERVAL_MS);
  }

  private stopPingTimer(): void {
    if (this.pingTimer !== null) {
      clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
  }

  private clearRestartTimer(): void {
    if (this.restartTimer !== null) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
  }

  private setConnected(value: boolean): void {
    if (this.connected !== value) {
      this.connected = value;
      this.options.onConnectionChange(value);
    }
  }

  private rejectAllPending(err: Error): void {
    for (const [, pending] of this.pending) {
      if (pending.timer) {
        clearTimeout(pending.timer);
      }
      pending.reject(err);
    }
    this.pending.clear();
  }

  private disposePromise: Promise<void> | null = null;

  async disposeAsync(): Promise<void> {
    if (this.disposePromise) {
      return this.disposePromise;
    }
    this.disposed = true;
    this.clearRestartTimer();
    this.stopPingTimer();
    this.disposePromise = (async () => {
      await this.stopGracefully();
      this.rejectAllPending(new Error('RpcClient disposed'));
    })();
    return this.disposePromise;
  }

  dispose(): void {
    void this.disposeAsync();
  }
}
