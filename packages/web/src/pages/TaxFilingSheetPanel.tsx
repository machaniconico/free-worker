import { useEffect, useState } from 'react';
import { api } from '../api.js';
import { toJapaneseError } from '../lib/format.js';
import { yen } from '../lib/ledgerList.js';

interface SheetRow {
  section: string;
  label: string;
  amount: string | null;
  sourceId: string;
  checkedOn: string | null;
  status: '転記候補' | '試算' | '要確認';
}
export interface Sheet {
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
    {sheet.warnings.length > 0 && <ul>{sheet.warnings.map((text,i) => <li key={i}>{text}</li>)}</ul>}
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

export function TaxFilingSheetPanel({year}: {year: number}) {
  const [sheet, setSheet] = useState<Sheet | null>(null);
  const [error, setError] = useState('');
  useEffect(() => loadSheet(year, setSheet, setError), [year]);
  return <section role="tabpanel" id="tax-panel-filing-sheet" aria-labelledby="tax-tab-filing-sheet">
    {error ? <p role="alert">{error}</p> : sheet?.year === year ? <SheetContent sheet={sheet} /> : <p role="status">読み込み中…</p>}
  </section>;
}
