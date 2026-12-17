import { useEffect, useState } from 'react';
import { NavLink, Outlet } from 'react-router-dom';
import { watchAgenda, urgentCount as countUrgent, type AgendaState } from './lib/agenda.js';
import { CommandPalette } from './components/CommandPalette.js';
import { ToastProvider } from './components/ToastProvider.js';
import { appliedTheme, changeTheme, THEMES, type Theme } from './lib/theme.js';

type NavItem = { to: string; label: string; end?: boolean };

const THEME_LABELS: Record<Theme, string> = { light: 'ライト', dark: 'ダーク', system: 'OS連動' };

const NAV: ReadonlyArray<{ heading: string; defaultOpen: boolean; links: NavItem[] }> = [
  {
    heading: '経営・ダッシュボード',
    defaultOpen: true,
    links: [
      { to: '/', label: 'ホーム', end: true },
      { to: '/dashboard', label: 'ダッシュボード' },
      { to: '/cashflow', label: '資金繰り' },
    ],
  },
  {
    heading: '取引・売上',
    defaultOpen: true,
    links: [
      { to: '/sales', label: '売上・請求' },
      { to: '/quotes', label: '見積書' },
      { to: '/recurring', label: '定期請求' },
      { to: '/products', label: '商品管理' },
      { to: '/customers', label: '顧客・同意' },
      { to: '/content', label: 'コンテンツ' },
    ],
  },
  {
    heading: '経費・証憑・資産',
    defaultOpen: true,
    links: [
      { to: '/expenses', label: '経費管理' },
      { to: '/attachments', label: '証憑ストレージ' },
      { to: '/fixed-assets', label: '固定資産' },
      { to: '/subcontractors', label: '外注管理' },
      { to: '/accounting-export', label: '会計仕訳CSV' },
    ],
  },
  {
    heading: '税務・法令・申告',
    defaultOpen: true,
    links: [
      { to: '/checklist', label: 'チェックリスト' },
      { to: '/tax', label: '確定申告' },
      { to: '/documents', label: '文書・規約' },
      { to: '/rule-packs', label: 'ルールパック' },
    ],
  },
  {
    heading: 'システム・設定',
    defaultOpen: false,
    links: [
      { to: '/profile', label: '事業プロフィール' },
      { to: '/backup', label: 'バックアップ' },
      { to: '/audit', label: '監査ログ' },
      { to: '/settings', label: '設定' },
    ],
  },
];

export function App() {
  const [cmdOpen, setCmdOpen] = useState(false);
  const [mobileCollapsed, setMobileCollapsed] = useState(true);
  const [openSections, setOpenSections] = useState<Record<string, boolean>>(() =>
    Object.fromEntries(NAV.map((g) => [g.heading, g.defaultOpen])),
  );
  const [state, setState] = useState<AgendaState>({ agenda: null, agendaError: null });
  const urgentCount = countUrgent(state.agenda);
  const [theme, setTheme] = useState<Theme>(() => appliedTheme());

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setCmdOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  useEffect(() => watchAgenda(setState), []);

  const toggleSection = (heading: string) => {
    setOpenSections((prev) => ({ ...prev, [heading]: !prev[heading] }));
  };

  return (
    <ToastProvider>
      <div className="app">
        <aside className={mobileCollapsed ? 'sidebar collapsed' : 'sidebar'}>
          <div className="sidebar-header">
            <div className="brand">
              <span className="brand-mark">FW</span>
              <div>
                <div className="brand-title">free-worker</div>
                <div className="brand-sub">個人事業支援デスク</div>
              </div>
            </div>
            <button
              type="button"
              className="btn sm mobile-menu-btn"
              aria-expanded={!mobileCollapsed}
              onClick={() => setMobileCollapsed((v) => !v)}
            >
              {mobileCollapsed ? 'メニュー' : '閉じる'}
            </button>
          </div>

          <button type="button" className="cmd-trigger" onClick={() => setCmdOpen(true)}>
            <span>クイック検索・移動…</span>
            <kbd>Ctrl+K</kbd>
          </button>

          <nav aria-label="メインメニュー" className="nav-sections">
            {NAV.map(({ heading, links }, index) => {
              const isOpen = openSections[heading] ?? true;
              return (
                <section className="nav-section" key={heading} aria-labelledby={`nav-section-${index}`}>
                  <button
                    type="button"
                    id={`nav-section-${index}`}
                    className="nav-section-toggle"
                    aria-expanded={isOpen}
                    onClick={() => toggleSection(heading)}
                  >
                    <span className="nav-section-caret" aria-hidden="true">{isOpen ? '▾' : '▸'}</span>
                    <span>{heading}</span>
                  </button>
                  {isOpen &&
                    links.map(({ to, label, end }) => (
                      <NavLink
                        key={to}
                        to={to}
                        end={end}
                        className={({ isActive }) => (isActive ? 'nav active' : 'nav')}
                        onClick={() => setMobileCollapsed(true)}
                      >
                        <span>{label}</span>
                        {to === '/' && urgentCount > 0 && (
                          <span className="nav-count" title={`期限超過・間近が${urgentCount}件`}>
                            {urgentCount}
                          </span>
                        )}
                      </NavLink>
                    ))}
                </section>
              );
            })}
          </nav>

          <div className="sidebar-footer">
            <div className="theme-switch" role="group" aria-label="表示テーマ">
              {THEMES.map((value) => (
                <button
                  key={value}
                  type="button"
                  aria-pressed={theme === value}
                  onClick={() => {
                    changeTheme(value);
                    setTheme(value);
                  }}
                >
                  {THEME_LABELS[value]}
                </button>
              ))}
            </div>
            <div className="offline-badge" title="クラウドAIに依存しません">
              ● ローカル動作 / AI非依存
            </div>
          </div>
        </aside>
        <main className="content">
          <Outlet context={state} />
        </main>
      </div>
      <CommandPalette open={cmdOpen} onClose={() => setCmdOpen(false)} />
    </ToastProvider>
  );
}
