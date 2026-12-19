import { useId, type ReactNode } from 'react';
import { Link, useInRouterContext } from 'react-router-dom';
import { formatYen } from '../lib/format.js';

export interface TrendMonth {
  month: string; salesTaxIncluded: number; expenseTaxIncluded: number; net: number;
  orderCount: number; expenseCount: number;
}
export interface AgingBucket { label: string; amount: number; count: number }
export interface HistoryMonth { month: string; net: number; partial: boolean; inflow: number; outflow: number }
type Balance = {
  month: string; closingBalance: number | null;
  openingBalance?: number | null; inflow?: number | null; outflow?: number | null;
};

function Drill({ to, label, children }: { to: string; label: string; children: ReactNode }) {
  return useInRouterContext() ? <Link to={to} aria-label={label}>{children}</Link>
    : <a href={to} aria-label={label}>{children}</a>;
}

function Hatch({ id, reverse = false }: { id: string; reverse?: boolean }) {
  return <defs><pattern id={id} patternTransform={reverse ? 'rotate(90)' : undefined} patternUnits="userSpaceOnUse" width="6" height="6">
    <rect width="6" height="6" fill="var(--panel)" />
    <path d="M-1 1L1 -1M0 6L6 0M5 7L7 5" stroke="currentColor" strokeWidth="2" />
  </pattern></defs>;
}

// Only pixel coordinates are scaled. All amounts come directly from the reports.
function scale(values: number[]) {
  const min = Math.min(0, ...values);
  const max = Math.max(0, ...values);
  return (v: number) => 158 - 140 * (v - min) / (max - min || 1);
}
const dashboard = (m: string) => '/dashboard?month=' + m;
const empty = <p className="muted">該当なし</p>;

export function MonthlyTrendChart({ months }: { months: TrendMonth[] }) {
  const id = useId();
  if (!months.length) return empty;
  const series = (m: TrendMonth) => [m.salesTaxIncluded, m.expenseTaxIncluded, m.net];
  const y = scale(months.flatMap(series));
  const width = months.length * 60;
  return <figure className="ledger-chart">
    <figcaption>左から売上（藍）・経費（斜線）・差引（墨）。月を選ぶと月次収支を表示します。</figcaption>
    {!months.some(m => m.orderCount || m.expenseCount) && <p>期間内の取引は未登録です。</p>}
    <div className="u-overflow-x-auto">
      <svg width={width} height="190" viewBox={'0 0 ' + width + ' 190'} role="group" aria-label="月別の売上・経費・差引">
        <Hatch id={id} />
        <path d={'M0 '+y(0)+'h'+width} stroke="var(--rule)" />
        {months.map((m, i) => <Drill key={m.month} to={dashboard(m.month)} label={m.month+' 差引 '+formatYen(m.net)}>
          <g transform={'translate('+i*60+' 0)'}>
            <title>{m.month+' 売上 '+formatYen(m.salesTaxIncluded)+' 経費 '+formatYen(m.expenseTaxIncluded)+' 差引 '+formatYen(m.net)}</title>
            <rect className="chart-hit" width="60" height="190" />
            {series(m).map((v,j) => <rect key={j} x={8+j*15} width="13" y={Math.min(y(0),y(v))}
              height={Math.abs(y(v)-y(0))} fill={['var(--accent)','url(#'+id+')','var(--text)'][j]} />)}
            <text x="30" y="181">{m.month.slice(2).replace('-', '/')}</text>
          </g>
        </Drill>)}
      </svg>
    </div>
    <div className="table-wrap"><table className="data-table" aria-label="月次収支（税込）">
      <thead><tr><th>月</th><th>売上</th><th>経費</th><th>差引</th></tr></thead>
      <tbody>{months.map(m => <tr key={m.month}>
        <th scope="row"><Drill to={dashboard(m.month)} label={m.month}>{m.month}</Drill></th>
        <td><Drill to={'/sales?month='+m.month} label={m.month+' 売上明細'}>{m.orderCount ? formatYen(m.salesTaxIncluded) : '未登録'}</Drill></td>
        <td><Drill to={'/expenses?month='+m.month} label={m.month+' 経費明細'}>{m.expenseCount ? formatYen(m.expenseTaxIncluded) : '未登録'}</Drill></td>
        <td>{formatYen(m.net)}</td>
      </tr>)}</tbody>
    </table></div>
  </figure>;
}

function agingLabel(id: string) {
  if (id === '90+') return '91日以上';
  if (/^\d+\+$/.test(id)) return id.slice(0, -1) + '日以上';
  return /^\d+-\d+$/.test(id) ? id.replace('-', '〜') + '日' : id;
}

export function AgingChart({ buckets, total }: { buckets: AgingBucket[]; total: { count: number; amount: number } }) {
  const id = useId();
  const matches = buckets.reduce((sum, b) => sum + b.amount, 0) === total.amount &&
    buckets.reduce((sum, b) => sum + b.count, 0) === total.count;
  if (matches && !total.count && !total.amount) return empty;
  const fills = ['var(--accent)', 'url(#'+id+')', 'var(--text)', 'var(--danger)', 'url(#'+id+'-reverse)'];
  let cumulative = 0;
  const target = (b: AgingBucket) => '/dashboard?bucket=' + encodeURIComponent(b.label);
  let offset = 0;
  return <figure className="ledger-chart">
    <figcaption>未入金額の構成比（左から経過日数順）。区分を選ぶと督促候補を絞り込みます。</figcaption>
    {!matches && <p role="alert" className="error">区分の合計が全体と一致しません。下の数値表を確認してください。</p>}
    {matches && total.amount > 0 && <svg viewBox="0 0 720 52" role="group" aria-label="売掛金エイジング 横積み棒グラフ">
      <Hatch id={id} />
      <Hatch id={id+'-reverse'} reverse />
      {buckets.map((b,i) => {
        const x = offset;
        cumulative += b.amount;
        offset = cumulative / total.amount * 720;
        const width = offset - x;
        const label = agingLabel(b.label);
        return width > 0 && <Drill key={b.label} to={target(b)} label={label+' '+formatYen(b.amount)}>
          <title>{label+' '+formatYen(b.amount)}</title>
          <rect x={x} width={width} height="52" stroke="var(--panel)" fill={fills[i % fills.length]} />
          {width > 88 && <text x={x+width/2} y="31" className="bucket-label">{label}</text>}
        </Drill>;
      })}
    </svg>}
    <div className="table-wrap"><table className="data-table" aria-label="経過日数別の売掛金">
      <thead><tr><th>経過日数</th><th>件数</th><th>金額（税込）</th></tr></thead>
      <tbody>{buckets.map(b => <tr key={b.label}><th scope="row"><Drill to={target(b)} label={agingLabel(b.label)}>{agingLabel(b.label)}</Drill></th>
        <td>{b.count}件</td><td>{formatYen(b.amount)}</td></tr>)}</tbody>
      <tfoot><tr><th>合計</th><td>{total.count}件</td><td>{formatYen(total.amount)}</td></tr></tfoot>
    </table></div>
  </figure>;
}

export function CashflowChart({ history, months, safetyBufferAmount }: {
  history: HistoryMonth[]; months: Balance[]; safetyBufferAmount: number;
}) {
  const forecast = months.flatMap(m => m.closingBalance === null ? [] : [{ month: m.month, net: m.closingBalance }]);
  if (!history.length && !months.length) return empty;
  function plot(rows: { month: string; net: number }[], future: boolean) {
    if (!rows.length) return empty;
    const y = scale([...rows.map(m => m.net), future ? safetyBufferAmount : 0]);
    const width = rows.length * 60;
    const title = future ? '月末残高の予測（破線）' : '帳簿上の月次入出金差引（実線）';
    return <div className="u-overflow-x-auto">
      <h3>{title}</h3>
      {future && <p>安全残高（点線） {formatYen(safetyBufferAmount)}</p>}
      <svg width={width} height="190" viewBox={'0 0 '+width+' 190'} role="group" aria-label={title}>
        <path d={'M0 '+y(0)+'h'+width} stroke="var(--rule)" />
        {future && <path d={'M0 '+y(safetyBufferAmount)+'h'+width} stroke="var(--danger)" strokeDasharray="2 4" strokeWidth="2" />}
        <polyline points={rows.map((r,i) => (30+60*i)+','+y(r.net)).join(' ')} stroke="var(--accent)"
          strokeDasharray={future ? '8 5' : undefined} strokeWidth="3" fill="none" />
        {rows.map((r,i) => <Drill key={r.month} to={future ? '/cashflow?month='+r.month : dashboard(r.month)}
          label={r.month+' '+title+' '+formatYen(r.net)}>
          <title>{r.month+' '+formatYen(r.net)}</title>
          <rect x={60*i} width="60" height="190" className="chart-hit" />
          <circle cx={30+60*i} cy={y(r.net)} r="5" fill="var(--accent)" />
          <text x={30+60*i} y="181">{r.month.slice(2).replace('-', '/')}</text>
        </Drill>)}
      </svg>
    </div>;
  }
  const amount = (v?: number | null) => v == null ? '—' : formatYen(v);
  return <figure className="ledger-chart">
    <figcaption>実績は帳簿からの概算です。過去の口座残高は推計していません。</figcaption>
    {!!history.length && <>
      {plot(history, false)}
      <div className="table-wrap"><table className="data-table" aria-label="入出金実績">
        <thead><tr><th>月</th><th>入金実績</th><th>出金実績</th><th>差引実績</th></tr></thead>
        <tbody>{history.map(m => <tr key={m.month}>
          <th scope="row"><Drill to={dashboard(m.month)} label={m.month+' 月次分析'}>{m.month}</Drill>{m.partial && '（途中）'}</th>
          <td>{formatYen(m.inflow)}</td><td>{formatYen(m.outflow)}</td><td>{formatYen(m.net)}</td>
        </tr>)}</tbody>
      </table></div>
    </>}
    {forecast.length ? plot(forecast, true) : <p>表示期間に予測残高はありません。</p>}
    {!!months.length && <div className="table-wrap"><table className="data-table" aria-label="月次残高の内訳">
      <thead><tr><th>月</th><th>開始残高</th><th>入金予定</th><th>出金予定</th><th>月末残高</th></tr></thead>
      <tbody>{months.map(m => <tr key={m.month} id={'balance-'+m.month} tabIndex={-1}>
        <th scope="row">{m.month}</th><td>{amount(m.openingBalance)}</td><td>{amount(m.inflow)}</td><td>{amount(m.outflow)}</td>
        <td className={m.closingBalance !== null && m.closingBalance < 0 ? 'num-negative' : ''}>{amount(m.closingBalance)}</td>
      </tr>)}</tbody>
    </table></div>}
  </figure>;
}
