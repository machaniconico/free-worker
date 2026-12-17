import { useEffect, useState, type ReactNode } from 'react';
import { api } from '../api.js';
import { toJapaneseError } from '../lib/format.js';
import { type LedgerPage, type LedgerRow, type Totals, selectedAmount, selectRows, yen } from '../lib/ledgerList.js';
import { ConfirmDialog } from './ConfirmDialog.js';
import { useToast } from './ToastProvider.js';

interface Props<T extends LedgerRow> {
  kind: 'sales' | 'expenses';
  filters: string;
  revision: number;
  columns: string[];
  cells: (row: T) => ReactNode;
  reload: () => void;
  onCategories?: (categories: string[]) => void;
}

export function DataTable<T extends LedgerRow>(props: Props<T>) {
  const [sort, setSort] = useState('date');
  const [dir, setDir] = useState('desc');
  const url = '/api/' + props.kind + '/list?' + props.filters + '&sort=' + sort + '&dir=' + dir;
  function toggleSort(next: string) {
    setDir(next === sort && dir === 'desc' ? 'asc' : 'desc');
    setSort(next);
  }
  // A new condition or mutation owns a fresh cursor stack, totals and selection.
  return <Pages key={url + ':' + props.revision} {...props} url={url} sort={sort} dir={dir} toggleSort={toggleSort} />;
}

function Pages<T extends LedgerRow>({ kind, url, columns, cells, reload, onCategories, sort, dir, toggleSort }:
  Props<T> & { url: string; sort: string; dir: string; toggleSort: (key: string) => void }) {
  const [stack, setStack] = useState<string[]>([]);
  const [page, setPage] = useState<LedgerPage<T> | null>(null);
  const [totals, setTotals] = useState<Totals | null>(null);
  const [selected, setSelected] = useState(new Map<number,T>());
  const [category, setCategory] = useState('');
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const toast = useToast();
  const cursor = stack.at(-1);
  useEffect(() => {
    let active = true;
    setPage(null);
    setError('');
    void api.get<LedgerPage<T>>(url + (cursor ? '&cursor=' + encodeURIComponent(cursor) : '')).then(result => {
      if (!active) return;
      setPage(result);
      if (result.filteredTotals) setTotals(result.filteredTotals);
      onCategories?.(result.items.flatMap(row => row.category ? [row.category] : []));
    }).catch((err: unknown) => { if (active) setError(toJapaneseError(err)); });
    return () => { active = false; };
  }, [url, cursor]);

  async function apply() {
    setBusy(true);
    try {
      const items = [...selected.values()].map(({id, category: expectedCategory}) => ({id, expectedCategory}));
      const result = await api.patch<{updatedCount: number; unchangedCount: number}>('/api/expenses/bulk-category', {items, category: category.trim()});
      toast.success(result.updatedCount + '件を変更しました（変更なし ' + result.unchangedCount + '件）');
      reload();
    } catch (e) {
      toast.error(toJapaneseError(e));
    } finally {
      setBusy(false);
      setConfirm(false);
    }
  }

  if (error) return <p role="alert">{error} <button className="btn" onClick={reload}>再読み込み</button></p>;
  if (!page) return <p role="status">読み込み中…</p>;
  const count = page.items.filter(row => selected.has(row.id)).length;
  const next = page.nextCursor;
  const summary = (title: string, t: Totals) => <span>{title} {t.count}件 <strong>{yen(t.amountTaxIncluded)}</strong>
    <small> 消費税 {yen(t.taxAmount)}{kind === 'sales' && ' / 源泉 ' + yen(t.withholdingTax)}</small></span>;
  return <>
    <div className="ledger-toolbar" aria-live="polite">
      <span>選択 {selected.size}件 <strong>{yen(selectedAmount(selected.values()))}</strong></span>
      {summary('現在ページ', page.pageTotals)}
      {totals && summary('条件一致全体', totals)}
    </div>
    {selected.size > 0 && <div className="ledger-toolbar">
      <button type="button" className="btn sm" onClick={() => setSelected(new Map())}>選択解除</button>
      {kind === 'expenses' && <>
        <input aria-label="変更先カテゴリ" placeholder="変更先カテゴリ" value={category} onChange={e => setCategory(e.target.value)} />
        <button className="btn sm primary" disabled={!category.trim() || [...category.trim()].length > 100 || selected.size > 200}
          onClick={() => setConfirm(true)}>カテゴリを一括変更</button>
        {selected.size > 200 && <span role="status">一括変更は200件までです。</span>}
      </>}
    </div>}
    {page.items.some(r => r.warnings?.includes('invalid_order_date')) && <p role="status">受注日が不正な注文は未収集計から除外しています。</p>}
    <div className="table-wrap ledger-scroll">
      <table className="data-table ledger-table">
        <thead><tr>
          <th><input type="checkbox" aria-label="このページを全選択" disabled={!page.items.length}
            ref={el => { if (el) el.indeterminate = count > 0 && count < page.items.length; }}
            checked={count > 0 && count === page.items.length}
            onChange={e => setSelected(selectRows(selected, page.items, e.target.checked))} /></th>
          {columns.map((title, i) => {
            const key = i === 0 ? 'date' : title === '税込金額' ? 'amount' : '';
            const active = key === sort;
            return <th key={title} aria-sort={active ? (dir === 'asc' ? 'ascending' : 'descending') : undefined}>
              {key ? <button className="sort-btn" onClick={() => toggleSort(key)}>{title} {active ? (dir === 'asc' ? '▲' : '▼') : '↕'}</button> : title}
            </th>;
          })}
        </tr></thead>
        <tbody>{page.items.map(row => <tr key={row.id} aria-selected={selected.has(row.id)}>
          <td><input type="checkbox" aria-label={'行 ' + row.id + ' を選択'} checked={selected.has(row.id)}
            onChange={e => setSelected(selectRows(selected, [row], e.target.checked))} /></td>
          {cells(row)}
        </tr>)}</tbody>
      </table>
    </div>
    {!page.items.length && <p role="status">条件に一致するデータがありません。</p>}
    <div className="ledger-toolbar">
      <button className="btn sm" disabled={!cursor} onClick={() => setStack(stack.slice(0,-1))}>前へ</button>
      <span>{stack.length + 1}ページ</span>
      <button className="btn sm" disabled={!next} onClick={() => next && setStack([...stack,next])}>次へ</button>
    </div>
    <ConfirmDialog open={confirm} busy={busy} title="カテゴリの一括変更" confirmLabel="変更する"
      message={selected.size + '件の経費を「' + category.trim() + '」に変更しますか？'}
      onConfirm={() => void apply()} onCancel={() => setConfirm(false)} />
  </>;
}
