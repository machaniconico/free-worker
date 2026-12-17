import { useEffect, useState } from 'react';
import { Link, useParams } from 'react-router-dom';
import { api } from '../api.js';
import { formatYenPrint } from '../lib/format.js';

type PrintKind = 'receipt' | 'delivery-note';
type DeliveryChannel = 'electronic' | 'paper';

interface PrintView {
  docNo: string | null;
  orderNo: string;
  issued: boolean;
  issuedOn: string;
  deliveryChannel: DeliveryChannel;
  transactionDate: string;
  issuerName: string | null;
  buyerName: string | null;
  amountTaxIncluded: number;
  taxAmount: number | null;
  items: { id: number; productTitle: string; quantity: number; subtotalTaxIncluded: number; taxRate: number }[];
  perRate: { taxRate: number; taxAmount: number; taxableAmountTaxIncluded: number }[];
  qualifiedInvoice: { qualified: boolean; missing: string[]; registrationNo: string | null };
  stampDuty: { required: boolean; checked: boolean; amount: number; basisAmount: number; note: string };
  payment: {
    receivedOn: string | null;
    net: number;
    fee: number;
    withholding: number;
    methods: { method: string; amount: number }[];
  };
  printLines: string[];
  warnings: string[];
  blockers: string[];
  canIssue: boolean;
  issuedHistory: { docNo: string } | null;
}

const CHECK_MESSAGES: Record<string, string> = {
  issuer_name: '発行者名',
  registration_number: '有効な登録番号',
  registration_effective_date: '取引日に有効なインボイス登録',
  taxable_issuer: '課税事業者の設定',
  transaction_date: '取引年月日',
  transaction_details: '取引内容',
  reduced_rate_mark: '軽減税率対象品目の確認',
  per_rate_totals: '税率別の対価と適用税率',
  per_rate_tax: '税率別の消費税額',
  recipient_name: '宛先名',
};

const MESSAGES: Record<string, string> = {
  before_registration_effective_date: '取引日はインボイスの登録日より前です。',
  incomplete_line_data: '取引明細が揃っていません。',
  inconsistent_tax_amount: '記録された消費税額が対価や税率と整合しないため、区分して記載できません。',
  reconciliation_mismatch: '入金・手数料・源泉徴収の合計が受注金額と一致しません。',
  partial_payment: '一部入金を表示しています。',
  payment_method_unknown: '決済方法が記録されていません。',
  mixed_payment_methods: '複数の決済方法があります。紙交付の印紙税は記載された非カード分で確認してください。',
  future_issue_date: '発行日は本日までの日付を指定してください。',
  order_cancelled: '取り消し済みの受注です。',
  order_refunded: '返金の記録がある受注です。',
  no_verified_payment: 'この発行日までの入金が記録されていません。',
  payment_not_reconciled: '入金の消込内容を確認してください。',
  transaction_date_missing: '有効な取引日を確認できません。',
  invalid_amount: '書類の金額が無効です。',
};

type StampDuty = PrintView['stampDuty'];

/**
 * 印紙税メモが発行者向けか。未確認(ルールパックなし)と課税(紙交付で印紙が必要)のメモは
 * 発行者への確認依頼なので、紙面に載せず画面の操作欄だけに出す。
 */
export function isIssuerStampNote(stampDuty: StampDuty): boolean {
  return !stampDuty.checked || stampDuty.required;
}

/** 紙面(PDF)に載せる行。顧客向けの非課税注記等だけを残し、発行者向けの印紙税メモとカード利用の重複を除く。 */
export function sheetPrintLines(view: Pick<PrintView, 'printLines' | 'stampDuty'>): string[] {
  const issuerNote = isIssuerStampNote(view.stampDuty) ? view.stampDuty.note : null;
  return view.printLines.filter((line) => line !== 'クレジットカード利用' && line !== issuerNote);
}

function methodName(method: string) {
  const names: Record<string, string> = {
    credit_card: 'クレジットカード利用', bank_transfer: '銀行振込', cash: '現金', unknown: '決済方法未記録',
  };
  return names[method] ?? method;
}

export function DocumentPrintPage({ kind }: { kind: PrintKind }) {
  const { orderId } = useParams<{ orderId: string }>();
  const [draft, setDraft] = useState<PrintView | null>(null);
  const [issued, setIssued] = useState<PrintView | null>(null);
  const [channel, setChannel] = useState<DeliveryChannel>('electronic');
  const [issuedOn, setIssuedOn] = useState('');
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const title = kind === 'receipt' ? '領収書' : '納品書';
  const endpoint = '/api/print/' + kind + '/' + orderId;

  useEffect(() => {
    let active = true;
    setLoading(true);
    setDraft(null);
    setIssued(null);
    setError('');
    const query = new URLSearchParams({ deliveryChannel: channel });
    if (issuedOn) query.set('issuedOn', issuedOn);
    api.get<PrintView>(endpoint + '?' + query)
      .then((data) => { if (active) setDraft(data); })
      .catch(async (problem: unknown) => {
        if (!active) return;
        try {
          const historical = await api.get<PrintView>(endpoint + '?issued=true');
          if (active) setIssued(historical);
        } catch {
          if (active) setError(String(problem));
        }
      })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [channel, issuedOn, endpoint]);

  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError('');
    try {
      await action();
    } catch (problem) {
      setError(String(problem));
    } finally {
      setBusy(false);
    }
  };

  const issue = () => void run(async () => {
    const result = await api.post<PrintView>(endpoint, {
      deliveryChannel: channel,
      issuedOn: issuedOn || undefined,
    });
    setIssued(result);
  });

  const view = issued ?? draft;
  const isReceipt = kind === 'receipt';
  return (
    <div className="invoice-wrap">
      <section className="invoice-screen-header" aria-label={title + 'の操作'}>
        {!issued && <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap' }}>
          <label className="field">
            <span>交付方法</span>
            <select disabled={busy} value={channel} onChange={(event) => setChannel(event.target.value as DeliveryChannel)}>
              <option value="electronic">電子</option>
              <option value="paper">紙</option>
            </select>
          </label>
          <label className="field">
            <span>発行日</span>
            <input aria-label="発行日" type="date" disabled={busy} value={issuedOn || draft?.issuedOn || ''}
              onChange={(event) => setIssuedOn(event.target.value)} />
          </label>
        </div>}
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          {issued && <button type="button" className="btn primary" disabled={busy}
            onClick={() => void run(api.printCurrentView)}>印刷 / PDF保存</button>}
          {!issued && draft?.issuedHistory &&
            <button type="button" className="btn primary" disabled={busy}
              onClick={() => void run(async () => setIssued(await api.get<PrintView>(endpoint + '?issued=true')))}>
              発行済みを表示 {draft.issuedHistory.docNo}
            </button>}
          {!issued && !draft?.issuedHistory &&
            <button type="button" className="btn primary" disabled={loading || busy || !draft?.canIssue} onClick={issue}>発番・発行</button>}
          {issued && <button type="button" className="btn" disabled={busy}
            onClick={() => {
              if (!draft?.issuedHistory && issued.docNo && draft) {
                setDraft({ ...draft, issuedHistory: { docNo: issued.docNo } });
              }
              setIssued(null);
            }}>現在のプレビュー</button>}
          <Link className="btn" to="/sales">売上一覧に戻る</Link>
        </div>
        {isReceipt && issued?.deliveryChannel === 'electronic' && <p>
          電子交付として発行済みです。この画面から紙で交付する場合は印紙税の扱いを確認してください。
        </p>}
        {loading && <p role="status">読み込み中…</p>}
        {error && <p className="error" role="alert">{error}</p>}
        {view && !view.qualifiedInvoice.qualified && <p>
          適格請求書の記載要件の確認が必要です（{view.qualifiedInvoice.missing.map((key) => CHECK_MESSAGES[key] ?? key).join('、')}）。
        </p>}
        {view && [...view.blockers, ...view.warnings].length > 0 &&
          <ul>{[...view.blockers, ...view.warnings].map((key) => <li key={key}>{MESSAGES[key] ?? key}</li>)}</ul>}
        {isReceipt && view?.stampDuty.required && <p role="status">印紙税 {formatYenPrint(view.stampDuty.amount)}（判定金額 {formatYenPrint(view.stampDuty.basisAmount)}）</p>}
        {isReceipt && view && isIssuerStampNote(view.stampDuty) && <p role="status">{view.stampDuty.note}</p>}
      </section>
      {view && <article className="invoice-body paper-sheet">
        <h1 className="invoice-title">{title}</h1>
        {!view.issued && <p><strong>プレビュー・未発行</strong></p>}
        <div className="invoice-meta">
          <div className="invoice-meta-left">
            <div className="invoice-to">{view.buyerName ? view.buyerName + ' 様' : '宛先未設定'}</div>
            {view.qualifiedInvoice.qualified && <div>適格請求書の記載要件を確認済み</div>}
          </div>
          <div className="invoice-meta-right">
            {view.docNo && <div><span className="invoice-label">書類番号</span>{view.docNo}</div>}
            <div><span className="invoice-label">発行日</span>{view.issuedOn}</div>
            <div><span className="invoice-label">交付方法</span>{view.deliveryChannel === 'paper' ? '紙' : '電子'}</div>
            <div><span className="invoice-label">取引日</span>{view.transactionDate}</div>
            <div><span className="invoice-label">注文番号</span>{view.orderNo}</div>
            <div><span className="invoice-label">発行者</span>{view.issuerName ?? '未設定'}</div>
            {view.qualifiedInvoice.registrationNo && <div><span className="invoice-label">登録番号</span>{view.qualifiedInvoice.registrationNo}</div>}
          </div>
        </div>
        {view.items.length > 0 && <table className="invoice-table">
          <thead><tr><th scope="col">品目</th><th scope="col">数量</th><th scope="col">小計（税込）</th></tr></thead>
          <tbody>{view.items.map((item) => <tr key={item.id}>
            <td>{item.productTitle}{item.taxRate === 8 && view.perRate.length > 0 ? ' ※' : ''}</td>
            <td>{item.quantity}</td><td>{formatYenPrint(item.subtotalTaxIncluded)}</td>
          </tr>)}</tbody>
        </table>}
        {view.perRate.length > 0 && <div className="invoice-breakdown">
          {view.perRate.map((rate) => <div className="invoice-breakdown-row" key={rate.taxRate}>
            <span>{rate.taxRate}%対象</span><span>{formatYenPrint(rate.taxableAmountTaxIncluded)}（税込）</span><span>消費税 {formatYenPrint(rate.taxAmount)}</span>
          </div>)}
        </div>}
        <div className="invoice-total"><span>{isReceipt ? '領収金額（税込）' : '合計（税込）'}</span>
          <strong>{formatYenPrint(view.amountTaxIncluded)}</strong>
        </div>
        {view.taxAmount !== null && <p>うち消費税等 {formatYenPrint(view.taxAmount)}</p>}
        {isReceipt && view.payment.receivedOn && <div>
          <p>最終入金日 {view.payment.receivedOn}</p>
          <ul>{view.payment.methods.map((method) => <li key={method.method}>{methodName(method.method)} {formatYenPrint(method.amount)}</li>)}</ul>
          {(view.payment.fee > 0 || view.payment.withholding > 0) && <p>
            実入金 {formatYenPrint(view.payment.net)} ／ 支払手数料 {formatYenPrint(view.payment.fee)} ／ 源泉徴収 {formatYenPrint(view.payment.withholding)}
          </p>}
        </div>}
        {/* 発行者向けの印紙税メモは画面の操作欄だけに出し、紙面(PDF)には載せない。 */}
        {sheetPrintLines(view).map((line) => <p key={line}>{line}</p>)}
      </article>}
    </div>
  );
}

export function ReceiptPrintPage() {
  return <DocumentPrintPage kind="receipt" />;
}
