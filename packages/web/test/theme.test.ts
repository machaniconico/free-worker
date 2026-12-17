import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { formatYen, formatYenPrint, parseNonNegativeInt } from '../src/lib/format.js';
import {
  appliedTheme,
  changeTheme,
  initTheme,
  loadTheme,
  THEME_STORAGE_KEY,
} from '../src/lib/theme.js';
import { buildYearOptions, parseYearInput, shiftYear } from '../src/lib/yearOptions.js';
import { isIssuerStampNote, sheetPrintLines } from '../src/pages/ReceiptPrintPage.js';

const source = (path: string) => readFileSync(new URL(`../src/${path}`, import.meta.url), 'utf8');

function fakeStorage(initial?: string) {
  const values = new Map<string, string>();
  if (initial !== undefined) values.set(THEME_STORAGE_KEY, initial);
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); },
  };
}

function fakeRoot() {
  const attrs = new Map<string, string>();
  return {
    getAttribute: (name: string) => attrs.get(name) ?? null,
    setAttribute: (name: string, value: string) => { attrs.set(name, value); },
  };
}

const throwingStorage = {
  getItem: (): string | null => { throw new Error('SecurityError'); },
  setItem: (): void => { throw new Error('QuotaExceededError'); },
};

describe('theme persistence', () => {
  it('defaults to light when nothing or an invalid value is saved', () => {
    for (const saved of [undefined, '', 'Dark', 'auto', 'null']) {
      const root = fakeRoot();
      initTheme(fakeStorage(saved), root);
      expect(root.getAttribute('data-theme')).toBe('light');
    }
  });

  it('saves, restores, and reflects each of the three states', () => {
    for (const theme of ['system', 'light', 'dark'] as const) {
      const storage = fakeStorage();
      const root = fakeRoot();
      changeTheme(theme, storage, root);
      expect(root.getAttribute('data-theme')).toBe(theme);
      expect(loadTheme(storage)).toBe(theme);

      const reloaded = fakeRoot();
      initTheme(storage, reloaded);
      expect(appliedTheme(reloaded)).toBe(theme);
    }
  });

  it('keeps working for the session when storage throws', () => {
    const root = fakeRoot();
    expect(() => initTheme(throwingStorage, root)).not.toThrow();
    expect(appliedTheme(root)).toBe('light');
    expect(() => changeTheme('dark', throwingStorage, root)).not.toThrow();
    expect(appliedTheme(root)).toBe('dark');
  });
});

describe('yen typography', () => {
  it('puts the sign before ¥ with U+2212 and keeps integer precision', () => {
    for (const format of [formatYen, formatYenPrint]) {
      expect(format(0)).toBe('¥0');
      expect(format(-0)).toBe('¥0');
      expect(format(1200)).toBe('¥1,200');
      expect(format(-1200)).toBe('−¥1,200');
      expect(format(Number.MAX_SAFE_INTEGER)).toBe('¥9,007,199,254,740,991');
      expect(format(-Number.MAX_SAFE_INTEGER)).toBe('−¥9,007,199,254,740,991');
    }
  });

  it('does not silently read a negative amount as positive', () => {
    expect(parseNonNegativeInt('−¥100')).toBeNull();
    expect(parseNonNegativeInt('−100')).toBeNull();
    expect(parseNonNegativeInt(formatYen(-100))).toBeNull();
  });
});

interface Rule {
  media: string[];
  selectors: string[];
  decls: Map<string, string>;
}

function parseCss(css: string, media: string[] = []): Rule[] {
  const rules: Rule[] = [];
  let start = 0;
  let depth = 0;
  let open = 0;
  for (let i = 0; i < css.length; i += 1) {
    if (css[i] === '{') {
      if (depth === 0) open = i;
      depth += 1;
    } else if (css[i] === '}') {
      depth -= 1;
      if (depth > 0) continue;
      const head = css.slice(start, open).trim();
      const body = css.slice(open + 1, i);
      if (head.startsWith('@media')) {
        rules.push(...parseCss(body, [...media, head]));
      } else {
        const decls = new Map<string, string>();
        for (const line of body.split(';')) {
          const colon = line.indexOf(':');
          if (colon > 0) decls.set(line.slice(0, colon).trim(), line.slice(colon + 1).trim());
        }
        rules.push({ media, selectors: head.split(',').map((s) => s.trim()), decls });
      }
      start = i + 1;
    }
  }
  return rules;
}

const css = source('styles.css').replace(/\/\*[\s\S]*?\*\//g, '');
const rules = parseCss(css);

function tokensOf(selector: string, media: string[]): Map<string, string> {
  const merged = new Map<string, string>();
  for (const rule of rules) {
    if (rule.selectors.includes(selector) && rule.media.join() === media.join()) {
      for (const [name, value] of rule.decls) merged.set(name, value);
    }
  }
  return merged;
}

const light = tokensOf(':root', []);
const darkOverrides = tokensOf(":root[data-theme='dark']", ['@media screen']);
const systemOverrides = tokensOf(":root[data-theme='system']", [
  '@media screen and (prefers-color-scheme: dark)',
]);
const palettes = {
  light,
  dark: new Map([...light, ...darkOverrides]),
  'system + OS dark': new Map([...light, ...systemOverrides]),
};

type Rgb = [number, number, number];

function hex(value: string | undefined): Rgb {
  const match = /^#([0-9a-f]{6})$/i.exec(value ?? '');
  if (!match) throw new Error(`not a 6-digit color: ${value}`);
  return [0, 2, 4].map((i) => parseInt(match[1]!.slice(i, i + 2), 16)) as Rgb;
}

function blend(value: string | undefined, base: Rgb): Rgb {
  const match = /^rgba\((\d+), (\d+), (\d+), ([\d.]+)\)$/.exec(value ?? '');
  if (!match) throw new Error(`not an rgba color: ${value}`);
  const alpha = Number(match[4]);
  return base.map((c, i) => Number(match[i + 1]) * alpha + c * (1 - alpha)) as Rgb;
}

function contrast(a: Rgb, b: Rgb): number {
  const luminance = (rgb: Rgb) => {
    const [r, g, bl] = rgb.map((c) => {
      const s = c / 255;
      return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
    }) as Rgb;
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

describe('palette contrast', () => {
  it('defines the same dark values for explicit dark and system + OS dark', () => {
    expect(darkOverrides.size).toBeGreaterThan(10);
    expect([...systemOverrides]).toEqual([...darkOverrides]);
  });

  for (const [name, palette] of Object.entries(palettes)) {
    it(`meets 4.5:1 in ${name}`, () => {
      for (const fill of ['--accent-fill', '--danger-fill']) {
        expect(contrast(hex(palette.get(fill)), [255, 255, 255]), fill).toBeGreaterThanOrEqual(4.5);
      }
      for (const bg of ['--bg', '--panel', '--panel-2']) {
        const base = hex(palette.get(bg));
        for (const fg of ['--text', '--muted', '--accent', '--danger', '--success', '--warn']) {
          expect(contrast(hex(palette.get(fg)), base), `${fg} on ${bg}`).toBeGreaterThanOrEqual(4.5);
        }
        for (const tone of ['accent', 'danger', 'success', 'warn']) {
          const tinted = blend(palette.get(`--${tone}-bg`), base);
          expect(contrast(hex(palette.get(`--${tone}`)), tinted), `${tone} badge on ${bg}`)
            .toBeGreaterThanOrEqual(4.5);
        }
      }
    });
  }

  it('puts white text only on the fill tokens', () => {
    const white = rules.filter((rule) => rule.decls.get('color') === '#fff' && !rule.media.includes('@media print'));
    expect(white.length).toBeGreaterThan(0);
    for (const rule of white) {
      expect(rule.decls.get('background')).toMatch(/^var\(--(accent|danger)-fill\)$/);
    }
  });
});

describe('stylesheet constraints', () => {
  it('loads nothing from the network', () => {
    expect(css).not.toContain('@import');
    expect(css).not.toMatch(/url\(\s*['"]?\s*(https?:|\/\/)/i);
  });

  it('uses six font sizes of 12px or more', () => {
    const scale = [...light.keys()].filter((name) => name.startsWith('--fs-'));
    expect(scale).toHaveLength(6);
    for (const name of scale) expect(parseFloat(light.get(name)!)).toBeGreaterThanOrEqual(12);
    for (const rule of rules) {
      const size = rule.decls.get('font-size');
      if (size) expect(size).toMatch(/^var\(--fs-[1-6]\)$/);
      const shorthand = rule.decls.get('font');
      if (shorthand) expect(shorthand).toBe('inherit');
    }
  });

  it('uses only the two radius tokens', () => {
    expect([light.get('--radius-s'), light.get('--radius-m')]).toEqual(['4px', '8px']);
    for (const rule of rules) {
      for (const [property, value] of rule.decls) {
        if (/^border-([a-z]+-)*radius$/.test(property)) expect(value).toMatch(/^var\(--radius-[sm]\)$/);
      }
    }
  });

  it('follows the OS color scheme only for the system theme', () => {
    const osRules = rules.filter((rule) => rule.media.some((m) => m.includes('prefers-color-scheme')));
    expect(osRules.map((rule) => rule.selectors)).toEqual([[":root[data-theme='system']"]]);
  });
});

describe('print sheets', () => {
  it('marks every print preview as a paper sheet', () => {
    for (const page of ['Invoice', 'Quote', 'Receipt', 'PurchaseOrder']) {
      expect(source(`pages/${page}PrintPage.tsx`)).toContain('invoice-body paper-sheet');
    }
    expect(source('pages/DeliveryNotePrintPage.tsx')).toContain('<DocumentPrintPage');
  });

  it('keeps the sheet light on screen and prints without screen-only parts', () => {
    const sheet = tokensOf('.paper-sheet', []);
    expect(sheet.get('--text')).toBe(light.get('--text'));
    expect(sheet.get('color-scheme')).toBe('light');
    expect(sheet.get('color')).toBe('var(--text)');
    expect(sheet.get('background')).toBe('var(--panel)');
    expect(sheet.get('box-shadow')).toBeTruthy();
    // ダークの定義は画面表示に限るので、印刷は常にライトの値になる。
    for (const rule of rules.filter((r) => r.selectors.some((s) => s.includes('data-theme')))) {
      expect(rule.media[0]).toMatch(/^@media screen/);
    }
    const print = ['@media print'];
    expect(tokensOf('.paper-sheet', print).get('box-shadow')).toBe('none');
    expect(tokensOf('.paper-sheet', print).get('--text')).toBe('#000000');
    expect(tokensOf('body', print).get('background')).toContain('#fff');
    for (const selector of ['.sidebar', '.invoice-screen-header', '.invoice-unqualified-banner']) {
      expect(tokensOf(selector, print).get('display')).toContain('none');
    }
  });
});

describe('tax year options', () => {
  const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

  it('offers ten past years through next year when there is no data', () => {
    // 2023年に所得控除だけを登録した場合(売上・経費なし)も選べる。
    expect(buildYearOptions([], 2026, 2026)).toEqual(range(2016, 2027));
  });

  it('adds each data year with its neighbours without duplicates', () => {
    expect(buildYearOptions(['2010-04-01', '2010-12-31', '2011/01/05T09:00:00Z'], 2026, 2026))
      .toEqual([...range(2009, 2012), ...range(2016, 2027)]);
  });

  it('ignores missing or malformed dates and stays within 2000-2100', () => {
    expect(buildYearOptions([null, undefined, '', 'abc', '20100101', '1990-01-01', '2999-01-01'], 2026, 2026))
      .toEqual(range(2016, 2027));
    expect(buildYearOptions(['1999-12-31', '2101-01-01'], 2026, 2026))
      .toEqual([2000, ...range(2016, 2027), 2100]);
    expect(buildYearOptions([], 2005, 2005)).toEqual(range(2000, 2006));
  });

  it('merges query and rule pack years in order and drops invalid ones', () => {
    // クエリがないと Number(null) = 0 になる。
    expect(buildYearOptions([], 2026, 2026, [2030, 2012, 2026, 0, Number('abc'), 2020.5, 1999, 2101]))
      .toEqual([2012, ...range(2016, 2027), 2030]);
  });

  it('always keeps the selected year', () => {
    expect(buildYearOptions([], 2026, 2009)).toEqual([2009, ...range(2016, 2027)]);
  });
});

describe('tax year navigation', () => {
  it('accepts only a complete 4-digit year within 2000-2100', () => {
    expect(parseYearInput('2015')).toBe(2015);
    expect(parseYearInput(' 2000 ')).toBe(2000);
    expect(parseYearInput('2100')).toBe(2100);
    // 入力途中・範囲外・全角・小数・符号付きは確定させない(API を呼ばない)。
    for (const text of ['', '2', '20', '202', '1999', '2101', '20150', '２０１５', '2015.0', '+2015', '-2015', '2015年', '2 015']) {
      expect(parseYearInput(text)).toBeNull();
    }
  });

  it('moves one year at a time and stops at 2000 and 2100', () => {
    expect(shiftYear(2016, -1)).toBe(2015);
    expect(shiftYear(2015, 1)).toBe(2016);
    expect(shiftYear(2001, -1)).toBe(2000);
    expect(shiftYear(2000, -1)).toBeNull();
    expect(shiftYear(2099, 1)).toBe(2100);
    expect(shiftYear(2100, 1)).toBeNull();
  });

  it('reaches a deduction-only year more than ten years back from the select', () => {
    // 2015年に所得控除だけを登録(売上・経費・ルールパックなし)。◀ で遡ると選択肢にも現れる。
    let year = 2026;
    while (year > 2015) year = shiftYear(year, -1)!;
    expect(buildYearOptions([], 2026, year)).toContain(2015);
    expect(buildYearOptions([], 2026, parseYearInput('2015')!)).toContain(2015);
  });

  it('wires the prev/next buttons and a confirmed custom year input on the tax report', () => {
    const page = source('pages/TaxReportPage.tsx');
    expect(page).toContain('aria-label="前の年"');
    expect(page).toContain('aria-label="次の年"');
    expect(page).toContain('他の年を指定');
    // 入力中は yearDraft だけを更新し、year(API の依存)は確定時にだけ変える。
    expect(page).toContain('onChange={(event) => setYearDraft(event.target.value)}');
    expect(page).not.toMatch(/onChange=\{[^}]*setYear\(Number\(event\.target\.value\)\)/);
    expect(page).toContain('const picked = parseYearInput(yearDraft);');
  });
});

describe('receipt sheet', () => {
  const stamp = (checked: boolean, required: boolean, note: string) =>
    ({ checked, required, note, amount: required ? 200 : 0, basisAmount: 60_000 });

  it('keeps issuer-facing stamp duty notes outside the paper sheet', () => {
    const [screen, sheet] = source('pages/ReceiptPrintPage.tsx').split('invoice-body paper-sheet');
    expect(screen).toContain('isIssuerStampNote(view.stampDuty) && <p role="status">{view.stampDuty.note}</p>');
    expect(sheet).toContain('sheetPrintLines(view)');
    expect(sheet).not.toContain('{view.stampDuty.note}');
    expect(sheet).not.toContain('view.printLines');
  });

  it('drops the paper stamp duty check memo when duty is required', () => {
    const note = '紙で交付する場合は印紙税の確認が必要です。';
    const stampDuty = stamp(true, true, note);
    expect(isIssuerStampNote(stampDuty)).toBe(true);
    expect(sheetPrintLines({ stampDuty, printLines: [note, '※は軽減税率対象'] })).toEqual(['※は軽減税率対象']);
  });

  it('drops the unchecked memo when no rule pack covers the issue date', () => {
    const note = '発行日を対象とするルールパックがありません。紙交付前に印紙税額を確認してください。';
    const stampDuty = stamp(false, false, note);
    expect(isIssuerStampNote(stampDuty)).toBe(true);
    expect(sheetPrintLines({ stampDuty, printLines: [note] })).toEqual([]);
  });

  it('keeps customer-facing exemption notes on the paper sheet', () => {
    for (const note of [
      '電子交付するPDFは印紙税の課税文書に当たりません。',
      'クレジットカード利用と記載する信用取引の領収書は印紙税の対象外です。',
      'この記載金額の紙の領収書は印紙税がかかりません。',
    ]) {
      const stampDuty = stamp(true, false, note);
      expect(isIssuerStampNote(stampDuty)).toBe(false);
      expect(sheetPrintLines({ stampDuty, printLines: [note, 'クレジットカード利用'] })).toEqual([note]);
    }
  });
});

describe('source constraints', () => {
  it('has no inline styles in the new files', () => {
    for (const path of ['lib/theme.ts', 'lib/yearOptions.ts']) {
      // このファイル自身が grep に掛からないよう分割して書く。
      expect(source(path)).not.toContain(['style=', '{{'].join(''));
    }
  });

  it('uses the shared helpers and a year select on the tax report', () => {
    const page = source('pages/TaxReportPage.tsx');
    expect(page).not.toContain('fmtYen');
    expect(page).not.toMatch(/String\((e|err|problem)\)/);
    expect(page).toMatch(/<span>対象年<\/span>\s*<select/);
  });
});
