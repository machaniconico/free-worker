/**
 * Wave 9-1 (R3) 受け入れテスト: BackupPage の復元セクション(SPEC 1.6 / 2.9)。
 * DOM 基盤がないため静的マークアップで初期状態のみを検証する。
 */
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { StaticRouter } from 'react-router-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BackupPage } from '../src/pages/BackupPage.js';

afterEach(() => {
  vi.unstubAllGlobals();
});

function render(): string {
  return renderToStaticMarkup(createElement(StaticRouter, { location: '/backup' }, createElement(BackupPage)));
}

function testId(id: string): string {
  return `data-testid="${id}"`;
}

/** 指定 testid を持つ要素の開始タグ。 */
function openTag(html: string, id: string): string {
  const tag = html.match(new RegExp(`<[^<>]*${testId(id)}[^<>]*>`))?.[0];
  expect(tag, id).toBeDefined();
  return tag as string;
}

describe('BackupPage 復元セクション', () => {
  it('非 desktop: 復元は案内のみ', () => {
    vi.stubGlobal('window', undefined);
    const html = render();
    expect(html).toContain(testId('restore-section'));
    expect(html).toContain(testId('restore-unavailable'));
    expect(html).not.toContain(testId('restore-submit'));
  });

  it('desktop: 危険操作 UI の初期状態', () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: vi.fn() } });
    const html = render();

    for (const id of [
      'restore-section',
      'restore-file-path',
      'restore-passphrase',
      'restore-ack',
      'restore-confirm-text',
      'restore-submit',
    ]) {
      expect(html).toContain(testId(id));
    }
    const passphrase = openTag(html, 'restore-passphrase');
    expect(passphrase).toContain('type="password"');
    expect(passphrase).toMatch(/autocomplete="off"/i);
    expect(openTag(html, 'restore-submit')).toMatch(/\sdisabled(=""|\s|\/|>)/);
    for (const word of ['自動', '退避', 'パスフレーズ', '監査ログ']) {
      expect(html).toContain(word);
    }
  });
});
