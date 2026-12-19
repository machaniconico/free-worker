import { PlatformPayoutsPanel } from './bank/PlatformPayoutsPanel.js';
import { useCallback, useEffect, useState } from 'react';
import { api, isTauriDesktop } from '../api.js';
import { apiMessage, type BankAccount, type BankTransaction, type Customer } from '../lib/wave11.js';
import { BankAccountsPanel } from './bank/BankAccountsPanel.js';
import { BankRulesPanel } from './bank/BankRulesPanel.js';
import { BankStagingPanel } from './bank/BankStagingPanel.js';
import { BankTransactionsPanel } from './bank/BankTransactionsPanel.js';

export const BANK_SECTIONS = [
  { id: 'unmatched', label: '未消込の明細' },
  { id: 'staged', label: '承認待ち・消込済み' },
  { id: 'payouts', label: 'プラットフォーム精算' },
  { id: 'accounts', label: '口座・CSV取込' },
  { id: 'rules', label: '分類ルール' },
] as const;
export type BankSection = (typeof BANK_SECTIONS)[number]['id'];

export function BankReconciliationPage() {
  const [section, setSection] = useState<BankSection>('unmatched');
  const [accounts, setAccounts] = useState<BankAccount[]>([]);
  const [customers, setCustomers] = useState<Customer[]>([]);
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState('');
  const [ruleSource, setRuleSource] = useState<BankTransaction | null>(null);
  const year = new Date().getFullYear();
  const bump = useCallback(() => setRevision((n) => n + 1), []);
  const usedPrefill = useCallback(() => setRuleSource(null), []);

  useEffect(() => {
    if (!isTauriDesktop()) return;
    let active = true;
    void Promise.all([api.get<BankAccount[]>('/api/bank/accounts'), api.get<Customer[]>('/api/customers')])
      .then(([a, c]) => { if (active) { setAccounts(a); setCustomers(c); setError(''); } })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [revision]);

  if (!isTauriDesktop()) return <section><h1>銀行消込</h1><p>デスクトップアプリで利用できます。</p></section>;

  return <div className="bank-page">
    <div className="page-header"><div><h1>銀行消込</h1>
      <p className="lead">銀行明細を取り込み、売上・経費・外注支払と突き合わせます。確定は必ず承認操作で行います。</p></div></div>
    {error && <p className="error" role="alert">{error}</p>}
    <div role="tablist" aria-label="銀行消込の画面" className="chip-group bank-tabs">
      {BANK_SECTIONS.map((s, index) => <button key={s.id} type="button" role="tab" id={`bank-tab-${s.id}`}
        tabIndex={section === s.id ? 0 : -1}
        onKeyDown={e => {
          const count = BANK_SECTIONS.length;
          const next = { ArrowLeft: (index + count - 1) % count, ArrowRight: (index + 1) % count, Home: 0, End: count - 1 };
          if (!Object.hasOwn(next, e.key)) return;
          e.preventDefault();
          const target = BANK_SECTIONS[next[e.key as keyof typeof next]]!;
          document.getElementById('bank-tab-' + target.id)?.focus();
        }}
        aria-controls={`bank-panel-${s.id}`} aria-selected={section === s.id}
        className={section === s.id ? 'chip active' : 'chip'} onClick={() => setSection(s.id)}>{s.label}</button>)}
    </div>
    {section === 'unmatched' && <BankTransactionsPanel accounts={accounts} customers={customers} revision={revision}
      onChanged={bump} onMakeRule={(tx: BankTransaction) => { setRuleSource(tx); setSection('rules'); }} />}
    {section === 'staged' && <BankStagingPanel revision={revision} year={year} onChanged={bump} />}
    {section === 'payouts' && <PlatformPayoutsPanel revision={revision} onChanged={bump} />}
    {section === 'accounts' && <BankAccountsPanel accounts={accounts} reload={bump} />}
    {section === 'rules' && <BankRulesPanel accounts={accounts} customers={customers} prefill={ruleSource?.description ?? null} outbound={ruleSource?.direction === 'out'} onPrefillUsed={usedPrefill} />}
  </div>;
}
