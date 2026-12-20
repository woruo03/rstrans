/**
 * Shared security and templating helpers for VS Code Webview HTML generation.
 */

import { randomBytes } from 'node:crypto';
import { sanitizeNonceBytes } from './helpers';

export function createNonce(): string {
  return sanitizeNonceBytes(randomBytes(24).toString('base64'));
}

export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function serializeForInlineScript(value: unknown): string {
  return JSON.stringify(value)
    .replace(/</g, '\\u003c')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029');
}
