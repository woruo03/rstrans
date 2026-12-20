import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  addProvider,
  formatProviderDisplayName,
  formatShortProviderName,
  formatStatusBar,
  generateUniqueProviderId,
  HoverReplaceStore,
  isSupportedDocumentScheme,
  makeHoverLockKey,
  moveProvider,
  NdjsonLineBuffer,
  redactProviderForLog,
  removeProvider,
  sanitizeNonceBytes,
  sanitizeProviders,
  ScrollSyncLock,
  shouldLogLevel,
  toggleProviderEnabled,
} from '../src/helpers';
import {
  getShortTargetLanguageLabelForLocale,
  normalizeUiLanguageSetting,
  resolveUiLocale,
} from '../src/i18nCore';
import type { ProviderConfig, StatusNotification } from '../src/types';
import { createNonce, escapeHtml, serializeForInlineScript } from '../src/webviewUtils';

describe('NdjsonLineBuffer', () => {
  it('parses multiple complete lines and ignores empty lines', () => {
    const buf = new NdjsonLineBuffer();
    const lines = buf.push('{"a":1}\n\n{"b":2}\r\n   \n');
    assert.deepEqual(lines, ['{"a":1}', '{"b":2}']);
  });

  it('handles multi-byte UTF-8 / CJK characters split across chunks', () => {
    const buf = new NdjsonLineBuffer();
    const payload = JSON.stringify({ text: '你好世界 🚀 Rust 翻译插件' }) + '\n';
    const raw = Buffer.from(payload, 'utf8');

    const collected: string[] = [];
    // Feed byte-by-byte to guarantee splits inside multi-byte UTF-8 sequences
    for (let i = 0; i < raw.length; i += 1) {
      collected.push(...buf.push(raw.subarray(i, i + 1)));
    }

    assert.equal(collected.length, 1);
    const parsed = JSON.parse(collected[0]) as { text: string };
    assert.equal(parsed.text, '你好世界 🚀 Rust 翻译插件');
  });

  it('flushes trailing partial line on close and resets cleanly', () => {
    const buf = new NdjsonLineBuffer();
    assert.deepEqual(buf.push('{"partial":true}'), []);
    assert.deepEqual(buf.flush(), ['{"partial":true}']);
    assert.deepEqual(buf.flush(), []);
    buf.push('{"x":1}');
    buf.reset();
    assert.deepEqual(buf.flush(), []);
  });
});

describe('Provider transforms and sanitization', () => {
  it('defaults to a single google2 entry when raw setting is empty or invalid', () => {
    assert.deepEqual(sanitizeProviders(undefined), [
      { id: 'google2', type: 'google2', enabled: true },
    ]);
    assert.deepEqual(sanitizeProviders([]), [
      { id: 'google2', type: 'google2', enabled: true },
    ]);
    assert.deepEqual(sanitizeProviders([{ id: '', type: 'bing' }, { id: 'x', type: 'invalid' }]), [
      { id: 'google2', type: 'google2', enabled: true },
    ]);
  });

  it('strips plaintext apiKey and deduplicates IDs when sanitizing', () => {
    const sanitized = sanitizeProviders([
      {
        id: 'deepseek',
        type: 'openaiCompatible',
        enabled: true,
        baseUrl: ' https://api.deepseek.com/v1 ',
        model: 'deepseek-chat',
        apiKeySecret: 'rstrans.deepseek',
        apiKey: 'sk-should-be-stripped',
        rateLimit: { maxConcurrency: 2.8, requestsPerSec: 0, burst: 0 },
        batch: { maxItems: 10, maxChars: 2000 },
        timeoutMs: 8000,
      },
      {
        id: 'deepseek',
        type: 'bing',
        enabled: true,
      },
    ]);

    assert.equal(sanitized.length, 1);
    assert.equal(sanitized[0].baseUrl, 'https://api.deepseek.com/v1');
    assert.equal('apiKey' in sanitized[0], false);
    assert.deepEqual(sanitized[0].rateLimit, {
      maxConcurrency: 2,
      requestsPerSec: 0.1,
      burst: 1,
    });
    assert.deepEqual(sanitized[0].batch, { maxItems: 10, maxChars: 2000 });
    assert.equal(sanitized[0].timeoutMs, 8000);
  });

  it('adds providers with unique IDs, toggles, reorders, and removes immutably', () => {
    const initial: ProviderConfig[] = [{ id: 'google2', type: 'google2', enabled: true }];
    const withDup = addProvider(initial, { id: 'google2', type: 'google2', enabled: true });
    assert.deepEqual(
      withDup.map((p) => p.id),
      ['google2', 'google2-2'],
    );
    assert.equal(initial.length, 1);

    const withBing = addProvider(withDup, { id: 'bing', type: 'bing', enabled: true });
    const movedUp = moveProvider(withBing, 'bing', 'up');
    assert.deepEqual(
      movedUp.map((p) => p.id),
      ['google2', 'bing', 'google2-2'],
    );

    // Out-of-bounds move is a no-op
    assert.deepEqual(
      moveProvider(movedUp, 'google2', 'up').map((p) => p.id),
      ['google2', 'bing', 'google2-2'],
    );

    const movedDown = moveProvider(movedUp, 'google2', 'down');
    assert.deepEqual(
      movedDown.map((p) => p.id),
      ['bing', 'google2', 'google2-2'],
    );

    const toggled = toggleProviderEnabled(movedDown, 'bing');
    assert.equal(toggled[0].enabled, false);
    assert.equal(movedDown[0].enabled, true);

    const removed = removeProvider(toggled, 'google2-2');
    assert.deepEqual(
      removed.map((p) => p.id),
      ['bing', 'google2'],
    );
  });

  it('generates sanitized unique provider IDs and redacts apiKey for logs', () => {
    assert.equal(
      generateUniqueProviderId('My OpenAI!', [{ id: 'my-openai-', type: 'bing', enabled: true }]),
      'my-openai--2',
    );
    const redacted = redactProviderForLog({
      id: 'ds',
      type: 'openaiCompatible',
      enabled: true,
      apiKey: 'secret-token',
    });
    assert.equal(redacted.apiKey, '[REDACTED]');
  });
});

describe('ScrollSyncLock', () => {
  it('blocks the opposite scroll direction within lock duration and releases after expiry', () => {
    const lock = new ScrollSyncLock(300);
    assert.equal(lock.tryAcquire('editor', 1000), true);
    assert.equal(lock.isBlocked('preview', 1100), true);
    assert.equal(lock.tryAcquire('preview', 1200), false);
    assert.equal(lock.tryAcquire('editor', 1250), true);
    // Lock extended to 1550
    assert.equal(lock.tryAcquire('preview', 1500), false);
    assert.equal(lock.tryAcquire('preview', 1550), true);
    lock.release();
    assert.equal(lock.isBlocked('editor', 1560), false);
  });
});

describe('HoverReplaceStore', () => {
  it('returns short opaque handles, consumes once, expires by TTL, and evicts oldest on cap', () => {
    const store = new HoverReplaceStore(1000, 2);
    const h1 = store.put(
      {
        uri: 'file:///a.rs',
        range: { start: { line: 0, character: 0 }, end: { line: 0, character: 5 } },
        replacementText: '你好',
        version: 1,
      },
      100,
    );
    const h2 = store.put(
      {
        uri: 'file:///b.rs',
        range: { start: { line: 1, character: 0 }, end: { line: 1, character: 5 } },
        replacementText: '世界',
        version: 1,
      },
      200,
    );
    const h3 = store.put(
      {
        uri: 'file:///c.rs',
        range: { start: { line: 2, character: 0 }, end: { line: 2, character: 5 } },
        replacementText: '测试',
        version: 2,
      },
      300,
    );

    assert.equal(store.size, 2);
    assert.equal(store.peek(h1, 400), undefined); // evicted by cap
    assert.equal(store.peek(h2, 400)?.replacementText, '世界');
    assert.equal(store.take(h2, 400)?.replacementText, '世界');
    assert.equal(store.take(h2, 400), undefined); // consumed once
    assert.equal(store.take(h3, 2000), undefined); // expired by TTL
  });
});

describe('Provider naming helpers', () => {
  it('formats short provider names for status bar compactness', () => {
    assert.equal(formatShortProviderName('google2', 'google2'), 'G2');
    assert.equal(formatShortProviderName('google', 'google'), 'G');
    assert.equal(formatShortProviderName('bing', 'bing'), 'Bing');
    assert.equal(formatShortProviderName('deepseek', 'openaiCompatible'), 'DS');
    assert.equal(formatShortProviderName('openai', 'openaiCompatible'), 'openai');
    assert.equal(formatShortProviderName('custom-llm', 'openaiCompatible'), 'custo…');
    assert.equal(formatShortProviderName('custom-long-id', 'openaiCompatible', 8), 'custom-…');
    assert.equal(formatShortProviderName(''), '—');
  });

  it('formats friendly provider display names', () => {
    assert.equal(formatProviderDisplayName('google2', 'google2'), 'Google2');
    assert.equal(formatProviderDisplayName('google', 'google'), 'Google');
    assert.equal(formatProviderDisplayName('bing', 'bing'), 'Bing');
    assert.equal(formatProviderDisplayName('deepseek', 'openaiCompatible'), 'deepseek');
  });
});

describe('i18nCore locale resolution and short target labels', () => {
  it('resolves auto locale from VS Code language and respects explicit overrides', () => {
    assert.equal(normalizeUiLanguageSetting('auto'), 'auto');
    assert.equal(normalizeUiLanguageSetting('en'), 'en');
    assert.equal(normalizeUiLanguageSetting('zh-CN'), 'zh-CN');
    assert.equal(normalizeUiLanguageSetting('invalid'), 'auto');

    assert.equal(resolveUiLocale('auto', 'zh-cn'), 'zh-CN');
    assert.equal(resolveUiLocale('auto', 'zh-TW'), 'zh-CN');
    assert.equal(resolveUiLocale('auto', 'en'), 'en');
    assert.equal(resolveUiLocale('auto', 'ja'), 'en');
    assert.equal(resolveUiLocale('en', 'zh-cn'), 'en');
    assert.equal(resolveUiLocale('zh-CN', 'en-US'), 'zh-CN');
  });

  it('formats short target language labels per UI locale', () => {
    assert.equal(getShortTargetLanguageLabelForLocale('zh-CN', 'en'), 'ZH');
    assert.equal(getShortTargetLanguageLabelForLocale('zh-TW', 'en'), 'TW');
    assert.equal(getShortTargetLanguageLabelForLocale('en', 'en'), 'EN');
    assert.equal(getShortTargetLanguageLabelForLocale('ja', 'en'), 'JA');
    assert.equal(getShortTargetLanguageLabelForLocale('ko', 'en'), 'KO');
    assert.equal(getShortTargetLanguageLabelForLocale('pt-BR', 'en'), 'PT-BR');

    assert.equal(getShortTargetLanguageLabelForLocale('zh-CN', 'zh-CN'), '中');
    assert.equal(getShortTargetLanguageLabelForLocale('zh-TW', 'zh-CN'), '繁');
    assert.equal(getShortTargetLanguageLabelForLocale('en', 'zh-CN'), 'EN');
    assert.equal(getShortTargetLanguageLabelForLocale('ja', 'zh-CN'), '日');
    assert.equal(getShortTargetLanguageLabelForLocale('ko', 'zh-CN'), '韩');
    assert.equal(getShortTargetLanguageLabelForLocale('pt-BR', 'zh-CN'), 'PT-BR');
  });
});

describe('Status bar formatting', () => {
  it('shows spinner when daemon is disconnected', () => {
    const displayZh = formatStatusBar({
      locale: 'zh-CN',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: '中',
      hoverEnabled: true,
      browseActive: false,
      status: null,
      primaryProviderId: 'google2',
      remainingCooldownSecs: null,
      daemonConnected: false,
    });
    assert.equal(displayZh.text, '$(sync~spin) RsTrans');
    assert.equal(displayZh.isCooling, false);
    assert.equal(displayZh.command, 'rstrans.openControlCenter');
    assert.match(displayZh.tooltipMarkdown, /守护进程连接中/);
    assert.match(displayZh.tooltipMarkdown, /悬停 开/);

    const displayEn = formatStatusBar({
      locale: 'en',
      targetLang: 'en',
      targetLangLabel: 'English',
      targetLangShort: 'EN',
      hoverEnabled: true,
      browseActive: false,
      status: null,
      primaryProviderId: 'google2',
      remainingCooldownSecs: null,
      daemonConnected: false,
    });
    assert.equal(displayEn.text, '$(sync~spin) RsTrans');
    assert.match(displayEn.tooltipMarkdown, /Connecting daemon/);
    assert.match(displayEn.tooltipMarkdown, /Hover On/);
  });

  it('shows compact cooldown text and reset link when all cooling', () => {
    const status: StatusNotification = {
      providers: [
        {
          id: 'google2',
          type: 'google2',
          enabled: true,
          state: 'open',
          retryAfterSecs: 42,
          consecutiveFailures: 3,
          consecutiveTrips: 1,
          lastError: 'HTTP 429',
        },
      ],
      allCooling: true,
      nextRetryAfterSecs: 42,
      activeProviderId: 'google2',
    };
    const displayZh = formatStatusBar({
      locale: 'zh-CN',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: '中',
      hoverEnabled: true,
      browseActive: true,
      status,
      primaryProviderId: 'google2',
      remainingCooldownSecs: 42,
      daemonConnected: true,
    });
    assert.equal(displayZh.text, '$(warning) 冷却 42s');
    assert.equal(displayZh.isCooling, true);
    assert.equal(displayZh.command, 'rstrans.openControlCenter');
    assert.match(displayZh.tooltipMarkdown, /HTTP 429/);
    assert.match(displayZh.tooltipMarkdown, /\*\*Google2\*\*/);
    assert.doesNotMatch(displayZh.tooltipMarkdown, /google2 \[google2\]/);
    assert.match(displayZh.tooltipMarkdown, /command:rstrans\.resetCircuitBreakers/);
    assert.match(displayZh.tooltipMarkdown, /悬停 开/);
    assert.match(displayZh.tooltipMarkdown, /下行对照 开/);

    const displayEn = formatStatusBar({
      locale: 'en',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: 'ZH',
      hoverEnabled: true,
      browseActive: true,
      status,
      primaryProviderId: 'google2',
      remainingCooldownSecs: 42,
      daemonConnected: true,
    });
    assert.equal(displayEn.text, '$(warning) Cooling 42s');
    assert.equal(displayEn.isCooling, true);
    assert.match(displayEn.tooltipMarkdown, /All enabled providers are cooling, retrying in ~42s/);
    assert.match(displayEn.tooltipMarkdown, /Below-line On/);
    assert.match(displayEn.tooltipMarkdown, /Reset Breakers/);
  });

  it('shows compact healthy text with short target lang and provider', () => {
    const status: StatusNotification = {
      providers: [
        {
          id: 'google2',
          type: 'google2',
          enabled: true,
          state: 'closed',
          consecutiveFailures: 0,
          consecutiveTrips: 0,
        },
        {
          id: 'google',
          type: 'google',
          enabled: false,
          state: 'closed',
          consecutiveFailures: 0,
          consecutiveTrips: 0,
        },
      ],
      allCooling: false,
      activeProviderId: 'google2',
    };
    const displayZh = formatStatusBar({
      locale: 'zh-CN',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: '中',
      hoverEnabled: false,
      browseActive: false,
      status,
      primaryProviderId: 'google2',
      remainingCooldownSecs: null,
      daemonConnected: true,
    });
    assert.equal(displayZh.text, '$(globe) 中 · G2');
    assert.equal(displayZh.isCooling, false);
    assert.equal(displayZh.command, 'rstrans.openControlCenter');
    assert.match(displayZh.tooltipMarkdown, /\*\*RsTrans\*\* · 简体中文/);
    assert.match(displayZh.tooltipMarkdown, /\$\(pass-filled\) \*\*Google2\*\* · 正常/);
    assert.match(displayZh.tooltipMarkdown, /\$\(circle-slash\) \*\*Google\*\* · 已禁用/);
    assert.doesNotMatch(displayZh.tooltipMarkdown, /\[google2\]/);
    assert.doesNotMatch(displayZh.tooltipMarkdown, /`\(google2\)`/);
    assert.doesNotMatch(displayZh.tooltipMarkdown, /`\(google\)`/);
    assert.doesNotMatch(displayZh.tooltipMarkdown, /command:rstrans\.resetCircuitBreakers/);

    const displayEn = formatStatusBar({
      locale: 'en',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: 'ZH',
      hoverEnabled: false,
      browseActive: false,
      status,
      primaryProviderId: 'google2',
      remainingCooldownSecs: null,
      daemonConnected: true,
    });
    assert.equal(displayEn.text, '$(globe) ZH · G2');
    assert.match(displayEn.tooltipMarkdown, /\$\(pass-filled\) \*\*Google2\*\* · Healthy/);
    assert.match(displayEn.tooltipMarkdown, /\$\(circle-slash\) \*\*Google\*\* · Disabled/);
  });

  it('shows warning with short provider when active provider is cooling in partial cooldown', () => {
    const display = formatStatusBar({
      locale: 'zh-CN',
      targetLang: 'zh-CN',
      targetLangLabel: '简体中文',
      targetLangShort: '中',
      hoverEnabled: false,
      browseActive: false,
      status: {
        providers: [
          {
            id: 'deepseek',
            type: 'openaiCompatible',
            enabled: true,
            state: 'open',
            retryAfterSecs: 18,
            consecutiveFailures: 3,
            consecutiveTrips: 1,
          },
          {
            id: 'google2',
            type: 'google2',
            enabled: true,
            state: 'closed',
            consecutiveFailures: 0,
            consecutiveTrips: 0,
          },
        ],
        allCooling: false,
        activeProviderId: 'deepseek',
      },
      primaryProviderId: 'deepseek',
      remainingCooldownSecs: 18,
      daemonConnected: true,
    });
    assert.equal(display.text, '$(warning) DS 18s');
    assert.equal(display.isCooling, true);
    assert.equal(display.command, 'rstrans.openControlCenter');
    assert.match(display.tooltipMarkdown, /\*\*deepseek\*\* `\(openaiCompatible\)` · 冷却 18s/);
  });

  it('clears cooling state once remainingCooldownSecs reaches null after expiry', () => {
    const display = formatStatusBar({
      locale: 'en',
      targetLang: 'en',
      targetLangLabel: 'English',
      targetLangShort: 'EN',
      hoverEnabled: false,
      browseActive: true,
      status: {
        providers: [
          {
            id: 'google2',
            type: 'google2',
            enabled: true,
            state: 'halfOpen',
            consecutiveFailures: 0,
            consecutiveTrips: 1,
          },
        ],
        allCooling: false,
        activeProviderId: 'google2',
      },
      primaryProviderId: 'google2',
      remainingCooldownSecs: null,
      daemonConnected: true,
    });
    assert.equal(display.isCooling, false);
    assert.equal(display.text, '$(globe) EN · G2');
    assert.equal(display.command, 'rstrans.openControlCenter');
    assert.match(display.tooltipMarkdown, /\$\(sync\) \*\*Google2\*\* · Probing/);
  });

  it('escapes Markdown command-link injection in provider errors and ids', () => {
    const display = formatStatusBar({
      locale: 'en',
      targetLang: 'en',
      targetLangLabel: 'English',
      targetLangShort: 'EN',
      hoverEnabled: false,
      browseActive: false,
      status: {
        providers: [
          {
            id: 'custom[id](command:workbench.action.terminal.new)',
            type: 'openaiCompatible',
            enabled: true,
            state: 'open',
            retryAfterSecs: 10,
            consecutiveFailures: 3,
            consecutiveTrips: 1,
            lastError: '[pwn](command:workbench.action.terminal.new)',
          },
        ],
        allCooling: true,
        nextRetryAfterSecs: 10,
        activeProviderId: 'custom[id](command:workbench.action.terminal.new)',
      },
      primaryProviderId: 'google2',
      remainingCooldownSecs: 10,
      daemonConnected: true,
    });
    assert.doesNotMatch(display.tooltipMarkdown, /\[pwn\]\(command:/);
    assert.doesNotMatch(display.tooltipMarkdown, /\[id\]\(command:/);
    assert.match(display.tooltipMarkdown, /\\\[pwn\\\]\\\(command:workbench\.action\.terminal\.new\\\)/);
  });
});

describe('webviewUtils', () => {
  it('generates alphanumeric unique cryptographic nonces', () => {
    const n1 = createNonce();
    const n2 = createNonce();
    assert.ok(n1.length >= 20);
    assert.match(n1, /^[A-Za-z0-9]+$/);
    assert.notEqual(n1, n2);
  });

  it('escapes HTML special characters', () => {
    assert.equal(
      escapeHtml('<script>"\'&</script>'),
      '&lt;script&gt;&quot;&#39;&amp;&lt;/script&gt;',
    );
  });

  it('escapes script-breaking characters when serializing inline JSON', () => {
    const serialized = serializeForInlineScript('</script>\u2028\u2029');
    assert.equal(serialized, '"\\u003c/script>\\u2028\\u2029"');
  });
});

describe('Misc pure helpers', () => {
  it('filters log levels, schemes, lock keys, and nonces', () => {
    assert.equal(shouldLogLevel('info', 'error'), true);
    assert.equal(shouldLogLevel('info', 'warn'), true);
    assert.equal(shouldLogLevel('info', 'info'), true);
    assert.equal(shouldLogLevel('info', 'debug'), false);
    assert.equal(isSupportedDocumentScheme('file'), true);
    assert.equal(isSupportedDocumentScheme('untitled'), true);
    assert.equal(isSupportedDocumentScheme('git'), false);
    assert.equal(makeHoverLockKey('file:///x.ts', 3, 7), 'file:///x.ts:3:7');
    assert.equal(sanitizeNonceBytes('abc+123/XYZ=='), 'abc123XYZ');
  });
});
