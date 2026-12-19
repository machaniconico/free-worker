import { useEffect, useMemo, useRef, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { api } from '../api.js';
import { toJapaneseError } from '../lib/format.js';
import { canonicalUrl, EXTRA_TABS, WORKSPACES } from '../lib/workspaces.js';

export interface CommandItem {
  id: string;
  label: string;
  sub: string;
  to: string;
  keywords: string;
}

const STATIC_COMMANDS: ReadonlyArray<CommandItem> = [
  // Quick actions
  { id: 'act-sale', label: '+ 売上・注文を登録', sub: 'クイック操作', to: '/sales?new=1', keywords: '売上 注文 新規 追加 sale order' },
  { id: 'act-expense', label: '+ 経費を登録', sub: 'クイック操作', to: '/expenses?new=1', keywords: '経費 新規 追加 レシート expense' },
  { id: 'act-quote', label: '+ 見積書を作成', sub: 'クイック操作', to: '/quotes?new=1', keywords: '見積 新規 作成 quote' },
  { id: 'act-unpaid', label: '未入金の注文一覧を開く', sub: 'クイック操作', to: '/sales?scope=all&status=unpaid', keywords: '未入金 未収 売掛 消込 unpaid' },
  // Navigation
  ...EXTRA_TABS.map(tab => ({
    id: 'nav-' + tab.path, label: tab.label, sub: '画面移動', to: tab.path,
    keywords: tab.path === '/work/sales/reconciliation' ? '銀行明細消込 銀行明細の消し込み bank reconciliation' : tab.path,
  })),
  { id: 'nav-home', label: 'ホーム（今日の業務デスク）', sub: '画面移動', to: '/', keywords: 'ホーム 今日 やること home' },
  { id: 'nav-dash', label: 'ダッシュボード（月次分析）', sub: '画面移動', to: '/dashboard', keywords: 'ダッシュボード KPI 分析 dashboard' },
  { id: 'nav-cashflow', label: '資金繰り', sub: '画面移動', to: '/cashflow', keywords: '資金繰り ランウェイ キャッシュ cashflow' },
  { id: 'nav-products', label: '商品管理', sub: '画面移動', to: '/products', keywords: '商品 サブスク SKU products' },
  { id: 'nav-quotes', label: '見積書', sub: '画面移動', to: '/quotes', keywords: '見積書 quotes' },
  { id: 'nav-sales', label: '売上・請求', sub: '画面移動', to: '/sales', keywords: '売上 請求 入金 領収書 sales' },
  { id: 'nav-recurring', label: '定期請求', sub: '画面移動', to: '/recurring', keywords: '定期請求 サブスク MRR recurring' },
  { id: 'nav-customers', label: '顧客・同意', sub: '画面移動', to: '/customers', keywords: '顧客 取引先 同意 customers' },
  { id: 'nav-content', label: 'コンテンツ', sub: '画面移動', to: '/content', keywords: 'コンテンツ 制作 タスク content' },
  { id: 'nav-expenses', label: '経費管理', sub: '画面移動', to: '/expenses', keywords: '経費 按分 expenses' },
  { id: 'nav-attachments', label: '証憑ストレージ', sub: '画面移動', to: '/attachments', keywords: '証憑 添付 電帳法 レシート attachments' },
  { id: 'nav-assets', label: '固定資産', sub: '画面移動', to: '/fixed-assets', keywords: '固定資産 減価償却 fixed assets' },
  { id: 'nav-sub', label: '外注管理', sub: '画面移動', to: '/subcontractors', keywords: '外注 支払調書 発注書 subcontractors' },
  { id: 'nav-csv', label: '会計仕訳CSV', sub: '画面移動', to: '/accounting-export', keywords: '会計 仕訳 CSV freee 弥生 マネーフォワード accounting' },
  { id: 'nav-check', label: 'チェックリスト', sub: '画面移動', to: '/checklist', keywords: 'チェックリスト 法令 期限 checklist' },
  { id: 'nav-tax', label: '確定申告', sub: '画面移動', to: '/tax', keywords: '確定申告 納税 源泉 消費税 tax' },
  { id: 'nav-docs', label: '文書・規約', sub: '画面移動', to: '/documents', keywords: '文書 規約 特商法 契約 documents' },
  { id: 'nav-packs', label: 'ルールパック', sub: '画面移動', to: '/rule-packs', keywords: 'ルールパック 税制 年度 rule packs' },
  { id: 'nav-profile', label: '事業プロフィール', sub: '画面移動', to: '/profile', keywords: '事業プロフィール 屋号 インボイス profile' },
  { id: 'nav-backup', label: 'バックアップ', sub: '画面移動', to: '/backup', keywords: 'バックアップ 復元 暗号化 backup' },
  { id: 'nav-audit', label: '監査ログ', sub: '画面移動', to: '/audit', keywords: '監査ログ 履歴 audit' },
  { id: 'nav-settings', label: '設定・稼働状況', sub: '画面移動', to: '/settings', keywords: '設定 稼働状況 通知 AI settings' },
];

const destinations = {
  order: ['/sales', '注文'], expense: ['/expenses', '経費'], customer: ['/customers', '顧客'],
  vendor: ['/subcontractors', '外注先'], attachment: ['/attachments', '証憑'], obligation: ['/checklist', 'チェックリスト'],
} as const;
interface Hit { type: keyof typeof destinations; id: number; label: string; subtitle: string }
type Groups = Record<string, Hit[]>;
export function commandFor(hit: Hit): CommandItem {
  const [path, type] = destinations[hit.type];
  return { id: hit.type + hit.id, label: type + '・' + hit.label, sub: hit.subtitle,
    keywords: '', to: canonicalUrl(path) + '?' + hit.type + 'Id=' + hit.id };
}

const storageKey = 'free-worker.recentPaths';
const paths = new Set<string>([...WORKSPACES.flatMap(w => w.tabs.map(t => t.path)), ...EXTRA_TABS.map(t => t.path)]);
export function recentPaths(current: string, stored: unknown): string[] {
  return [...new Set([current, ...(Array.isArray(stored) ? stored : [])]
    .filter((p): p is string => typeof p === 'string' && paths.has(p)))].slice(0, 8);
}

export function scheduleSearch(query: string, composing: boolean, publish: (items: CommandItem[]) => void,
  fail: (message: string) => void) {
  let active = true;
  if (!query.trim() || composing) return () => {};
  const timer = setTimeout(() => {
    void api.get<{groups: Groups}>('/api/search?q=' + encodeURIComponent(query.trim()))
      .then(({groups}) => { if (active) publish(Object.values(groups).flat().map(commandFor)); })
      .catch((e: unknown) => { if (active) fail(toJapaneseError(e)); });
  }, 150);
  return () => { active = false; clearTimeout(timer); };
}

export function matchingCommands(query: string) {
  const q = query.normalize('NFKC').trim().toLowerCase();
  return STATIC_COMMANDS.filter(c =>
    `${c.label} ${c.sub} ${c.keywords}`.toLowerCase().includes(q));
}

export function CommandPalette({ open, onClose }: { open: boolean; onClose: () => void }) {
  const navigate = useNavigate();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [records, setRecords] = useState<CommandItem[]>([]);
  const [recent, setRecent] = useState<string[]>([]);
  const [composing, setComposing] = useState(false);
  const [error, setError] = useState('');
  const sequence = useRef(0);
  const { pathname } = useLocation();
  useEffect(() => {
    let stored: unknown;
    try { stored = JSON.parse(localStorage.getItem(storageKey) ?? '[]'); } catch { stored = []; }
    const paths = recentPaths(pathname, stored);
    setRecent(paths);
    try { localStorage.setItem(storageKey, JSON.stringify(paths)); } catch { /* storage unavailable */ }
  }, [pathname]);

  useEffect(() => {
    const n = ++sequence.current;
    setRecords([]);
    setError('');
    if (!open) return;
    return scheduleSearch(query, composing, items => {
      if (sequence.current === n) setRecords(items);
    }, message => { if (sequence.current === n) setError(message); });
  }, [query, composing, open]);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
      setQuery('');
      setSelectedIndex(0);
      window.setTimeout(() => inputRef.current?.focus(), 0);
      setComposing(false);
    } else if (!open && el.open) {
      el.close();
    }
  }, [open]);

  const items = useMemo<CommandItem[]>(() => {
    if (query.trim()) return [...matchingCommands(query), ...records];
    const history = recent.flatMap(path => {
      const command = STATIC_COMMANDS.find(c => canonicalUrl(c.to) === path);
      return command ? [{...command, sub: '最近使った画面'}] : [];
    });
    return [...history, ...STATIC_COMMANDS.filter(c => !recent.includes(canonicalUrl(c.to)))];
  }, [query, records, recent]);

  useEffect(() => {
    dialogRef.current?.querySelector('[aria-selected=true]')?.scrollIntoView({block: 'nearest'});
  }, [selectedIndex]);

  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  const execute = (item: CommandItem) => {
    onClose();
    // 旧URLのまま遷移すると、表示中の画面へのクイック操作で画面が作り直される。
    navigate(canonicalUrl(item.to));
  };

  if (!open) return null;

  return (
    <dialog
      ref={dialogRef}
      className="cmd-dialog"
      aria-label="クイック検索・画面移動"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current) onClose();
      }}
    >
      <div className="cmd-input-wrap">
        <input
          ref={inputRef}
          type="search"
          className="cmd-input"
          placeholder="画面移動・新規登録・帳簿・顧客・外注先・証憑・チェックリストを検索…"
          value={query}
          onCompositionStart={() => setComposing(true)}
          onCompositionEnd={e => { setQuery(e.currentTarget.value); setComposing(false); }}
          onChange={e => { setQuery(e.target.value); setRecords([]); }}
          onKeyDown={(e) => {
            if (composing || e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (e.key === 'ArrowDown') {
              e.preventDefault();
              setSelectedIndex((i) => Math.min(i + 1, Math.max(items.length - 1, 0)));
            } else if (e.key === 'ArrowUp') {
              e.preventDefault();
              setSelectedIndex((i) => Math.max(i - 1, 0));
            } else if (e.key === 'Enter' && items[selectedIndex]) {
              e.preventDefault();
              execute(items[selectedIndex]!);
            }
          }}
        />
      </div>
      {error && <p role="alert">{error}</p>}
      <div className="cmd-list" role="listbox">
        {items.length === 0 ? (
          <p className="muted">一致する項目がありません。</p>
        ) : (
          items.map((item, idx) => (
            <button
              key={item.id}
              type="button"
              role="option"
              aria-selected={idx === selectedIndex}
              className={idx === selectedIndex ? 'cmd-item selected' : 'cmd-item'}
              onMouseEnter={() => setSelectedIndex(idx)}
              onClick={() => execute(item)}
            >
              <span>{item.label}</span>
              <span className="cmd-item-sub">{item.sub}</span>
            </button>
          ))
        )}
      </div>
      <div className="cmd-footer">
        <span>↑↓ 選択 / Enter 開く / Esc 閉じる</span>
        <span>ローカル検索（オフライン）</span>
      </div>
    </dialog>
  );
}
