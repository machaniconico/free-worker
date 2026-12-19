import type { RunResult } from './RecurringBillingPage.js';
import { useEffect, useState } from 'react';
import { Link, useOutletContext } from 'react-router-dom';
import { api, isTauriDesktop, type Health } from '../api.js';
import { currentMonth, formatYen, todayStr, toJapaneseError } from '../lib/format.js';

import { yearTransitionLinks } from '../lib/agendaLinks.js';
import { alertTargetLink, type AgendaAlert, type AgendaState } from '../lib/agenda.js';

interface SalesSummary {
  month: string;
  salesTaxIncluded: number;
  uncollectedAmount: number;
  orderCount: number;
}

interface ExpensesSummary {
  month: string;
  amountTaxIncluded: number;
}

const KIND_LABELS: Record<AgendaAlert['kind'], string> = {
  ar_followup_due: "入金フォロー",
  recurring_billing: '定期請求',
  obligation: '法令期限',
  task: 'タスク',
  document_review: '文書見直し',
  backup: 'バックアップ',
  cash_shortage: '資金繰り',
  subcontract_withholding: '外注源泉',
  subcontract_terms_missing: '外注管理',
  subcontract_payment_terms: '外注管理',
  payroll_withholding: '給与源泉',
  payroll_year_end: '年末調整',
  payroll_salary_report: '給与支払報告書',
  rule_pack_missing_year: 'ルールパック',
  rule_pack_stale: 'ルールパック',
  year_transition_checklist: '年跨ぎ',
  law_transition: '制度移行',
};

function AlertLink({ alert }: { alert: AgendaAlert }) {
  const links = yearTransitionLinks(alert);
  if (links) return <>
    <strong>{alert.title}</strong>
    {links.openCount !== null && <span>　未対応 {links.openCount}件</span>}
    {links.items.length > 0 && <details>
      <summary>チェック項目を表示</summary>
      <ul>{links.items.map(item => <li key={item.title}>{item.due}　{item.title}（{item.status}）</li>)}</ul>
    </details>}
    <div className="actions">
      <Link to={links.filing}>申告準備</Link>
      <Link to={links.rules}>翌年のルールパック</Link>
      {links.transition && <Link to={links.transition}>制度移行チェック</Link>}
    </div>
  </>;
  const to = alertTargetLink(alert);
  return to ? <Link to={to}>{alert.title}</Link> : <>{alert.title}</>;
}

function severityBadgeClass(s: AgendaAlert['severity']) {
  if (s === 'overdue') return 'badge badge-danger';
  if (s === 'due_soon') return 'badge badge-warn';
  return 'badge badge-default';
}

function severityLabel(s: AgendaAlert['severity']) {
  if (s === 'overdue') return '期限超過';
  if (s === 'due_soon') return '期限間近';
  return '情報';
}

export function HomePage() {
  const desktop = isTauriDesktop();
  const month = currentMonth();
  const [healthError, setHealthError] = useState<string | null>(null);
  const { agenda, agendaError } = useOutletContext<AgendaState>();
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState('');
  const [runError, setRunError] = useState('');
  const pending = agenda?.alerts.filter(a => a.kind === 'recurring_billing').length ?? 0;
  async function generate() {
    if (running) return;
    setRunning(true);
    setRunError('');
    setResult('');
    try {
      // api.post notifies watchAgenda after a successful mutation, including partial runs.
      const run = await api.post<RunResult>('/api/recurring-billings/run', {asOf: todayStr()});
      setResult('定期請求から売上を' + run.generated.length + '件生成しました。');
      setRunError((run.errors ?? []).map(e => '契約 #' + e.billingId + ' ' + e.message).join(' / '));
    } catch (e) { setRunError(toJapaneseError(e)); }
    finally { setRunning(false); }
  }
  const [sales, setSales] = useState<SalesSummary | null>(null);
  const [expenses, setExpenses] = useState<ExpensesSummary | null>(null);

  useEffect(() => {
    api
      .get<Health>('/api/health')
      .then((h) => {
        if (h.status !== 'ok') setHealthError(`ローカルバックエンドの状態が異常です: ${h.status}`);
      })
      .catch((e: unknown) => setHealthError(`ローカルバックエンドに接続できません: ${toJapaneseError(e)}`));

    Promise.all([
      api.get<SalesSummary[]>(`/api/sales/summary?month=${month}`),
      api.get<ExpensesSummary[]>(`/api/expenses/summary?month=${month}`),
    ])
      .then(([sRows, eRows]) => {
        setSales(sRows.find((r) => r.month === month) ?? { month, salesTaxIncluded: 0, uncollectedAmount: 0, orderCount: 0 });
        setExpenses(eRows.find((r) => r.month === month) ?? { month, amountTaxIncluded: 0 });
      })
      .catch(() => {});
  }, [month, result]);

  return (
    <div>
      <div className="page-header">
        <div>
          <h1>今日の業務デスク</h1>
          <p className="lead">
            日々の売上・経費登録と期限対応をここから始められます（完全ローカル動作・外部送信なし）。
          </p>
        </div>
        <Link className="btn" to="/dashboard">月次分析ダッシュボード →</Link>
      </div>

      {healthError && (
        <section className="card u-border-color-danger-border u-danger-bg" role="alert">
          <p className="error u-margin-0">{healthError}</p>
        </section>
      )}

      {/* クイックアクション */}
      <div className="quick-actions" aria-label="クイック操作">
        <Link className="btn primary" to="/sales?new=1">+ 売上を登録</Link>
        <Link className="btn primary" to="/expenses?new=1">+ 経費を登録</Link>
        <Link className="btn" to="/quotes?new=1">+ 見積書を作成</Link>
        {desktop && <Link className="btn" to="/attachments">証憑を取り込む</Link>}
        <Link className="btn" to="/sales?scope=all&status=unpaid">未入金を確認</Link>
        <Link className="btn" to="/backup">バックアップ</Link>
      </div>

      {/* 当月サマリー（3指標） */}
      {sales && expenses && (
        <div className="kpi-grid kpi-hero u-mt-18">
          <div className="kpi-card">
            <div className="kpi-label">{month} 売上合計</div>
            <div className="kpi-value">{formatYen(sales.salesTaxIncluded)}</div>
            <div className="kpi-sub">
              {sales.orderCount}件 ・ <Link to={`/sales?month=${month}`}>明細を開く</Link>
            </div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">{month} 経費合計</div>
            <div className="kpi-value">{formatYen(expenses.amountTaxIncluded)}</div>
            <div className="kpi-sub">
              <Link to={`/expenses?month=${month}`}>明細を開く</Link>
            </div>
          </div>
          <div className={`kpi-card ${sales.uncollectedAmount > 0 ? 'accent-warn' : 'accent-green'}`}>
            <div className="kpi-label">{month} 未収残高</div>
            <div className="kpi-value">{formatYen(sales.uncollectedAmount)}</div>
            <div className="kpi-sub">
              {sales.uncollectedAmount > 0
                ? <Link to={`/sales?month=${month}&status=unpaid`}>入金消込へ →</Link>
                : '当月の未収はありません'}
            </div>
          </div>
        </div>
      )}

      {/* 今日のやること（全種別リンク付き） */}
      <section className="card">
        <div className="card-header">
          <h2>今日のやること（{todayStr()} 時点）</h2>
          <Link className="btn sm" to="/checklist">チェックリスト一覧</Link>
        </div>

        {pending > 0 && <div className="actions">
          <button className="btn primary" disabled={running} onClick={() => void generate()}>
            {running ? '生成中…' : '本日までの定期請求を一括生成'}
          </button>
          <span>生成待ち {pending} 契約</span>
        </div>}
        {result && <p role="status" className="saved">{result}</p>}
        {runError && <p role="alert" className="error">{runError}</p>}
        {agendaError && <p className="error" role="alert">アラート取得エラー: {agendaError}</p>}
        {!agendaError && agenda === null && <p className="muted">読み込み中…</p>}
        {agenda !== null && agenda.alerts.length === 0 && (
          <p className="saved u-margin-0">✓ 期限超過・対応が必要な項目はありません。</p>
        )}
        {agenda !== null && agenda.alerts.length > 0 && (
          <div className="agenda-list">
            {agenda.alerts.map((alert, i) => (
              <div key={i} className="agenda-row">
                <span className={severityBadgeClass(alert.severity)}>{severityLabel(alert.severity)}</span>
                <span className="agenda-kind">{Object.hasOwn(KIND_LABELS, alert.kind) ? KIND_LABELS[alert.kind] : 'その他'}</span>
                <div className="agenda-title">
                  <AlertLink alert={alert} />
                </div>
                {alert.dueDate && <span className="agenda-due">期日: {alert.dueDate}</span>}
              </div>
            ))}
          </div>
        )}
      </section>

      <p className="muted u-mt-14">
        ヒント: どの画面でも <strong>Ctrl+K</strong>（Macは <strong>Cmd+K</strong>）で画面移動や取引検索ができます。システム稼働状況は <Link to="/settings">設定</Link> で確認できます。
      </p>
    </div>
  );
}
