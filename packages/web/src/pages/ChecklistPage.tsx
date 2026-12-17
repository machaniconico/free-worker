import { useSearchParams } from 'react-router-dom';
import { parseYearInput } from '../lib/yearOptions.js';
import { missingTarget, useAgendaRow, useAgendaFocus } from '../lib/agenda.js';
import { useEffect, useState } from 'react';
import { api, isTauriDesktop } from '../api.js';

interface Obligation {
  id: string;
  category: string;
  title: string;
  description?: string;
  dueDate?: string;
  status: string;
  sourceId?: string;
  dueStatus?: string;
}

const STATUS_LABELS: Record<string, string> = {
  pending: '未対応',
  done: '完了',
  skipped: 'スキップ',
  in_progress: '対応中',
};

function statusClass(s: string) {
  if (s === 'done') return 'badge badge-ok';
  if (s === 'skipped') return 'badge badge-muted';
  if (s === 'in_progress') return 'badge badge-warn';
  return 'badge badge-default';
}

function dueStatusClass(d?: string) {
  if (d === 'overdue') return 'badge badge-danger';
  if (d === 'due_soon') return 'badge badge-warn';
  return '';
}

export function ChecklistPage() {
  const [tab, setTab] = useState<'checklist' | 'calendar'>('checklist');
  const [items, setItems] = useState<Obligation[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const load = () => {
    setLoading(true);
    api.get<Obligation[]>('/api/obligations')
      .then(setItems)
      .catch((e: unknown) => setError(String(e)))
      .finally(() => setLoading(false));
  };

  useEffect(load, []);
  const { params, missing } = useAgendaRow('obligationId', items, loading, tab === 'checklist');
  useEffect(() => {
    if (params.has('obligationId')) setTab('checklist');
    else if (params.get('tab') === 'calendar' && isTauriDesktop()) setTab('calendar');
  }, [params]);

  const changeStatus = async (id: string, status: string) => {
    try {
      await api.post(`/api/obligations/${id}/status`, { status });
      load();
    } catch (e: unknown) {
      setError(String(e));
    }
  };

  // Group by category
  const byCategory: Record<string, Obligation[]> = {};
  for (const item of items) {
    const cat = item.category ?? '未分類';
    if (!byCategory[cat]) byCategory[cat] = [];
    byCategory[cat].push(item);
  }

  return (
    <div>
      <h1>法令・税務チェックリスト</h1>
      {missing && <p role="status">{missingTarget}</p>}
      <p className="lead">義務・手続きの状態を管理します。カテゴリごとに整理されます。</p>

      {isTauriDesktop() && (
        <div role="group" aria-label="チェックリストの表示">
          <button type="button" className={tab === 'checklist' ? 'btn primary' : 'btn'} aria-pressed={tab === 'checklist'}
            onClick={() => { setTab('checklist'); load(); }}>チェックリスト</button>{' '}
          <button type="button" className={tab === 'calendar' ? 'btn primary' : 'btn'} aria-pressed={tab === 'calendar'}
            onClick={() => setTab('calendar')}>年間税務カレンダー</button>
        </div>
      )}
      {tab === 'calendar' ? <AnnualTaxCalendar key={params.toString()} /> : (
        <>

          {error && <p className="error">{error}</p>}
          {loading && <p style={{ color: 'var(--muted)' }}>読み込み中…</p>}

          {Object.entries(byCategory).map(([cat, catItems]) => (
            <section className="card" key={cat}>
              <h2>{cat}</h2>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>タイトル</th>
                    <th>期日</th>
                    <th>状態</th>
                    <th>出典</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {catItems.map((item) => (
                    <tr key={item.id} id={'obligationId-' + item.id} tabIndex={-1}>
                      <td>
                        <div>{item.title}</div>
                        {item.description && <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>{item.description}</div>}
                      </td>
                      <td>
                        {item.dueDate && (
                          <span>
                            {item.dueDate}
                            {item.dueStatus && (
                              <span className={dueStatusClass(item.dueStatus)} style={{ marginLeft: 6 }}>
                                {item.dueStatus === 'overdue' ? '超過' : '間近'}
                              </span>
                            )}
                          </span>
                        )}
                      </td>
                      <td><span className={statusClass(item.status)}>{STATUS_LABELS[item.status] ?? item.status}</span></td>
                      <td style={{ fontSize: 12, color: 'var(--muted)' }}>{item.sourceId ?? '—'}</td>
                      <td>
                        <select
                          value={item.status}
                          onChange={(e) => void changeStatus(item.id, e.target.value)}
                          style={{ padding: '4px 8px', borderRadius: 6, border: '1px solid var(--border)', background: 'var(--panel-2)', color: 'var(--text)', fontSize: 13 }}
                        >
                          {Object.entries(STATUS_LABELS).map(([v, l]) => (
                            <option key={v} value={v}>{l}</option>
                          ))}
                        </select>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </section>
          ))}

          {!loading && items.length === 0 && !error && (
            <section className="card">
              <p style={{ color: 'var(--muted)' }}>チェックリスト項目がありません。</p>
            </section>
          )}
        </>
      )}
    </div>
  );
}

interface CalendarItem {
  ruleKey: string;
  id: number;
  title: string;
  dueDate: string;
  status: string;
  sourceId: string | null;
}

interface CalendarGeneration {
  inserted: number;
  unchanged: number;
  items: CalendarItem[];
}

function AnnualTaxCalendar() {
  const [params] = useSearchParams();
  const [year, setYear] = useState(String(parseYearInput(params.get('year') ?? '') ?? new Date().getFullYear()));
  const [items, setItems] = useState<CalendarItem[] | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const [result, setResult] = useState('');
  const match = items?.find(item => item.ruleKey === params.get('key') && item.dueDate === params.get('dueDate'));
  useAgendaFocus(params.has('key') ? (match ? 'calendar-' + match.id : 'calendar') : null, !!items);
  const validYear = /^[0-9]{4}$/.test(year) && Number(year) >= 2000 && Number(year) <= 2100;

  useEffect(() => {
    setItems(null);
    setError('');
    setResult('');
    if (!validYear) return;
    let current = true;
    api.get<CalendarItem[]>(`/api/tax-calendar?year=${year}`).then(
      (list) => { if (current) setItems(list); },
      (err: unknown) => { if (current) setError(calendarError(err)); },
    );
    return () => { current = false; };
  }, [year, validYear]);

  async function generate() {
    setPending(true);
    setError('');
    setResult('');
    try {
      const response = await api.post<CalendarGeneration>('/api/tax-calendar/generate', {
        fiscalYear: Number(year),
      });
      setItems(response.items);
      setResult(`${response.inserted}件追加、${response.unchanged}件は登録済みです。`);
    } catch (err) {
      setError(calendarError(err));
    } finally {
      setPending(false);
    }
  }

  return (
    <section className="card" aria-busy={pending}>
      <h2 id="calendar" tabIndex={-1}>年間税務カレンダー</h2>
      <label className="field">
        <span>対象年分</span>
        <input type="text" inputMode="numeric" value={year} maxLength={4}
          disabled={pending} onChange={(e) => setYear(e.target.value.normalize('NFKC'))} />
      </label>
      <button type="button" className="btn primary" disabled={!validYear || pending || (items === null && !error)}
        onClick={() => void generate()}>期限を生成</button>
      {result && <p className="saved" role="status">{result}</p>}
      {error && <p className="error" role="alert">{error}</p>}
      {validYear && items === null && !error && <p>読み込み中…</p>}
      {items?.length === 0 && <p>この年分の期限はまだ登録されていません。</p>}
      {items && items.length > 0 && (
        <table className="data-table">
          <thead><tr><th scope="col">手続き</th><th scope="col">期日</th>
            <th scope="col">状態</th><th scope="col">出典</th></tr></thead>
          <tbody>{items.map((item) => (
            <tr key={item.id} id={'calendar-' + item.id} tabIndex={-1}>
              <td>{item.title}</td><td>{item.dueDate}</td>
              <td>{STATUS_LABELS[item.status] ?? item.status}</td><td>{item.sourceId ?? '—'}</td>
            </tr>
          ))}</tbody>
        </table>
      )}
    </section>
  );
}

function calendarError(error: unknown): string {
  const data = error instanceof Error ? (error as Error & { data?: { message?: unknown } }).data : null;
  return typeof data?.message === 'string' ? data.message : String(error);
}
