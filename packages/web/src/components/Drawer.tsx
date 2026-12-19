import { useEffect, useState, useRef, type ReactNode } from 'react';
import { useBlocker } from 'react-router-dom';
import { draftStore, isTauriDesktop, type DraftPayload, type EntryKind } from '../api.js';
import { ConfirmDialog } from './ConfirmDialog.js';
import { toJapaneseError } from '../lib/format.js';

export interface DrawerProps {
  open: boolean;
  title: string;
  onClose: () => void;
  children: ReactNode;
}

export function Drawer({ open, title, onClose, children }: DrawerProps) {
  const ref = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
    } else if (!open && el.open) {
      el.close();
    }
  }, [open]);

  if (!open) return null;

  return (
    <dialog
      ref={ref}
      className="drawer-dialog"
      aria-label={title}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === ref.current) onClose();
      }}
    >
      <div className="drawer-header">
        <h2>{title}</h2>
        <button type="button" className="btn sm" onClick={onClose} aria-label="閉じる">
          閉じる (Esc)
        </button>
      </div>
      <div className="drawer-body">{children}</div>
    </dialog>
  );
}

export function canSubmitNext(e: Pick<KeyboardEvent, 'key'|'ctrlKey'|'metaKey'|'isComposing'|'keyCode'|'repeat'>, busy: boolean) {
  return e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !e.isComposing && e.keyCode !== 229 && !e.repeat && !busy;
}

interface EntryProps<T> extends Omit<DrawerProps, 'open'> {
  kind: EntryKind;
  editing: boolean;
  value: T;
  restore: (form: T) => void;
  save: (key: string) => Promise<boolean | void>;
  next: () => T;
}

export function EntryDrawer<T>({ kind, editing, value, restore, save, next, children, title, onClose }: EntryProps<T>) {
  const [store] = useState(() => !editing && isTauriDesktop() ? draftStore<T>(kind) : null);
  const [ready, setReady] = useState(!store);
  const [recovery, setRecovery] = useState<DraftPayload<T>>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const locked = useRef(false);
  const [key, setKey] = useState<string>(() => crypto.randomUUID());
  const serialized = JSON.stringify(value);
  const baseline = useRef(serialized);
  const restored = useRef<string | null>();
  const hasWritten = useRef(false);
  const dirty = baseline.current !== serialized;
  const blocker = useBlocker(dirty || busy);
  const form = useRef<HTMLFormElement>(null);
  const nextButton = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!store) return;
    let active = true;
    store.read().then(payload => {
      if (active) { setRecovery(payload); setReady(true); }
    }).catch(e => { if (active) setError('下書きを取得できません。' + toJapaneseError(e)); });
    return () => { active = false; };
  }, [store]);

  useEffect(() => {
    // Capture the rendered form after restore, since the stored JSON may use a different field order.
    if (restored.current === null) restored.current = serialized;
    else if (restored.current !== undefined && restored.current !== serialized) {
      restored.current = undefined;
      setKey(crypto.randomUUID());
    }
  }, [recovery, serialized]);

  useEffect(() => {
    if (!store || !ready || recovery || busy || (!dirty && !hasWritten.current)) return;
    const timer = setTimeout(() => {
      hasWritten.current = dirty;
      const write = dirty ? store.write({form: JSON.parse(serialized) as T, idempotencyKey: key}) : store.clear();
      write.then(() => setError('')).catch(e => setError('下書きを保存できません。' + toJapaneseError(e)));
    }, 300);
    return () => clearTimeout(timer);
  }, [store, ready, recovery, busy, serialized, dirty, key]);

  useEffect(() => {
    if (ready && !recovery) form.current?.querySelector<HTMLElement>('input')?.focus();
  }, [ready, recovery]);

  function close() {
    if (locked.current) return;
    if (dirty) setLeaving(true);
    else if (hasWritten.current) void run(async () => { await store?.clear(); onClose(); });
    else onClose();
  }
  async function run(action: () => Promise<void>) {
    if (locked.current) return;
    locked.current = true;
    setBusy(true);
    setError('');
    try { await action(); }
    catch (e) { setError(toJapaneseError(e)); }
    finally { locked.current = false; setBusy(false); }
  }
  function exit() {
    if (blocker.state === 'blocked') blocker.proceed();
    else onClose();
  }
  async function submit(again: boolean) {
    if (!ready || recovery) return;
    hasWritten.current = !!store;
    await store?.write({form: value, idempotencyKey: key});
    if (!await save(key)) return;
    await store?.clear();
    if (!again) return onClose();
    const fresh = next();
    baseline.current = JSON.stringify(fresh);
    restored.current = undefined;
    restore(fresh);
    setKey(crypto.randomUUID());
    hasWritten.current = false;
    requestAnimationFrame(() => form.current?.querySelector<HTMLElement>('[data-entry-focus]')?.focus());
  }
  return <Drawer open title={title} onClose={close}>
    {error && <p className="error" role="alert">{error}</p>}
    {!ready && !error && <p role="status">下書きを確認中…</p>}
    {recovery && <div className="actions">
      <span>保存済みの下書きがあります。</span>
      <button className="btn primary" disabled={busy} onClick={() => {
        baseline.current = '';
        restored.current = null;
        restore(recovery.form);
        setKey(recovery.idempotencyKey);
        setRecovery(undefined);
      }}>復元する</button>
      <button className="btn" disabled={busy} onClick={() => void run(async () => {
        await store?.clear();
        setRecovery(undefined);
      })}>下書きを破棄</button>
    </div>}
    <form ref={form} onReset={e => { e.preventDefault(); close(); }}
      onSubmit={e => {
        e.preventDefault();
        const again = !editing && (e.nativeEvent as SubmitEvent).submitter === nextButton.current;
        void run(() => submit(again));
      }}
      onKeyDown={e => {
        if (e.key !== 'Enter' || !(e.ctrlKey || e.metaKey)) return;
        e.preventDefault();
        if (canSubmitNext(e.nativeEvent, locked.current || !ready || !!recovery))
          e.currentTarget.requestSubmit(nextButton.current ?? undefined);
      }}>
      <fieldset className="entry-fields" disabled={busy || !ready || !!recovery}>
        {children}
        <div className="actions entry-gap">
          <button type="submit" className="btn primary">
            {busy ? '処理中…' : editing ? '更新する (Ctrl+Enter)' : '登録する'}
          </button>
          {!editing && <button ref={nextButton} className="btn" type="submit">保存して次へ (Ctrl+Enter)</button>}
          <button type="reset" className="btn">キャンセル</button>
        </div>
      </fieldset>
    </form>
    <ConfirmDialog open={leaving || blocker.state === 'blocked'} title="入力を終了しますか？"
      message={store ? '下書きをこの端末に残して閉じます。' : '保存していない入力を破棄します。'}
      confirmLabel={store ? '下書きを残す' : '破棄する'} danger={!store} busy={busy}
      extra={store && <button className="btn danger" disabled={busy} onClick={() => void run(async () => {
        await store.clear(); exit();
      })}>破棄する</button>}
      onConfirm={() => void run(async () => {
        await store?.write({form: value, idempotencyKey: key}); exit();
      })}
      onCancel={() => { setLeaving(false); if (blocker.state === 'blocked') blocker.reset(); }} />
  </Drawer>;
}
