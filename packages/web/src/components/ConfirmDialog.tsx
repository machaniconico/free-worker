import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from 'react';

export interface ConfirmDialogProps {
  open: boolean;
  title: string;
  message: string;
  details?: string[];
  extra?: ReactNode;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  busy?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

export function ConfirmDialog({
  open,
  title,
  message,
  details,
  extra,
  confirmLabel = '実行する',
  cancelLabel = 'キャンセル',
  danger = false,
  busy = false,
  onConfirm,
  onCancel,
}: ConfirmDialogProps) {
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
      className="confirm-dialog"
      aria-labelledby="confirm-dialog-title"
      aria-describedby="confirm-dialog-message"
      onCancel={(e) => {
        e.stopPropagation();
        e.preventDefault();
        if (!busy) onCancel();
      }}
      onClick={(e) => {
        if (e.target === ref.current && !busy) onCancel();
      }}
    >
      <h2 id="confirm-dialog-title">{title}</h2>
      <p id="confirm-dialog-message">{message}</p>
      {details && details.length > 0 && (
        <ul className="confirm-details">
          {details.map((line, i) => (
            <li key={i}>{line}</li>
          ))}
        </ul>
      )}
      <div className="actions">
        {extra}
        <button type="button" className="btn" disabled={busy} autoFocus={danger} onClick={onCancel}>
          {cancelLabel}
        </button>
        <button
          type="button"
          className={danger ? 'btn danger-solid' : 'btn primary'}
          disabled={busy}
          autoFocus={!danger}
          onClick={onConfirm}
        >
          {busy ? '処理中…' : confirmLabel}
        </button>
      </div>
    </dialog>
  );
}

type Question = { message: string; label: string; resolve: (answer: boolean) => void };
const QuestionContext = createContext<(message: string, label?: string) => Promise<boolean>>(async () => false);
export const useQuestion = () => useContext(QuestionContext);

export function QuestionProvider({ children }: { children: ReactNode }) {
  const [question, setQuestion] = useState<Question | null>(null);
  function finish(answer: boolean) {
    question?.resolve(answer);
    setQuestion(null);
  }
  return <QuestionContext.Provider value={(message, label = '削除する') =>
    new Promise(resolve => setQuestion({ message, label, resolve }))}>
    {children}
    {question && <ConfirmDialog open danger title="操作の確認" message={question.message}
      confirmLabel={question.label} onCancel={() => finish(false)} onConfirm={() => finish(true)} />}
  </QuestionContext.Provider>;
}
