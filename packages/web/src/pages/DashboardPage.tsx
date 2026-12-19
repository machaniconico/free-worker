import { useEffect, useState } from 'react';
import { ArAgingPage } from "./ArAgingPage.js";
import { MonthlyTrendChart, type TrendMonth } from "../components/Charts.js";
import { useAgendaFocus } from "../lib/agenda.js";
import { Link, useSearchParams } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { runwayLabel, type CashflowSummary } from './CashflowPage.js';
import { currentMonth, formatYen, toJapaneseError } from '../lib/format.js';

interface SalesSummary {
  month: string;
  salesTaxIncluded: number;
  taxAmount: number;
  uncollectedAmount: number;
  refundAmount: number;
  unknownRefundCount?: number;
  orderCount: number;
}

interface ExpensesSummary {
  expenseCount: number;
  month: string;
  amountTaxIncluded: number;
}

interface SubscriptionMetrics {
  mrr: number;
  activeCount: number;
  newCount: number;
  endedCount: number;
  churnRatePercent: number;
  monthlySales: number;
  monthlyExpenses: number;
  grossProfit: number;
}

export function DashboardPage() {
  const [params, setParams] = useSearchParams();
  const selected = params.get('month');
  const month = selected && /^\d{4}-(0[1-9]|1[0-2])$/.test(selected) ? selected : currentMonth();
  useAgendaFocus(selected ? 'monthly-report' : null);
  const [sales, setSales] = useState<SalesSummary | null>(null);
  const [expenses, setExpenses] = useState<ExpensesSummary | null>(null);
  const [cashflow, setCashflow] = useState<CashflowSummary | null>(null);
  const [cashflowError, setCashflowError] = useState(false);
  const [trend, setTrend] = useState<TrendMonth[] | null>(null);
  const [trendError, setTrendError] = useState<string | null>(null);
  const [subscriptionResult, setSubscriptionResult] = useState<{ month: string; metrics: SubscriptionMetrics } | null>(null);
  const [subscriptionMetricsError, setSubscriptionMetricsError] = useState<string | null>(null);
  const [subscriptionMetricsLoading, setSubscriptionMetricsLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    void api.get<CashflowSummary>('/api/cashflow/summary?months=12')
      .then((value) => { if (active) setCashflow(value); })
      .catch(() => { if (active) setCashflowError(true); });
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    setTrend(null);
    setTrendError(null);
    api.get<{months: TrendMonth[]}>('/api/metrics/monthly-trend?months=12&to=' + month)
      .then(data => { if (active) setTrend(data.months); })
      .catch(e => { if (active) setTrendError(toJapaneseError(e)); });
    return () => { active = false; };
  }, [month]);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<SalesSummary[]>(`/api/sales/summary?month=${month}`),
      api.get<ExpensesSummary[]>(`/api/expenses/summary?month=${month}`),
    ])
      .then(([salesRows, expenseRows]) => {
        if (!active) return;
        setSales(salesRows.find((row) => row.month === month) ?? {
          month,
          salesTaxIncluded: 0,
          taxAmount: 0,
          uncollectedAmount: 0,
          refundAmount: 0,
          orderCount: 0,
        });
        setExpenses(expenseRows.find((row) => row.month === month) ?? { month, expenseCount: 0, amountTaxIncluded: 0 });
      })
      .catch((e: unknown) => {
        if (!active) return;
        setSales(null);
        setExpenses(null);
        setError(toJapaneseError(e));
      })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [month]);

  useEffect(() => {
    let active = true;
    setSubscriptionMetricsLoading(true);
    setSubscriptionMetricsError(null);
    api.get<SubscriptionMetrics>(`/api/metrics/subscriptions?month=${month}`)
      .then((metrics) => { if (active) setSubscriptionResult({ month, metrics }); })
      .catch((e: unknown) => {
        if (!active) return;
        setSubscriptionResult(null);
        setSubscriptionMetricsError(toJapaneseError(e));
      })
      .finally(() => { if (active) setSubscriptionMetricsLoading(false); });
    return () => { active = false; };
  }, [month]);

  const subscriptionMetrics = subscriptionResult?.month === month ? subscriptionResult.metrics : null;
  const grossProfit = sales && expenses ? sales.salesTaxIncluded - expenses.amountTaxIncluded : null;

  return (
    <div>
      <div id="monthly-report" tabIndex={-1} className="page-header">
        <div>
          <h1>ダッシュボード（月次分析）</h1>
          <p className="lead">月次の収支・サブスク指標・資金繰り・売掛金エイジングを俯瞰します。</p>
        </div>
        <label className="field u-margin-0">
          <span className="u-width-auto">対象月</span>
          <input type="month" value={month} onChange={(e) => setParams((prev) => {
            const next = new URLSearchParams(prev);
            next.set('month', e.target.value);
            return next;
          })} />
        </label>
      </div>

      {error && <p className="error" role="alert">{error}</p>}
      {loading && <p className="muted">月次指標を読み込み中…</p>}

      {/* ── 月次収支（主要3指標） ── */}
      {!loading && sales?.month === month && (
        <section className="card">
          <div className="card-header">
            <h2>{month} 月次収支（売上 − 経費）</h2>
            <div className="actions">
              <Link className="btn sm" to={`/sales?month=${month}`}>売上明細</Link>
              <Link className="btn sm" to={`/expenses?month=${month}`}>経費明細</Link>
            </div>
          </div>

          <div className="kpi-grid kpi-hero">
            <div className="kpi-card">
              <div className="kpi-label">売上合計（税込）</div>
              <div className="kpi-value">{sales.orderCount ? formatYen(sales.salesTaxIncluded) : '未登録'}</div>
              <div className="kpi-sub">{sales.orderCount}件</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">経費合計（税込）</div>
              <div className="kpi-value">{expenses?.expenseCount === 0 ? '未登録' : expenses ? formatYen(expenses.amountTaxIncluded) : '該当なし'}</div>
            </div>
            <div className={`kpi-card ${grossProfit === null ? '' : grossProfit >= 0 ? 'accent-green' : 'accent-danger'}`}>
              <div className="kpi-label">差額（売上 − 経費）</div>
              <div className="kpi-value">{grossProfit !== null ? formatYen(grossProfit) : '—'}</div>
            </div>
          </div>

          <div className="kpi-grid">
            <div className={`kpi-card ${sales.uncollectedAmount > 0 ? 'accent-warn' : ''}`}>
              <div className="kpi-label">当月未収</div>
              <div className="kpi-value">{sales.uncollectedAmount ? formatYen(sales.uncollectedAmount) : '該当なし'}</div>
              {sales.uncollectedAmount > 0 && (
                <div className="kpi-sub">
                  <Link to={`/sales?month=${month}&status=unpaid`}>未入金一覧を見る →</Link>
                </div>
              )}
            </div>
            <div className="kpi-card">
              <div className="kpi-label">当月返金</div>
              <div className="kpi-value">{formatYen(sales.refundAmount)}</div>
            {!!sales.unknownRefundCount && <p className="muted">返金額不明 {sales.unknownRefundCount}件を除く</p>}
            </div>
            <div className="kpi-card">
              <div className="kpi-label">当月消費税</div>
              <div className="kpi-value">{formatYen(sales.taxAmount)}</div>
            </div>
          </div>
        </section>
      )}

      {isTauriDesktop() && <section className="card">
        <h2>過去12か月の収支</h2>
        {trendError ? <p role="alert">{trendError}</p> : trend
          ? <MonthlyTrendChart months={trend} /> : <p role="status">読み込み中…</p>}
      </section>}

      {/* ── サブスク指標 ── */}
      <section className="card">
        <div className="card-header">
          <h2>{month} サブスク指標</h2>
          <Link className="btn sm" to="/recurring">定期請求管理</Link>
        </div>
        {subscriptionMetricsError && <p className="muted">サブスク指標取得エラー: {subscriptionMetricsError}</p>}
        {subscriptionMetricsLoading && <p className="muted">サブスク指標を読み込み中…</p>}
        {!subscriptionMetricsLoading && subscriptionMetrics && (
          <div className="kpi-grid">
            <div className="kpi-card">
              <div className="kpi-label">MRR（月次経常収益）</div>
              <div className="kpi-value">{formatYen(subscriptionMetrics.mrr)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">アクティブ契約数</div>
              <div className="kpi-value">{subscriptionMetrics.activeCount}件</div>
              <div className="kpi-sub">新規 +{subscriptionMetrics.newCount}件</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">当月解約</div>
              <div className="kpi-value">{subscriptionMetrics.endedCount}件</div>
              <div className="kpi-sub">解約率 {subscriptionMetrics.churnRatePercent}%</div>
            </div>
          </div>
        )}
      </section>

      {/* ── 資金繰り・納税積立（デスクトップ） ── */}
      {isTauriDesktop() && (
        <section className="card" aria-label="資金繰りと納税積立">
          <div className="card-header">
            <h2>本日時点の資金繰りと納税積立</h2>
            <div className="actions">
              <Link className="btn sm" to="/cashflow">資金繰り表</Link>
              <Link className="btn sm" to="/tax">納税積立の試算</Link>
            </div>
          </div>
          {cashflowError && <p className="error" role="alert">資金繰りの集計を読み込めませんでした。</p>}
          {!cashflowError && !cashflow && <p className="muted" role="status">読み込み中…</p>}
          {cashflow && (
            <div className="kpi-grid">
              <div className="kpi-card">
                <div className="kpi-label">可処分キャッシュ{cashflow.taxReserveNeeded === null ? '（納税積立控除前）' : ''}</div>
                <div className="kpi-value">{cashflow.accountCount ? formatYen(cashflow.usableCash) : '未登録'}</div>
                <div className="kpi-sub">ランウェイ {runwayLabel(cashflow.runwayX10)}</div>
              </div>
              <div className="kpi-card">
                <div className="kpi-label">納税積立必要額</div>
                <div className="kpi-value">{cashflow.taxReserveNeeded === null ? '未保存' : formatYen(cashflow.taxReserveNeeded)}</div>
              </div>
            </div>
          )}
        </section>
      )}

      <ArAgingPage />
    </div>
  );
}
