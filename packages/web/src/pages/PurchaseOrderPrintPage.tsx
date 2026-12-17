import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router-dom';
import { api } from '../api.js';
import { formatYenPrint } from '../lib/format.js';
import { TERM_WARNINGS } from './SubcontractorsPage.js';

type PurchaseOrder = {
  issuerName: string | null; vendorName: string; orderNo: string; title: string; orderedOn: string;
  expectedDeliveryOn: string | null; deliveryPlace: string | null; inspectionRequired: boolean;
  inspectionDueOn?: string; grossAmount: number; taxAmount: number | null; withholdingTax: number;
  netPayable: number; dueDate: string; paymentMethod: string | null; status: string;
  article3: { complete: boolean; missing: string[] }; warnings: string[];
};
const LABELS: Record<string, string> = {
  issuer_name: '発注者名', vendor_name: '外注先名', work_description: '委託内容',
  ordered_on: '発注日', expected_delivery_on: '納品・役務提供予定日', delivery_place: '納入・役務提供場所',
  inspection_due_on: '検査完了期日', gross_amount: '報酬額', due_date: '支払期日', payment_method: '支払方法',
};

export function PurchaseOrderPrintPage() {
  const { orderId } = useParams<{ orderId: string }>();
  const [view, setView] = useState<PurchaseOrder | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    if (!orderId) return;
    let active = true;
    setView(null); setError('');
    void api.get<PurchaseOrder>('/api/print/purchase-order/' + orderId)
      .then((data) => { if (active) setView(data); })
      .catch(() => { if (active) setError('発注書を読み込めませんでした。'); });
    return () => { active = false; };
  }, [orderId]);
  return <div className="invoice-wrap">
    <section className="invoice-screen-header" aria-label="発注書の操作">
      <Link to="/subcontractors" className="btn">外注管理に戻る</Link>{' '}
      {view?.article3.complete && view.status !== 'cancelled' &&
        <button className="btn primary" onClick={() => {
          void api.printCurrentView().catch(() => setError('印刷を開始できませんでした。'));
        }}>印刷 / PDF保存</button>}
      {view && !view.article3.complete && <p role="status">
        取引条件明示のために入力してください。{view.article3.missing.map((key) => LABELS[key] ?? key).join('、')}
      </p>}
      {view?.status === 'cancelled' && <p role="status">この発注は取り消されています。</p>}
      {view?.warnings.map((warning) => <p key={warning}>{TERM_WARNINGS[warning] ?? warning}</p>)}
      {error && <p role="alert">{error}</p>}
    </section>
    {!view && !error && <p role="status">読み込み中…</p>}
    {view && <article className="invoice-body paper-sheet">
      <h1 className="invoice-title">発注書</h1>
      <p><strong>{view.vendorName} 御中</strong></p>
      <dl style={{ display: "grid", gridTemplateColumns: "minmax(120px, max-content) 1fr", gap: "8px 4px" }}>
        <dt>発注者</dt><dd>{view.issuerName ?? '—'}</dd>
        <dt>発注番号</dt><dd>{view.orderNo}</dd>
        <dt>発注日</dt><dd>{view.orderedOn}</dd>
        <dt>委託内容</dt><dd style={{ whiteSpace: 'pre-wrap' }}>{view.title}</dd>
        <dt>納品・役務提供予定日</dt><dd>{view.expectedDeliveryOn ?? '—'}</dd>
        <dt>納入・役務提供場所</dt><dd>{view.deliveryPlace ?? '—'}</dd>
        {view.inspectionRequired && <><dt>検査完了期日</dt><dd>{view.inspectionDueOn ?? '—'}</dd></>}
        <dt>報酬額（税込）</dt><dd>{formatYenPrint(view.grossAmount)}</dd>
        {view.taxAmount !== null && <><dt>うち消費税</dt><dd>{formatYenPrint(view.taxAmount)}</dd></>}
        {view.withholdingTax > 0 && <>
          <dt>源泉徴収額</dt><dd>{formatYenPrint(view.withholdingTax)}</dd>
          <dt>差引支払額</dt><dd>{formatYenPrint(view.netPayable)}</dd>
        </>}
        <dt>支払期日</dt><dd>{view.dueDate}</dd>
        <dt>支払方法</dt><dd>{view.paymentMethod === 'bank_transfer' ? '銀行振込' : view.paymentMethod === 'cash' ? '現金' : '—'}</dd>
      </dl>
    </article>}
  </div>;
}
