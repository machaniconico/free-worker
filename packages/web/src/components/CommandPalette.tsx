import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { api } from '../api.js';
import { formatYen } from '../lib/format.js';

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

interface SearchRecord {
  orders: Array<{ id?: string | number; orderNo?: string; productTitle?: string; orderedAt?: string; amountTaxIncluded?: number }>;
  expenses: Array<{ id?: number; vendor?: string | null; category: string; spentAt: string; amountTaxIncluded: number }>;
  customers: Array<{ id: number; name: string }>;
}

export function CommandPalette({ open, onClose }: { open: boolean; onClose: () => void }) {
  const navigate = useNavigate();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [records, setRecords] = useState<SearchRecord | null>(null);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
      setQuery('');
      setSelectedIndex(0);
      window.setTimeout(() => inputRef.current?.focus(), 0);
      // ローカルDBから検索対象を一度だけ取得（完全ローカル）
      if (!records) {
        Promise.all([
          api.get<SearchRecord['orders']>('/api/sales').catch(() => []),
          api.get<SearchRecord['expenses']>('/api/expenses').catch(() => []),
          api.get<SearchRecord['customers']>('/api/customers').catch(() => []),
        ]).then(([orders, expenses, customers]) => setRecords({ orders, expenses, customers }));
      }
    } else if (!open && el.open) {
      el.close();
    }
  }, [open, records]);

  const items = useMemo<CommandItem[]>(() => {
    const q = query.trim().toLowerCase();
    const base = q
      ? STATIC_COMMANDS.filter((c) => `${c.label} ${c.sub} ${c.keywords}`.toLowerCase().includes(q))
      : STATIC_COMMANDS.slice(0, 12);

    if (q.length < 2 || !records) return base;

    const dynamic: CommandItem[] = [];
    for (const c of records.customers) {
      if (c.name.toLowerCase().includes(q)) {
        dynamic.push({
          id: `cust-${c.id}`,
          label: `顧客: ${c.name}`,
          sub: '売上を検索',
          to: `/sales?scope=all&q=${encodeURIComponent(c.name)}`,
          keywords: c.name,
        });
      }
    }
    for (const o of records.orders) {
      const hay = `${o.orderNo ?? ''} ${o.productTitle ?? ''} ${o.orderedAt ?? ''} ${o.amountTaxIncluded ?? ''}`.toLowerCase();
      if (hay.includes(q)) {
        dynamic.push({
          id: `order-${o.id}`,
          label: `注文: ${o.productTitle ?? o.orderNo ?? `#${o.id}`}`,
          sub: `${o.orderedAt ?? ''} / ${o.amountTaxIncluded != null ? formatYen(o.amountTaxIncluded) : ''}`,
          to: `/sales?scope=all&q=${encodeURIComponent(String(o.orderNo ?? o.productTitle ?? ''))}`,
          keywords: hay,
        });
      }
      if (dynamic.length >= 12) break;
    }
    for (const e of records.expenses) {
      const hay = `${e.vendor ?? ''} ${e.category} ${e.spentAt} ${e.amountTaxIncluded}`.toLowerCase();
      if (hay.includes(q)) {
        dynamic.push({
          id: `exp-${e.id}`,
          label: `経費: ${e.vendor || e.category} (${e.category})`,
          sub: `${e.spentAt} / ${formatYen(e.amountTaxIncluded)}`,
          to: `/expenses?scope=all&q=${encodeURIComponent(e.vendor || e.category)}`,
          keywords: hay,
        });
      }
      if (dynamic.length >= 18) break;
    }
    return [...base, ...dynamic].slice(0, 20);
  }, [query, records]);

  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  const execute = (item: CommandItem) => {
    onClose();
    navigate(item.to);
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
          placeholder="画面移動・新規登録・顧客/注文/経費を検索…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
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
      <div className="cmd-list" role="listbox">
        {items.length === 0 ? (
          <p className="muted" style={{ padding: '14px 12px', margin: 0 }}>一致する項目がありません。</p>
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
