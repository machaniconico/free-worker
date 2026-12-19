import { useEffect } from 'react';
import { useLocation, useSearchParams } from 'react-router-dom';
import { api, onMutation } from '../api.js';
import { todayStr, toJapaneseError } from './format.js';
import { restoreDrillLink } from './agendaLinks.js';
import { parseYearInput } from './yearOptions.js';

export interface AgendaAlert {
  kind: string;
  severity: 'overdue' | 'due_soon' | 'info';
  title: string;
  dueDate?: string | null;
  ref?: Record<string, unknown>;
}
export interface Agenda { today: string; alerts: AgendaAlert[] }
export interface AgendaState { agenda: Agenda | null; agendaError: string | null }

export function urgentCount(agenda: Agenda | null) {
  return agenda?.alerts.filter(a => a.severity === 'overdue' || a.severity === 'due_soon').length ?? 0;
}

export function watchAgenda(publish: (state: AgendaState) => void) {
  let revision = 0;
  let last: Agenda | null = null;
  let timer: ReturnType<typeof setTimeout>;
  async function refresh() {
    const requested = revision;
    try {
      const agenda = await api.get<Agenda>('/api/agenda?today=' + todayStr());
      if (requested !== revision) return;
      last = agenda;
      publish({ agenda, agendaError: null });
    } catch (err) {
      if (requested === revision) publish({ agenda: last, agendaError: toJapaneseError(err) });
    }
  }
  const unsubscribe = onMutation(() => {
    revision++;
    clearTimeout(timer);
    timer = setTimeout(refresh, 30);
  });
  void refresh();
  return () => { revision++; clearTimeout(timer); unsubscribe(); };
}

export function validId(value: unknown): string | null {
  if (typeof value !== 'number' && typeof value !== 'string') return null;
  return /^[1-9]\d*$/.test(String(value)) && Number.isSafeInteger(Number(value)) ? String(value) : null;
}

export function alertTargetLink({ kind, ref, dueDate }: AgendaAlert): string | null {
  const r = ref ?? {};
  const id = validId(r.id);
  const year = typeof r.fiscalYear === 'number' || typeof r.fiscalYear === 'string'
    ? parseYearInput(String(r.fiscalYear)) : null;
  const due = typeof dueDate === 'string' && /^\d{4}-\d\d-\d\d$/.test(dueDate) &&
    Number.isFinite(Date.parse(dueDate)) && new Date(dueDate).toISOString().startsWith(dueDate) ? dueDate : null;
  const link = (path: string, params?: Record<string, string>) =>
    path + '?' + new URLSearchParams(params ?? { missing: '1' });
  const record = (path: string, type: string, key: string) =>
    link(path, id && (r.type == null || r.type === type) ? { [key]: id } : undefined);
  switch (kind) {
    case 'ar_followup_due': {
      const orderId = validId(r.orderId);
      return link('/dashboard', orderId ? { orderId } : undefined);
    }
    case 'recurring_billing': {
      const billingId = validId(r.recurringBillingId);
      return link('/recurring', billingId ? { recurringBillingId: billingId } : undefined);
    }
    case 'obligation': return record('/checklist', 'obligation', 'obligationId');
    case 'task': return record('/content', 'task', 'taskId');
    case 'document_review': return record('/documents', 'document_version', 'documentId');
    case 'backup':
      return r.reason === 'empty' && r.id == null ? '/backup#backup-create' : record('/backup', 'backup_history', 'backupId');
    case 'subcontract_withholding':
    case 'subcontract_terms_missing':
    case 'subcontract_payment_terms': {
      const orderId = validId(r.orderId);
      return link('/subcontractors', orderId ? { orderId, ...(kind === 'subcontract_withholding' ? { field: 'withholding' } : {}) } : undefined);
    }
    case 'payroll_year_end':
    case 'payroll_salary_report':
    case 'payroll_withholding': {
      const base = { tab: 'payroll', year: String(year) };
      if (!year) return link('/tax');
      if (kind === 'payroll_salary_report') return link('/tax', { ...base, section: 'salary-report' });
      const workerId = validId(r.workerId);
      if (kind === 'payroll_year_end') return link('/tax', workerId ? { ...base, workerId } : undefined);
      const ids = r.paymentIds;
      return link('/tax', due && typeof r.period === 'string' && r.period && Array.isArray(ids) && ids.length && ids.every(validId)
        ? { ...base, period: r.period, dueDate: due, paymentIds: ids.join(',') } : undefined);
    }
    case 'cash_shortage': return link('/cashflow', due && ref ? { shortage: due } : undefined);
    case 'rule_pack_missing_year':
    case 'rule_pack_stale': {
      if (!year) return link('/rule-packs');
      const params = { fiscalYear: String(year) };
      if (kind === 'rule_pack_missing_year') return link('/rule-packs', params);
      return link('/rule-packs', typeof r.packId === 'string' && r.packId ? { ...params, packId: r.packId } : undefined);
    }
    case 'law_transition':
      return link('/checklist', due && typeof r.key === 'string' && r.key
        ? { tab: 'calendar', year: due.slice(0, 4), key: r.key, dueDate: due } : undefined);
    default: return restoreDrillLink(kind);
  }
}

export const missingTarget = '対象が見つかりません。';
export function focusTarget(element: Pick<HTMLElement, 'focus' | 'scrollIntoView'>) {
  element.focus({ preventScroll: true });
  element.scrollIntoView({ block: 'center' });
}

// Resolve after React commits the selected tab and its asynchronously loaded rows.
export function useAgendaFocus(target: string | null, ready = true) {
  const location = useLocation();
  useEffect(() => {
    if (!ready || !target) return;
    const element = document.getElementById(target);
    if (element) focusTarget(element);
  }, [location.key, target, ready]);
}

export function findTarget<T extends { id?: string | number }>(rows: T[], id: string | null) {
  return id ? rows.find(row => String(row.id) === id) : undefined;
}
export function useAgendaRow<T extends { id?: string | number }>(key: string, rows: T[], loading: boolean, visible = true) {
  const [params] = useSearchParams();
  const id = validId(params.get(key));
  const row = findTarget(rows, id);
  const missing = params.has('missing') || (params.has(key) && !loading && !row);
  useAgendaFocus(row ? key + '-' + id : null, visible && !loading);
  return { row, missing, params, id };
}
