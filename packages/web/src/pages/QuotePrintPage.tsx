import { useEffect, useState } from 'react';
import { useParams } from 'react-router-dom';
import { api } from '../api.js';
import { formatYenPrint } from '../lib/format.js';

type QuoteStatus = 'draft' | 'sent' | 'accepted' | 'declined' | 'expired' | 'converted';

interface QuoteItem {
  id?: string | number;
  productId?: string | number | null;
  description?: string | null;
  quantity: number;
  unitPriceTaxIncluded: number;
  subtotalTaxIncluded?: number;
}

interface Quote {
  id: string | number;
  quoteNo: string;
  customerId?: string | number | null;
  issuedAt: string;
  validUntil?: string | null;
  status: QuoteStatus;
  subtotalTaxIncluded: number;
  taxAmount?: number | null;
  note?: string | null;
  convertedOrderId?: string | number | null;
  createdAt: string;
  items: QuoteItem[];
}

interface Profile {
  tradeName?: string | null;
  invoiceRegistrationNumber?: string | null;
}

interface Customer {
  displayName?: string | null;
}

function itemSubtotal(item: QuoteItem): number {
  return item.subtotalTaxIncluded ?? item.quantity * item.unitPriceTaxIncluded;
}

function quoteLoadErrorMessage(e: unknown): string {
  const data = (e as { data?: { error?: string } })?.data;
  if (data?.error === 'not_found') return '見積書が見つかりません。';
  return String(e);
}

export function QuotePrintPage() {
  const { id } = useParams<{ id: string }>();
  const [quote, setQuote] = useState<Quote | null>(null);
  const [profile, setProfile] = useState<Profile | null>(null);
  const [customer, setCustomer] = useState<Customer | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    if (!id) {
      setError('見積IDが指定されていません。');
      setLoading(false);
      return;
    }

    let cancelled = false;

    async function load() {
      setLoading(true);
      setError(null);
      try {
        const loadedQuote = await api.get<Quote>(`/api/quotes/${id}`);
        if (cancelled) return;
        setQuote(loadedQuote);

        const [profiles, loadedCustomer] = await Promise.all([
          api.get<Profile[]>('/api/profile').catch(() => [] as Profile[]),
          loadedQuote.customerId != null
            ? api.get<Customer>(`/api/customers/${loadedQuote.customerId}`).catch(() => null)
            : Promise.resolve(null),
        ]);
        if (cancelled) return;
        setProfile(profiles[0] ?? null);
        setCustomer(loadedCustomer);
      } catch (e: unknown) {
        if (!cancelled) setError(quoteLoadErrorMessage(e));
      } finally {
        if (!cancelled) setLoading(false);
      }
    }

    void load();

    return () => {
      cancelled = true;
    };
  }, [id]);

  if (loading) return <p style={{ padding: 32, color: 'var(--muted)' }}>読み込み中…</p>;
  if (error) return <p style={{ padding: 32, color: 'var(--danger)' }}>エラー: {error}</p>;
  if (!quote) return <p style={{ padding: 32, color: 'var(--muted)' }}>見積書が見つかりません。</p>;

  const buyerName = customer?.displayName ?? (quote.customerId != null ? `顧客ID: ${quote.customerId}` : '—');

  return (
    <div className="invoice-wrap">
      <div className="invoice-screen-header">
        <button className="btn primary" onClick={() => window.print()}>
          印刷 / PDF保存
        </button>
        <a href="/quotes" className="btn" style={{ marginLeft: 8 }}>← 見積一覧に戻る</a>
      </div>

      <div className="invoice-body paper-sheet">
        <h1 className="invoice-title">見積書</h1>

        <div className="invoice-meta">
          <div className="invoice-meta-left">
            <div className="invoice-to">
              <span className="invoice-label">宛先</span>
              <strong>{buyerName} 御中</strong>
            </div>
          </div>
          <div className="invoice-meta-right">
            <div><span className="invoice-label">発行者</span>{profile?.tradeName ?? '—'}</div>
            {profile?.invoiceRegistrationNumber && (
              <div>
                <span className="invoice-label">登録番号</span>
                {profile.invoiceRegistrationNumber}
              </div>
            )}
            <div><span className="invoice-label">見積番号</span>{quote.quoteNo}</div>
            <div><span className="invoice-label">発行日</span>{quote.issuedAt}</div>
            <div><span className="invoice-label">有効期限</span>{quote.validUntil ?? '—'}</div>
          </div>
        </div>

        <table className="invoice-table">
          <thead>
            <tr>
              <th>品目</th>
              <th style={{ textAlign: 'center' }}>数量</th>
              <th style={{ textAlign: 'right' }}>単価(税込)</th>
              <th style={{ textAlign: 'right' }}>小計(税込)</th>
            </tr>
          </thead>
          <tbody>
            {quote.items.map((item, i) => (
              <tr key={item.id ?? i}>
                <td>{item.description ?? (item.productId != null ? `商品ID: ${item.productId}` : '—')}</td>
                <td style={{ textAlign: 'center' }}>{item.quantity}</td>
                <td style={{ textAlign: 'right' }}>{formatYenPrint(item.unitPriceTaxIncluded)}</td>
                <td style={{ textAlign: 'right' }}>{formatYenPrint(itemSubtotal(item))}</td>
              </tr>
            ))}
          </tbody>
        </table>

        <div className="invoice-breakdown">
          <div className="invoice-breakdown-title">税額</div>
          <div className="invoice-breakdown-row">
            <span>消費税</span>
            <span>{quote.taxAmount != null ? formatYenPrint(quote.taxAmount) : '—'}</span>
          </div>
        </div>

        {quote.note && (
          <div className="invoice-breakdown">
            <div className="invoice-breakdown-title">備考</div>
            <div>{quote.note}</div>
          </div>
        )}

        <div className="invoice-total">
          <span>合計(税込)</span>
          <strong>{formatYenPrint(quote.subtotalTaxIncluded)}</strong>
        </div>
      </div>
    </div>
  );
}
