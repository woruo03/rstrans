import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  addProvider,
  formatMarkdownHardBreaks,
  formatProviderDisplayName,
  formatShortProviderName,
  buildBrowseLinePresentation,
  computeBelowLineIndentPadding,
  computeVisualIndent,
  extractCommentLinePrefix,
  formatBelowLineCommentText,
  cycleBrowseDisplayMode,
  cycleHoverDisplayMode,
  cycleMarkdownViewMode,
  cycleUiLanguageSetting,
  normalizeBrowseDisplayMode,
  normalizeHoverDisplayMode,
  providerRequiresApiKey,
  resolveProviderHealthState,
  generateUniqueProviderId,
  HoverReplaceStore,
  isSupportedDocumentScheme,
  isUnchangedTranslation,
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
import { SecretCache, type SecretStorageLike } from '../src/secretCache';
import {
  buildMarkdownWebviewStrings,
  getShortTargetLanguageLabelForLocale,
  normalizeUiLanguageSetting,
  resolveUiLocale,
} from '../src/i18nCore';
import type { ProviderConfig } from '../src/types';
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
  it('defaults to a single google entry when raw setting is empty or invalid', () => {
    assert.deepEqual(sanitizeProviders(undefined), [
      { id: 'google', type: 'google', enabled: true },
    ]);
    assert.deepEqual(sanitizeProviders([]), [
      { id: 'google', type: 'google', enabled: true },
    ]);
    assert.deepEqual(sanitizeProviders([{ id: '', type: 'bing' }, { id: 'x', type: 'invalid' }]), [
      { id: 'google', type: 'google', enabled: true },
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

describe('addProvider secret deduplication', () => {
  it('rewrites default apiKeySecret when deduplicating provider IDs and preserves custom secret names', () => {
    const initial: ProviderConfig[] = [
      {
        id: 'deepseek',
        type: 'openaiCompatible',
        enabled: true,
        apiKeySecret: 'rstrans.deepseek',
      },
    ];
    const withDefaultSecret = addProvider(initial, {
      id: 'deepseek',
      type: 'openaiCompatible',
      enabled: true,
      apiKeySecret: 'rstrans.deepseek',
    });
    assert.equal(withDefaultSecret[1].id, 'deepseek-2');
    assert.equal(withDefaultSecret[1].apiKeySecret, 'rstrans.deepseek-2');

    const withCustomSecret = addProvider(withDefaultSecret, {
      id: 'deepseek',
      type: 'openaiCompatible',
      enabled: true,
      apiKeySecret: 'my.shared.key',
    });
    assert.equal(withCustomSecret[2].id, 'deepseek-3');
    assert.equal(withCustomSecret[2].apiKeySecret, 'my.shared.key');
  });
});

describe('formatMarkdownHardBreaks', () => {
  it('adds hard breaks for prose lines while preserving paragraphs and fenced code blocks', () => {
    const input = [
      '@param x input value',
      '@return translated output',
      '',
      '```ts',
      'const a = 1;',
      'const b = 2;',
      '```',
      '~~~sh',
      'echo hi',
      'echo bye',
      '~~~',
    ].join('\r\n');
    const expected = [
      '@param x input value  ',
      '@return translated output',
      '',
      '```ts',
      'const a = 1;',
      'const b = 2;',
      '```',
      '~~~sh',
      'echo hi',
      'echo bye',
      '~~~',
    ].join('\n');
    assert.equal(formatMarkdownHardBreaks(input), expected);
  });
});

describe('Webview i18n string bundles', () => {
  it('provides non-empty markdown webview strings for both en and zh-CN', () => {
    for (const locale of ['en', 'zh-CN'] as const) {
      const md = buildMarkdownWebviewStrings(locale);
      for (const [k, v] of Object.entries(md)) {
        assert.equal(typeof v, 'string', `markdown.${locale}.${k} must be string`);
        assert.ok(v.trim().length > 0, `markdown.${locale}.${k} must be non-empty`);
      }
    }
  });
});

describe('Provider health state resolution', () => {
  it('identifies providers requiring API keys accurately', () => {
    assert.equal(providerRequiresApiKey('google'), false);
    assert.equal(providerRequiresApiKey('bing'), false);
    assert.equal(providerRequiresApiKey('google2'), true);
    assert.equal(providerRequiresApiKey('openaiCompatible'), true);
  });

  it('never marks disabled or missing-key providers as healthy even when circuit is closed', () => {
    assert.equal(
      resolveProviderHealthState({
        enabled: false,
        needsKey: false,
        isChecking: true,
        daemonConnected: true,
      }).state,
      'disabled',
    );

    const missingKey = resolveProviderHealthState({
      enabled: true,
      needsKey: true,
      isChecking: false,
      daemonConnected: true,
      runtime: {
        id: 'google2',
        type: 'google2',
        enabled: true,
        state: 'closed',
        consecutiveFailures: 0,
        consecutiveTrips: 0,
      },
      testResult: {
        id: 'google2',
        ok: false,
        latencyMs: 0,
        error: 'configuration error: missing api key',
      },
    });
    assert.equal(missingKey.state, 'unconfigured');
  });

  it('prioritizes checking, cooling, failed test results, and verified healthy latency', () => {
    assert.equal(
      resolveProviderHealthState({
        enabled: true,
        needsKey: false,
        isChecking: true,
        daemonConnected: true,
      }).state,
      'checking',
    );

    const cooling = resolveProviderHealthState({
      enabled: true,
      needsKey: false,
      isChecking: false,
      daemonConnected: true,
      runtime: {
        id: 'google',
        type: 'google',
        enabled: true,
        state: 'open',
        retryAfterSecs: 25,
        consecutiveFailures: 3,
        consecutiveTrips: 1,
        lastError: 'HTTP 429',
      },
    });
    assert.equal(cooling.state, 'cooling');
    assert.equal(cooling.retryAfterSecs, 25);

    const failedTest = resolveProviderHealthState({
      enabled: true,
      needsKey: false,
      isChecking: false,
      daemonConnected: true,
      testResult: {
        id: 'google',
        ok: false,
        latencyMs: 120,
        error: 'timeout',
      },
    });
    assert.equal(failedTest.state, 'error');
    assert.equal(failedTest.error, 'timeout');

    const untested = resolveProviderHealthState({
      enabled: true,
      needsKey: false,
      isChecking: false,
      daemonConnected: true,
    });
    assert.equal(untested.state, 'untested');

    const healthy = resolveProviderHealthState({
      enabled: true,
      needsKey: false,
      isChecking: false,
      daemonConnected: true,
      testResult: {
        id: 'google',
        ok: true,
        latencyMs: 318,
      },
    });
    assert.equal(healthy.state, 'healthy');
    assert.equal(healthy.latencyMs, 318);
  });
});

describe('Below-line comment indentation alignment', () => {
  it('computes visual indent for spaces and tabs', () => {
    assert.equal(computeVisualIndent('    // comment', 4), 4);
    assert.equal(computeVisualIndent('\t// comment', 4), 4);
    assert.equal(computeVisualIndent('  \t// comment', 4), 4);
    assert.equal(computeVisualIndent('no indent', 4), 4 - 4);
  });

  it('pads with ZWSP + non-breaking spaces so CodeLens trim() preserves indent', () => {
    // Comment at indent 2, next line blank
    const blankPad = computeBelowLineIndentPadding('  /** @TODO */', '', 4);
    assert.equal(blankPad, '\u200B\u00A0\u00A0');
    assert.equal(`${blankPad}/** @TODO */`.trim(), `${blankPad}/** @TODO */`);
    // Comment at indent 2, next line whitespace-only (VS Code aligns CodeLens to col 0)
    assert.equal(computeBelowLineIndentPadding('  /** @TODO */', '    ', 4), '\u200B\u00A0\u00A0');
    // Comment at indent 2, next line closing brace at col 0
    assert.equal(computeBelowLineIndentPadding('  /** @TODO */', '}', 4), '\u200B\u00A0\u00A0');
    // Comment at indent 4, next line code at indent 4 -> no extra padding needed
    assert.equal(computeBelowLineIndentPadding('    // init', '    hash.reserve(d);', 4), '');
    // Comment at indent 4, next line at indent 2 -> pad 2
    assert.equal(computeBelowLineIndentPadding('    // end', '  }', 4), '\u200B\u00A0\u00A0');
    // Comment shallower than next line -> no negative padding
    assert.equal(computeBelowLineIndentPadding('  // header', '    body();', 4), '');
  });

  it('plans browse line rendering across belowLine, belowLineRaw, inlineEnd, and EOF', () => {
    const aligned = buildBrowseLinePresentation({
      displayMode: 'belowLine',
      commentLineText: '    // Hello',
      nextLineText: '',
      translatedText: '你好',
    });
    assert.deepEqual(aligned, {
      surface: 'codeLens',
      text: '\u200B\u00A0\u00A0\u00A0\u00A0// 你好',
    });

    const raw = buildBrowseLinePresentation({
      displayMode: 'belowLineRaw',
      commentLineText: '    // Hello',
      nextLineText: '',
      translatedText: '你好',
    });
    assert.deepEqual(raw, {
      surface: 'codeLens',
      text: '// 你好',
    });

    const inline = buildBrowseLinePresentation({
      displayMode: 'inlineEnd',
      commentLineText: '    // Hello',
      nextLineText: '    let x = 1;',
      translatedText: '你好',
    });
    assert.deepEqual(inline, {
      surface: 'inlineEnd',
      text: '// 你好',
    });

    const eof = buildBrowseLinePresentation({
      displayMode: 'belowLine',
      commentLineText: '    // Last line',
      nextLineText: undefined,
      translatedText: '最后一行',
    });
    assert.deepEqual(eof, {
      surface: 'inlineEnd',
      text: '// 最后一行',
    });
  });

  it('preserves leading comment prefixes (//, *, /**, #) in below-line translations', () => {
    assert.equal(extractCommentLinePrefix('  // Initialize hash'), '// ');
    assert.equal(extractCommentLinePrefix(' * Constructor for sketch.'), '* ');
    assert.equal(extractCommentLinePrefix('  /** @TODO(student) */'), '/** ');
    assert.equal(extractCommentLinePrefix('  /// Rust doc comment'), '/// ');
    assert.equal(extractCommentLinePrefix('  # Python comment'), '# ');
    assert.equal(extractCommentLinePrefix(' */'), '');

    assert.equal(
      formatBelowLineCommentText('  // Initialize hash', '初始化哈希'),
      '// 初始化哈希',
    );
    assert.equal(
      formatBelowLineCommentText(' * Constructor', '构造函数'),
      '* 构造函数',
    );
    assert.equal(
      formatBelowLineCommentText('  /** @TODO(student) */', '@TODO(student) 实现'),
      '/** @TODO(student) 实现',
    );
    assert.equal(
      formatBelowLineCommentText('  // already prefixed', '// 已有前缀'),
      '// 已有前缀',
    );
  });
});

describe('Quick-setting enum cycling & normalization', () => {
  it('normalizes legacy originalOnly and unknown hover modes to replace', () => {
    assert.equal(normalizeHoverDisplayMode('replace'), 'replace');
    assert.equal(normalizeHoverDisplayMode('appendBelow'), 'appendBelow');
    assert.equal(normalizeHoverDisplayMode('prependAbove'), 'prependAbove');
    assert.equal(normalizeHoverDisplayMode('originalOnly'), 'replace');
    assert.equal(normalizeHoverDisplayMode('invalid'), 'replace');
  });

  it('cycles hover display mode through 3 valid modes', () => {
    assert.equal(cycleHoverDisplayMode('replace'), 'appendBelow');
    assert.equal(cycleHoverDisplayMode('appendBelow'), 'prependAbove');
    assert.equal(cycleHoverDisplayMode('prependAbove'), 'replace');
    assert.equal(cycleHoverDisplayMode('originalOnly'), 'appendBelow');
  });

  it('normalizes and cycles browse display mode through 3 modes', () => {
    assert.equal(normalizeBrowseDisplayMode('belowLine'), 'belowLine');
    assert.equal(normalizeBrowseDisplayMode('belowLineRaw'), 'belowLineRaw');
    assert.equal(normalizeBrowseDisplayMode('inlineEnd'), 'inlineEnd');
    assert.equal(normalizeBrowseDisplayMode('invalid'), 'belowLine');

    assert.equal(cycleBrowseDisplayMode('belowLine'), 'belowLineRaw');
    assert.equal(cycleBrowseDisplayMode('belowLineRaw'), 'inlineEnd');
    assert.equal(cycleBrowseDisplayMode('inlineEnd'), 'belowLine');
  });

  it('cycles markdown preview mode and UI language', () => {
    assert.equal(cycleMarkdownViewMode('bilingual'), 'replace');
    assert.equal(cycleMarkdownViewMode('replace'), 'bilingual');

    assert.equal(cycleUiLanguageSetting('auto'), 'zh-CN');
    assert.equal(cycleUiLanguageSetting('zh-CN'), 'en');
    assert.equal(cycleUiLanguageSetting('en'), 'auto');
  });
});

describe('SecretCache', () => {
  it('caches hits, deduplicates concurrent reads, and invalidates on change', async () => {
    let calls = 0;
    const store = new Map<string, string | undefined>([
      ['rstrans.deepseek', 'sk-first'],
    ]);
    let listener: ((e: { key: string }) => unknown) | undefined;
    const mockStorage: SecretStorageLike = {
      async get(key: string) {
        calls += 1;
        return store.get(key);
      },
      onDidChange(cb) {
        listener = cb;
        return {
          dispose() {
            listener = undefined;
          },
        };
      },
    };

    const cache = new SecretCache(mockStorage);
    const [a, b] = await Promise.all([
      cache.get('rstrans.deepseek'),
      cache.get('rstrans.deepseek'),
    ]);
    assert.equal(a, 'sk-first');
    assert.equal(b, 'sk-first');
    assert.equal(calls, 1);

    // Cached hit avoids storage IPC
    assert.equal(await cache.get('rstrans.deepseek'), 'sk-first');
    assert.equal(calls, 1);

    // Missing keys are also cached as undefined
    assert.equal(await cache.get('rstrans.missing'), undefined);
    assert.equal(await cache.get('rstrans.missing'), undefined);
    assert.equal(calls, 2);

    // onDidChange invalidates only the changed key
    store.set('rstrans.deepseek', 'sk-updated');
    listener?.({ key: 'rstrans.deepseek' });
    assert.equal(await cache.get('rstrans.deepseek'), 'sk-updated');
    assert.equal(calls, 3);
    assert.equal(await cache.get('rstrans.missing'), undefined);
    assert.equal(calls, 3);

    cache.dispose();
  });
});

describe('isUnchangedTranslation and duplicate browse-line suppression', () => {
  it('treats whitespace-normalized identical original and translation as unchanged', () => {
    assert.equal(
      isUnchangedTranslation(
        '@brief 获取物品的估计数量\n\n@param item 要查找的项目\n@return 估计计数',
        '  @brief 获取物品的估计数量\n@param item   要查找的项目\n@return 估计计数  ',
      ),
      true,
    );
    assert.equal(
      isUnchangedTranslation(
        '@brief Resets the sketch to initial empty state',
        '@brief 将草图重置为初始空白状态',
      ),
      false,
    );
    assert.equal(isUnchangedTranslation('   ', '   '), false);
  });

  it('suppresses browse-mode lines whose formatted translation duplicates the source line', () => {
    assert.equal(
      buildBrowseLinePresentation({
        displayMode: 'belowLine',
        commentLineText: '   * @brief 获取物品的估计数量',
        nextLineText: '   *',
        translatedText: '@brief 获取物品的估计数量',
      }),
      undefined,
    );
    assert.equal(
      buildBrowseLinePresentation({
        displayMode: 'belowLine',
        commentLineText: '  /** @brief 获取物品的估计数量 */',
        nextLineText: '  auto Count() const -> uint32_t;',
        translatedText: '@brief 获取物品的估计数量',
      }),
      undefined,
    );
    const translated = buildBrowseLinePresentation({
      displayMode: 'belowLine',
      commentLineText: '   * @brief Resets the sketch',
      nextLineText: '   *',
      translatedText: '@brief 将草图重置',
    });
    assert.ok(translated !== undefined);
    assert.equal(translated.text.trim(), '* @brief 将草图重置');
  });
});
