import { Drawer } from "../components/Drawer.js";
import { missingTarget, useAgendaRow, focusTarget } from '../lib/agenda.js';
import { useCallback, useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { Link } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';

type Tab = 'orders' | 'vendors' | 'outgoing' | 'received';
type Vendor = {
  id: number; name: string; isIndividual: boolean; invoiceRegNo: string | null;
  withholdingRequired: boolean; withholdingCategory: string; paymentTermsDays: number;
  myNumberCollected: boolean; myNumberCollectedOn: string | null; bankNote: string | null;
  isActive: boolean; note: string | null;
};
type Order = {
  id: number; orderNo: string; vendorId: number; vendorName: string; title: string;
  orderedOn: string; expectedDeliveryOn: string | null; deliveryPlace: string | null;
  inspectionRequired: boolean; inspectionDueOn: string | null; termsNotifiedOn: string | null;
  deliveredOn: string | null; acceptedOn: string | null; dueDate: string; paymentMethod: string | null;
  grossAmount: number; taxAmount: number | null; withholdingTax: number; netPayable: number;
  status: string; paidOn: string | null; withholdingRemittedOn: string | null;
  withholdingSpecialApproved: boolean; withholdingCategory: string; paymentRecordNote: string | null;
  obligationConfirmedOn: string | null; reportableReward: number | null; expenseId: number | null;
  warnings: string[]; deadlineIsEstimated: boolean;
};

const VENDORS = '/api/vendors';
const ORDERS = '/api/subcontract-orders';
const STATUSES: Record<string, string> = {
  draft: '下書き', ordered: '発注済み', delivered: '受領済み', accepted: '検査完了', paid: '支払済み', cancelled: '取消',
};
export const TERM_WARNINGS: Record<string, string> = {
  terms_not_notified: '取引条件の明示日が未登録です。',
  payment_due_exceeds_60_days: '支払期日が受領日を含む60日を超えています。',
  payment_late_beyond_60_days: '実支払が受領日を含む60日を超えています。',
  payment_after_due_date: '実支払日が設定した支払期日を超えています。',
};

const yen = (amount: number) => amount.toLocaleString('ja-JP') + '円';
const text = (form: FormData, field: string) => String(form.get(field) ?? '').trim();
const optional = (form: FormData, field: string) => text(form, field) || null;
const checked = (form: FormData, field: string) => form.has(field);

function localDay() {
  const d = new Date();
  return [d.getFullYear(), String(d.getMonth() + 1).padStart(2, '0'), String(d.getDate()).padStart(2, '0')].join('-');
}
function amount(form: FormData, field: string, label: string) {
  const raw = optional(form, field);
  if (raw === null) return null;
  const value = Number(raw);
  if (!/^[0-9]+$/.test(raw) || !Number.isSafeInteger(value)) {
    throw new Error(label + 'は0以上の整数で入力してください。');
  }
  return value;
}
function errorMessage(error: unknown) {
  if (error && typeof error === 'object' && 'data' in error && error.data
    && typeof error.data === 'object' && 'message' in error.data && typeof error.data.message === 'string') {
    return error.data.message;
  }
  return error instanceof Error ? error.message : String(error);
}

function Field({ label, name, value, type = 'text', required = false, min, max }: {
  label: string; name: string; value?: string | number | null; type?: string; required?: boolean; min?: number; max?: number;
}) {
  return <label className="field"><span>{label}</span><input name={name} type={type}
    defaultValue={value ?? ''} required={required} min={min} max={max} step={type === 'number' ? 1 : undefined} /></label>;
}

function VendorForm({ vendor, busy, save, cancel }: {
  vendor: Vendor | null; busy: boolean; save: (body: object) => void; cancel: () => void;
}) {
  const [collected, setCollected] = useState(vendor?.myNumberCollected ?? false);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    save({
      name: text(form, 'name'), isIndividual: checked(form, 'isIndividual'), invoiceRegNo: optional(form, 'invoiceRegNo'),
      withholdingRequired: checked(form, 'withholdingRequired'), withholdingCategory: text(form, 'withholdingCategory'),
      paymentTermsDays: Number(text(form, 'paymentTermsDays')), myNumberCollected: collected,
      myNumberCollectedOn: collected ? optional(form, 'myNumberCollectedOn') : null,
      bankNote: optional(form, 'bankNote'), note: optional(form, 'note'), isActive: checked(form, 'isActive'),
    });
  };
  return <form className="card" onSubmit={submit}>
    <h2>{vendor ? '外注先を編集' : '外注先を登録'}</h2>
    <fieldset disabled={busy} className="form-grid">
      <Field label="外注先名" name="name" value={vendor?.name} required />
      <Field label="適格請求書発行事業者の登録番号" name="invoiceRegNo" value={vendor?.invoiceRegNo} />
      <Field label="標準支払日数" name="paymentTermsDays" value={vendor?.paymentTermsDays ?? 30} type="number" min={1} max={60} required />
      <label className="field"><span>報酬の源泉区分</span><select name="withholdingCategory" defaultValue={vendor?.withholdingCategory ?? 'general_204'}>
        <option value="general_204">原稿料・デザイン料等（翌月10日）</option>
        <option value="professional_tokurei">納期特例対象の士業等</option>
      </select></label>
      <label><input type="checkbox" name="isIndividual" defaultChecked={vendor?.isIndividual ?? true} /> 個人の外注先</label>
      <label><input type="checkbox" name="withholdingRequired" defaultChecked={vendor?.withholdingRequired ?? false} /> 源泉徴収対象</label>
      <label><input type="checkbox" name="isActive" defaultChecked={vendor?.isActive ?? true} /> 有効</label>
      <label><input type="checkbox" checked={collected} onChange={(event) => setCollected(event.target.checked)} /> 個人番号の収集済み</label>
      {collected && <Field label="個人番号の収集日" name="myNumberCollectedOn" value={vendor?.myNumberCollectedOn} type="date" />}
      <Field label="振込メモ" name="bankNote" value={vendor?.bankNote} />
      <Field label="メモ" name="note" value={vendor?.note} />
    </fieldset>
    <p className="muted">個人番号は収集状況だけを記録します。</p>
    <button className="btn primary" disabled={busy}>保存</button>{' '}
    <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button>
  </form>;
}

function OrderForm({ order, vendors, busy, save, cancel }: {
  order: Order | null; vendors: Vendor[]; busy: boolean; save: (body: object) => void; cancel: () => void;
}) {
  const [status, setStatus] = useState(order?.status ?? 'ordered');
  const [vendorId, setVendorId] = useState(order?.vendorId ?? vendors.find((vendor) => vendor.isActive)?.id ?? 0);
  const [inspection, setInspection] = useState(order?.inspectionRequired ?? false);
  const [issue, setIssue] = useState('');
  const vendor = vendors.find((vendor) => vendor.id === vendorId);
  const isProfessional = (order?.vendorId === vendorId ? order.withholdingCategory : vendor?.withholdingCategory) === 'professional_tokurei';
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setIssue('');
    const form = new FormData(event.currentTarget);
    try {
      save({
        orderNo: text(form, 'orderNo'), vendorId, title: text(form, 'title'),
        orderedOn: text(form, 'orderedOn'), expectedDeliveryOn: optional(form, 'expectedDeliveryOn'),
        deliveryPlace: optional(form, 'deliveryPlace'), inspectionRequired: inspection,
        inspectionDueOn: optional(form, 'inspectionDueOn'), termsNotifiedOn: optional(form, 'termsNotifiedOn'),
        deliveredOn: optional(form, 'deliveredOn'), acceptedOn: optional(form, 'acceptedOn'),
        dueDate: text(form, 'dueDate'), paymentMethod: optional(form, 'paymentMethod'), status,
        grossAmount: amount(form, 'grossAmount', '報酬額'), taxAmount: amount(form, 'taxAmount', '消費税額'),
        withholdingTax: amount(form, 'withholdingTax', '源泉徴収額') ?? 0,
        paidOn: optional(form, 'paidOn'), withholdingRemittedOn: optional(form, 'withholdingRemittedOn'),
        withholdingSpecialApproved: isProfessional && checked(form, 'withholdingSpecialApproved'),
        paymentRecordNote: optional(form, 'paymentRecordNote'),
        expenseId: amount(form, 'expenseId', '関連経費ID'),
        obligationConfirmedOn: optional(form, 'obligationConfirmedOn'),
        reportableReward: amount(form, 'reportableReward', '支払調書の対象額'),
      });
    } catch (error) {
      setIssue(errorMessage(error));
    }
  };
  return <form className="card" onSubmit={submit}>
    <h2>{order ? '発注を編集' : '発注を登録'}</h2>
    {issue && <p role="alert">{issue}</p>}
    <fieldset disabled={busy}>
      <div className="form-grid">
        <Field label="発注番号" name="orderNo" value={order?.orderNo} required />
        <label className="field"><span>外注先</span><select required name="vendorId" value={vendorId || ''}
          onChange={(event) => setVendorId(Number(event.target.value))}>
          <option value="">選択</option>
          {vendors.filter((item) => item.isActive || item.id === order?.vendorId).map((item) =>
            <option key={item.id} value={item.id}>{item.name}</option>)}
        </select></label>
        <Field label="委託内容" name="title" value={order?.title} required />
        <Field label="発注日" name="orderedOn" value={order?.orderedOn ?? localDay()} type="date" required />
        <Field label="納品・役務提供予定日" name="expectedDeliveryOn" value={order?.expectedDeliveryOn} type="date" />
        <Field label="納入・役務提供場所" name="deliveryPlace" value={order?.deliveryPlace} />
        <Field label="取引条件の明示日" name="termsNotifiedOn" value={order?.termsNotifiedOn} type="date" />
        <label><input type="checkbox" checked={inspection} onChange={(event) => setInspection(event.target.checked)} /> 検査を行う</label>
        {inspection && <Field label="検査完了期日" name="inspectionDueOn" value={order?.inspectionDueOn} type="date" required />}
        <Field label="給付の受領日" name="deliveredOn" value={order?.deliveredOn} type="date" required={status === 'delivered' || status === 'accepted'} />
        <Field label="検査完了日" name="acceptedOn" value={order?.acceptedOn} type="date" required={status === 'accepted'} />
        <Field label="支払期日" name="dueDate" value={order?.dueDate} type="date" required />
        <label className="field"><span>支払方法</span><select name="paymentMethod" defaultValue={order?.paymentMethod ?? 'bank_transfer'}>
          <option value="">未指定</option><option value="bank_transfer">銀行振込</option><option value="cash">現金</option>
        </select></label>
        <Field label="報酬額（税込）" name="grossAmount" value={order?.grossAmount} type="number" min={1} required />
        <Field label="明示した消費税額" name="taxAmount" value={order?.taxAmount} type="number" min={0} />
        <Field label="源泉徴収額" name="withholdingTax" value={order?.withholdingTax ?? 0} type="number" min={0} />
        {isProfessional && <label><input type="checkbox" name="withholdingSpecialApproved"
          defaultChecked={order?.withholdingSpecialApproved ?? false} /> 承認済みの納期特例をこの支払に適用</label>}
        <label className="field"><span>状態</span><select value={status} onChange={(event) => setStatus(event.target.value)}>
          {Object.entries(STATUSES).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
        </select></label>
        {status === 'paid' && <>
          <Field label="実支払日" name="paidOn" value={order?.paidOn} type="date" required />
          <Field label="源泉所得税の納付日" name="withholdingRemittedOn" value={order?.withholdingRemittedOn} type="date" />
        </>}
        <Field label="支払確定日" name="obligationConfirmedOn" value={order?.obligationConfirmedOn} type="date" />
        <Field label="支払調書の対象額（対象外は0）" name="reportableReward" value={order?.reportableReward} type="number" min={0} />
        <Field label="関連経費ID" name="expenseId" value={order?.expenseId} type="number" min={1} />
        <Field label="支払メモ" name="paymentRecordNote" value={order?.paymentRecordNote} />
      </div>
    </fieldset>
    <button className="btn primary" disabled={busy}>保存</button>{' '}
    <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button>
  </form>;
}

export function SubcontractorsPage() {
  const [tab, setTab] = useState<Tab>('orders');
  const [vendors, setVendors] = useState<Vendor[]>([]);
  const [orders, setOrders] = useState<Order[]>([]);
  const [editVendor, setEditVendor] = useState<Vendor | null>();
  const [editOrder, setEditOrder] = useState<Order | null>();
  const [proposal, setProposal] = useState<Proposal>();
  const [notice, setNotice] = useState("");
  async function previewExpense(id: number) {
    setBusy(true); setError(""); setNotice("");
    try { setProposal(await api.get<Proposal>(ORDERS + "/" + id + "/expense-proposal")); }
    catch (e) { setError(errorMessage(e)); }
    finally { setBusy(false); }
  }
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [removing, setRemoving] = useState<{ endpoint: string; name: string } | null>(null);
  const vendorTarget = useAgendaRow('vendorId', vendors, loading, tab === 'vendors');
  useEffect(() => {
    if (vendorTarget.id) setTab('vendors');
  }, [vendorTarget.params]);
  const { row, params, missing } = useAgendaRow('orderId', orders, loading, tab === 'orders');
  useEffect(() => {
    if (!params.has('orderId') || loading) return;
    setTab('orders');
    setEditOrder(params.get('field') === 'withholding' ? row : undefined);
  }, [params, loading, row]);
  useEffect(() => {
    if (row && row === editOrder && params.get('field') === 'withholding') {
      const field = document.querySelector<HTMLInputElement>('input[name="withholdingRemittedOn"]');
      if (field) focusTarget(field);
    }
  }, [row, editOrder, params]);
  const refresh = useCallback(async () => {
    const [nextVendors, nextOrders] = await Promise.all([api.get<Vendor[]>(VENDORS), api.get<Order[]>(ORDERS)]);
    setVendors(nextVendors); setOrders(nextOrders);
  }, []);
  useEffect(() => {
    if (!isTauriDesktop()) return;
    void refresh().catch((err: unknown) => setError(errorMessage(err))).finally(() => setLoading(false));
  }, [refresh]);
  const run = async (work: () => Promise<unknown>, close: () => void) => {
    setBusy(true); setError('');
    try { await work(); close(); await refresh(); } catch (err) { setError(errorMessage(err)); } finally { setBusy(false); }
  };
  if (!isTauriDesktop()) return <section><h1>外注管理</h1><p>デスクトップアプリで利用できます。</p></section>;
  return <div>
    <h1>外注管理</h1>
    {notice && <p role="status">{notice}</p>}
    {proposal && <ExpenseProposal proposal={proposal} close={() => setProposal(undefined)} done={message => {
      setProposal(undefined); setEditOrder(undefined); setNotice(message);
      setBusy(true);
      void refresh().catch(e => setError(errorMessage(e))).finally(() => setBusy(false));
    }} />}
    {(missing || vendorTarget.missing) && <p role="status">{missingTarget}</p>}
    <nav className="actions" aria-label="外注管理">
      <button className={tab === 'orders' ? 'btn primary' : 'btn'} aria-pressed={tab === 'orders'} disabled={busy} onClick={() => setTab('orders')}>発注</button>{' '}
      <button className={tab === 'vendors' ? 'btn primary' : 'btn'} aria-pressed={tab === 'vendors'} disabled={busy} onClick={() => setTab('vendors')}>外注先</button>{' '}
      <button className={tab === 'outgoing' ? 'btn primary' : 'btn'} aria-pressed={tab === 'outgoing'} disabled={busy} onClick={() => setTab('outgoing')}>支払調書集計</button>{' '}
      <button className={tab === 'received' ? 'btn primary' : 'btn'} aria-pressed={tab === 'received'} disabled={busy} onClick={() => setTab('received')}>受領支払調書突合</button>
    </nav>
    {error && <p role="alert">{error}</p>}
    {loading && <p role="status">読み込み中…</p>}
    {removing && <section className="card" aria-label="削除の確認">
      <p>「{removing.name}」を削除しますか。</p>
      <button className="btn danger" disabled={busy} onClick={() => void run(() => api.del(removing.endpoint), () => setRemoving(null))}>削除する</button>{' '}
      <button className="btn" disabled={busy} onClick={() => setRemoving(null)}>キャンセル</button>
    </section>}
    {tab === 'outgoing' && <OutgoingReports />}
    {tab === 'received' && <ReceivedReports />}
    {tab === 'orders' && !loading && <>
      {editOrder === undefined ? <p>
        <button className="btn primary" disabled={busy || !vendors.some((vendor) => vendor.isActive)} onClick={() => setEditOrder(null)}>発注を登録</button>
        {!vendors.some((vendor) => vendor.isActive) && <>　外注先を登録してください。</>}
      </p> : <OrderForm key={editOrder?.id ?? 'new'} order={editOrder} vendors={vendors} busy={busy}
        save={(body) => void run(() => editOrder ? api.put(ORDERS + '/' + editOrder.id, body) : api.post(ORDERS, body), () => setEditOrder(undefined))}
        cancel={() => setEditOrder(undefined)} />}
      <section className="card u-overflow-x-auto">
        <h2>発注一覧</h2>
        {orders.length === 0 ? <p>発注はまだありません。</p> : <table className="data-table">
          <thead><tr><th>外注先・委託内容</th><th>支払期日</th><th>差引支払額</th><th>状態</th><th>操作</th></tr></thead>
          <tbody>{orders.map((order) => <tr key={order.id} id={'orderId-' + order.id} tabIndex={-1}>
            <td><strong>{order.title}</strong><br /><small>{order.orderNo} / {order.vendorName}</small>
              {order.warnings.map((warning) => <div key={warning} className="muted">{TERM_WARNINGS[warning] ?? warning}{order.deadlineIsEstimated && warning === 'payment_due_exceeds_60_days' ? '（受領予定日で試算）' : ''}</div>)}</td>
            <td className="u-white-space-nowrap">{order.dueDate}</td><td className="u-white-space-nowrap">{yen(order.netPayable)}</td><td className="u-white-space-nowrap">{STATUSES[order.status] ?? order.status}</td>
            <td><button className="btn" disabled={busy} onClick={() => setEditOrder(order)}>編集</button>{' '}
              <Link className="btn" to={'/purchase-order/' + order.id}>発注書</Link>{' '}
              {order.expenseId ? <span>経費計上済み #{order.expenseId}</span> : order.status === "paid" && order.paidOn &&
                <button className="btn" disabled={busy || editOrder !== undefined} onClick={() => void previewExpense(order.id)}>経費に計上</button>}
              <button className="btn" disabled={busy} onClick={() => setRemoving({ endpoint: ORDERS + '/' + order.id, name: order.title })}>削除</button></td>
          </tr>)}</tbody>
        </table>}
      </section>
    </>}
    {tab === 'vendors' && !loading && <>
      {editVendor === undefined ? <p><button className="btn primary" disabled={busy} onClick={() => setEditVendor(null)}>外注先を登録</button></p>
        : <VendorForm key={editVendor?.id ?? 'new'} vendor={editVendor} busy={busy}
          save={(body) => void run(() => editVendor ? api.put(VENDORS + '/' + editVendor.id, body) : api.post(VENDORS, body), () => setEditVendor(undefined))}
          cancel={() => setEditVendor(undefined)} />}
      <section className="card u-overflow-x-auto">
        <h2>外注先一覧</h2>
        {vendors.length === 0 ? <p>外注先はまだありません。</p> : <table className="data-table">
          <thead><tr><th>外注先</th><th>区分</th><th>標準支払日数</th><th>状態</th><th>操作</th></tr></thead>
          <tbody>{vendors.map((vendor) => <tr key={vendor.id} id={'vendorId-' + vendor.id} tabIndex={-1}>
            <td>{vendor.name}</td><td>{vendor.isIndividual ? '個人' : '法人'}</td><td>{vendor.paymentTermsDays}日</td><td>{vendor.isActive ? '有効' : '無効'}</td>
            <td><button className="btn" disabled={busy} onClick={() => setEditVendor(vendor)}>編集</button>{' '}
              <button className="btn" disabled={busy} onClick={() => setRemoving({ endpoint: VENDORS + '/' + vendor.id, name: vendor.name })}>削除</button></td>
          </tr>)}</tbody>
        </table>}
      </section>
    </>}
  </div>;
}

const OUTGOING_REPORT = '/api/subcontract-orders/shiharai-chosho';
const RECEIVED_REPORTS = '/api/received-withholding-reports';

type TotalsTableAmounts = { recipientCount: number; totalAmount: number; withholdingTax: number };
type Outgoing = {
  year: number; asOf: string; preparedOn: string; label: string; guidance: string; taxExcluded: boolean;
  rows: { vendorId: number; vendorName: string; withholdingCategory: string; orderCount: number;
    totalAmount: number; unpaidAmount: number; withholdingTax: number; uncollectedTax: number;
    consumptionTax: number; thresholdAmount: number; subject: boolean | null }[];
  missing: { confirmedOnNull: number; reportableRewardNull: number };
  totalsTable: { withholdingCategory: string; overall: TotalsTableAmounts; aboveThreshold: TotalsTableAmounts }[] | null;
  totals: { totalAmount: number; unpaidAmount: number; withholdingTax: number; uncollectedTax: number;
    subjectCount: number | null; belowThresholdCount: number | null; unclassifiedCount: number };
};
type ComparedAmounts = { gross: number; withholding: number };
type Received = {
  id: number; customerId: number | null; payerName: string; fiscalYear: number;
  reportedGrossAmount: number; reportedWithholdingTax: number; receivedOn: string | null;
  attachmentId: number | null; note: string | null; reconciliationStatus: string; liveStatus: string;
  accrual: ComparedAmounts | null; cash: ComparedAmounts | null; staleResolution: boolean;
  reasons: string[]; limitations: string[];
};
type CustomerOption = { id: number; displayName: string };
const RECONCILIATION_LABELS: Record<string, string> = {
  pending: '未突合', matched: '一致', timing_diff_likely: '期ずれの可能性', discrepancy: '差額あり', resolved: '確認済み',
};
const COMPARISON_HINTS: Record<string, string> = {
  customer_unlinked: '顧客を選ぶと照合できます。',
  cash_missing: '入金記録が見つかりません。',
  cash_incomplete: '一部の入金明細が不足しています。',
  ordered_date_incomplete: '受注日の一部が不明です。',
  tax_excluded_likely: '差額が消費税額と一致します。',
  cancelled_with_posted_payment: '取消済みの受注に入金が残っています。',
  refunds_netted: '台帳の返金額を相殺しています。',
  refunds_unquantified: '返金の日付または金額が未記録です。台帳と調書を確認してください。',
};

function OutgoingReports() {
  const year = Number(localDay().slice(0, 4));
  const [path, setPath] = useState(OUTGOING_REPORT + '?year=' + year);
  const [data, setData] = useState<Outgoing | null>(null);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    let active = true;
    setData(null); setError('');
    void api.get<Outgoing>(path)
      .then((value) => { if (active) setData(value); })
      .catch((err: unknown) => { if (active) setError(errorMessage(err)); });
    return () => { active = false; };
  }, [path]);
  const view = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const query = new URLSearchParams({
      year: text(form, 'year'), basis: text(form, 'basis'), taxExcluded: String(checked(form, 'taxExcluded')),
    });
    for (const key of ['asOf', 'preparedOn']) {
      const value = optional(form, key);
      if (value) query.set(key, value);
    }
    setPath(OUTGOING_REPORT + '?' + query.toString());
  };
  const download = async () => {
    if (!data) return;
    setSaving(true); setError('');
    try { await api.downloadCsv(path + '&format=csv', 'shiharai-chosho-' + data.year + '.csv'); }
    catch (err) { setError(errorMessage(err)); }
    finally { setSaving(false); }
  };
  return <section className="card u-mt-16 u-overflow-x-auto">
    <h2>支払調書集計</h2>
    <form onSubmit={view}>
      <div className="form-grid">
        <Field label="対象年" name="year" type="number" value={year} min={2000} max={2100} required />
        <label className="field"><span>集計区分</span><select name="basis">
          <option value="confirmed">支払確定日基準</option><option value="cash">参考（支払日基準）</option>
        </select></label>
        <Field label="集計基準日（省略時は年末）" name="asOf" type="date" />
        <Field label="作成日（未払額の確認日）" name="preparedOn" type="date" />
        <label><input name="taxExcluded" type="checkbox" /> 区分記載の消費税を分けて表示</label>
      </div>
      <button className="btn primary">集計</button>{' '}
      <button type="button" className="btn" disabled={!data || saving} onClick={() => void download()}>CSV保存</button>
    </form>
    {error && <p role="alert">{error}</p>}
    {!data && !error && <p role="status">集計中…</p>}
    {data && <>
      <h3>{data.year}年分 {data.label}</h3>
      <p>{data.guidance}</p>
      <p>集計基準日 {data.asOf}　未払額の確認日 {data.preparedOn}</p>
      <dl>
        <dt>支払金額合計</dt><dd>{yen(data.totals.totalAmount)}（うち未払 {yen(data.totals.unpaidAmount)}）</dd>
        <dt>源泉徴収税額合計</dt><dd>{yen(data.totals.withholdingTax)}（うち未徴収 {yen(data.totals.uncollectedTax)}）</dd>
        {data.totals.subjectCount !== null && <><dt>提出金額基準超</dt><dd>{data.totals.subjectCount}件</dd></>}
      </dl>
      {data.totals.unclassifiedCount > 0 && <p role="status">未分類 {data.totals.unclassifiedCount}件（支払確定日未入力 {data.missing.confirmedOnNull}件、対象額未入力 {data.missing.reportableRewardNull}件）</p>}
      {!!data.totalsTable?.length && <section aria-label="法定調書合計表の集計">
        <h4>法定調書合計表の集計</h4>
        <table className="data-table">
          <thead><tr><th>報酬区分</th><th>集計範囲</th><th>人員</th><th>支払金額</th><th>源泉徴収税額</th></tr></thead>
          <tbody>{data.totalsTable.flatMap((row) => [
            { label: '全対象', values: row.overall }, { label: 'うち提出金額基準超', values: row.aboveThreshold },
          ].map(({ label, values }) => <tr key={row.withholdingCategory + label}>
            <td>{row.withholdingCategory === 'professional_tokurei' ? '士業等' : '原稿料・デザイン料等'}</td>
            <td>{label}</td><td>{values.recipientCount}人</td>
            <td>{yen(values.totalAmount)}</td><td>{yen(values.withholdingTax)}</td>
          </tr>))}</tbody>
        </table>
      </section>}
      {data.rows.length === 0 ? <p>集計対象がありません。</p> : <table className="data-table">
        <thead><tr><th>支払先</th><th>報酬区分</th><th>件数</th><th>金額 / うち未払</th>
          <th>源泉 / うち未徴収</th>{data.taxExcluded && <th>区分記載の消費税</th>}
          {data.totals.subjectCount !== null && <th>金額基準</th>}</tr></thead>
        <tbody>{data.rows.map((row) => <tr key={row.vendorId + ':' + row.withholdingCategory}>
          <td>{row.vendorName}</td><td>{row.withholdingCategory === 'professional_tokurei' ? '士業等' : '原稿料・デザイン料等'}</td>
          <td>{row.orderCount}</td><td>{yen(row.totalAmount)} / {yen(row.unpaidAmount)}</td>
          <td>{yen(row.withholdingTax)} / {yen(row.uncollectedTax)}</td>
          {data.taxExcluded && <td>{yen(row.consumptionTax)}</td>}
          {row.subject !== null && <td>{row.subject ? '5万円超' : '5万円以下'}</td>}
        </tr>)}</tbody>
      </table>}
    </>}
  </section>;
}

function ReceivedForm({ record, year, customers, busy, save, cancel }: {
  record: Received | null; year: number; customers: CustomerOption[]; busy: boolean;
  save: (body: object) => void; cancel: () => void;
}) {
  const [decision, setDecision] = useState('');
  const [error, setError] = useState('');
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setError('');
    try {
      save({
        fiscalYear: Number(text(form, 'year')), payerName: text(form, 'payerName'),
        customerId: amount(form, 'customerId', '顧客'), reportedGrossAmount: amount(form, 'reportedGrossAmount', '支払金額'),
        reportedWithholdingTax: amount(form, 'reportedWithholdingTax', '源泉徴収税額'),
        receivedOn: optional(form, 'receivedOn'), attachmentId: amount(form, 'attachmentId', '証憑ID'),
        note: optional(form, 'note'), ...(decision ? { reconciliationStatus: decision } : {}),
      });
    } catch (err) { setError(errorMessage(err)); }
  };
  return <form className="card" onSubmit={submit}>
    <h3>{record ? '受領支払調書を編集' : '受領支払調書を登録'}</h3>
    {error && <p role="alert">{error}</p>}
    <fieldset className="form-grid" disabled={busy}>
      <Field label="年分" name="year" value={record?.fiscalYear ?? year} type="number" min={2000} max={2100} required />
      <Field label="調書に記載された支払者名" name="payerName" value={record?.payerName} required />
      <label className="field"><span>照合する顧客</span><select name="customerId" defaultValue={record?.customerId ?? ''}>
        <option value="">未選択</option>
        {customers.map((customer) => <option key={customer.id} value={customer.id}>{customer.displayName}</option>)}
      </select></label>
      <Field label="記載された支払金額" name="reportedGrossAmount" value={record?.reportedGrossAmount} type="number" min={0} required />
      <Field label="記載された源泉徴収税額" name="reportedWithholdingTax" value={record?.reportedWithholdingTax ?? 0} type="number" min={0} required />
      <Field label="受領日" name="receivedOn" value={record?.receivedOn} type="date" />
      <Field label="関連証憑ID" name="attachmentId" value={record?.attachmentId} type="number" min={1} />
      <label className="field"><span>確認結果</span><select value={decision} onChange={(event) => setDecision(event.target.value)}>
        <option value=""> {record?.reconciliationStatus === 'resolved' ? '現在の確認済み状態を保持' : '自動照合'}</option>
        <option value="resolved">確認済みにする</option>
        {record?.reconciliationStatus === 'resolved' && <option value="pending">自動照合に戻す</option>}
      </select></label>
      <Field label="確認メモ" name="note" value={record?.note} required={decision === 'resolved'} />
    </fieldset>
    <button className="btn primary" disabled={busy}>保存</button>{' '}
    <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button>
  </form>;
}

function ReceivedReports() {
  const [year, setYear] = useState(Number(localDay().slice(0, 4)));
  const [records, setRecords] = useState<Received[] | null>(null);
  const [customers, setCustomers] = useState<CustomerOption[]>([]);
  const [edit, setEdit] = useState<Received | null>();
  const [deleting, setDeleting] = useState<Received | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let active = true;
    setRecords(null);
    void Promise.all([
      api.get<Received[]>(RECEIVED_REPORTS + '?year=' + year), api.get<CustomerOption[]>('/api/customers'),
    ]).then(([next, known]) => {
      if (active) { setRecords(next); setCustomers(known); }
    }).catch((err: unknown) => { if (active) setError(errorMessage(err)); });
    return () => { active = false; };
  }, [year, refresh]);
  const save = async (body: object) => {
    setBusy(true); setError('');
    try {
      const record = edit ? await api.put<Received>(RECEIVED_REPORTS + '/' + edit.id, body) : await api.post<Received>(RECEIVED_REPORTS, body);
      setEdit(undefined); setYear(record.fiscalYear); setRefresh((count) => count + 1);
    } catch (err) { setError(errorMessage(err)); }
    finally { setBusy(false); }
  };
  const remove = async () => {
    if (!deleting) return;
    setBusy(true); setError('');
    try {
      await api.del(RECEIVED_REPORTS + '/' + deleting.id);
      if (edit?.id === deleting.id) setEdit(undefined);
      setDeleting(null); setRefresh((count) => count + 1);
    } catch (err) { setError(errorMessage(err)); }
    finally { setBusy(false); }
  };
  const pair = (value: ComparedAmounts | null) => value ? yen(value.gross) + ' / ' + yen(value.withholding) : '—';
  return <section className="card u-mt-16 u-overflow-x-auto">
    <h2>受領支払調書突合</h2>
    <form onSubmit={(event) => {
      event.preventDefault(); setError(''); setYear(Number(text(new FormData(event.currentTarget), 'reportYear')));
    }}>
      <Field key={year} label="表示する年分" name="reportYear" value={year} type="number" min={2000} max={2100} required />
      <button className="btn" disabled={busy}>表示</button>{' '}
      <button className="btn primary" type="button" disabled={busy} onClick={() => setEdit(null)}>受領支払調書を登録</button>
    </form>
    {error && <p role="alert">{error}</p>}
    {edit !== undefined && <ReceivedForm key={edit?.id ?? 'new'} record={edit} year={year}
      customers={customers} save={save} busy={busy} cancel={() => setEdit(undefined)} />}
    {deleting && <section className="card" aria-label="受領調書の削除">
      <p>「{deleting.payerName}」の受領支払調書を削除しますか。</p>
      <button className="btn danger" type="button" disabled={busy} onClick={() => void remove()}>削除する</button>{' '}
      <button className="btn" type="button" disabled={busy} onClick={() => setDeleting(null)}>キャンセル</button>
    </section>}
    {!records && !error && <p role="status">読み込み中…</p>}
    {records?.length === 0 && <p>この年分の受領支払調書はありません。</p>}
    {!!records?.length && <table className="data-table">
      <thead><tr><th>支払者</th><th>調書 支払額 / 源泉</th><th>発生ベース</th><th>入金ベース</th><th>照合結果</th><th>操作</th></tr></thead>
      <tbody>{records.map((record) => <tr key={record.id}>
        <td>{record.payerName}</td><td>{yen(record.reportedGrossAmount)} / {yen(record.reportedWithholdingTax)}</td>
        <td>{pair(record.accrual)}</td><td>{pair(record.cash)}</td>
        <td>{RECONCILIATION_LABELS[record.reconciliationStatus] ?? record.reconciliationStatus}
          {record.staleResolution && <p>台帳が変わりました。現在の照合は「{RECONCILIATION_LABELS[record.liveStatus]}」です。</p>}
          {[...record.reasons, ...record.limitations].map((reason) => COMPARISON_HINTS[reason] && <div key={reason}><small>{COMPARISON_HINTS[reason]}</small></div>)}</td>
        <td><button className="btn" type="button" disabled={busy} onClick={() => setEdit(record)}>編集</button>{' '}
          <button className="btn" type="button" disabled={busy} onClick={() => setDeleting(record)}>削除</button></td>
      </tr>)}</tbody>
    </table>}
  </section>;
}

interface Proposal {
  orderId: number; orderNo: string; withholdingTax: number; netPayable: number; previewDigest: string;
  draft: { vendor: string; spentAt: string; category: string; amountTaxIncluded: number };
  duplicateCandidates: { expenseId: number; spentAt: string; vendor: string | null; amountTaxIncluded: number; matchedAmount: string }[];
}

export function expenseResolution(proposal: Proposal, choice: string) {
  const { previewDigest, duplicateCandidates } = proposal;
  const common = { previewDigest, confirm: true };
  if (choice === 'create') {
    return { ...common, resolution: 'create', acknowledgeDuplicates: duplicateCandidates.length > 0 };
  }
  const candidate = duplicateCandidates.find(c => String(c.expenseId) === choice);
  return candidate ? { ...common, resolution: 'link_existing', expenseId: candidate.expenseId } : null;
}

export function ExpenseProposal({ proposal, close, done }: {
  proposal: Proposal; close: () => void; done: (message: string) => void;
}) {
  const { draft, duplicateCandidates } = proposal;
  const [choice, setChoice] = useState(duplicateCandidates.length ? '' : 'create');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function submit() {
    const body = expenseResolution(proposal, choice);
    if (!body || busy) return;
    setBusy(true); setError('');
    try {
      const result = await api.post<{warnings: string[]}>(ORDERS+'/'+proposal.orderId+'/expense-proposal/confirm', body);
      done(proposal.orderNo + (choice === 'create' ? ' を経費に計上しました。' : ' を既存の経費に紐付けました。')
        + (result.warnings.includes('linked_amount_is_net') ? '差引支払額の経費です。金額を確認してください。' : ''));
    } catch (e) { setError(errorMessage(e)+' 提案が更新された場合は閉じて開き直してください。'); setBusy(false); }
  }
  return <Drawer open title={'経費に計上　'+proposal.orderNo} onClose={()=>{ if (!busy) close(); }}>
    <p>{draft.spentAt}　{draft.vendor}　{draft.category}</p>
    <p>税込総額 <strong>{yen(draft.amountTaxIncluded)}</strong>　源泉税 {yen(proposal.withholdingTax)}　差引支払額 {yen(proposal.netPayable)}</p>
    {!!duplicateCandidates.length && <>
      <p role="alert" className="error">重複候補があります。既存の経費を選ぶと、金額や日付は変更せずに紐付けます。</p>
      <fieldset className="ledger-fields" disabled={busy}>
        <legend>計上方法</legend>
        {duplicateCandidates.map(c=><label key={c.expenseId}>
          <input type="radio" name="expense" checked={choice===String(c.expenseId)} onChange={()=>setChoice(String(c.expenseId))} />
          #{c.expenseId}　{c.spentAt}　{c.vendor || '取引先未登録'}　{yen(c.amountTaxIncluded)}
          {c.matchedAmount==='net' && '（源泉税控除後の金額）'}
        </label>)}
        <label><input type="radio" name="expense" checked={choice==='create'} onChange={()=>setChoice('create')} />重複候補を確認し、別の経費として新規計上</label>
      </fieldset>
    </>}
    {error && <p role="alert">{error}</p>}
    <button className="btn primary" disabled={busy || !choice} onClick={()=>void submit()}>
      {busy ? '処理中…' : !choice ? '計上方法を選択してください' : choice==='create' ? '税込総額で新規計上' : '既存の経費に紐付け'}
    </button>
  </Drawer>;
}
