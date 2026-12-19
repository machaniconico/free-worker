/**
 * ローカル API クライアント。
 * - Tauri v2 デスクトップ実行時: Rust バックエンドへ IPC(invoke) 直結(HTTPポート不要)。
 * - ブラウザ/開発サーバ実行時: 同一オリジン(127.0.0.1)への fetch にフォールバック。
 * どちらのモードでも外部ネットワークへは出ない。
 */

import type { ExportFormat } from './lib/wave11.js';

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
  transformCallback: (callback: (event: { payload: { dropToken: string } }) => void) => number;
  unregisterCallback: (id: number) => void;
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
  if (['POST', 'PUT', 'PATCH', 'DELETE'].includes(method) && !preview && !route.startsWith('/api/drafts/') &&
      !/\/(preview|print|export|download|calculate|simulate|verify)(\/|$)/.test(route)) {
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

export interface RestoreTicket {
  ticket: string;
  fileName: string;
  sizeBytes: number;
  expiresAtMs: number;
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

export interface AccountantPackRequest {
  year: number;
  format: ExportFormat;
  expectedDigest: string;
  includeEncryptedEvidence: boolean;
  passphrase?: string;
}

export type AccountantPackResult = { cancelled: true } | {
  cancelled: false;
  dirName: string;
  manifestSha256: string;
  fileCount: number;
  isProvisionalDraft: boolean;
  packDigest: string;
};

export async function generateAccountantPack(request: AccountantPackRequest): Promise<AccountantPackResult> {
  if (!isTauriDesktop()) throw new Error('パックの書き出しはデスクトップ版専用です。');
  const { year, format, expectedDigest, includeEncryptedEvidence, passphrase } = request;
  try {
    return await invokeTauri<AccountantPackResult>('generate_accountant_pack', {
      request: { year, format, expectedDigest, includeEncryptedEvidence,
        ...(includeEncryptedEvidence ? { passphrase } : {}) },
    });
  } catch (err) {
    // Tauri rejects with ApiResponse on command failure.
    const body = (err as Partial<TauriApiResponse> | null)?.body;
    throw Object.assign(new Error('パックを書き出せませんでした。'), { data: body });
  }
}

export const api = {
  pickRestoreFile: () => invokeTauri<RestoreTicket | null>('pick_restore_file'),
  async restoreBackup(request: { ticket: string; passphrase: string; confirmOverwrite: true }): Promise<RestoreOutcome> {
    if (!isTauriDesktop()) {
      throw Object.assign(new Error('Restore unavailable'), { data: { error: 'restore_unavailable' } });
    }
    const res = await invokeTauri<TauriApiResponse>('restore_backup', {
      request: { ticket: request.ticket, passphrase: request.passphrase, confirmOverwrite: request.confirmOverwrite },
    });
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

export type EntryKind = 'expense' | 'order';
export interface DraftPayload<T> { form: T; idempotencyKey: string }
interface Draft<T> { targetId: number | null; version: number; payload: DraftPayload<T> }

// Serialize autosave, final flush and removal against the latest acknowledged version.
export function draftStore<T>(kind: EntryKind) {
  const path = '/api/drafts/' + kind + '/new';
  let version: number | null = null;
  let tail = Promise.resolve();
  function enqueue(work: () => Promise<void>) {
    const pending = tail.then(work);
    tail = pending.catch(() => {});
    return pending;
  }
  return {
    async read() {
      const { items } = await api.get<{items: Draft<T>[]}>('/api/drafts?formType=' + kind);
      const row = items.find(item => item.targetId === null);
      version = row?.version ?? null;
      return row?.payload;
    },
    write: (payload: DraftPayload<T>) => enqueue(async () => {
      const row = await api.put<Draft<T>>(path, { payload, baseVersion: version });
      version = row.version;
    }),
    clear: () => enqueue(async () => {
      if (version !== null) await api.del(path);
      version = null;
    }),
  };
}

export interface PendingDeletion {
  id: number;
  entityType: EntryKind;
  entityId: number;
  dueAtMs: number;
  status: string;
}
const pendingPath = '/api/pending-deletions';
export const deletions = {
  register: (entityType: EntryKind, entityId: number) => api.post<PendingDeletion>(pendingPath, {entityType, entityId}),
  cancel: (id: number) => api.post(pendingPath + '/' + id + '/cancel'),
  commit: () => api.post<{committed: number[]; failed: {id: number}[]}>(pendingPath + '/commit-due'),
  list: (status = 'pending') => api.get<{items: PendingDeletion[]}>(pendingPath + '?status=' + status),
};

export interface Candidate { value: string; source: string }
export interface InboxItem {
  id: number;
  originalFilename: string;
  candidates: { dates: Candidate[]; amounts: Candidate[] };
}
interface Batch {
  added: number; duplicate: number; rejected: number;
  results: {filename: string; outcome: string; reason?: string; deleted?: boolean; reopened?: boolean}[];
}
interface Preview {
  kind: 'text' | 'image' | 'none'; mimeType: string; page: number; pageCount: number;
  dataBase64: string | null; text: string | null; tooLarge: boolean; truncated: boolean;
}
const inboxPath = '/api/attachment-inbox';
export const inbox = {
  pick: () => invokeTauri<Batch>('attachment_inbox_pick'),
  drop: (dropToken: string) => invokeTauri<Batch>('attachment_inbox_drop', {dropToken}),
  list: (status: string, cursor?: number) =>
    api.get<{items: InboxItem[]; nextCursor: number | null; counts: {pending: number; skipped: number}}>(
      inboxPath + '?status=' + status + (cursor ? '&cursor=' + cursor : '')),
  preview: (id: number, page: number) => api.get<Preview>(inboxPath + '/' + id + '/preview?page=' + page),
  resolve: (id: number, requestId: string, action: object) =>
    api.post(inboxPath + '/' + id + '/resolve', {requestId, action}),
};

// Only the one-use token issued by the native window crosses the IPC boundary.
export function listenInboxDrop(receive: (token: string) => void, fail: (e: unknown) => void) {
  const runtime = window.__TAURI_INTERNALS__;
  if (!runtime) return;
  let active = true;
  const event = 'attachment-inbox-drop';
  const handler = runtime.transformCallback(({payload}) => { if (active) receive(payload.dropToken); });
  const listening = invokeTauri<number>('plugin:event|listen', {event, target: {kind: 'Any'}, handler});
  void listening.catch(e => { if (active) fail(e); });
  return () => {
    active = false;
    runtime.unregisterCallback(handler);
    void listening.then(eventId => invokeTauri('plugin:event|unlisten', {event, eventId})).catch(() => {});
  };
}
