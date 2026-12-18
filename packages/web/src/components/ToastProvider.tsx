import { deletions, isTauriDesktop, type EntryKind, type PendingDeletion } from '../api.js';
import { toJapaneseError } from '../lib/format.js';
import { useEffect, useRef, createContext, useCallback, useContext, useState, type ReactNode } from 'react';

export type ToastKind = 'success' | 'error' | 'info';

interface ToastItem {
  id: number;
  kind: ToastKind;
  message: string;
  pending?: PendingDeletion;
}

interface ToastContextValue {
  deletionRevision: Record<EntryKind, number>;
  schedule: (kind: EntryKind, id: number) => Promise<void>;
  push: (message: string, kind?: ToastKind) => void;
  success: (message: string) => void;
  error: (message: string) => void;
  info: (message: string) => void;
}

const ToastContext = createContext<ToastContextValue | null>(null);

let nextToastId = 1;

export function ToastProvider({ children }: { children: ReactNode }) {
  const [deletionRevision, setDeletionRevision] = useState({expense: 0, order: 0});
  const [items, setItems] = useState<ToastItem[]>([]);

  const remove = useCallback((id: number) => {
    setItems((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const push = useCallback((message: string, kind: ToastKind = 'info') => {
    const id = nextToastId++;
    setItems((prev) => [...prev.filter((item, i) => item.pending || i >= prev.length - 3), { id, kind, message }]);
    window.setTimeout(() => remove(id), kind === 'error' ? 6000 : 3500);
  }, [remove]);

  const timers = useRef(new Map<number, number>());
  const showPending = useCallback((row: PendingDeletion) => {
    if (timers.current.has(row.id)) return;
    const id = -row.id;
    const message = (row.entityType === 'order' ? '売上' : '経費') + ' #' + row.entityId + ' を削除待ちにしました。';
    setItems(prev => [...prev, { id, message, kind: 'info', pending: row }]);
    const finish = async () => {
      remove(id);
      try {
        const result = await deletions.commit();
        // The native ticker may already have processed this row.
        if (!result.committed.includes(row.id)) {
          const current = (await deletions.list('all')).items.find(item => item.id === row.id);
          if (current?.status === 'failed') push('対象が変更されたか、削除できない状態です。', 'error');
          if (current?.status === 'pending') {
            timers.current.set(row.id, window.setTimeout(finish, 1000));
            return;
          }
        }
      } catch (e) { push(toJapaneseError(e), 'error'); }
      timers.current.delete(row.id);
      setDeletionRevision(prev => ({...prev, [row.entityType]: prev[row.entityType] + 1}));
    };
    timers.current.set(row.id, window.setTimeout(finish, undoDelay(row.dueAtMs, Date.now())));
  }, [push, remove]);
  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    void deletions.list().then(({items}) => {
      if (active) items.forEach(row => showPending(row));
    }).catch(e => { if (active) push(toJapaneseError(e), 'error'); });
    return () => {
      active = false;
      timers.current.forEach(timer => window.clearTimeout(timer));
      timers.current.clear();
    };
  }, [showPending, push]);
  async function undo(row: PendingDeletion) {
    try {
      await deletions.cancel(row.id);
      window.clearTimeout(timers.current.get(row.id));
      timers.current.delete(row.id);
      remove(-row.id);
      push('削除を取り消しました。', 'success');
    } catch (e) { push(toJapaneseError(e), 'error'); }
  }
  const value: ToastContextValue = {
    deletionRevision,
    schedule: async (kind, id) => showPending(await deletions.register(kind, id)),
    push,
    success: useCallback((m: string) => push(m, 'success'), [push]),
    error: useCallback((m: string) => push(m, 'error'), [push]),
    info: useCallback((m: string) => push(m, 'info'), [push]),
  };

  return (
    <ToastContext.Provider value={value}>
      {children}
      <div className="toast-region" role="region" aria-label="通知" aria-live="polite">
        {items.map((item) => (
          <div
            key={item.id}
            className={`toast toast-${item.kind}`}
            role={item.kind === 'error' ? 'alert' : 'status'}
          >
            <span>{item.message}</span>
            {item.pending ? <button type="button" className="btn sm" onClick={() => void undo(item.pending!)}>
              元に戻す
            </button> : <button
              type="button"
              className="toast-close"
              aria-label="通知を閉じる"
              onClick={() => remove(item.id)}
            >
              ×
            </button>}
          </div>
        ))}
      </div>
    </ToastContext.Provider>
  );
}

export function useToast(): ToastContextValue {
  const ctx = useContext(ToastContext);
  if (!ctx) {
    return {
      deletionRevision: {expense: 0, order: 0},
      schedule: async () => {},
      push: () => {},
      success: () => {},
      error: () => {},
      info: () => {},
    };
  }
  return ctx;
}

export function undoDelay(dueAtMs: number, now: number) {
  return Math.max(0, Math.min(10_000, dueAtMs - now));
}
