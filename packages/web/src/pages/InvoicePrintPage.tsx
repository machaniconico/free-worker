import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router-dom';
import { api } from '../api.js';
import { useToast } from '../components/ToastProvider.js';
import { formatYenPrint, toJapaneseError } from '../lib/format.js';

interface InvoiceItem {
  productTitle: string;
  quantity: number;
  unitPriceTaxIncluded: number;
  subtotalTaxIncluded: number;
  taxRate: number;
}

interface TaxRateBreakdown {
  taxRate: number;
  taxableAmountTaxIncluded: number;
  taxAmount: number;
}

interface InvoiceView {
  qualified: boolean;
  issuer: { name: string; invoiceRegistrationNumber?: string };
  buyer: { name?: string };
  order: { id: string; orderNo?: string; orderedAt?: string };
  items: InvoiceItem[];
  taxRateBreakdown: TaxRateBreakdown[];
  totalTaxIncluded: number;
}

export function InvoicePrintPage() {
  const { orderId } = useParams<{ orderId: string }>();
  const toast = useToast();
  const [invoice, setInvoice] = useState<InvoiceView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [printError, setPrintError] = useState<string | null>(null);

  useEffect(() => {
    if (!orderId) return;
    api.get<InvoiceView>(`/api/invoices/${orderId}/view`)
      .then(setInvoice)
      .catch((e: unknown) => setError(toJapaneseError(e)))
      .finally(() => setLoading(false));
  }, [orderId]);

  const copyDeliveryMessage = async () => {
    if (!invoice) return;
    const lines = [
      `${invoice.buyer.name ?? 'ご担当者様'} 御中`,
      '',
      'いつもお世話になっております。',
      `${invoice.issuer.name}です。`,
      '',
      `${invoice.qualified ? '適格請求書' : '請求書'}をお送りいたしますので、ご確認のほどよろしくお願いいたします。`,
      '',
      ...(invoice.order.orderNo ? [`・注文番号: ${invoice.order.orderNo}`] : []),
      ...(invoice.order.orderedAt ? [`・発行日: ${invoice.order.orderedAt}`] : []),
      `・ご請求金額（税込）: ${formatYenPrint(invoice.totalTaxIncluded)}`,
      '',
      'ご不明点がございましたらお知らせください。',
      '引き続きよろしくお願いいたします。',
    ];
    try {
      await navigator.clipboard.writeText(lines.join('\n'));
      toast.success('送付文面をクリップボードにコピーしました。');
    } catch {
      toast.error('クリップボードへのコピーに失敗しました。');
    }
  };

  if (loading) return <p style={{ padding: 32, color: 'var(--muted)' }}>読み込み中…</p>;
  if (error) return <p style={{ padding: 32, color: 'var(--danger)' }}>エラー: {error}</p>;
  if (!invoice) return <p style={{ padding: 32, color: 'var(--muted)' }}>請求書が見つかりません。</p>;

  return (
    <div className="invoice-wrap">
      {/* Screen-only header: print button + nav hint */}
      <div className="invoice-screen-header">
        <button type="button" className="btn primary" onClick={() => {
          setPrintError(null);
          void api.printCurrentView().catch((problem: unknown) => setPrintError(toJapaneseError(problem)));
        }}>
          印刷 / PDF保存
        </button>
        <button type="button" className="btn" onClick={() => void copyDeliveryMessage()}>
          送付文面をコピー
        </button>
        <Link to="/sales" className="btn">← 売上一覧に戻る</Link>
        {printError && <p className="error" role="alert" style={{ margin: 0 }}>{printError}</p>}
      </div>

      {/* Unqualified warning */}
      {!invoice.qualified && (
        <div className="invoice-unqualified-banner">
          ⚠️ 登録番号未設定 — 適格請求書の要件を満たしていません
        </div>
      )}

      {/* Invoice body */}
      <div className="invoice-body paper-sheet">
        <h1 className="invoice-title">
          {invoice.qualified ? '適格請求書' : '請求書'}
        </h1>

        <div className="invoice-meta">
          <div className="invoice-meta-left">
            <div className="invoice-to">
              <span className="invoice-label">請求先</span>
              <strong>{invoice.buyer.name ?? '—'} 御中</strong>
            </div>
          </div>
          <div className="invoice-meta-right">
            <div><span className="invoice-label">発行者</span>{invoice.issuer.name}</div>
            {invoice.issuer.invoiceRegistrationNumber && (
              <div>
                <span className="invoice-label">登録番号</span>
                {invoice.issuer.invoiceRegistrationNumber}
              </div>
            )}
            {invoice.order.orderNo && (
              <div><span className="invoice-label">注文番号</span>{invoice.order.orderNo}</div>
            )}
            {invoice.order.orderedAt && (
              <div><span className="invoice-label">注文日</span>{invoice.order.orderedAt}</div>
            )}
          </div>
        </div>

        {/* Line items */}
        <table className="invoice-table">
          <thead>
            <tr>
              <th>品目</th>
              <th style={{ textAlign: 'center' }}>数量</th>
              <th style={{ textAlign: 'right' }}>単価(税込)</th>
              <th style={{ textAlign: 'right' }}>小計(税込)</th>
              <th style={{ textAlign: 'center' }}>税率</th>
            </tr>
          </thead>
          <tbody>
            {invoice.items.map((item, i) => (
              <tr key={i}>
                <td>{item.productTitle}</td>
                <td style={{ textAlign: 'center' }}>{item.quantity}</td>
                <td style={{ textAlign: 'right' }}>{formatYenPrint(item.unitPriceTaxIncluded)}</td>
                <td style={{ textAlign: 'right' }}>{formatYenPrint(item.subtotalTaxIncluded)}</td>
                <td style={{ textAlign: 'center' }}>{item.taxRate}%</td>
              </tr>
            ))}
          </tbody>
        </table>

        {/* Tax rate breakdown */}
        {invoice.taxRateBreakdown.length > 0 && (
          <div className="invoice-breakdown">
            <div className="invoice-breakdown-title">税率別内訳</div>
            {invoice.taxRateBreakdown.map((row, i) => (
              <div key={i} className="invoice-breakdown-row">
                <span>{row.taxRate}% 対象</span>
                <span>{formatYenPrint(row.taxableAmountTaxIncluded)}</span>
                <span>消費税 {formatYenPrint(row.taxAmount)}</span>
              </div>
            ))}
          </div>
        )}

        {/* Total */}
        <div className="invoice-total">
          <span>合計(税込)</span>
          <strong>{formatYenPrint(invoice.totalTaxIncluded)}</strong>
        </div>
      </div>
    </div>
  );
}
