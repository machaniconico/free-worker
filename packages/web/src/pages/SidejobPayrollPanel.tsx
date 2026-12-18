import { useQuestion } from '../components/ConfirmDialog.js';
import { missingTarget, useAgendaRow, useAgendaFocus } from '../lib/agenda.js';
import { useCallback, useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { api } from '../api.js';

export type OptionalTaxFlags = { id: number; sideJobEnabled: boolean; payrollEnabled: boolean };
type Slip = {
  id: number; employerName: string; grossSalary: number; yearEndAdjusted: boolean;
  incomeAfterSalaryDeduction: number | null; withheldIncomeTax: number; totalIncomeDeductions: number;
  socialInsurancePaid: number; residentTaxSelfCollectionChecked: boolean; attachmentId: number | null; note: string | null;
};
export type PayrollWorker = {
  id: number; name: string; workerType: string; withholdingColumn: string; dependentsCount: number;
  isActive: boolean; specialPaymentDeliveryEnabled: boolean; blueFamilyNotificationFiledOn: string | null;
  blueFamilyEligibilityConfirmed: boolean; hiredOn: string | null; terminatedOn: string | null; note: string | null;
};
type Payment = {
  id: number; workerId: number; payMonth: string; paidOn: string; grossPay: number; nonTaxableCommute: number;
  socialInsuranceWithheld: number; incomeTaxWithheld: number; residentTaxWithheld: number; netPay: number;
  withholdingRemittancePeriod: string; withholdingRemittedOn: string | null; yearEndAdjustmentDone: boolean;
  expenseId: number | null; note: string | null;
};
export type SideJobFiling = {
  status: string; filingThreshold: number; nonSalaryIncome: number; liableSum: number;
  residentTaxWarning: boolean; notes: string[];
};
type Summary = {
  asOf: string; salaryGross: number; salaryIncome: number; salaryWithheld: number; eligibleFamilySalary: number;
  payrollPaidGross: number; remittances: { dueDate: string; period: string; amount: number; paymentIds: number[] }[];
  filing: SideJobFiling | null; warnings: string[];
};
type Draft =
  | { kind: 'slip'; row: Slip | null }
  | { kind: 'worker'; row: PayrollWorker | null }
  | { kind: 'payment'; row: Payment | null };
const ROUTES = {
  slip: '/api/salary-withholding-slips', worker: '/api/payroll-workers', payment: '/api/payroll-payments',
};
const WORKER_TYPES = { blue_family: '青色事業専従者', employee: '従業員', part_time: 'パート・アルバイト' };
const PERIODS: Record<string, string> = { monthly: '毎月', special_h1: '納期の特例 1〜6月', special_h2: '納期の特例 7〜12月' };
const FILING = {
  possible_exemption: '所得税の確定申告を省略できる場合があります。',
  filing_likely_required: '所得税の確定申告が必要となる見込みです。',
  review_required: '年末調整などの条件を確認してください。',
} as Record<string, string>;
const yen = (amount: number) => amount.toLocaleString('ja-JP') + '円';
const text = (data: FormData, key: string) => String(data.get(key) ?? '').trim();
const optional = (data: FormData, key: string) => text(data, key) || null;
function integer(data: FormData, key: string) {
  const raw = optional(data, key);
  if (raw === null) return null;
  const amount = Number(raw);
  if (!/^[0-9]+$/.test(raw) || !Number.isSafeInteger(amount)) throw new Error('金額と件数は0以上の整数で入力してください。');
  return amount;
}
export function errorMessage(error: unknown) {
  if (error && typeof error === 'object' && 'data' in error && error.data
    && typeof error.data === 'object' && 'message' in error.data && typeof error.data.message === 'string') return error.data.message;
  return error instanceof Error ? error.message : String(error);
}

function Field({ name, label, value, type = 'text', required = false }: {
  name: string; label: string; value?: number | string | null; type?: string; required?: boolean;
}) {
  return <label className="field"><span>{label}</span><input name={name} type={type} defaultValue={value ?? ''} required={required}
    min={type === 'number' ? 0 : undefined} step={type === 'number' ? 1 : undefined} /></label>;
}
function Check({ name, label, value }: { name: string; label: string; value?: boolean }) {
  return <label><input type="checkbox" name={name} defaultChecked={value} /> {label}</label>;
}

export function FilingChecklist({ guidance }: { guidance: SideJobFiling }) {
  return <section aria-label="申告と住民税の確認">
    <h3>申告と住民税の確認</h3>
    <p>{FILING[guidance.status] ?? FILING.review_required}</p>
    <p>判定に用いる合計 {yen(guidance.liableSum)} ／ 基準 {yen(guidance.filingThreshold)}</p>
    <ul>{guidance.notes.map((note) => <li key={note}>{note}</li>)}</ul>
  </section>;
}

function OptionalForm({ draft, year, workers, busy, save, cancel }: {
  draft: Draft; year: number; workers: PayrollWorker[]; busy: boolean;
  save: (body: object) => void; cancel: () => void;
}) {
  const [kind, setKind] = useState(draft.kind === 'worker' ? draft.row?.workerType ?? 'employee' : 'employee');
  const [error, setError] = useState('');
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault(); setError('');
    const form = new FormData(event.currentTarget);
    const note = optional(form, 'note');
    try {
      if (draft.kind === 'slip') save({
        fiscalYear: year, employerName: text(form, 'employerName'), grossSalary: integer(form, 'grossSalary'),
        yearEndAdjusted: form.has('yearEndAdjusted'), incomeAfterSalaryDeduction: integer(form, 'incomeAfterSalaryDeduction'),
        totalIncomeDeductions: integer(form, 'totalIncomeDeductions') ?? 0, withheldIncomeTax: integer(form, 'withheldIncomeTax') ?? 0,
        socialInsurancePaid: integer(form, 'socialInsurancePaid') ?? 0, attachmentId: integer(form, 'attachmentId'),
        residentTaxSelfCollectionChecked: form.has('residentTaxSelfCollectionChecked'), note,
      });
      if (draft.kind === 'worker') save({
        name: text(form, 'name'), workerType: kind, withholdingColumn: text(form, 'withholdingColumn'),
        dependentsCount: integer(form, 'dependentsCount') ?? 0, hiredOn: optional(form, 'hiredOn'),
        terminatedOn: optional(form, 'terminatedOn'), isActive: form.has('isActive'),
        specialPaymentDeliveryEnabled: form.has('specialPaymentDeliveryEnabled'),
        blueFamilyEligibilityConfirmed: form.has('blueFamilyEligibilityConfirmed'),
        blueFamilyNotificationFiledOn: optional(form, 'blueFamilyNotificationFiledOn'), note,
      });
      if (draft.kind === 'payment') save({
        workerId: integer(form, 'workerId'), fiscalYear: year, payMonth: text(form, 'payMonth'), paidOn: text(form, 'paidOn'),
        grossPay: integer(form, 'grossPay'), nonTaxableCommute: integer(form, 'nonTaxableCommute') ?? 0,
        incomeTaxWithheld: integer(form, 'incomeTaxWithheld') ?? 0, residentTaxWithheld: integer(form, 'residentTaxWithheld') ?? 0,
        socialInsuranceWithheld: integer(form, 'socialInsuranceWithheld') ?? 0, withholdingRemittancePeriod: text(form, 'withholdingRemittancePeriod'),
        withholdingRemittedOn: optional(form, 'withholdingRemittedOn'), yearEndAdjustmentDone: form.has('yearEndAdjustmentDone'),
        expenseId: integer(form, 'expenseId'), note,
      });
    } catch (err) { setError(errorMessage(err)); }
  };
  return <form className="card" onSubmit={submit}>
    <h3>{draft.kind === 'slip' ? '給与所得の源泉徴収票' : draft.kind === 'worker' ? '従業員・専従者' : '給与支払'}</h3>
    {error && <p role="alert">{error}</p>}
    <fieldset className="form-grid" disabled={busy}>
      {draft.kind === 'slip' && <>
        <Field label="勤務先名" name="employerName" value={draft.row?.employerName} required />
        <Field label="支払金額" name="grossSalary" type="number" value={draft.row?.grossSalary} required />
        <Field label="給与所得控除後の金額" name="incomeAfterSalaryDeduction" type="number" value={draft.row?.incomeAfterSalaryDeduction} />
        <Field label="所得控除の額の合計額" name="totalIncomeDeductions" type="number" value={draft.row?.totalIncomeDeductions ?? 0} />
        <Field label="源泉徴収税額" name="withheldIncomeTax" type="number" value={draft.row?.withheldIncomeTax ?? 0} />
        <Field label="社会保険料等の金額" name="socialInsurancePaid" type="number" value={draft.row?.socialInsurancePaid ?? 0} />
        <Field label="関連証憑ID" name="attachmentId" type="number" value={draft.row?.attachmentId} />
        <Check label="年末調整済み" name="yearEndAdjusted" value={draft.row?.yearEndAdjusted ?? true} />
        <Check label="給与以外の所得分の普通徴収を確認" name="residentTaxSelfCollectionChecked" value={draft.row?.residentTaxSelfCollectionChecked} />
      </>}
      {draft.kind === 'worker' && <>
        <Field label="氏名" name="name" value={draft.row?.name} required />
        <label className="field"><span>区分</span><select value={kind} onChange={(event) => setKind(event.target.value)}>
          {Object.entries(WORKER_TYPES).map(([code, label]) => <option key={code} value={code}>{label}</option>)}
        </select></label>
        <label className="field"><span>源泉徴収税額表の区分</span><select name="withholdingColumn" defaultValue={draft.row?.withholdingColumn ?? 'kou'}>
          <option value="kou">甲欄</option><option value="otsu">乙欄</option>
        </select></label>
        <Field label="扶養親族等の数" name="dependentsCount" type="number" value={draft.row?.dependentsCount ?? 0} />
        <Field label="雇入れ・専従を始めた日" name="hiredOn" type="date" value={draft.row?.hiredOn} />
        <Field label="退職・専従終了日" name="terminatedOn" type="date" value={draft.row?.terminatedOn} />
        <Check label="在籍中" name="isActive" value={draft.row?.isActive ?? true} />
        <Check label="給与の源泉所得税の納期の特例を承認済み" name="specialPaymentDeliveryEnabled" value={draft.row?.specialPaymentDeliveryEnabled} />
        {kind === 'blue_family' && <>
          <Field label="青色事業専従者給与の届出日" name="blueFamilyNotificationFiledOn" type="date" value={draft.row?.blueFamilyNotificationFiledOn} />
          <Check label="専従要件と給与額が届出の範囲内であることを確認" name="blueFamilyEligibilityConfirmed" value={draft.row?.blueFamilyEligibilityConfirmed} />
        </>}
      </>}
      {draft.kind === 'payment' && <>
        <label className="field"><span>支払先</span><select name="workerId" required defaultValue={draft.row?.workerId ?? ''}>
          <option value="">選択</option>{workers.filter((worker) => worker.isActive || worker.id === draft.row?.workerId).map((worker) =>
            <option key={worker.id} value={worker.id}>{worker.name}</option>)}
        </select></label>
        <Field label="給与の対象月" name="payMonth" type="month" value={draft.row?.payMonth} required />
        <Field label="支払日" name="paidOn" type="date" value={draft.row?.paidOn} required />
        <Field label="総支給額（非課税通勤費を含む）" name="grossPay" type="number" value={draft.row?.grossPay} required />
        <Field label="うち非課税通勤費" name="nonTaxableCommute" type="number" value={draft.row?.nonTaxableCommute ?? 0} />
        <Field label="社会保険料控除額" name="socialInsuranceWithheld" type="number" value={draft.row?.socialInsuranceWithheld ?? 0} />
        <Field label="所得税等の源泉徴収額" name="incomeTaxWithheld" type="number" value={draft.row?.incomeTaxWithheld ?? 0} />
        <Field label="住民税控除額" name="residentTaxWithheld" type="number" value={draft.row?.residentTaxWithheld ?? 0} />
        <label className="field"><span>源泉納付区分</span><select name="withholdingRemittancePeriod" defaultValue={draft.row?.withholdingRemittancePeriod ?? 'monthly'}>
          {Object.entries(PERIODS).map(([code, label]) => <option key={code} value={code}>{label}</option>)}
        </select></label>
        <Field label="源泉所得税等の納付日" name="withholdingRemittedOn" type="date" value={draft.row?.withholdingRemittedOn} />
        <Field label="関連経費ID" name="expenseId" type="number" value={draft.row?.expenseId} />
        <Check label="年末調整を完了した" name="yearEndAdjustmentDone" value={draft.row?.yearEndAdjustmentDone} />
      </>}
      <Field label="メモ" name="note" value={draft.row?.note} />
    </fieldset>
    <button className="btn primary" disabled={busy}>保存</button>{' '}
    <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button>
  </form>;
}

export function SidejobPayrollPanel({ year, flags }: { year: number; flags: OptionalTaxFlags }) {
  const ask = useQuestion();
  const [summary, setSummary] = useState<Summary | null>(null);
  const [summaryError, setSummaryError] = useState('');
  const [slips, setSlips] = useState<Slip[]>([]);
  const [workers, setWorkers] = useState<PayrollWorker[]>([]);
  const [payments, setPayments] = useState<Payment[]>([]);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const load = useCallback(async () => {
    const query = '?year=' + year;
    const [nextSlips, nextWorkers, nextPayments] = await Promise.all([
      flags.sideJobEnabled ? api.get<Slip[]>(ROUTES.slip + query) : Promise.resolve([]),
      flags.payrollEnabled ? api.get<PayrollWorker[]>(ROUTES.worker) : Promise.resolve([]),
      flags.payrollEnabled ? api.get<Payment[]>(ROUTES.payment + query) : Promise.resolve([]),
    ]);
    setSlips(nextSlips); setWorkers(nextWorkers); setPayments(nextPayments);
    try {
      setSummary(await api.get<Summary>('/api/sidejob-payroll/summary' + query));
      setSummaryError('');
    } catch (err) {
      setSummary(null);
      setSummaryError(errorMessage(err));
    }
  }, [flags.payrollEnabled, flags.sideJobEnabled, year]);
  useEffect(() => { void load().catch((err: unknown) => setError(errorMessage(err))); }, [load]);
  const { params, missing } = useAgendaRow('workerId', workers, !summary && !summaryError);
  const dueGroup = summary?.remittances.find(due => due.period === params.get('period') &&
    due.dueDate === params.get('dueDate') && due.paymentIds.join(',') === params.get('paymentIds'));
  const salaryReport = params.get('section') === 'salary-report';
  useAgendaFocus(dueGroup ? 'remittance' : salaryReport ? 'salary-report' : null, !!summary);
  const run = async (command: () => Promise<unknown>) => {
    setBusy(true); setError('');
    try { await command(); setDraft(null); await load(); } catch (err) { setError(errorMessage(err)); }
    finally { setBusy(false); }
  };
  const deleteRow = async (kind: Draft['kind'], id: number) => {
    if (await ask('この記録を削除しますか。')) void run(() => api.del(ROUTES[kind] + '/' + id));
  };
  return <div id="tax-panel-payroll" role="tabpanel" aria-labelledby="tax-tab-payroll">
    {error && <p role="alert">{error}</p>}
    {(missing || (params.has('period') && summary && !dueGroup)) && <p role="status">{missingTarget}</p>}
    {summaryError && <p role="status">この年分の試算を取得できませんでした。{summaryError}</p>}
    {draft && <OptionalForm key={draft.kind + ':' + (draft.row?.id ?? 'new')} draft={draft} year={year} workers={workers} busy={busy}
      save={(body) => void run(() => draft.row ? api.put(ROUTES[draft.kind] + '/' + draft.row.id, body) : api.post(ROUTES[draft.kind], body))}
      cancel={() => setDraft(null)} />}
    {flags.sideJobEnabled && <section className="card">
      <h2>副業・給与所得</h2>
      {summary && <p>年間給与収入 {yen(summary.salaryGross)} ／ 給与所得 {yen(summary.salaryIncome)} ／ 源泉徴収済額 {yen(summary.salaryWithheld)}</p>}
      <button className="btn primary" disabled={busy} onClick={() => setDraft({ kind: 'slip', row: null })}>源泉徴収票を登録</button>
      {slips.length === 0 ? <p>登録された源泉徴収票はありません。</p> : <table className="data-table">
        <thead><tr><th>勤務先</th><th>支払金額</th><th>源泉徴収税額</th><th>年末調整</th><th>操作</th></tr></thead>
        <tbody>{slips.map((row) => <tr key={row.id}>
          <td>{row.employerName}</td><td>{yen(row.grossSalary)}</td><td>{yen(row.withheldIncomeTax)}</td>
          <td>{row.yearEndAdjusted ? '済み' : '未了'}</td>
          <td><button disabled={busy} className="btn" onClick={() => setDraft({ kind: 'slip', row })}>編集</button>{' '}
            <button disabled={busy} className="btn" onClick={() => deleteRow('slip', row.id)}>削除</button></td>
        </tr>)}</tbody>
      </table>}
      {summary?.filing && <FilingChecklist guidance={summary.filing} />}
    </section>}
    {flags.payrollEnabled && <>
      <section className="card">
        <h2>専従者・従業員</h2>
        <button className="btn primary" disabled={busy} onClick={() => setDraft({ kind: 'worker', row: null })}>従業員を登録</button>
        {workers.length === 0 ? <p>登録された従業員はありません。</p> : <table className="data-table">
          <thead><tr><th>氏名</th><th>区分</th><th>専従者給与の届出</th><th>操作</th></tr></thead>
          <tbody>{workers.map((row) => <tr key={row.id} id={'workerId-' + row.id} tabIndex={-1}>
            <td>{row.name}{row.isActive ? '' : '（退職・無効）'}</td>
            <td>{WORKER_TYPES[row.workerType as keyof typeof WORKER_TYPES] ?? row.workerType}</td>
            <td>{row.workerType === 'blue_family' ? row.blueFamilyNotificationFiledOn ?? '未確認' : '—'}</td>
            <td><button disabled={busy} className="btn" onClick={() => setDraft({ kind: 'worker', row })}>編集</button>{' '}
              <button disabled={busy} className="btn" onClick={() => deleteRow('worker', row.id)}>削除</button></td>
          </tr>)}</tbody>
        </table>}
      </section>
      <section className="card">
        <h2>給与支払</h2>
        {salaryReport && <h3 id="salary-report" tabIndex={-1}>{year}年分の給与支払報告書の対象明細</h3>}
        {summary && <p>総支給額 {yen(summary.payrollPaidGross)} ／ 試算に反映する専従者給与 {yen(summary.eligibleFamilySalary)}</p>}
        <button className="btn primary" disabled={busy || !workers.some((row) => row.isActive)}
          onClick={() => setDraft({ kind: 'payment', row: null })}>給与支払を登録</button>
        {payments.length === 0 ? <p>この年分の給与支払はありません。</p> : <table className="data-table">
          <thead><tr><th>支払日・支払先</th><th>総支給額</th><th>差引支給額</th><th>源泉納付</th><th>操作</th></tr></thead>
          <tbody>{payments.map((row) => <tr key={row.id}>
            <td>{row.paidOn}　{workers.find((worker) => worker.id === row.workerId)?.name}</td>
            <td>{yen(row.grossPay)}</td><td>{yen(row.netPay)}</td><td>{row.withholdingRemittedOn ?? (row.incomeTaxWithheld ? '未納付' : '—')}</td>
            <td><button disabled={busy} className="btn" onClick={() => setDraft({ kind: 'payment', row })}>編集</button>{' '}
              <button disabled={busy} className="btn" onClick={() => deleteRow('payment', row.id)}>削除</button></td>
          </tr>)}</tbody>
        </table>}
      </section>
      <section className="card">
        <h2>給与の源泉納付期限</h2>
        {summary && summary.remittances.length === 0 && <p>未納付の源泉所得税等はありません。</p>}
        {!!summary?.remittances.length && <ul>{summary.remittances.map((due) =>
          <li key={due.period + due.dueDate} id={due === dueGroup ? 'remittance' : undefined} tabIndex={-1}>{due.dueDate}　{PERIODS[due.period]}　{yen(due.amount)}</li>)}</ul>}
      </section>
    </>}
    {!!summary?.warnings.length && <section className="card" aria-label="試算の確認事項"><ul>
      {summary.warnings.map((warning) => <li key={warning}>{warning}</li>)}
    </ul></section>}
  </div>;
}
