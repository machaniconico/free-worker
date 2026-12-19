import { AccountantPackPanel } from './AccountantPackPanel.js';
import { useQuestion } from '../components/ConfirmDialog.js';
import { TaxFilingSheetPanel, TaxWarnings, type Provisional } from './TaxFilingSheetPanel.js';
import { missingTarget } from '../lib/agenda.js';
import { useEffect, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { formatYen, toJapaneseError } from '../lib/format.js';
import { buildYearOptions, parseYearInput, shiftYear } from '../lib/yearOptions.js';
import { errorMessage, SidejobPayrollPanel, FilingChecklist } from './SidejobPayrollPanel.js';
import type { OptionalTaxFlags, PayrollWorker, SideJobFiling } from './SidejobPayrollPanel.js';

interface AnnualReportMonth {
  month: string;
  salesTaxIncluded: number;
  taxAmount: number;
  expenseTaxIncluded: number;
  grossProfit: number;
  withholdingTax: number;
}

interface AnnualReport {
  year: number | null;
  salesTotal: number;
  taxAmountTotal: number;
  expenseTotal: number;
  grossProfit: number;
  withholdingTotal: number;
  totals: {
    salesTaxIncluded: number;
    taxAmount: number;
    expenseTaxIncluded: number;
    grossProfit: number;
    withholdingTax: number;
  };
  months: AnnualReportMonth[];
}

function currentYear() {
  return new Date().getFullYear();
}

export function TaxReportPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const requestedYear = parseYearInput(searchParams.get('year') ?? '');
  const year = requestedYear ?? currentYear();
  const requestedTab = searchParams.get('tab');
  const tab = requestedTab === 'accountant-pack' ? requestedTab :
    isTauriDesktop() && (requestedTab === 'reserve' || requestedTab === 'invoice' ||
    requestedTab === 'payroll' || requestedTab === 'filing-sheet') ? requestedTab : 'annual';
  function setTab(next: string) {
    const params = new URLSearchParams(searchParams);
    params.set('tab', next);
    params.set('year', String(year));
    setSearchParams(params);
  }
  function setYear(next: number) {
    const params = new URLSearchParams(searchParams);
    params.set('year', String(next));
    setSearchParams(params);
  }
  const [loaded, setLoaded] = useState<{ year: number; report: AnnualReport } | null>(null);
  const [failure, setFailure] = useState<{ year: number; message: string } | null>(null);
  const [packYears, setPackYears] = useState<number[]>([]);
  // 「他の年を指定」欄の入力中の文字列。null の間は欄を閉じている。確定するまで year は変えない。
  const [yearDraft, setYearDraft] = useState<string | null>(null);
  const [optionalFlags, setOptionalFlags] = useState<OptionalTaxFlags | null>(null);

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    void api.get<OptionalTaxFlags[]>('/api/profile').then((profiles) => {
      if (active) setOptionalFlags(profiles[0] ?? null);
    }).catch(() => { if (active) setOptionalFlags(null); });
    return () => { active = false; };
  }, []);


  useEffect(() => {
    let active = true;
    // 取得に失敗しても当年の10年前〜翌年は選べるので、失敗は空扱いにする。
    void api.get<number[]>('/api/tax-report/years').then(years => {
      if (!active) return;
      setPackYears(years);
    }).catch(() => {});
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (tab !== 'annual') return;
    let active = true;
    setLoaded(null);
    setFailure(null);
    api.get<AnnualReport>(`/api/tax-report?year=${year}`)
      .then((next) => { if (active) setLoaded({ year, report: next }); })
      .catch((e: unknown) => { if (active) setFailure({ year, message: toJapaneseError(e) }); });
    return () => { active = false; };
  }, [year, tab]);

  // 年を切り替えた直後の描画でも、別の年の結果は出さない。
  const report = loaded?.year === year ? loaded.report : null;
  const error = failure?.year === year ? failure.message : null;
  const loading = !report && !error;

  return (
    <div>
      <h1>確定申告</h1>
      {(searchParams.has('missing') || (searchParams.has('year') && !requestedYear)) && <p role="status">{missingTarget}</p>}
      <div role="tablist" aria-label="確定申告" className="u-d-flex u-gap-8 u-wrap">
        <button type="button" id="tax-tab-annual" role="tab" aria-controls="tax-panel-annual" aria-selected={tab === 'annual'}
          className={tab === 'annual' ? 'btn primary' : 'btn'} onClick={() => setTab('annual')}>年間集計</button>
        {isTauriDesktop() && <>
          <button type="button" id="tax-tab-filing-sheet" role="tab" aria-controls="tax-panel-filing-sheet" aria-selected={tab === 'filing-sheet'}
            className={tab === 'filing-sheet' ? 'btn primary' : 'btn'} onClick={() => setTab('filing-sheet')}>申告準備</button>
          <button type="button" id="tax-tab-reserve" role="tab" aria-controls="tax-panel-reserve" aria-selected={tab === 'reserve'}
            className={tab === 'reserve' ? 'btn primary' : 'btn'} onClick={() => setTab('reserve')}>所得控除・納税積立</button>
          <button type="button" id="tax-tab-invoice" role="tab" aria-controls="tax-panel-invoice" aria-selected={tab === 'invoice'}
            className={tab === 'invoice' ? 'btn primary' : 'btn'} onClick={() => setTab('invoice')}>インボイス比較</button>
          {(optionalFlags?.sideJobEnabled || optionalFlags?.payrollEnabled) &&
            <button type="button" id="tax-tab-payroll" role="tab" aria-controls="tax-panel-payroll" aria-selected={tab === 'payroll'}
              className={tab === 'payroll' ? 'btn primary' : 'btn'} onClick={() => setTab('payroll')}>
              {optionalFlags.sideJobEnabled && optionalFlags.payrollEnabled ? '副業・専従者給与' :
                optionalFlags.sideJobEnabled ? '副業・給与所得' : '専従者・給与支払'}
            </button>}
        </>}
        <button type="button" id="tax-tab-accountant-pack" role="tab" aria-controls="tax-panel-accountant-pack"
          aria-selected={tab === 'accountant-pack'} className={tab === 'accountant-pack' ? 'btn primary' : 'btn'}
          onClick={() => setTab('accountant-pack')}>税理士渡しパック</button>
      </div>

      <div className="tax-toolbar">
        <label className="field">
          <span>対象年</span>
          <select value={year} onChange={(e) => setYear(Number(e.target.value))}>
            {buildYearOptions(packYears.map(y => y + '-01'), currentYear(), year).map((value) => (
              <option key={value} value={value}>{value}年</option>
            ))}
          </select>
        </label>
        <button type="button" className="btn" aria-label="前の年" disabled={shiftYear(year, -1) === null}
          onClick={() => { const prev = shiftYear(year, -1); if (prev !== null) setYear(prev); }}>◀</button>
        <button type="button" className="btn" aria-label="次の年" disabled={shiftYear(year, 1) === null}
          onClick={() => { const next = shiftYear(year, 1); if (next !== null) setYear(next); }}>▶</button>
        {yearDraft === null
          ? <button type="button" className="btn" onClick={() => setYearDraft(String(year))}>他の年を指定</button>
          : <form onSubmit={(event) => {
              event.preventDefault();
              const picked = parseYearInput(yearDraft);
              if (picked === null) return;
              setYear(picked);
              setYearDraft(null);
            }}>
              <label className="field">
                <span>年(2000〜2100)</span>
                <input type="text" inputMode="numeric" maxLength={4} value={yearDraft} autoFocus
                  aria-invalid={parseYearInput(yearDraft) === null}
                  onChange={(event) => setYearDraft(event.target.value)} />
              </label>
              <button type="submit" className="btn" disabled={parseYearInput(yearDraft) === null}>確定</button>
              <button type="button" className="btn" onClick={() => setYearDraft(null)}>取消</button>
              {parseYearInput(yearDraft) === null && <span role="status">2000〜2100 の4桁の年を入力してください。</span>}
            </form>}
        {tab === 'annual' && (
        <button
          type="button"
          className="btn"
          onClick={() => void api.downloadCsv(`/api/tax-report/export?year=${year}`, `tax_report_${year}.csv`)
            .catch((e: unknown) => setFailure({ year, message: toJapaneseError(e) }))}
        >
          CSVダウンロード
        </button>
        )}
      </div>

      {tab === 'accountant-pack' && <AccountantPackPanel key={year} year={year} />}
      {tab === 'filing-sheet' && <TaxFilingSheetPanel key={year} year={year} />}
      {tab === 'reserve' && <TaxReservePanel key={year} year={year} payrollEnabled={optionalFlags?.payrollEnabled ?? false} sideJobEnabled={optionalFlags?.sideJobEnabled ?? false} />}
      {tab === 'payroll' && optionalFlags && <SidejobPayrollPanel key={year} year={year} flags={optionalFlags} />}
      {tab === 'invoice' && <InvoiceComparisonPanel key={year} year={year} />}
      {tab === 'annual' && <div id="tax-panel-annual" role="tabpanel" aria-labelledby="tax-tab-annual">
        <p className="lead">年間の売上・経費・粗利を集計します。</p>
      {error && <p className="error u-mt-12">{error}</p>}
      {loading && <p className="u-color-muted u-mt-12">読み込み中…</p>}

      {!loading && report && (
        <>
          <div className="kpi-grid">
            <div className="kpi-card">
              <div className="kpi-label">年間売上</div>
              <div className="kpi-value">{formatYen(report.totals.salesTaxIncluded)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">消費税合計</div>
              <div className="kpi-value">{formatYen(report.totals.taxAmount)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">年間経費</div>
              <div className="kpi-value">{formatYen(report.totals.expenseTaxIncluded)}</div>
            </div>
            <div className={report.totals.grossProfit < 0 ? 'kpi-card accent-danger' : 'kpi-card'}>
              <div className="kpi-label">年間粗利</div>
              <div className="kpi-value">{formatYen(report.totals.grossProfit)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">源泉徴収税合計(前払い分)</div>
              <div className="kpi-value">{formatYen(report.totals.withholdingTax ?? report.withholdingTotal ?? 0)}</div>
              <div className="kpi-sub">
                確定申告で所得税の前払いとして控除できます
              </div>
            </div>
          </div>

          {report.months.length > 0 && (
            <section className="card">
              <h2>月別内訳</h2>
              <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>月</th>
                    <th className="num">売上(税込)</th>
                    <th className="num">消費税</th>
                    <th className="num">経費(税込)</th>
                    <th className="num">粗利</th>
                    <th className="num">源泉徴収</th>
                  </tr>
                </thead>
                <tbody>
                  {report.months.map((m) => (
                    <tr key={m.month}>
                      <td>{m.month}</td>
                      <td className="num">{formatYen(m.salesTaxIncluded)}</td>
                      <td className="num">{formatYen(m.taxAmount)}</td>
                      <td className="num">{formatYen(m.expenseTaxIncluded)}</td>
                      <td className={m.grossProfit < 0 ? 'num num-negative' : 'num'}>
                        {formatYen(m.grossProfit)}
                      </td>
                      <td className="num">
                        {m.withholdingTax != null && m.withholdingTax > 0 ? formatYen(m.withholdingTax) : '—'}
                      </td>
                    </tr>
                  ))}
                </tbody>
                <tfoot>
                  <tr>
                    <td>合計</td>
                    <td className="num">{formatYen(report.totals.salesTaxIncluded)}</td>
                    <td className="num">{formatYen(report.totals.taxAmount)}</td>
                    <td className="num">{formatYen(report.totals.expenseTaxIncluded)}</td>
                    <td className={report.totals.grossProfit < 0 ? 'num num-negative' : 'num'}>
                      {formatYen(report.totals.grossProfit)}
                    </td>
                    <td className="num">
                      {formatYen(report.totals.withholdingTax ?? report.withholdingTotal ?? 0)}
                    </td>
                  </tr>
                </tfoot>
              </table>
              </div>
            </section>
          )}

          {report.months.length === 0 && (
            <section className="card">
              <p className="u-color-muted">{year}年のデータがありません。</p>
            </section>
          )}
        </>
      )}
      </div>}
    </div>
  );
}


const DEDUCTION_LABELS = {
  pension: '年金保険料',
  health_ins: '健康保険料',
  shokibo_kyosai: '小規模企業共済',
  safety_kyosai: '経営セーフティ共済',
  ideco: 'iDeCo',
  life_ins_general: '一般生命保険',
  life_ins_care: '介護医療保険',
  life_ins_pension: '個人年金保険',
  quake_ins: '地震保険',
  medical: '医療費',
  furusato: 'ふるさと納税',
  spouse: '配偶者',
  dependent: '扶養',
  disability: '障害者',
  widow_single_parent: '寡婦・ひとり親',
  basic_override: '基礎控除の上書き',
  blue_override: '青色申告特別控除の上書き',
  other: 'その他',
} as const;

type DeductionKind = keyof typeof DEDUCTION_LABELS;
type KokuhoMode = 'estimate' | 'manual_annual' | 'exempt_or_other';

interface DeductionRow {
  id: number;
  deductionType: DeductionKind;
  label: string;
  paidAmount: number;
  deductibleAmount: number | null;
  payrollWorkerId?: number | null;
  paidOn: string | null;
  certificateReceivedFlag: boolean;
  note: string | null;
}

interface TransferRow {
  id: number;
  transferDate: string;
  amount: number;
  note: string | null;
}

interface TaxReserveEstimate {
  fiscalYear: number;
  asOfDate: string;
  rulePackId: string;
  rulePackLocked: boolean;
  exactFields: {
    profitBeforeBlue: number;
    depreciationTotal?: number;
    blueDeductionApplied: number;
    businessIncome: number;
    salaryIncome?: number;
    combinedIncome?: number;
    payrollPaidGross?: number;
    totalDeductions: number;
    taxableIncome: number;
    incomeTaxBeforeSurtax: number;
    reconstructionSurtax: number;
    defenseSurtax: number;
    withholdingCredit: number;
    prepaymentPaid: number;
    incomeTaxAssessmentBeforePrepayment?: number;
    incomeTaxPaymentDue: number;
    incomeTaxRefund: number;
    businessTax: number;
    prepayment: { required: boolean | null; installmentAmount: number | null; dueDates: string[] };
  };
  estimatedFields: { residentTax: number; kokuho: number; kokuhoMode: KokuhoMode; kokuhoExampleMunicipality: string; consumptionTax: number };
  reserve: {
    outstandingPrepayment?: number | null;
    totalTaxReserveNeeded: number;
    transferredTotal: number;
    remainingNeeded: number;
    monthsRemaining: number;
    monthlyReserveTarget: number;
  };
  warnings: string[];
  sideJobFiling?: SideJobFiling;
  disclaimers: Array<{ text: string; sourceIds: string[] }>;
}

interface ReserveSnapshotRow {
  id: number;
  asOfDate: string;
  rulePackId: string | null;
  totalTaxReserveNeeded: number;
  monthlyReserveTarget: number;
  breakdown: TaxReserveEstimate | null;
}

function todayForYear(year: number) {
  const today = new Date();
  if (year < today.getFullYear()) return year + '-12-31';
  if (year > today.getFullYear()) return year + '-01-01';
  return [year, String(today.getMonth() + 1).padStart(2, '0'), String(today.getDate()).padStart(2, '0')].join('-');
}

function parseYen(value: string, label: string): number | undefined {
  if (!value.trim()) return undefined;
  const amount = Number(value);
  if (!Number.isSafeInteger(amount) || amount < 0) throw new Error(label + 'は0円以上の整数で入力してください。');
  return amount;
}

const RESERVE_PATH = '/api/tax-reserve';
const EMPTY_DEDUCTION = {
  deductionType: 'pension' as DeductionKind, label: '', paidAmount: '', deductibleAmount: '',
  paidOn: '', certificateReceivedFlag: false, note: '', payrollWorkerId: '',
};

function TaxReservePanel({ year, payrollEnabled, sideJobEnabled }: { year: number; payrollEnabled: boolean; sideJobEnabled: boolean }) {
  const ask = useQuestion();
  const [estimate, setEstimate] = useState<TaxReserveEstimate | null>(null);
  const [snapshotPreview, setSnapshotPreview] = useState<ReserveSnapshotRow | null>(null);
  const [deductions, setDeductions] = useState<DeductionRow[]>([]);
  const [workers, setWorkers] = useState<PayrollWorker[]>([]);
  const [transfers, setTransfers] = useState<TransferRow[]>([]);
  const [snapshots, setSnapshots] = useState<ReserveSnapshotRow[]>([]);
  const [deduction, setDeduction] = useState(EMPTY_DEDUCTION);
  const [deductionId, setDeductionId] = useState<number | null>(null);
  const [transfer, setTransfer] = useState({ transferDate: todayForYear(year), amount: '', note: '' });
  const [transferId, setTransferId] = useState<number | null>(null);
  const [error, setError] = useState('');
  const [estimateError, setEstimateError] = useState('');
  const [notice, setNotice] = useState('');
  const [saving, setSaving] = useState(false);
  const [estimating, setEstimating] = useState(false);
  const [options, setOptions] = useState({
    asOf: todayForYear(year), priorAssessmentBasis: '', prepaymentPaid: '',
    kokuhoMode: 'estimate' as KokuhoMode, kokuhoManualAnnual: '', careComponent: false,
    consumptionTaxManual: '', depreciationTotal: '', senjushaSalary: '', withholdingCredit: '', salarySlipSocialInsuranceOverlap: '',
  });

  const inputValues = () => ({
    asOf: options.asOf,
    priorAssessmentBasis: parseYen(options.priorAssessmentBasis, '予定納税基準額'),
    prepaymentPaid: parseYen(options.prepaymentPaid, '納付済みの予定納税額'),
    kokuhoMode: options.kokuhoMode,
    kokuhoManualAnnual: options.kokuhoMode === 'manual_annual' ? parseYen(options.kokuhoManualAnnual, '国保年額') : undefined,
    careComponent: options.kokuhoMode === 'estimate' && options.careComponent,
    consumptionTaxManual: parseYen(options.consumptionTaxManual, '消費税見込み額'),
    depreciationTotal: parseYen(options.depreciationTotal, '減価償却費'),
    senjushaSalary: parseYen(options.senjushaSalary, '青色事業専従者給与'),
    withholdingCredit: parseYen(options.withholdingCredit, '源泉徴収済額'),
    salarySlipSocialInsuranceOverlap: sideJobEnabled ? parseYen(options.salarySlipSocialInsuranceOverlap, '社会保険料の重複額') : undefined,
  });

  const loadRecords = async () => {
    const suffix = '?year=' + year;
    const [deductionRows, transferRows, snapshotRows, workerRows] = await Promise.all([
      api.get<DeductionRow[]>(RESERVE_PATH + '/deductions' + suffix),
      api.get<TransferRow[]>(RESERVE_PATH + '/transfers' + suffix),
      api.get<ReserveSnapshotRow[]>(RESERVE_PATH + '/snapshots' + suffix),
      payrollEnabled ? api.get<PayrollWorker[]>('/api/payroll-workers') : Promise.resolve([]),
    ]);
    setWorkers(workerRows);
    setDeductions(deductionRows);
    setTransfers(transferRows);
    setSnapshots(snapshotRows);
  };

  const calculate = async () => {
    setEstimating(true);
    setEstimateError('');
    try {
      const params = new URLSearchParams({ year: String(year) });
      for (const [key, value] of Object.entries(inputValues())) {
        if (value !== undefined && value !== '') params.set(key, String(value));
      }
      setEstimate(await api.get<TaxReserveEstimate>(RESERVE_PATH + '/estimate?' + params));
    } catch (problem) {
      setEstimate(null);
      setEstimateError(errorMessage(problem));
    } finally {
      setEstimating(false);
    }
  };

  useEffect(() => {
    void loadRecords().catch((problem: unknown) => setError(errorMessage(problem)));
    void calculate();
  }, [year, payrollEnabled]);

  const mutate = async (action: () => Promise<unknown>, message: string, refreshEstimate = true) => {
    setSaving(true);
    setError('');
    setNotice('');
    try {
      await action();
      setNotice(message);
      await loadRecords();
      if (refreshEstimate) await calculate();
    } catch (problem) {
      setError(errorMessage(problem));
    } finally {
      setSaving(false);
    }
  };

  const saveDeduction = () => void mutate(async () => {
    const paidAmount = parseYen(deduction.paidAmount, '支払額');
    if (paidAmount === undefined) throw new Error('支払額を入力してください。');
    const body = {
      ...deduction, fiscalYear: year, paidAmount,
      deductibleAmount: parseYen(deduction.deductibleAmount, '控除額') ?? null,
      paidOn: deduction.paidOn || null,
      payrollWorkerId: payrollEnabled
        ? (['spouse', 'dependent'].includes(deduction.deductionType) && deduction.payrollWorkerId ? Number(deduction.payrollWorkerId) : null)
        : undefined,
    };
    if (deductionId === null) await api.post(RESERVE_PATH + '/deductions', body);
    else await api.put(RESERVE_PATH + '/deductions/' + deductionId, body);
    setDeductionId(null);
    setDeduction(EMPTY_DEDUCTION);
  }, '控除を保存しました');

  const saveTransfer = () => void mutate(async () => {
    const amount = parseYen(transfer.amount, '振替額');
    if (!amount) throw new Error('振替額は1円以上で入力してください。');
    const body = { ...transfer, fiscalYear: year, amount };
    if (transferId === null) await api.post(RESERVE_PATH + '/transfers', body);
    else await api.put(RESERVE_PATH + '/transfers/' + transferId, body);
    setTransferId(null);
    setTransfer({ transferDate: todayForYear(year), amount: '', note: '' });
  }, '振替を保存しました');

  const remove = async (resource: string, id: number, label: string) => {
    if (!await ask(label + 'を削除しますか？')) return;
    void mutate(async () => {
      await api.del(RESERVE_PATH + '/' + resource + '/' + id);
      if (resource === 'deductions' && deductionId === id) {
        setDeductionId(null);
        setDeduction(EMPTY_DEDUCTION);
      }
      if (resource === 'transfers' && transferId === id) {
        setTransferId(null);
        setTransfer({ transferDate: todayForYear(year), amount: '', note: '' });
      }
      if (resource === 'snapshots' && snapshotPreview?.id === id) setSnapshotPreview(null);
    }, label + 'を削除しました', resource !== 'snapshots');
  };

  const saveSnapshot = (id?: number) => void mutate(async () => {
    const body = { fiscalYear: year, ...inputValues() };
    if (id === undefined) await api.post(RESERVE_PATH + '/snapshots', body);
    else setSnapshotPreview(await api.put<ReserveSnapshotRow>(RESERVE_PATH + '/snapshots/' + id, body));
  }, '試算の保存結果を更新しました', false);


  return (
    <div id="tax-panel-reserve" role="tabpanel" aria-labelledby="tax-tab-reserve">
      {error && <p className="error" role="alert">{error}</p>}
      {notice && <p className="saved" role="status">{notice}</p>}
      {estimate?.sideJobFiling && <section className="card">
        <h2>給与所得を含めた試算</h2>
        <p>給与所得 {formatYen(estimate.exactFields.salaryIncome ?? 0)} ／ 合算所得 {formatYen(estimate.exactFields.combinedIncome ?? 0)}</p>
        <FilingChecklist guidance={estimate.sideJobFiling} />
      </section>}

      <section className="card">
        <h2>納税積立の試算</h2>
        <form onSubmit={(event) => { event.preventDefault(); void calculate(); }}>
          <label className="field">
            <span>試算基準日</span>
            <input type="date" required value={options.asOf} onChange={(event) => setOptions({ ...options, asOf: event.target.value })} />
          </label>
          <label className="field">
            <span>予定納税基準額（円）</span>
            <input type="number" min={0} step={1} placeholder="通知書の基準額" value={options.priorAssessmentBasis} onChange={(event) => setOptions({ ...options, priorAssessmentBasis: event.target.value })} />
          </label>
          <label className="field">
            <span>納付済みの予定納税額（円）</span>
            <input type="number" min={0} step={1} value={options.prepaymentPaid} onChange={(event) => setOptions({ ...options, prepaymentPaid: event.target.value })} />
          </label>
          <label className="field">
            <span>国民健康保険</span>
            <select value={options.kokuhoMode} onChange={(event) => setOptions({ ...options, kokuhoMode: event.target.value as KokuhoMode })}>
              <option value="estimate">例示料率で概算</option>
              <option value="manual_annual">年額を手入力</option>
              <option value="exempt_or_other">対象外・他の保険</option>
            </select>
          </label>
          {options.kokuhoMode === 'estimate' && (
            <label className="field">
              <span>介護分を含める（40〜64歳）</span>
              <input type="checkbox" checked={options.careComponent} onChange={(event) => setOptions({ ...options, careComponent: event.target.checked })} />
            </label>
          )}
          {options.kokuhoMode === 'manual_annual' && (
            <label className="field">
              <span>国保年額（円）</span>
              <input type="number" min={0} step={1} required value={options.kokuhoManualAnnual} onChange={(event) => setOptions({ ...options, kokuhoManualAnnual: event.target.value })} />
            </label>
          )}
          <details>
            <summary>試算の追加項目</summary>
            <label className="field">
              <span>消費税見込み額（円）</span>
              <input type="number" min={0} step={1} value={options.consumptionTaxManual} onChange={(event) => setOptions({ ...options, consumptionTaxManual: event.target.value })} />
            </label>
            <label className="field">
              <span>減価償却費の上書き（円）</span>
              <input type="number" min={0} step={1} placeholder="空欄は固定資産台帳から集計" value={options.depreciationTotal} onChange={(event) => setOptions({ ...options, depreciationTotal: event.target.value })} />
            </label>
            <label className="field">
              <span>青色事業専従者給与（円）</span>
              <input type="number" min={0} step={1} value={options.senjushaSalary} onChange={(event) => setOptions({ ...options, senjushaSalary: event.target.value })} />
            </label>
            <label className="field">
              <span>源泉徴収済額の上書き（円）</span>
              <input type="number" min={0} step={1} value={options.withholdingCredit} onChange={(event) => setOptions({ ...options, withholdingCredit: event.target.value })} />
            </label>
            {sideJobEnabled && <label className="field">
              <span>源泉徴収票と控除記録の両方に含まれる社会保険料（円）</span>
              <input type="number" min={0} step={1} value={options.salarySlipSocialInsuranceOverlap}
                onChange={(event) => setOptions({ ...options, salarySlipSocialInsuranceOverlap: event.target.value })} />
              <small>重複がなければ 0。空欄の場合は、両方の合計のうち少ない方を重複額とします。</small>
            </label>}
          </details>
          <div className="u-d-flex u-gap-8 u-mt-12 u-wrap">
            <button className="btn primary" type="submit" disabled={estimating || saving}>{estimating ? '計算中…' : '試算する'}</button>
            <button className="btn" type="button" disabled={saving || estimating || !estimate} onClick={() => saveSnapshot()}>現在の入力で試算を保存</button>
          </div>
        </form>
        {estimateError && <p className="error" role="alert">{estimateError}</p>}
        {estimate && !estimating && <TaxReserveBreakdown estimate={estimate} />}
      </section>

      <section className="card">
        <h2>所得控除・控除証明書</h2>
        {deductions.length === 0 && <p>控除の登録がありません。</p>}
        {deductions.length > 0 && (
          <div className="u-overflow-x-auto">
            <table className="data-table">
              <thead><tr><th>区分</th><th>項目名</th><th className="num">支払額</th><th className="num">控除額</th><th>証明書</th><th>操作</th></tr></thead>
              <tbody>{deductions.map((row) => (
                <tr key={row.id}>
                  <td>{DEDUCTION_LABELS[row.deductionType]}</td><td>{row.label}</td><td className="num">{formatYen(row.paidAmount)}</td>
                  <td className="num">{row.deductibleAmount === null ? '—' : formatYen(row.deductibleAmount)}</td>
                  <td>
                    <label>
                      <input type="checkbox" aria-label={row.label + 'の証明書受領'} checked={row.certificateReceivedFlag} disabled={saving || deductionId === row.id}
                        onChange={(event) => {
                          const certificateReceivedFlag = event.target.checked;
                          void mutate(() => api.put(RESERVE_PATH + '/deductions/' + row.id, { certificateReceivedFlag }), '証明書の受領状態を保存しました');
                        }} />
                      {row.certificateReceivedFlag ? '受領済み' : '未受領'}
                    </label>
                  </td>
                  <td>
                    <button className="btn" type="button" disabled={saving} onClick={() => {
                      setDeductionId(row.id);
                      setDeduction({
                        deductionType: row.deductionType, label: row.label, paidAmount: String(row.paidAmount),
                        deductibleAmount: row.deductibleAmount === null ? '' : String(row.deductibleAmount),
                        paidOn: row.paidOn ?? '', certificateReceivedFlag: row.certificateReceivedFlag, note: row.note ?? '',
                        payrollWorkerId: row.payrollWorkerId == null ? '' : String(row.payrollWorkerId),
                      });
                    }}>編集</button>{' '}
                    <button className="btn" type="button" disabled={saving} onClick={() => remove('deductions', row.id, '控除')}>削除</button>
                  </td>
                </tr>
              ))}</tbody>
            </table>
          </div>
        )}
        <form onSubmit={(event) => { event.preventDefault(); saveDeduction(); }}>
          <label className="field">
            <span>控除区分</span>
            <select value={deduction.deductionType} onChange={(event) => setDeduction({ ...deduction, deductionType: event.target.value as DeductionKind })}>
              {Object.entries(DEDUCTION_LABELS).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
            </select>
          </label>
          {payrollEnabled && ['spouse', 'dependent'].includes(deduction.deductionType) && <label className="field">
            <span>同じ人の従業員記録（任意）</span>
            <select value={deduction.payrollWorkerId} onChange={(event) => setDeduction({ ...deduction, payrollWorkerId: event.target.value })}>
              <option value="">関連付けなし</option>
              {workers.map((worker) => <option key={worker.id} value={worker.id}>{worker.name}</option>)}
            </select>
          </label>}
          <label className="field"><span>控除の項目名</span><input required value={deduction.label} onChange={(event) => setDeduction({ ...deduction, label: event.target.value })} /></label>
          <label className="field"><span>支払額（円）</span><input type="number" min={0} step={1} required value={deduction.paidAmount} onChange={(event) => setDeduction({ ...deduction, paidAmount: event.target.value })} /></label>
          <label className="field"><span>確認済みの控除額（円）</span><input type="number" min={0} step={1} value={deduction.deductibleAmount} onChange={(event) => setDeduction({ ...deduction, deductibleAmount: event.target.value })} /></label>
          <label className="field"><span>支払日</span><input type="date" min={year + '-01-01'} max={year + '-12-31'} value={deduction.paidOn} onChange={(event) => setDeduction({ ...deduction, paidOn: event.target.value })} /></label>
          <label className="field"><span>証明書を受領した</span><input type="checkbox" checked={deduction.certificateReceivedFlag} onChange={(event) => setDeduction({ ...deduction, certificateReceivedFlag: event.target.checked })} /></label>
          <label className="field"><span>控除メモ</span><input value={deduction.note} onChange={(event) => setDeduction({ ...deduction, note: event.target.value })} /></label>
          <button className="btn primary" type="submit" disabled={saving}>{deductionId === null ? '控除を登録' : '控除を更新'}</button>{' '}
          {deductionId !== null && <button className="btn" type="button" onClick={() => { setDeductionId(null); setDeduction(EMPTY_DEDUCTION); }}>キャンセル</button>}
        </form>
      </section>


      <section className="card">
        <h2>積立の振替記録</h2>
        {transfers.length > 0 && (
          <table className="data-table">
            <thead><tr><th>振替日</th><th className="num">金額</th><th>メモ</th><th>操作</th></tr></thead>
            <tbody>{transfers.map((row) => (
              <tr key={row.id}>
                <td>{row.transferDate}</td><td className="num">{formatYen(row.amount)}</td><td>{row.note ?? '—'}</td>
                <td>
                  <button type="button" className="btn" onClick={() => {
                    setTransferId(row.id);
                    setTransfer({ transferDate: row.transferDate, amount: String(row.amount), note: row.note ?? '' });
                  }}>編集</button>{' '}
                  <button type="button" className="btn" disabled={saving} onClick={() => remove('transfers', row.id, '振替')}>削除</button>
                </td>
              </tr>
            ))}</tbody>
          </table>
        )}
        <form onSubmit={(event) => { event.preventDefault(); saveTransfer(); }}>
          <label className="field"><span>振替日</span><input type="date" required value={transfer.transferDate} onChange={(event) => setTransfer({ ...transfer, transferDate: event.target.value })} /></label>
          <label className="field"><span>振替額（円）</span><input type="number" min={1} step={1} required value={transfer.amount} onChange={(event) => setTransfer({ ...transfer, amount: event.target.value })} /></label>
          <label className="field"><span>振替メモ</span><input value={transfer.note} onChange={(event) => setTransfer({ ...transfer, note: event.target.value })} /></label>
          <button className="btn primary" type="submit" disabled={saving}>{transferId === null ? '振替を登録' : '振替を更新'}</button>{' '}
          {transferId !== null && <button className="btn" type="button" onClick={() => {
            setTransferId(null);
            setTransfer({ transferDate: todayForYear(year), amount: '', note: '' });
          }}>キャンセル</button>}
        </form>
      </section>

      <section className="card">
        <h2>保存した試算</h2>
        {snapshots.length === 0 && <p>保存した試算はありません。</p>}
        {snapshots.length > 0 && (
          <table className="data-table">
            <thead><tr><th>基準日</th><th>ルールパック</th><th className="num">積立必要額</th><th className="num">月額目安</th><th>操作</th></tr></thead>
            <tbody>{snapshots.map((row) => (
              <tr key={row.id}>
                <td>{row.asOfDate}</td><td>{row.rulePackId ?? '—'}</td>
                <td className="num">{formatYen(row.totalTaxReserveNeeded)}</td><td className="num">{formatYen(row.monthlyReserveTarget)}</td>
                <td>
                  <button type="button" className="btn" onClick={() => setSnapshotPreview(row)}>表示</button>{' '}
                  <button type="button" className="btn" disabled={saving || !estimate} onClick={async () => {
                    if (await ask('現在の試算条件で、この保存結果を更新しますか？', '更新する')) saveSnapshot(row.id);
                  }}>現在の入力で更新</button>{' '}
                  <button type="button" className="btn" disabled={saving} onClick={() => remove('snapshots', row.id, '保存した試算')}>削除</button>
                </td>
              </tr>
            ))}</tbody>
          </table>
        )}
        {snapshotPreview?.breakdown?.exactFields && (
          <>
            <h3>{snapshotPreview.asOfDate} の保存結果</h3>
            <TaxReserveBreakdown estimate={snapshotPreview.breakdown} />
            <button className="btn" type="button" onClick={() => setSnapshotPreview(null)}>閉じる</button>
          </>
        )}
      </section>
    </div>
  );
}

function TaxReserveBreakdown({ estimate }: { estimate: TaxReserveEstimate }) {
  const { exactFields: exact, estimatedFields: estimated, reserve } = estimate;
  const insuranceLabel = estimated.kokuhoMode === 'estimate' ? '国保（概算）'
    : estimated.kokuhoMode === 'manual_annual' ? '国保（入力年額）' : '国保（対象外・他の保険）';
  return (
    <>
      <div className="kpi-grid">
        <div className="kpi-card"><div className="kpi-label">積立必要額</div><div className="kpi-value">{formatYen(reserve.totalTaxReserveNeeded)}</div></div>
        <div className="kpi-card"><div className="kpi-label">積立済み</div><div className="kpi-value">{formatYen(reserve.transferredTotal)}</div></div>
        <div className="kpi-card"><div className="kpi-label">積立の残額</div><div className="kpi-value">{formatYen(reserve.remainingNeeded)}</div></div>
        <div className="kpi-card"><div className="kpi-label">月額目安（残り{reserve.monthsRemaining}か月）</div><div className="kpi-value">{formatYen(reserve.monthlyReserveTarget)}</div></div>
      </div>
      <details>
        <summary>税額の内訳</summary>
        <p>{estimate.rulePackId}{estimate.rulePackLocked ? '（申告時に固定したルール）' : ''}</p>
        <ul className="kv">
          {exact.depreciationTotal !== undefined && <li><span>減価償却費</span><b>{formatYen(exact.depreciationTotal)}</b></li>}
          <li><span>青色控除前の所得</span><b>{formatYen(exact.profitBeforeBlue)}</b></li>
          <li><span>青色申告特別控除</span><b>{formatYen(exact.blueDeductionApplied)}</b></li>
          <li><span>事業所得</span><b>{formatYen(exact.businessIncome)}</b></li>
          <li><span>所得控除の合計</span><b>{formatYen(exact.totalDeductions)}</b></li>
          <li><span>課税所得</span><b>{formatYen(exact.taxableIncome)}</b></li>
          <li><span>所得税</span><b>{formatYen(exact.incomeTaxBeforeSurtax)}</b></li>
          <li><span>復興特別所得税</span><b>{formatYen(exact.reconstructionSurtax)}</b></li>
          {exact.defenseSurtax > 0 && <li><span>防衛特別所得税</span><b>{formatYen(exact.defenseSurtax)}</b></li>}
          <li><span>源泉徴収済額</span><b>{formatYen(exact.withholdingCredit)}</b></li>
          {exact.incomeTaxAssessmentBeforePrepayment !== undefined && (
            <li><span>申告納税額（予定納税差引前）</span><b>{formatYen(exact.incomeTaxAssessmentBeforePrepayment)}</b></li>
          )}
          <li><span>納付済みの予定納税額</span><b>{formatYen(exact.prepaymentPaid)}</b></li>
          <li><span>{exact.incomeTaxRefund > 0 ? '所得税等の還付見込み' : '所得税等の納付見込み'}</span><b>{formatYen(exact.incomeTaxRefund || exact.incomeTaxPaymentDue)}</b></li>
          <li><span>個人事業税</span><b>{formatYen(exact.businessTax)}</b></li>
          <li><span>住民税（概算）</span><b>{formatYen(estimated.residentTax)}</b></li>
          <li><span>{insuranceLabel}</span><b>{formatYen(estimated.kokuho)}</b></li>
          <li><span>消費税（入力見込み額）</span><b>{formatYen(estimated.consumptionTax)}</b></li>
        </ul>
        {estimated.kokuhoMode === 'estimate' && <p>国保の例示料率は{estimated.kokuhoExampleMunicipality}です。</p>}
      </details>
      <div className="u-mt-12">
        <h3>予定納税</h3>
        {exact.prepayment.required === null && <p>基準額を入力すると判定します。</p>}
        {exact.prepayment.required === false && <p>入力された基準額は予定納税の基準に達していません。</p>}
        {(reserve.outstandingPrepayment ?? 0) > 0 && <p>未納の予定納税の見込み額 {formatYen(reserve.outstandingPrepayment ?? 0)}</p>}
        {exact.prepayment.required && (
          <ul className="kv">{exact.prepayment.dueDates.map((day, index) => (
            <li key={day}><span>第{index + 1}期 {day}</span><b>{formatYen(exact.prepayment.installmentAmount ?? 0)}</b></li>
          ))}</ul>
        )}
      </div>
      {estimate.warnings.length > 0 && <ul>{estimate.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>}
      {estimate.disclaimers.map((item) => <p key={item.text} className="u-color-muted u-fs-13">{item.text}</p>)}
    </>
  );
}


interface InvoiceTaxAmount {
  nationalTax: number;
  localTax: number;
  totalTax: number;
}

interface InvoiceCompMethod {
  potentiallyEligible: boolean;
  conditions: string[];
  deemedPurchaseBps: number | null;
  taxBurdenBps: number | null;
  amount: InvoiceTaxAmount | null;
}

interface InvoiceCompResult {
  year: number;
  rulePackId: string;
  ruleSource: 'bundled' | 'imported' | 'locked' | 'projected';
  projectedRuleSource: string | null;
  taxableFrom: string;
  businessClass: number | null;
  basePeriodTaxableSales: number | null;
  supplierCapYen: number | null;
  capUndetermined: boolean;
  sales: { grossStandard: number; grossReduced: number; grossExempt: number; nationalOutputTax: number };
  general: InvoiceTaxAmount & {
    inputCreditNational: number; qualifiedCreditNational: number; preInvoiceCreditNational: number; transitionalCreditNational: number;
  };
  simplified: InvoiceCompMethod;
  twoTenths: InvoiceCompMethod;
  threeTenths: InvoiceCompMethod;
  transitionCredits: Array<{ rateBps: number; eligibleGross: number; creditedNationalTax: number }>;
  warnings: string[];
  disclaimer: string;
}

const INVOICE_BUSINESS_CLASSES = ['卸売業', '小売業等', '製造業等', 'その他の事業', 'サービス業等', '不動産業'];

function percentFromBps(bps: number) {
  const whole = Math.trunc(bps / 100);
  const decimal = bps % 100;
  return decimal ? whole + '.' + String(decimal).padStart(2, '0') + '%' : whole + '%';
}

function signedTax(amount: number | undefined) {
  if (amount === undefined) return '—';
  return amount < 0 ? '還付 ' + formatYen(-amount) : formatYen(amount);
}

function InvoiceComparisonPanel({ year }: { year: number }) {
  const [result, setResult] = useState<InvoiceCompResult | null>(null);
  const [businessClass, setBusinessClass] = useState('');
  const [baseSales, setBaseSales] = useState('');
  const [conversion, setConversion] = useState('');
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);

  const calculate = async () => {
    setLoading(true);
    setError('');
    try {
      const params = new URLSearchParams({ year: String(year) });
      if (businessClass) params.set('businessClass', businessClass);
      if (conversion) params.set('becameTaxableViaInvoice', conversion);
      const basis = parseYen(baseSales, '基準期間の課税売上高');
      if (basis !== undefined) params.set('basePeriodTaxableSales', String(basis));
      setResult(await api.get<InvoiceCompResult>('/api/tax-sim/invoice?' + params));
    } catch (problem) {
      setError(toJapaneseError(problem));
      setResult(null);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => { void calculate(); }, [year]);

  return (
    <div id="tax-panel-invoice" role="tabpanel" aria-labelledby="tax-tab-invoice">
      <section className="card">
        <h2>消費税の方式比較</h2>
        <form onSubmit={(event) => { event.preventDefault(); void calculate(); }}>
          <label className="field">
            <span>簡易課税の事業区分</span>
            <select value={businessClass} onChange={(event) => setBusinessClass(event.target.value)}>
              <option value="">プロフィールの設定を使用</option>
              {INVOICE_BUSINESS_CLASSES.map((label, index) => (
                <option key={label} value={index + 1}>第{index + 1}種（{label}）</option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>基準期間の課税売上高（円）</span>
            <input type="text" inputMode="numeric" value={baseSales} placeholder="プロフィールの設定を使用"
              onChange={(event) => setBaseSales(event.target.value)} />
          </label>
          <label className="field">
            <span>インボイス登録による課税への変更</span>
            <select value={conversion} onChange={(event) => setConversion(event.target.value)}>
              <option value="">未確認</option>
              <option value="true">登録で課税事業者になった</option>
              <option value="false">登録前から課税事業者だった</option>
            </select>
          </label>
          <button type="submit" className="btn primary" disabled={loading}>{loading ? '計算中…' : '比較する'}</button>
        </form>
        {error && <p className="error" role="alert">{error}</p>}
      </section>
      {year === 2026 && <YearTransitionPanel />}
      {!loading && result && <InvoiceComparisonResult result={result} />}
    </div>
  );
}

function InvoiceComparisonResult({ result }: { result: InvoiceCompResult }) {
  const methods = [
    { name: '本則課税', detail: null, amount: result.general },
    { name: '簡易課税', detail: result.simplified, amount: result.simplified.amount },
    { name: '2割特例', detail: result.twoTenths, amount: result.twoTenths.amount },
    { name: '3割特例', detail: result.threeTenths, amount: result.threeTenths.amount },
  ];
  const ruleSource = result.ruleSource === 'projected' ? '公開済みルールによる投影'
    : result.ruleSource === 'locked' ? '申告時に固定したルール' : '年分のルールパック';

  return (
    <>
      <section className="card">
        <h2>{result.year}年分の比較結果</h2>
        <p>{ruleSource} {result.projectedRuleSource ?? result.rulePackId}</p>
        <ul className="kv">
          <li><span>標準税率の税込売上</span><b>{formatYen(result.sales.grossStandard)}</b></li>
          <li><span>軽減税率の税込売上</span><b>{formatYen(result.sales.grossReduced)}</b></li>
          <li><span>非課税・対象外の売上</span><b>{formatYen(result.sales.grossExempt)}</b></li>
          <li><span>売上に係る国税</span><b>{formatYen(result.sales.nationalOutputTax)}</b></li>
          <li><span>集計の開始日</span><b>{result.taxableFrom}</b></li>
          <li><span>基準期間の課税売上高</span><b>{result.basePeriodTaxableSales === null ? '未設定' : formatYen(result.basePeriodTaxableSales)}</b></li>
        </ul>
        <div className="u-overflow-x-auto">
          <table className="data-table">
            <thead><tr><th>方式</th><th className="num">国税</th><th className="num">地方消費税</th><th className="num">納付・還付合計</th><th>適用の確認</th></tr></thead>
            <tbody>{methods.map(({ name, detail, amount }) => (
              <tr key={name}>
                <th scope="row">
                  {name}
                  {detail?.deemedPurchaseBps != null && <small>（みなし仕入率 {percentFromBps(detail.deemedPurchaseBps)}）</small>}
                </th>
                <td className="num">{signedTax(amount?.nationalTax)}</td>
                <td className="num">{signedTax(amount?.localTax)}</td>
                <td className="num"><b>{signedTax(amount?.totalTax)}</b></td>
                <td>{detail === null ? '計算結果'
                  : detail.potentiallyEligible ? '候補・要件確認' : amount === null ? 'この条件では試算対象外' : '要件が未確認または対象外'}</td>
              </tr>
            ))}</tbody>
          </table>
        </div>
        {methods.filter(({ detail }) => detail?.conditions.length).map(({ name, detail }) => (
          <details key={name}>
            <summary>{name}の確認事項</summary>
            <ul>{detail?.conditions.map((condition) => <li key={condition}>{condition}</li>)}</ul>
          </details>
        ))}
      </section>

      <section className="card">
        <h2>本則課税の仕入税額控除</h2>
        <ul className="kv">
          <li><span>控除国税の合計</span><b>{formatYen(result.general.inputCreditNational)}</b></li>
          <li><span>適格の仕入れ</span><b>{formatYen(result.general.qualifiedCreditNational)}</b></li>
          {result.year < 2024 && <li><span>インボイス制度開始前の仕入れ</span><b>{formatYen(result.general.preInvoiceCreditNational)}</b></li>}
          <li><span>経過措置の控除</span><b>{formatYen(result.general.transitionalCreditNational)}</b></li>
          {result.supplierCapYen !== null && <li><span>相手先ごとの税込仕入上限</span><b>{formatYen(result.supplierCapYen)}</b></li>}
        </ul>
        {result.transitionCredits.length > 0 && (
          <table className="data-table">
            <thead><tr><th>経過措置の控除率</th><th className="num">控除計算に使った税込仕入</th><th className="num">控除国税</th></tr></thead>
            <tbody>{result.transitionCredits.map((credit) => (
              <tr key={credit.rateBps}><td>{percentFromBps(credit.rateBps)}</td>
                <td className="num">{formatYen(credit.eligibleGross)}</td><td className="num">{formatYen(credit.creditedNationalTax)}</td></tr>
            ))}</tbody>
          </table>
        )}
        {result.warnings.length > 0 && <ul>{result.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>}
        <p className="u-color-muted u-fs-13">{result.disclaimer}</p>
      </section>
    </>
  );
}

const transitionMethods = {
  general: '本則課税', simplified: '簡易課税', two_tenths: '2割特例', three_tenths: '3割特例',
};
type Method = keyof typeof transitionMethods;
interface Estimate { potentiallyEligible: boolean; totalTax: number | null }
interface YearTransition {
  fromYear: number;
  toYear: number;
  methods: {method: Method; from: Estimate; to: Estimate; deltaTotalTax: number | null}[];
  lowestEstimate: {method: Method; totalTax: number} | null;
  simplifiedElection: {principleDueDate: string; principle: string; transitionalGuidance: string};
  provisional?: Provisional[];
  warnings: string[];
  disclaimer: string;
}

function estimateText(value: Estimate) {
  const amount = value.totalTax === null ? '試算不可' : signedTax(value.totalTax);
  return value.potentiallyEligible ? amount : amount + '（適用要件を確認）';
}

export function TransitionResult({result}: {result: YearTransition}) {
  const {fromYear, toYear, lowestEstimate, simplifiedElection} = result;
  return <>
    <p>{fromYear}年分で2割特例が終了します。登録済みの取引とプロフィールを使い、上の比較フォームの入力は反映しません。</p>
    <p><strong>{toYear}年分の試算上の最小額　{lowestEstimate
      ? transitionMethods[lowestEstimate.method] + ' ' + signedTax(lowestEstimate.totalTax)
      : '試算不可'}</strong></p>
    <div className="table-wrap">
      <table className="data-table ledger-table" aria-label="制度移行前後の消費税額">
        <thead><tr><th scope="col">課税方式</th><th scope="col" className="num">{fromYear}年分</th>
          <th scope="col" className="num">{toYear}年分（試算）</th><th scope="col" className="num">増減</th></tr></thead>
        <tbody>{result.methods.map(({method, from, to, deltaTotalTax}) => <tr key={method}>
          <th scope="row">{transitionMethods[method]}</th>
          <td className="num">{method === 'three_tenths' ? '開始前' : estimateText(from)}</td><td className="num">{method === 'two_tenths' ? '終了' : estimateText(to)}</td>
          <td className="num">{deltaTotalTax === null ? '比較不可' : formatYen(deltaTotalTax)}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <h3>簡易課税の選択届出　原則期限 {simplifiedElection.principleDueDate}</h3>
    <p>{simplifiedElection.principle}</p>
    <p><span className="badge badge-warn">移行特例・要確認</span> {simplifiedElection.transitionalGuidance}</p>
    <TaxWarnings warnings={result.warnings} provisional={result.provisional} />
    <p className="muted">{result.disclaimer}</p>
  </>;
}

export function YearTransitionPanel() {
  const [result, setResult] = useState<YearTransition>();
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let active = true;
    setError('');
    api.get<YearTransition>('/api/tax-sim/year-transition?fromYear=2026')
      .then(data => { if (active) setResult(data); })
      .catch(err => { if (active) setError(toJapaneseError(err)); });
    return () => { active = false; };
  }, [retry]);
  return <section className="card" aria-labelledby="year-transition">
    <h2 id="year-transition">2026年から2027年への制度移行チェック</h2>
    {error ? <p role="alert" className="error">制度移行の試算を取得できません。{error}
      <button type="button" className="btn" onClick={() => setRetry(n => n + 1)}>再試行</button></p>
      : result ? <TransitionResult result={result} /> : <p role="status">試算中…</p>}
  </section>;
}
