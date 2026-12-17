/**
 * ローカル API クライアント。
 * - Tauri v2 デスクトップ実行時: Rust バックエンドへ IPC(invoke) 直結(HTTPポート不要)。
 * - ブラウザ/開発サーバ実行時: 同一オリジン(127.0.0.1)への fetch にフォールバック。
 * どちらのモードでも外部ネットワークへは出ない。
 */

export interface ApiError {
  error: string;
  [k: string]: unknown;
}

interface TauriApiResponse {
  status: number;
  contentType: string;
  body: unknown;
}

interface TauriInternals {
  invoke: <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: TauriInternals;
  }
}

export function isTauriDesktop(): boolean {
  return typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
}

export async function invokeTauri<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriDesktop()) {
    throw new Error('Tauri desktop runtime is not available');
  }
  return window.__TAURI_INTERNALS__!.invoke<T>(cmd, args);
}

const listeners = new Set<() => void>();

export function onMutation(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function notifyMutation() {
  for (const listener of listeners) listener();
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const result = await transport<T>(method, path, body);
  const route = path.split('?')[0] ?? path;
  const preview = route === '/api/legal/generate' && !(body as { save?: boolean } | undefined)?.save;
  if (['POST', 'PUT', 'PATCH', 'DELETE'].includes(method) && !preview &&
      !/\/(preview|print|export|download|calculate|simulate|verify|restore-test)(\/|$)/.test(route)) {
    notifyMutation();
  }
  return result;
}

async function transport<T>(method: string, path: string, body?: unknown): Promise<T> {
  if (isTauriDesktop()) {
    const res = await invokeTauri<TauriApiResponse>('api_request', {
      method,
      path,
      body: body === undefined ? null : body,
    });
    if (res.status < 200 || res.status >= 300) {
      throw Object.assign(new Error(`API ${method} ${path} failed: ${res.status}`), { data: res.body });
    }
    return res.body as T;
  }

  const res = await fetch(path, {
    method,
    headers: body !== undefined ? { 'content-type': 'application/json' } : undefined,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  const data = text ? JSON.parse(text) : null;
  if (!res.ok) {
    throw Object.assign(new Error(`API ${method} ${path} failed: ${res.status}`), { data });
  }
  return data as T;
}

/**
 * CSV エクスポート。Tauri 環境ではネイティブ保存ダイアログを開き、
 * ブラウザ環境では Blob ダウンロードを実行する。
 */
async function downloadCsv(path: string, defaultFilename: string): Promise<string | null> {
  let csvText: string;
  if (isTauriDesktop()) {
    const res = await invokeTauri<TauriApiResponse>('api_request', {
      method: 'GET',
      path,
      body: null,
    });
    if (res.status < 200 || res.status >= 300 || typeof res.body !== 'string') {
      throw Object.assign(new Error(`CSV export failed: ${res.status}`), { data: res.body });
    }
    csvText = res.body;
    return invokeTauri<string | null>('save_text_file', {
      defaultName: defaultFilename,
      content: csvText,
    });
  }

  const res = await fetch(path);
  if (!res.ok) {
    throw new Error(`CSV export failed: ${res.status}`);
  }
  csvText = await res.text();
  const blob = new Blob([csvText], { type: 'text/csv;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = defaultFilename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
  return defaultFilename;
}

export interface RestoreOutcome {
  restored: true;
  formatVersion: 1 | 2;
  backupSha256: string;
  attachmentCount: number | null;
  preRestore: { id: number; filePath: string; sha256: string; sizeBytes: number; createdAt: string };
  rowCounts: Record<string, number>;
  integrityCheck: 'ok';
  migrations: number;
  restoredAt: string;
}

export const api = {
  async restoreBackup(request: { filePath: string; passphrase: string; confirmOverwrite: true }): Promise<RestoreOutcome> {
    if (!isTauriDesktop()) {
      throw Object.assign(new Error('Restore unavailable'), { data: { error: 'restore_unavailable' } });
    }
    const res = await invokeTauri<TauriApiResponse>('restore_backup', { request });
    if (res.status < 200 || res.status >= 300) {
      throw Object.assign(new Error('Restore failed'), { data: res.body });
    }
    notifyMutation();
    return res.body as RestoreOutcome;
  },
  get: <T>(path: string) => request<T>('GET', path),
  post: <T>(path: string, body?: unknown) => request<T>('POST', path, body),
  put: <T>(path: string, body?: unknown) => request<T>('PUT', path, body),
  patch: <T>(path: string, body?: unknown) => request<T>('PATCH', path, body),
  del: <T>(path: string, body?: unknown) => request<T>('DELETE', path, body),
  downloadCsv,
  exportTextFile: (defaultName: string, content: string, encoding: 'utf8' | 'utf8-bom') =>
    invokeTauri<string | null>('export_text_file', { defaultName, content, encoding }),
  printCurrentView: async () => {
    if (isTauriDesktop()) await invokeTauri<void>('export_pdf_print');
    else window.print();
  },
  async importRulePackFile() {
    const result = await invokeTauri<RulePackMeta | null>('import_rule_pack_file');
    if (result) notifyMutation();
    return result;
  },
};

export interface RulePackMeta {
  packId: string;
  fiscalYear: number;
  checkedOn: string;
  sourceOrigin: 'bundled' | 'imported';
  isActive: boolean;
}

export interface Health {
  status: string;
  offline: boolean;
  runtime?: string;
  migrations: number;
  now: string;
}

export interface AiConfig {
  enabled: boolean;
  provider: 'none' | 'ollama' | 'lmstudio' | 'gemini_flash';
  endpoint?: string;
  model?: string;
}
