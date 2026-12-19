import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const extDir = path.resolve(__dirname, '..');
const repoRoot = path.resolve(extDir, '..');

function findDaemonBinary() {
  const exe = process.platform === 'win32' ? 'rstrans-daemon.exe' : 'rstrans-daemon';
  const platformKey = `${process.platform}-${process.arch}`;
  const candidates = [
    process.env.RSTRANS_DAEMON_BIN,
    path.join(extDir, 'bin', platformKey, exe),
    path.join(repoRoot, 'target', 'release', exe),
    path.join(repoRoot, 'target', 'debug', exe),
  ].filter(Boolean);

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  throw new Error(`rstrans-daemon binary not found. Checked:\n${candidates.join('\n')}`);
}

class E2eClient {
  constructor(binary, cacheDir) {
    this.child = spawn(binary, ['--cache-dir', cacheDir, '--log-level', 'info'], {
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    this.buf = Buffer.alloc(0);
    this.pending = new Map();
    this.nextId = 1;
    this.notifications = [];

    this.child.stdout.on('data', (chunk) => {
      this.buf = Buffer.concat([this.buf, chunk]);
      let idx = this.buf.indexOf(0x0a);
      while (idx !== -1) {
        const line = this.buf.subarray(0, idx).toString('utf8').trim();
        this.buf = this.buf.subarray(idx + 1);
        if (line.length > 0) {
          this.handleLine(line);
        }
        idx = this.buf.indexOf(0x0a);
      }
    });

    this.child.stderr.on('data', (chunk) => {
      process.stderr.write(`[daemon stderr] ${chunk.toString('utf8')}`);
    });

    this.child.on('exit', (code, signal) => {
      for (const [, p] of this.pending) {
        clearTimeout(p.timer);
        p.reject(new Error(`daemon exited early (code=${code}, signal=${signal})`));
      }
      this.pending.clear();
    });
  }

  handleLine(line) {
    const msg = JSON.parse(line);
    if (typeof msg.method === 'string' && (msg.id === undefined || msg.id === null)) {
      this.notifications.push(msg);
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) {
      return;
    }
    this.pending.delete(msg.id);
    clearTimeout(p.timer);
    if (msg.error) {
      p.reject(Object.assign(new Error(msg.error.message), { rpcError: msg.error }));
    } else {
      p.resolve(msg.result);
    }
  }

  request(method, params = {}, timeoutMs = 15000) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`timeout waiting for ${method} (id=${id})`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    });
  }

  notify(method, params = {}) {
    this.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method, params })}\n`);
  }

  async waitForExit(timeoutMs = 5000) {
    if (this.child.exitCode !== null) {
      return this.child.exitCode;
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.child.kill('SIGKILL');
        reject(new Error('daemon did not exit after system/shutdown'));
      }, timeoutMs);
      this.child.once('exit', (code) => {
        clearTimeout(timer);
        resolve(code);
      });
    });
  }
}

async function run() {
  const binary = findDaemonBinary();
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rstrans-e2e-'));
  console.log(`Starting E2E daemon test: ${binary}`);
  const client = new E2eClient(binary, cacheDir);

  try {
    // 1. system/ping
    const ping = await client.request('system/ping', {});
    assert.equal(typeof ping.version, 'string');
    assert.equal(typeof ping.uptimeSecs, 'number');
    console.log('PASS system/ping', ping);

    // 2. config/update (point at unreachable local port for deterministic offline test)
    const configRes = await client.request('config/update', {
      workspaceRoots: [repoRoot],
      config: {
        providers: [
          {
            id: 'offline-test',
            type: 'openaiCompatible',
            enabled: true,
            baseUrl: 'http://127.0.0.1:1',
            model: 'test-model',
            timeoutMs: 1000,
          },
        ],
        languages: {
          source: 'auto',
          target: 'zh-CN',
          secondary: 'en',
          skipIfTargetLang: true,
        },
        network: { proxy: null, timeoutMs: 1500 },
        circuitBreaker: {
          baseCooldownSecs: 10,
          captchaBaseCooldownSecs: 20,
          maxCooldownSecs: 60,
          failureThreshold: 3,
          jitterRatio: 0,
        },
        cache: {
          enabled: true,
          maxMemoryEntries: 500,
          maxDiskEntries: 5000,
          ttlDays: 7,
        },
        extract: {
          maxFileSizeBytes: 2097152,
          mergeAdjacentLineComments: true,
          filterTrivialStrings: true,
        },
        hover: {
          enabled: false,
          debounceMs: 100,
          contentMode: 'replace',
          translateComments: true,
          translateStrings: true,
          translateLsp: true,
          translateDiagnostics: true,
          showReplaceAction: true,
        },
        browse: {
          defaultViewMode: 'sideBySide',
          viewportBufferLines: 15,
          scrollDebounceMs: 300,
          maxLineWidth: 80,
          autoRevealOnCursor: true,
          rememberPerWorkspace: false,
          rememberedUris: [],
        },
        editAssist: {
          bidirectionalReplace: true,
          preserveCommentPrefix: true,
          varNameStyles: [
            'camelCase',
            'PascalCase',
            'snake_case',
            'SCREAMING_SNAKE_CASE',
            'kebab-case',
          ],
        },
        markdown: {
          defaultViewMode: 'bilingual',
          editDebounceMs: 400,
          syncScroll: true,
        },
        glossary: {
          enabled: true,
          useBuiltinTechTerms: true,
          doNotTranslate: [],
          terms: {},
        },
        sidebar: {
          historyEnabled: true,
          maxHistoryEntries: 200,
        },
        logging: { level: 'info' },
      },
    });
    assert.deepEqual(configRes.activeProviders, ['offline-test']);
    console.log('PASS config/update', configRes);

    // 3. doc/sync (pure code + math Markdown)
    const mdUri = 'file:///tmp/rstrans-e2e.md';
    client.notify('doc/sync', {
      uri: mdUri,
      version: 1,
      languageId: 'markdown',
      text: '```rust\nfn main() {}\n```\n\n$$\nE = mc^2\n$$\n',
    });
    console.log('PASS doc/sync');

    // 4. translate/varName (offline error path acceptable)
    try {
      const varRes = await client.request('translate/varName', { text: '用户登录' }, 5000);
      assert.ok(Array.isArray(varRes.candidates));
      console.log('PASS translate/varName (resolved)', varRes);
    } catch (err) {
      assert.ok(err.rpcError, `Expected RPC error, got: ${err.message}`);
      console.log('PASS translate/varName (offline RPC error)', err.rpcError.code, err.message);
    }

    // 5. cache/stats
    const stats = await client.request('cache/stats', {});
    assert.equal(typeof stats.memoryEntries, 'number');
    assert.equal(typeof stats.diskEntries, 'number');
    console.log('PASS cache/stats', stats);

    // 6. cache/clear
    await client.request('cache/clear', {});
    console.log('PASS cache/clear');

    // 7. history/list
    const history = await client.request('history/list', { limit: 10 });
    assert.ok(Array.isArray(history.entries));
    console.log('PASS history/list', history.entries.length);

    // 8. provider/status
    const status = await client.request('provider/status', {});
    assert.ok(Array.isArray(status.providers));
    assert.equal(status.providers.length, 1);
    console.log('PASS provider/status', status.providers[0].state);

    // 9. provider/resetBreakers
    await client.request('provider/resetBreakers', {});
    console.log('PASS provider/resetBreakers');

    // 10. markdown/render (pure code/math document should render without network calls)
    const mdRes = await client.request('markdown/render', {
      uri: mdUri,
      version: 1,
      viewMode: 'bilingual',
      knownBlockHashes: [],
    });
    assert.ok(Array.isArray(mdRes.blockOrder));
    assert.ok(mdRes.blockOrder.length >= 1);
    assert.equal(mdRes.networkTranslated, 0);
    console.log('PASS markdown/render', mdRes.blockOrder.length, 'blocks');

    // 11. $/cancelRequest
    const cancelId = 99999;
    client.notify('$/cancelRequest', { id: cancelId });
    console.log('PASS $/cancelRequest notification sent');

    // 12. system/shutdown
    await client.request('system/shutdown', {}, 5000);
    const exitCode = await client.waitForExit(5000);
    assert.equal(exitCode, 0);
    console.log('PASS system/shutdown (exit code 0)');
  } finally {
    if (client.child.exitCode === null) {
      client.child.kill('SIGKILL');
    }
    fs.rmSync(cacheDir, { recursive: true, force: true });
  }
}

run().catch((err) => {
  console.error('E2E FAILED:', err);
  process.exit(1);
});
