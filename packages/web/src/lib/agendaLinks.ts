import type { AgendaAlert } from './agenda.js';
import { isSelectableYear } from './yearOptions.js';

export function restoreDrillLink(kind: string) {
  return kind === 'restore_drill_due' || kind === 'restore_drill' ? '/backup' : null;
}

const statuses = {
  todo: '未対応', blocked: '前提未完了', scheduled: '予定あり', done: '完了', not_applicable: '対象外',
};

export function yearTransitionLinks({kind, ref}: AgendaAlert) {
  if (kind !== 'year_transition_checklist' || !ref) return null;
  const {fromYear, toYear, openCount, items} = ref;
  if (typeof fromYear !== 'number' || typeof toYear !== 'number' ||
      !isSelectableYear(fromYear) || !isSelectableYear(toYear) || toYear !== fromYear + 1) return null;
  return {
    filing: '/tax?tab=filing-sheet&year=' + fromYear,
    rules: '/rule-packs?fiscalYear=' + toYear,
    transition: fromYear === 2026 ? '/tax?tab=invoice&year=2026' : null,
    openCount: typeof openCount === 'number' && Number.isSafeInteger(openCount) && openCount >= 0 ? openCount : null,
    items: Array.isArray(items) ? items.flatMap(item => {
      if (!item || typeof item.title !== 'string' || typeof item.dueDate !== 'string' ||
          typeof item.status !== 'string' || !Object.hasOwn(statuses, item.status)) return [];
      return [{title: item.title, due: item.dueDate, status: statuses[item.status as keyof typeof statuses]}];
    }) : [],
  };
}
