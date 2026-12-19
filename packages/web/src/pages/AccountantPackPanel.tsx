import { useEffect, useState } from 'react';
import { api, generateAccountantPack, isTauriDesktop, type AccountantPackResult } from '../api.js';
import { formatYen, toJapaneseError } from '../lib/format.js';
import { PERIOD_STATUS_CLASS, PERIOD_STATUS_LABELS, type ExportFormat, type PeriodStatus } from '../lib/wave11.js';
import { TaxWarnings } from './TaxFilingSheetPanel.js';

const formats: Record<ExportFormat, string> = {
  standard_journal: '標準仕訳', freee: 'freee会計', mf_cloud: 'マネーフォワード クラウド', yayoi: '弥生会計',
};
const checks: Record<string, string> = {
  unfiled_inbox: '未整理の証憑（全年）',
  unmatched_deposits: '未消込の入金',
  journal_export_diff: '未出力・変更済みの仕訳',
  withholding_report_discrepancy: '受領した支払調書の差異',
  missing_deduction_certificates: '未受領の控除証明書',
  legacy_refund_unknown_amount: '返金額が不明な注文',
  expenses_without_evidence: '証憑未添付の経費',
  provisional_rules: '暫定値・未収録の税制ルール',
};

interface Preflight {
  closure: { status: PeriodStatus };
  summary: { blockers: number; warnings: number; readyToClose: boolean };
  items: {
    key: string; severity: 'blocker' | 'warning'; count: number; sourceId: string | null;
    samples: { id: number | string; label: string }[]; truncated: boolean;
  }[];
  notice: string;
}

interface Preview {
  files: { name: string; rows: number | null; bytes: number; sha256: string }[];
  packDigest: string;
  isProvisionalDraft: boolean;
  summary: {
    sales: { totalTaxIncluded: number; taxAmount: number; withholdingTax: number };
    expenses: { totalTaxIncluded: number };
    grossProfit: number;
    journal: { debitTotal: number; creditTotal: number };
  };
  warnings: string[];
}

export function PreflightReport({ report }: { report: Preflight }) {
  const { closure: { status }, summary, items, notice } = report;
  return <>
    <div className="u-d-flex u-wrap u-align-items-center u-gap-12 u-mb-12" role="status">
      <strong>{summary.readyToClose ? '年次締め可能' : '年次締め前に対応が必要です'}</strong>
      <span className={PERIOD_STATUS_CLASS[status]}>{PERIOD_STATUS_LABELS[status]}</span>
      <span>ブロッカー {summary.blockers}件</span><span>警告 {summary.warnings}件</span>
    </div>
    <div className="table-wrap" tabIndex={0} role="region" aria-label="診断結果">
      <table className="data-table">
        <thead><tr>
          <th scope="col">診断項目</th><th scope="col">重要度</th>
          <th scope="col" className="num">件数</th><th scope="col">出典 ID</th>
        </tr></thead>
        <tbody>{items.map(item => <tr key={item.key}>
          <td>{checks[item.key] ?? item.key}
            {item.samples.length > 0 && <details className="u-overflow-wrap-anywhere">
              <summary>該当例（{item.truncated && '先頭'}{item.samples.length}件）</summary>
              <ul>{item.samples.map(sample => <li key={sample.id}>
                {sample.label}{!sample.label.endsWith('#' + sample.id) && <>（ID {sample.id}）</>}
              </li>)}</ul>
            </details>}
          </td>
          <td><span className={!item.count ? 'badge badge-muted' :
            item.severity === 'blocker' ? 'badge badge-danger' : 'badge badge-warn'}>
            {item.severity === 'blocker' ? 'ブロッカー' : '警告'}
          </span></td>
          <td className="num">{item.count}</td><td>{item.sourceId ?? '—'}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="u-color-muted">{notice}</p>
  </>;
}

export function PackPreview({ preview }: { preview: Preview }) {
  const { files, summary: { sales, expenses, grossProfit, journal } } = preview;
  return <>
    <div className="card-header" role="status">
      <h3>出力内容（{files.length}ファイル）</h3>
      {preview.isProvisionalDraft && <span className="badge badge-warn">未確定版（DRAFT）</span>}
    </div>
    <div className="form-grid">
      <ul className="kv">
        <li><span>売上（税込）</span><b>{formatYen(sales.totalTaxIncluded)}</b></li>
        <li><span>経費（税込）</span><b>{formatYen(expenses.totalTaxIncluded)}</b></li>
        <li><span>粗利益</span><b>{formatYen(grossProfit)}</b></li>
      </ul>
      <ul className="kv">
        <li><span>売上の消費税額</span><b>{formatYen(sales.taxAmount)}</b></li>
        <li><span>源泉徴収税額</span><b>{formatYen(sales.withholdingTax)}</b></li>
      </ul>
      <ul className="kv">
        <li><span>借方合計</span><b>{formatYen(journal.debitTotal)}</b></li>
        <li><span>貸方合計</span><b>{formatYen(journal.creditTotal)}</b></li>
      </ul>
    </div>
    <TaxWarnings warnings={preview.warnings} />
    <div className="table-wrap u-mt-16" tabIndex={0} role="region" aria-label="ファイル一覧">
      <table className="data-table">
        <thead><tr>
          <th scope="col">ファイル名</th><th className="num" scope="col">行数</th>
          <th className="num" scope="col">バイト数</th>
        </tr></thead>
        <tbody>{files.map(file => <tr key={file.name}>
          <td>{file.name}
            <details>
              <summary aria-label={file.name + ' の SHA-256'}>SHA-256</summary>
              <code>{file.sha256}</code>
            </details>
          </td>
          <td className="num">{file.rows ?? '—'}</td>
          <td className="num">{file.bytes.toLocaleString('ja-JP')}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <p>パックの識別値（SHA-256） <code>{preview.packDigest}</code></p>
  </>;
}

// A failed preview must leave the independent closing diagnosis available.
function useReport<T>(path: string, revision: number) {
  const [result, setResult] = useState<{ path: string; revision: number; data?: T; error?: string }>();
  useEffect(() => {
    let active = true;
    setResult(undefined);
    void api.get<T>(path).then(
      data => { if (active) setResult({ path, revision, data }); },
      err => { if (active) setResult({ path, revision, error: toJapaneseError(err) }); },
    );
    return () => { active = false; };
  }, [path, revision]);
  return result?.path === path && result.revision === revision ? result : undefined;
}

export function AccountantPackPanel({ year }: { year: number }) {
  const [format, setFormat] = useState<ExportFormat>('standard_journal');
  const [includeEncryptedEvidence, setInclude] = useState(false);
  const [passphrase, setPassphrase] = useState('');
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<{ message: string; stale: boolean }>();
  const [result, setResult] = useState<AccountantPackResult>();
  const query = 'year=' + year + '&format=' + format;
  const diagnosis = useReport<Preflight>('/api/closing/preflight?' + query, revision);
  const preview = useReport<Preview>('/api/accountant-pack/preview?' + query +
    '&includeEncryptedEvidence=' + includeEncryptedEvidence, revision);
  const desktop = isTauriDesktop();
  const tooShort = includeEncryptedEvidence && Array.from(passphrase).length < 8;
  const canWrite = desktop && !busy && !tooShort && !failure?.stale && !!preview?.data?.files.length;

  function resetOutput() {
    setResult(undefined);
    setFailure(undefined);
    setPassphrase('');
  }

  function refresh() {
    resetOutput();
    setRevision(n => n + 1);
  }

  async function writePack() {
    if (!canWrite || !preview?.data) return;
    setBusy(true);
    setFailure(undefined);
    setResult(undefined);
    try {
      const outcome = await generateAccountantPack({
        year, format, expectedDigest: preview.data.packDigest, includeEncryptedEvidence,
        ...(includeEncryptedEvidence ? { passphrase } : {}),
      });
      setResult(outcome);
      if (!outcome.cancelled) setPassphrase('');
    } catch (err) {
      const code = (err as { data?: { error?: string } })?.data?.error;
      setFailure({ message: toJapaneseError(err), stale: code === 'pack_preview_stale' });
      if (code === 'pack_confidentiality_check_failed') setPassphrase('');
    } finally {
      setBusy(false);
    }
  }

  return <div id="tax-panel-accountant-pack" role="tabpanel" aria-labelledby="tax-tab-accountant-pack"
    className="u-overflow-wrap-anywhere">
    <section className="card">
      <div className="card-header">
        <h2>{year}年の年次決算プリフライト診断</h2>
        <label className="field field-stack u-min-width-0"><span>仕訳形式</span>
          <select value={format} disabled={busy} onChange={e => {
            setFormat(e.target.value as ExportFormat);
            refresh();
          }}>
            {Object.entries(formats).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
          </select>
        </label>
      </div>
      {diagnosis?.error ? <div role="alert">{diagnosis.error} <button type="button" className="btn"
        disabled={busy} onClick={refresh}>再診断</button></div> :
        diagnosis?.data ? <PreflightReport report={diagnosis.data} /> : <p role="status">診断中です…</p>}
    </section>
    <section className="card">
      <h2>税理士渡しパックのプレビュー</h2>
      <label className="u-d-flex u-align-items-center u-gap-8">
        <input type="checkbox" checked={includeEncryptedEvidence} disabled={busy}
          onChange={e => { setInclude(e.target.checked); resetOutput(); }} />
        証憑原本を暗号化して同梱する
      </label>
      {includeEncryptedEvidence && <div className="u-mt-12">
        <label className="field field-stack"><span>暗号化パスフレーズ</span>
          <input type="password" autoComplete="new-password" minLength={8} required disabled={busy}
            aria-describedby="pack-pass-help" aria-invalid={tooShort && !!passphrase}
            value={passphrase} onChange={e => setPassphrase(e.target.value)} />
        </label>
        <p id="pack-pass-help" className={tooShort && passphrase ? 'u-color-danger' : 'u-color-muted'}>
          8文字以上で入力してください。DB・監査ログには保存しません。暗号化の対象は証憑原本のみです。
        </p>
      </div>}
      {preview?.error ? <p role="alert">{preview.error}</p> :
        preview?.data ? <PackPreview preview={preview.data} /> : <p role="status">プレビューを作成中です…</p>}
      {!desktop && <p>保存先の選択と書き出しはデスクトップ版専用です。</p>}
      {failure && <p role="alert" className="u-color-danger">{failure.message}</p>}
      <div className="u-d-flex u-wrap u-gap-8 u-mt-12">
        <button type="button" className="btn" disabled={busy || !preview} onClick={refresh}>再プレビュー</button>
        <button type="button" className="btn primary" disabled={!canWrite} onClick={writePack}>
          保存先フォルダを選んで書き出し
        </button>
      </div>
      <div role="status">
        {busy && <p>保存先の選択・書き出し中です…</p>}
        {result && (result.cancelled ? <p>書き出しをキャンセルしました。</p> : <>
          <p><strong>{result.dirName}</strong> に{result.fileCount}ファイルを書き出しました。</p>
          <p>MANIFEST.json の SHA-256 <code>{result.manifestSha256}</code></p>
        </>)}
      </div>
    </section>
  </div>;
}
