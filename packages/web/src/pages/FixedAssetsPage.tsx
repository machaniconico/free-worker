import { useQuestion } from '../components/ConfirmDialog.js';
import { useEffect, useState } from 'react';
import { api } from '../api.js';

type AssetKind = 'tangible' | 'software' | 'vehicle';
type Method = 'immediate_expense' | 'lump_sum_3y' | 'blue_small_asset' | 'straight_line';

interface Asset {
  id: number;
  assetCode: string;
  name: string;
  category: string;
  assetKind: AssetKind;
  acquisitionDate: string;
  inServiceDate: string;
  costTaxIncluded: number;
  method: Method;
  usefulLifeYears: number | null;
  businessUseRatioBps: number;
  disposedDate: string | null;
  disposalProceeds: number | null;
  depreciableAssetTaxFlag: boolean;
  expenseId: number | null;
  attachmentId: number | null;
  note: string | null;
}

interface Depreciation {
  year: number;
  rulePackId: string;
  rawTotal: number;
  businessTotal: number;
  blueSmallAssetAnnualCap: number | null;
  blueSmallAssetUsed: number;
  rows: {
    assetId: number;
    assetCode: string;
    name: string;
    method: Method;
    months: number | null;
    rawDepreciation: number | null;
    deductibleDepreciation: number | null;
    openingBookValue: number | null;
    closingBookValue: number | null;
    disposedDate: string | null;
  }[];
  warnings: string[];
}

interface DepreciableTax {
  asOf: string;
  rows: { assetId: number; assetCode: string; name: string; acquisitionDate: string; costTaxIncluded: number; estimatedAssessedValue: number | null }[];
  estimatedAssessedTotal: number | null;
  guidance: string;
  warnings: string[];
}

const KINDS: Record<AssetKind, string> = { tangible: '有形資産', software: 'ソフトウェア', vehicle: '自動車等' };
const METHODS: Record<Method, string> = {
  immediate_expense: '即時経費', lump_sum_3y: '一括償却（3年）', blue_small_asset: '青色・少額資産特例', straight_line: '定額法',
};
const PATH = '/api/fixed-assets';
const PATHS = { assets: PATH, depreciation: PATH + '/depreciation', tax: PATH + '/depreciable-tax' };
const TABS = { assets: '資産台帳', depreciation: '年次償却表', tax: '償却資産申告' } as const;

type AssetTab = keyof typeof TABS;

function yen(value: number | null) {
  return value === null ? '—' : '¥' + value.toLocaleString('ja-JP');
}

function percentage(bps: number) {
  const fraction = bps % 100;
  return Math.floor(bps / 100).toString()
    + (fraction === 0 ? '' : '.' + String(fraction).padStart(2, '0').replace(/0$/, ''));
}

function basisPoints(value: string) {
  const match = /^([0-9]{1,3})(?:\.([0-9]{1,2}))?$/.exec(value.trim());
  if (!match) throw new Error('事業使用割合は小数点以下2桁までの割合を入力してください。');
  const bps = Number(match[1]) * 100 + Number((match[2] ?? '').padEnd(2, '0'));
  if (bps > 10000) throw new Error('事業使用割合は100%以下にしてください。');
  return bps;
}

function initialForm(asset?: Asset) {
  return {
    assetCode: asset?.assetCode ?? '',
    name: asset?.name ?? '',
    category: asset?.category ?? '',
    assetKind: asset?.assetKind ?? 'tangible' as AssetKind,
    acquisitionDate: asset?.acquisitionDate ?? '',
    inServiceDate: asset?.inServiceDate ?? '',
    costTaxIncluded: asset ? String(asset.costTaxIncluded) : '',
    method: asset?.method ?? 'straight_line' as Method,
    usefulLifeYears: asset?.usefulLifeYears?.toString() ?? '',
    businessUseRatioBps: percentage(asset?.businessUseRatioBps ?? 10000),
    disposedDate: asset?.disposedDate ?? '',
    disposalProceeds: asset?.disposalProceeds?.toString() ?? '',
    depreciableAssetTaxFlag: asset?.depreciableAssetTaxFlag ?? true,
    expenseId: asset?.expenseId?.toString() ?? '',
    attachmentId: asset?.attachmentId?.toString() ?? '',
    note: asset?.note ?? '',
  };
}

type Form = ReturnType<typeof initialForm>;

function integer(value: string, label: string) {
  if (!/^[0-9]+$/.test(value.trim()) || !Number.isSafeInteger(Number(value))) {
    throw new Error(label + 'を整数で入力してください。');
  }
  return Number(value);
}

function optionalInteger(value: string, label: string) {
  return value.trim() ? integer(value, label) : null;
}

function failure(problem: unknown) {
  if (problem && typeof problem === 'object' && 'data' in problem && problem.data
    && typeof problem.data === 'object' && 'message' in problem.data && typeof problem.data.message === 'string') {
    return problem.data.message;
  }
  return String(problem);
}

export function FixedAssetsPage() {
  const ask = useQuestion();
  const [tab, setTab] = useState<AssetTab>('assets');
  const [year, setYear] = useState(String(new Date().getFullYear()));
  const [assets, setAssets] = useState<Asset[]>([]);
  const [schedule, setSchedule] = useState<Depreciation | null>(null);
  const [tax, setTax] = useState<DepreciableTax | null>(null);
  const [editor, setEditor] = useState<{ id: number | null; form: Form } | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [revision, refresh] = useState(0);
  const [error, setError] = useState('');

  useEffect(() => {
    if (tab !== 'assets' && (!/^[0-9]{4}$/.test(year) || Number(year) < 2000 || Number(year) > 2100)) {
      setLoading(false);
      setSchedule(null);
      setTax(null);
      return;
    }
    let active = true;
    setLoading(true);
    setError('');
    const request = tab === 'assets'
      ? api.get<Asset[]>(PATH).then((data) => { if (active) setAssets(data); })
      : tab === 'depreciation'
        ? api.get<Depreciation>(PATHS.depreciation + '?year=' + year).then((data) => { if (active) setSchedule(data); })
        : api.get<DepreciableTax>(PATHS.tax + '?year=' + year).then((data) => { if (active) setTax(data); });
    void request.catch((problem: unknown) => {
      if (active) setError(failure(problem));
    }).finally(() => {
      if (active) setLoading(false);
    });
    return () => { active = false; };
  }, [tab, year, revision]);

  const change = <K extends keyof Form>(key: K, value: Form[K]) => {
    setEditor((previous) => previous && { ...previous, form: { ...previous.form, [key]: value } });
  };

  const save = async () => {
    if (!editor || busy) return;
    setError('');
    setBusy(true);
    const form = editor.form;
    try {
      const payload = {
        ...form,
        costTaxIncluded: integer(form.costTaxIncluded, '取得価額'),
        businessUseRatioBps: basisPoints(form.businessUseRatioBps),
        usefulLifeYears: optionalInteger(form.usefulLifeYears, '耐用年数'),
        disposedDate: form.disposedDate || null,
        disposalProceeds: optionalInteger(form.disposalProceeds, '売却額'),
        expenseId: optionalInteger(form.expenseId, '取得経費ID'),
        attachmentId: optionalInteger(form.attachmentId, '証憑ID'),
        note: form.note || null,
      };
      if (editor.id === null) await api.post(PATH, payload);
      else await api.put(PATH + '/' + editor.id, payload);
      setEditor(null);
      refresh((value) => value + 1);
    } catch (problem) {
      setError(failure(problem));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (asset: Asset) => {
    if (busy || !await ask(asset.name + 'を台帳から削除しますか？')) return;
    setError('');
    setBusy(true);
    try {
      await api.del(PATH + '/' + asset.id);
      if (editor?.id === asset.id) setEditor(null);
      refresh((value) => value + 1);
    } catch (problem) {
      setError(failure(problem));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div>
      <h1>固定資産</h1>
      <div role="tablist" aria-label="固定資産" style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
        {(Object.keys(TABS) as AssetTab[]).map((key) => <button type="button" role="tab" key={key}
          id={'assets-tab-' + key} aria-controls={'assets-panel-' + key} aria-selected={key === tab}
          className={key === tab ? 'btn primary' : 'btn'} disabled={busy}
          onClick={() => { setTab(key); setError(''); }}>{TABS[key]}</button>)}
      </div>
      {tab !== 'assets' && <label className="field">
        <span>対象年</span><input type="text" inputMode="numeric" maxLength={4} style={{ maxWidth: 120 }} value={year} onChange={(event) => setYear(event.target.value)} />
      </label>}
      {error && <p className="error" role="alert">{error}</p>}
      {loading && <p role="status">読み込み中…</p>}
      <div id={'assets-panel-' + tab} role="tabpanel" aria-labelledby={'assets-tab-' + tab}>
        {tab === 'assets' && <>
          <section className="card">
            <button className="btn primary" type="button" disabled={busy} onClick={() => setEditor({ id: null, form: initialForm() })}>資産を登録</button>
            {!loading && assets.length === 0 && <p>登録した資産はありません。</p>}
            {assets.length > 0 && <div style={{ overflowX: 'auto' }}><table className="data-table">
              <thead><tr><th>資産</th><th>事業供用日</th><th>取得価額（税込）</th><th>償却方法</th><th>操作</th></tr></thead>
              <tbody>{assets.map((asset) => <tr key={asset.id}>
                <td>{asset.assetCode} {asset.name}<br /><small>{KINDS[asset.assetKind]}・{asset.category}</small></td>
                <td>{asset.inServiceDate}</td><td>{yen(asset.costTaxIncluded)}</td><td>{METHODS[asset.method]}</td>
                <td><button className="btn" type="button" disabled={busy} onClick={() => setEditor({ id: asset.id, form: initialForm(asset) })}>編集</button>{' '}
                  <button className="btn" type="button" disabled={busy} onClick={() => void remove(asset)}>削除</button></td>
              </tr>)}</tbody>
            </table></div>}
          </section>
          {editor && <AssetEditor editing={editor.id !== null} form={editor.form} busy={busy}
            change={change} save={() => void save()} cancel={() => setEditor(null)} />}
        </>}
        {tab === 'depreciation' && !loading && !error && schedule && <DepreciationTable value={schedule} />}
        {tab === 'tax' && !loading && !error && tax && <DepreciableTaxTable value={tax} />}
      </div>
    </div>
  );
}

interface EditorProps {
  editing: boolean;
  busy: boolean;
  form: Form;
  change: <K extends keyof Form>(key: K, value: Form[K]) => void;
  save: () => void;
  cancel: () => void;
}

interface ExpenseChoice { id: number; spentAt: string; vendor: string | null; category: string; amountTaxIncluded: number }
interface AttachmentChoice { id: number; label: string | null; originalFilename: string | null; transactionDate: string | null }

function AssetEditor({ editing, busy, form, change, save, cancel }: EditorProps) {
  const [expenses, setExpenses] = useState<ExpenseChoice[]>([]);
  const [attachments, setAttachments] = useState<AttachmentChoice[]>([]);
  const [referenceError, setReferenceError] = useState(false);
  useEffect(() => {
    let active = true;
    void api.get<ExpenseChoice[]>('/api/expenses')
      .then((rows) => { if (active) setExpenses(rows.filter((row) => row.amountTaxIncluded > 0)); })
      .catch(() => { if (active) setReferenceError(true); });
    void api.get<AttachmentChoice[]>('/api/attachments')
      .then((rows) => { if (active) setAttachments(rows); })
      .catch(() => { if (active) setReferenceError(true); });
    return () => { active = false; };
  }, []);

  const field = (key: 'assetCode' | 'name' | 'category' | 'costTaxIncluded' | 'usefulLifeYears' | 'businessUseRatioBps' | 'disposalProceeds',
    label: string, required = false, numeric = false) => <label className="field">
    <span>{label}</span><input type="text" inputMode={key === 'businessUseRatioBps' ? 'decimal' : numeric ? 'numeric' : undefined}
      value={form[key]} required={required} onChange={(event) => change(key, event.target.value)} />
  </label>;

  return <section className="card">
    <h2>{editing ? '資産の編集' : '資産の登録'}</h2>
    <form onSubmit={(event) => { event.preventDefault(); save(); }}>
      <fieldset disabled={busy} style={{ border: 0, padding: 0, margin: 0 }}>
        {field('assetCode', '資産コード', true)}
        {field('name', '資産名', true)}
        {field('category', '区分', true)}
        <label className="field"><span>資産の種類</span>
          <select value={form.assetKind} onChange={(event) => change('assetKind', event.target.value as AssetKind)}>
            {Object.entries(KINDS).map(([key, label]) => <option value={key} key={key}>{label}</option>)}
          </select>
        </label>
        <label className="field"><span>取得日</span><input type="date" value={form.acquisitionDate} required
          onChange={(event) => {
            change('acquisitionDate', event.target.value);
            if (!form.inServiceDate) change('inServiceDate', event.target.value);
          }} /></label>
        <label className="field"><span>事業供用日</span><input type="date" value={form.inServiceDate} required
          onChange={(event) => change('inServiceDate', event.target.value)} /></label>
        {field('costTaxIncluded', '取得価額（税込・円）', true, true)}
        <label className="field"><span>償却方法</span>
          <select value={form.method} onChange={(event) => change('method', event.target.value as Method)}>
            {Object.entries(METHODS).map(([key, label]) => <option value={key} key={key}>{label}</option>)}
          </select>
        </label>
        {field('usefulLifeYears', '耐用年数（年）', form.method === 'straight_line', true)}
        {field('businessUseRatioBps', '事業使用割合（%）', true, true)}
        <label className="field"><span>除却・売却日</span><input type="date" value={form.disposedDate}
          onChange={(event) => change('disposedDate', event.target.value)} /></label>
        {field('disposalProceeds', '売却額（円）', false, true)}
        <label className="field"><span>償却資産申告の一覧に含める</span>
          <input type="checkbox" checked={form.depreciableAssetTaxFlag}
            onChange={(event) => change('depreciableAssetTaxFlag', event.target.checked)} />
        </label>
        <label className="field"><span>取得を記録した経費</span>
          <select value={form.expenseId} onChange={(event) => change('expenseId', event.target.value)}>
            <option value="">選択なし</option>
            {form.expenseId && !expenses.some((row) => String(row.id) === form.expenseId)
              && <option value={form.expenseId}>登録済みの経費（{form.expenseId}）</option>}
            {expenses.map((row) => <option value={row.id} key={row.id}>
              {row.spentAt} {row.vendor ?? row.category} {yen(row.amountTaxIncluded)}
            </option>)}
          </select>
        </label>
        <label className="field"><span>取得時の証憑</span>
          <select value={form.attachmentId} onChange={(event) => change('attachmentId', event.target.value)}>
            <option value="">選択なし</option>
            {form.attachmentId && !attachments.some((row) => String(row.id) === form.attachmentId)
              && <option value={form.attachmentId}>登録済みの証憑（{form.attachmentId}）</option>}
            {attachments.map((row) => <option value={row.id} key={row.id}>
              {row.transactionDate ?? ''} {row.label ?? row.originalFilename ?? '証憑'}
            </option>)}
          </select>
        </label>
        {referenceError && <p role="status">経費または証憑の一覧を読み込めませんでした。</p>}
        <label className="field"><span>備考</span><input type="text" value={form.note}
          onChange={(event) => change('note', event.target.value)} /></label>
        <button className="btn primary" type="submit">{busy ? '保存中…' : '保存'}</button>{' '}
        <button className="btn" type="button" onClick={cancel}>キャンセル</button>
      </fieldset>
    </form>
  </section>;
}

function DepreciationTable({ value }: { value: Depreciation }) {
  return <section className="card">
    <h2>{value.year}年分の償却費</h2>
    <ul className="kv">
      <li><span>償却額の合計</span><b>{yen(value.rawTotal)}</b></li>
      <li><span>必要経費に算入できる事業分</span><b>{yen(value.businessTotal)}</b></li>
      <li><span>少額資産特例の使用額 / 年間上限</span><b>{yen(value.blueSmallAssetUsed)} / {yen(value.blueSmallAssetAnnualCap)}</b></li>
    </ul>
    {value.warnings.length > 0 && <ul>{value.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>}
    {value.rows.length > 0 ? <div style={{ overflowX: 'auto' }}><table className="data-table">
      <thead><tr><th>資産</th><th>方法</th><th>期間</th><th>期首・取得時簿価</th><th>償却額</th><th>事業分</th><th>償却後簿価</th></tr></thead>
      <tbody>{value.rows.map((row) => <tr key={row.assetId}>
        <td>{row.assetCode} {row.name}
          {row.disposedDate && Number(row.disposedDate.slice(0, 4)) <= value.year
            && <><br /><small>除却・売却 {row.disposedDate}</small></>}</td><td>{METHODS[row.method]}</td><td>{row.months === null ? '—' : row.months + 'か月'}</td>
        <td>{yen(row.openingBookValue)}</td><td>{yen(row.rawDepreciation)}</td><td>{yen(row.deductibleDepreciation)}</td><td>{yen(row.closingBookValue)}</td>
      </tr>)}</tbody>
    </table></div> : <p>この年分の対象資産はありません。</p>}
  </section>;
}

function DepreciableTaxTable({ value }: { value: DepreciableTax }) {
  return <section className="card">
    <h2>{value.asOf} 時点の申告対象</h2>
    <p>{value.guidance}</p>
    <ul className="kv"><li><span>評価額の概算合計</span><b>{yen(value.estimatedAssessedTotal)}</b></li></ul>
    {value.warnings.length > 0 && <ul>{value.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>}
    {value.rows.length > 0 ? <div style={{ overflowX: 'auto' }}><table className="data-table">
      <thead><tr><th>資産</th><th>取得日</th><th>取得価額</th><th>評価額（概算）</th></tr></thead>
      <tbody>{value.rows.map((row) => <tr key={row.assetId}>
        <td>{row.assetCode} {row.name}</td><td>{row.acquisitionDate}</td><td>{yen(row.costTaxIncluded)}</td><td>{yen(row.estimatedAssessedValue)}</td>
      </tr>)}</tbody>
    </table></div> : <p>該当する資産はありません。</p>}
  </section>;
}
