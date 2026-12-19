import { useEffect, useState, type ReactNode } from 'react';
import { Link, useInRouterContext } from 'react-router-dom';
import { api } from '../api.js';
import { formatYen, toJapaneseError, todayStr } from '../lib/format.js';
import { yen } from '../lib/ledgerList.js';
import {
  summarizeDeductions, summarizeWithholding, unresolvedBadges, WITHHOLDING_STATUS_LABELS, yearRange,
  type ClosingPeriodsResponse, type DeductionRow, type ExportDiffResponse, type PackInputs,
  type ReceivedWithholdingReport, type SalarySlipRow, type StageBadge, type WithholdingSummary,
} from '../lib/wave11.js';

interface SheetRow {
  section: string;
  label: string;
  amount: string | null;
  sourceId: string;
  checkedOn: string | null;
  status: '転記候補' | '試算' | '要確認';
}
export interface Provisional {
  path: string;
  reason: string;
  overridden: boolean;
  reviewAfter: string | null;
}

export function ProvisionalNotice({items, context}: {items?: Provisional[]; context?: string}) {
  if (!items?.length) return null;
  return <section className="u-overflow-wrap-anywhere">
    <h3>{context} <span className="badge badge-warn">暫定値（要確認）</span></h3>
    <ul>{items.map(item => <li key={item.path}>
      <strong>{item.path}</strong>（{item.overridden ? '上書きあり' : '上書きなし'}）<br />
      {item.reason}<br />
      再確認の目安　{item.reviewAfter ? item.reviewAfter + ' 以降' : '未設定'}
    </li>)}</ul>
  </section>;
}

export function TaxWarnings({warnings, provisional}: {warnings: string[]; provisional?: Provisional[]}) {
  // 同じ暫定値の理由は詳細欄に一度だけ表示する。
  const other = warnings.filter(text => !provisional?.some(item =>
    text === `要確認: 暫定値を含みます（${item.path}）— ${item.reason}`));
  return <>
    {other.length > 0 && <ul>{other.map((text,i) => <li key={i}>{text}</li>)}</ul>}
    <ProvisionalNotice items={provisional} />
  </>;
}

export interface Sheet {
  provisional?: Provisional[];
  year: number;
  rulePackId: string | null;
  rulePackLocked: boolean | null;
  rows: SheetRow[];
  warnings: string[];
}

export function loadSheet(year: number, publish: (sheet: Sheet) => void, fail: (message: string) => void) {
  let active = true;
  void api.get<Sheet>('/api/tax-report/filing-sheet?year=' + year)
    .then(sheet => { if (active && sheet.year === year) publish(sheet); })
    .catch((err: unknown) => { if (active) fail(toJapaneseError(err)); });
  return () => { active = false; };
}

export function SheetContent({sheet}: {sheet: Sheet}) {
  const sections = new Map<string, SheetRow[]>();
  for (const row of sheet.rows) {
    if (!sections.has(row.section)) sections.set(row.section, []);
    sections.get(row.section)!.push(row);
  }
  return <>
    <h2>{sheet.year}年分 申告準備・転記シート</h2>
    <p>登録データに基づく申告準備資料です。転記前に帳簿・証明書・対象年分の公式様式と照合してください</p>
    <p>適用ルールパック　{sheet.rulePackId ? sheet.rulePackId + (sheet.rulePackLocked ? '（固定済み）' : '（未固定）') : '未収録'}</p>
    <TaxWarnings warnings={sheet.warnings} provisional={sheet.provisional} />
    {[...sections].map(([section, rows]) => <section className="card" key={section}>
      <h3>{section}</h3>
      <div className="table-wrap">
        <table className="data-table ledger-table" aria-label={section}>
          <thead><tr><th>項目</th><th className="num">金額（円）</th><th>状態</th><th>出典</th><th>確認日</th></tr></thead>
          <tbody>{rows.map((row,i) => <tr key={i}>
            <td>{row.label}</td><td className="num">{row.amount === null ? '' : yen(row.amount)}</td>
            <td><span className={row.status === '要確認' ? 'badge badge-warn' : 'badge'}>{row.status}</span></td>
            <td>{row.sourceId}</td><td>{row.checkedOn ?? '未確認'}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </section>)}
  </>;
}

/** 申告準備パック v2 の入力。取得に失敗した項目は null のまま残し、0件とは区別して表示する。 */
export interface PackData {
  year: number;
  closing: ClosingPeriodsResponse | null;
  diff: ExportDiffResponse | null;
  deductions: DeductionRow[] | null;
  withholding: WithholdingSummary | null;
}

export function loadPackData(year: number, publish: (data: PackData) => void) {
  let active = true;
  const range = yearRange(year);
  void Promise.allSettled([
    api.get<ClosingPeriodsResponse>('/api/closing/periods?year=' + year),
    api.get<ExportDiffResponse>('/api/accounting-export/diff?format=standard_journal&from=' + range.from + '&to=' + range.to),
    api.get<DeductionRow[]>('/api/tax-reserve/deductions?year=' + year),
    api.get<ReceivedWithholdingReport[]>('/api/received-withholding-reports?year=' + year),
    api.get<SalarySlipRow[]>('/api/salary-withholding-slips?year=' + year),
  ]).then(([closing, diff, deductions, reports, slips]) => {
    if (!active) return;
    publish({
      year,
      closing: closing.status === 'fulfilled' ? closing.value : null,
      diff: diff.status === 'fulfilled' ? diff.value : null,
      deductions: deductions.status === 'fulfilled' ? deductions.value : null,
      withholding: reports.status === 'fulfilled'
        ? summarizeWithholding(reports.value, slips.status === 'fulfilled' ? slips.value : []) : null,
    });
  });
  return () => { active = false; };
}

function PackLink({ to, children, className }: { to: string; children: ReactNode; className: string }) {
  // ルーターの外(静的描画・単体テスト)でも落ちないよう、通常のリンクにする。
  return useInRouterContext() ? <Link to={to} className={className}>{children}</Link> : <a href={to} className={className}>{children}</a>;
}

export function StageBadges({badges}: {badges: StageBadge[]}) {
  return <ul className="pack-badges" aria-label="各工程の未解決件数">
    {badges.map(b => <li key={b.id}>
      <PackLink to={b.href} className="pack-badge">
        <span>{b.label}</span>
        <span className={b.count === null ? 'badge badge-muted' : b.count > 0 ? 'badge badge-warn' : 'badge badge-ok'}>
          {b.count === null ? '取得不可' : b.count > 0 ? b.count + '件' : '済'}
        </span>
      </PackLink>
    </li>)}
  </ul>;
}

export function DeductionCertificates({rows}: {rows: DeductionRow[]}) {
  const sum = summarizeDeductions(rows);
  return <section className="card" aria-label="控除証明書の受領状況">
    <h3>控除証明書の受領状況　<small>{sum.received} / {sum.total}件 受領</small></h3>
    {rows.length === 0 ? <p>登録された所得控除はありません。</p> : <div className="table-wrap">
      <table className="data-table"><caption className="sr-only">控除証明書の受領状況</caption>
        <thead><tr><th>控除</th><th className="num">支払額</th><th className="num">控除額</th><th>証明書</th></tr></thead>
        <tbody>{rows.map(r => <tr key={r.id}>
          <td>{r.label}</td><td className="num">{formatYen(r.paidAmount)}</td>
          <td className="num">{r.deductibleAmount === null ? '' : formatYen(r.deductibleAmount)}</td>
          <td>{r.certificateReceivedFlag ? <span className="badge badge-ok">受領済み</span> : <span className="badge badge-warn">未受領</span>}</td>
        </tr>)}</tbody></table></div>}
    {sum.missing > 0 && <p className="muted">未受領の証明書は、届き次第「所得控除・納税積立」で受領済みにしてください。</p>}
  </section>;
}

export function WithholdingSummaryTable({summary}: {summary: WithholdingSummary}) {
  const empty = summary.rows.length === 0 && summary.salaryRows.length === 0;
  return <section className="card" aria-label="支払元別の源泉徴収額の照合">
    <h3>源泉徴収額の照合(支払元別)</h3>
    <p className="muted">支払調書の記載額と、売上の記録から計算した源泉徴収額を比べます。差があれば支払元に確認してください。</p>
    {empty ? <p>照合する支払調書・源泉徴収票が登録されていません。</p> : <div className="table-wrap">
      <table className="data-table"><caption className="sr-only">支払元別の源泉徴収額</caption>
        <thead><tr><th>支払元</th><th className="num">支払調書の源泉額</th><th className="num">売上記録の源泉額</th>
          <th className="num">入金時の源泉額</th><th className="num">差(調書−売上記録)</th><th>状態</th></tr></thead>
        <tbody>
          {summary.rows.map(r => <tr key={r.key}>
            <td>{r.payer}</td><td className="num">{formatYen(r.reported)}</td>
            <td className="num">{r.accrual === null ? '—' : formatYen(r.accrual)}</td>
            <td className="num">{r.cash === null ? '—' : formatYen(r.cash)}</td>
            <td className={r.diff ? 'num num-negative' : 'num'}>{r.diff === null ? '—' : formatYen(r.diff)}</td>
            <td><span className={r.status === 'matched' ? 'badge badge-ok' : r.status === 'discrepancy' ? 'badge badge-danger' : 'badge badge-warn'}>
              {WITHHOLDING_STATUS_LABELS[r.status]}</span></td></tr>)}
          {summary.salaryRows.map(r => <tr key={r.key}>
            <td>{r.payer}(給与・源泉徴収票)</td><td className="num">{formatYen(r.withheld)}</td>
            <td className="num">—</td><td className="num">—</td><td className="num">—</td>
            <td><span className="badge badge-muted">照合対象外</span></td></tr>)}
        </tbody>
        <tfoot><tr><td>合計</td><td className="num">{formatYen(summary.reportedTotal + summary.salaryTotal)}</td>
          <td className="num">{formatYen(summary.accrualTotal)}</td><td colSpan={3}></td></tr></tfoot>
      </table></div>}
  </section>;
}

/** 申告準備パック v2: 各工程の未解決件数・控除証明書・源泉徴収の照合。読み取り専用で、移動リンクのみ持つ。 */
export function PackV2({data, sheetNeedsReview, today}: {data: PackData | null; sheetNeedsReview: number | null; today?: string}) {
  if (!data) return <p role="status">申告準備の状況を集計中…</p>;
  const inputs: PackInputs = {
    year: data.year, today: today ?? todayStr(), closing: data.closing, diff: data.diff,
    deductions: data.deductions, withholding: data.withholding, sheetNeedsReview,
  };
  return <div className="pack-v2">
    <h3>申告前の確認(未解決の件数)</h3>
    <StageBadges badges={unresolvedBadges(inputs)} />
    {data.deductions ? <DeductionCertificates rows={data.deductions} /> : <p role="alert">控除証明書の状況を取得できませんでした。</p>}
    {data.withholding ? <WithholdingSummaryTable summary={data.withholding} /> : <p role="alert">源泉徴収額の照合を取得できませんでした。</p>}
  </div>;
}

export function TaxFilingSheetPanel({year}: {year: number}) {
  const [sheet, setSheet] = useState<Sheet | null>(null);
  const [pack, setPack] = useState<PackData | null>(null);
  const [error, setError] = useState('');
  useEffect(() => loadSheet(year, setSheet, setError), [year]);
  useEffect(() => { setPack(null); return loadPackData(year, setPack); }, [year]);
  const current = sheet?.year === year ? sheet : null;
  const needsReview = current ? current.rows.filter(r => r.status === '要確認').length : null;
  return <section role="tabpanel" id="tax-panel-filing-sheet" aria-labelledby="tax-tab-filing-sheet">
    {error ? <p role="alert">{error}</p> : current ? <>
      <SheetContent sheet={current} />
      <PackV2 data={pack?.year === year ? pack : null} sheetNeedsReview={needsReview} />
    </> : <p role="status">読み込み中…</p>}
  </section>;
}
