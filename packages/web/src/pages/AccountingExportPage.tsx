import { useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { api, isTauriDesktop } from '../api.js';

const EXPORT = '/api/accounting-export';
const MAPPINGS = '/api/accounting-mappings';
const FORMATS = {
  standard_journal: '標準仕訳',
  freee: 'freee会計（振替伝票）',
  mf_cloud: 'マネーフォワード クラウド確定申告',
  yayoi: '弥生会計・やよいの青色申告',
} as const;
const TAX_CATEGORIES: Record<string, string> = {
  auto: '取引の情報を使う', out_of_scope: '対象外', sales_10: '課税売上 10%', sales_8: '課税売上 8%',
  purchase_10: '課税仕入 10%', purchase_8: '課税仕入 8%', taxable_10: '課税 10%', taxable_8: '課税 8%', exempt: '非課税',
};
const ACCOUNT_LABELS: Record<string, string> = {
  revenue: '売上', receivable: '売掛金', bank: '銀行口座', cash: '現金', owner_draw: '家事使用・事業主貸',
  owner_fund: '個人資金からの支払', withheld_income: '入金で差し引かれた源泉所得税',
  payment_fee: '入金で差し引かれた手数料', subcontract: '外注工賃', withholding_deposit: '外注源泉の預り金',
  depreciation: '減価償却費', fixed_asset: '固定資産', credit_card: 'カード払い', 'expense:default': '経費（既定）',
};
const SOURCE_LABELS: Record<string, string> = {
  sale: '売上', payment: '入金', expense: '経費', subcontract: '外注支払', depreciation: '減価償却',
};
type Format = keyof typeof FORMATS;
type Preview = {
  year: number; format: Format; filename: string; columns: string[]; rows: string[][];
  journals: unknown[]; totals: { debit: number; credit: number };
  warnings: { code: string; source: string; sourceId: number; message: string }[];
};
type Mapping = {
  sourceCategory: string; accountName: string; subAccount: string | null; defaultTaxCategory: string;
  fiscalYear: number; id: number | null;
};
const label = (category: string) => ACCOUNT_LABELS[category] ?? category.replace(/^expense:/, '');
const yen = (value: number) => value.toLocaleString('ja-JP') + '円';
function message(err: unknown) {
  if (err && typeof err === 'object' && 'data' in err && err.data && typeof err.data === 'object'
    && 'message' in err.data && typeof err.data.message === 'string') return err.data.message;
  return err instanceof Error ? err.message : String(err);
}

function MappingEditor({ row, error, busy, cancel, save }: {
  row: Mapping; error: string; busy: boolean; cancel: () => void;
  save: (input: { accountName: string; subAccount: string | null; defaultTaxCategory: string }) => void;
}) {
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    save({
      accountName: String(form.get('accountName') ?? '').trim(),
      subAccount: String(form.get('subAccount') ?? '').trim() || null,
      defaultTaxCategory: String(form.get('defaultTaxCategory') ?? ''),
    });
  };
  return <form className="card" onSubmit={submit}>
    <h3>{label(row.sourceCategory)}の科目を編集</h3>
    {error && <p role="alert">{error}</p>}
    <fieldset className="form-grid" disabled={busy}>
      <label className="field"><span>勘定科目</span>
        <input name="accountName" required maxLength={30} defaultValue={row.accountName} /></label>
      <label className="field"><span>補助科目</span><input name="subAccount" maxLength={30} defaultValue={row.subAccount ?? ''} /></label>
      <label className="field"><span>税区分</span><select name="defaultTaxCategory" defaultValue={row.defaultTaxCategory}>
        {Object.entries(TAX_CATEGORIES).map(([value, description]) => <option key={value} value={value}>{description}</option>)}
      </select></label>
    </fieldset>
    <button className="btn primary" disabled={busy}>保存</button>{' '}
    <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button>
  </form>;
}

export function AccountingExportPage() {
  const [year, setYear] = useState(new Date().getFullYear());
  const [format, setFormat] = useState<Format>('standard_journal');
  const [preview, setPreview] = useState<Preview | null>(null);
  const [mappings, setMappings] = useState<Mapping[]>([]);
  const [tab, setTab] = useState<'preview' | 'accounts'>('preview');
  const [edit, setEdit] = useState<Mapping | null>(null);
  const [error, setError] = useState('');
  const [mappingError, setMappingError] = useState('');
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const path = EXPORT + '?year=' + year + '&format=' + format;

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    setError(''); setPreview(null);
    void api.get<Preview>(path).then((data) => { if (active) setPreview(data); })
      .catch((err: unknown) => { if (active) setError(message(err)); });
    return () => { active = false; };
  }, [path, revision]);

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    setMappings([]); setEdit(null); setMappingError('');
    void api.get<Mapping[]>(MAPPINGS + '?year=' + year).then((data) => { if (active) setMappings(data); })
      .catch((err: unknown) => { if (active) setMappingError(message(err)); });
    return () => { active = false; };
  }, [year, revision]);

  const saveMapping = async (body: object) => {
    if (!edit) return;
    setBusy(true); setMappingError('');
    try {
      await api.put(MAPPINGS + '/' + encodeURIComponent(edit.sourceCategory) + '?year=' + year, body);
      setEdit(null); setRevision((value) => value + 1);
    } catch (err) { setMappingError(message(err)); }
    finally { setBusy(false); }
  };
  const download = async () => {
    if (!preview || preview.year !== year || preview.format !== format) return;
    setBusy(true); setError('');
    try { await api.downloadCsv(path + '&download=true', preview.filename); }
    catch (err) { setError(message(err)); }
    finally { setBusy(false); }
  };
  if (!isTauriDesktop()) return <section><h1>会計仕訳CSV</h1><p>デスクトップアプリで利用できます。</p></section>;
  return <div>
    <h1>会計仕訳CSV</h1>
    <form className="card" onSubmit={(event) => {
      event.preventDefault();
      const value = new FormData(event.currentTarget).get('exportYear');
      setYear(Number(value));
    }}>
      <div className="form-grid">
        <label className="field"><span>年分</span><input name="exportYear" type="number" min={2000} max={2100}
          defaultValue={year} required disabled={busy} /></label>
        <label className="field"><span>出力形式</span><select value={format} disabled={busy}
          onChange={(event) => setFormat(event.target.value as Format)}>
          {Object.entries(FORMATS).map(([value, description]) => <option key={value} value={value}>{description}</option>)}
        </select></label>
      </div>
      <button className="btn" disabled={busy}>年分を表示</button>{' '}
      <button type="button" className="btn primary" disabled={!preview || preview.year !== year || preview.format !== format || busy} onClick={() => void download()}>CSV保存</button>
    </form>
    <nav aria-label="仕訳CSVの操作" style={{ marginTop: 16 }}>
      <button className={tab === 'preview' ? 'btn primary' : 'btn'} type="button" aria-pressed={tab === 'preview'}
        onClick={() => setTab('preview')}>仕訳プレビュー</button>{' '}
      <button className={tab === 'accounts' ? 'btn primary' : 'btn'} type="button" aria-pressed={tab === 'accounts'}
        onClick={() => setTab('accounts')}>科目マッピング</button>
    </nav>
    {error && <p role="alert">{error}</p>}
    {tab === 'preview' && <section className="card" style={{ marginTop: 16, overflowX: 'auto' }}>
      <h2>{year}年分　{FORMATS[format]}</h2>
      {!preview && !error && <p role="status">集計中…</p>}
      {preview && <>
        <p>{preview.journals.length}伝票　借方合計 {yen(preview.totals.debit)}　貸方合計 {yen(preview.totals.credit)}</p>
        {preview.format === 'freee' && <p>freeeの振替伝票にある「他社会計ソフトインポート」用のCSVです。</p>}
        {preview.warnings.length > 0 && <details open>
          <summary>確認が必要な仕訳 {preview.warnings.length}件</summary>
          <ul>{preview.warnings.map((warning, i) => <li key={warning.code + ':' + i}>
            {SOURCE_LABELS[warning.source] ?? warning.source}{warning.sourceId ? ' #' + warning.sourceId : ''}　{warning.message}
          </li>)}</ul>
        </details>}
        {preview.rows.length === 0 ? <p>出力する仕訳はありません。</p> : <>
          {preview.rows.length > 30 && <p>先頭30行を表示しています。CSVには全{preview.rows.length}行を保存します。</p>}
          <table className="data-table" style={{ whiteSpace: 'nowrap' }}>
            <thead><tr>{preview.columns.map((column, index) => <th key={index}>{column}</th>)}</tr></thead>
            <tbody>{preview.rows.slice(0, 30).map((row, index) => <tr key={index}>
              {row.map((cell, column) => <td key={column}>{cell}</td>)}
            </tr>)}</tbody>
          </table>
        </>}
      </>}
    </section>}
    {tab === 'accounts' && <section className="card" style={{ marginTop: 16 }}>
      <h2>{year}年分の科目マッピング</h2>
      {edit && <MappingEditor key={edit.sourceCategory} row={edit} error={mappingError} busy={busy}
        cancel={() => { setEdit(null); setMappingError(''); }} save={saveMapping} />}
      {!edit && mappingError && <p role="alert">{mappingError}</p>}
      <table className="data-table">
        <thead><tr><th>区分</th><th>勘定科目</th><th>補助科目</th><th>税区分</th><th>操作</th></tr></thead>
        <tbody>{mappings.map((row) => <tr key={row.sourceCategory}>
          <td>{label(row.sourceCategory)}</td><td>{row.accountName}</td><td>{row.subAccount ?? '—'}</td>
          <td>{TAX_CATEGORIES[row.defaultTaxCategory] ?? row.defaultTaxCategory}</td>
          <td><button className="btn" type="button" disabled={busy}
            onClick={() => { setMappingError(''); setEdit(row); }}>編集</button></td>
        </tr>)}</tbody>
      </table>
    </section>}
  </div>;
}
