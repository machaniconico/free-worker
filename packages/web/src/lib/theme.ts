/**
 * 表示テーマ (system / light / dark)。:root[data-theme] へ反映し localStorage に保存する。
 * system の OS 追従は styles.css の prefers-color-scheme が担うため、JS 側の監視は持たない。
 */

export const THEMES = ['light', 'dark', 'system'] as const;
export type Theme = (typeof THEMES)[number];

export const THEME_STORAGE_KEY = 'free-worker.theme';

type ThemeStorage = Pick<Storage, 'getItem' | 'setItem'>;
type ThemeRoot = Pick<Element, 'getAttribute' | 'setAttribute'>;

function toTheme(value: unknown): Theme {
  return THEMES.find((theme) => theme === value) ?? 'light';
}

export function loadTheme(storage?: ThemeStorage): Theme {
  try {
    // window.localStorage は参照するだけで例外になる環境があるため try 内で解決する。
    return toTheme((storage ?? window.localStorage).getItem(THEME_STORAGE_KEY));
  } catch {
    return 'light';
  }
}

export function appliedTheme(root: ThemeRoot = document.documentElement): Theme {
  return toTheme(root.getAttribute('data-theme'));
}

export function initTheme(storage?: ThemeStorage, root: ThemeRoot = document.documentElement): void {
  root.setAttribute('data-theme', loadTheme(storage));
}

export function changeTheme(
  theme: Theme,
  storage?: ThemeStorage,
  root: ThemeRoot = document.documentElement,
): void {
  root.setAttribute('data-theme', theme);
  try {
    (storage ?? window.localStorage).setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // 保存できなくても当該セッションの切替は有効なままにする。
  }
}
