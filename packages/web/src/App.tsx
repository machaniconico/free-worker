import { QuestionProvider } from './components/ConfirmDialog.js';
import { useEffect, useState } from 'react';
import { Link, Outlet, useLocation } from 'react-router-dom';
import { watchAgenda, urgentCount as countUrgent, type AgendaState } from './lib/agenda.js';
import { CommandPalette } from './components/CommandPalette.js';
import { ToastProvider } from './components/ToastProvider.js';
import { WorkspaceTabs } from './components/WorkspaceTabs.js';
import { appliedTheme, changeTheme, THEMES, type Theme } from './lib/theme.js';
import { findWorkspace, WORKSPACES } from './lib/workspaces.js';

const icons = {
  overview: 'M3 11L12 3L21 11V21H14V14H10V21H3Z',
  sales: 'M4 3H20V21H4Z M8 8H16 M8 12H16 M8 16H12',
  products: 'M3 7L12 3L21 7V17L12 21L3 17Z M3 7L12 11L21 7 M12 11V21',
  customers: 'M8 8a4 4 0 1 0 8 0a4 4 0 1 0 -8 0 M4 21a8 7 0 0 1 16 0',
  expenses: 'M5 3H19V21L15 18L12 21L9 18L5 21Z M9 7L12 11L15 7 M9 12H15 M12 11V16',
  assets: 'M3 4H21V16H3Z M12 16V20 M7 20H17',
  subcontracts: 'M3 7H21V20H3Z M8 7V4H16V7 M3 12H21 M12 11V14',
  tax: 'M5 3H19V21H5Z M8 7H16 M9 12H10 M14 12H15 M9 16H10 M14 16H15',
  documents: 'M3 5H10L13 8H21V20H3Z M3 11H21',
  accounting: 'M3 4H14V9 M14 16V21H3V4 M9 12H22L18 8 M22 12L18 16',
  content: 'M4 16L17 3L21 7L8 20L3 21Z M14 6L18 10',
  system: 'M3 6H10 M14 6H21 M10 4H14V8H10Z M3 17H6 M10 17H21 M6 15H10V19H6Z',
};
const THEME_LABELS: Record<Theme, string> = { light: 'ライト', dark: 'ダーク', system: 'OS連動' };

export function App() {
  const [cmdOpen, setCmdOpen] = useState(false);
  const [mobileCollapsed, setMobileCollapsed] = useState(true);
  const { pathname } = useLocation();
  const currentWorkspace = findWorkspace(pathname);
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

  return (
    <ToastProvider><QuestionProvider>
      <div className={pathname === '/work/expenses/attachments' ? 'app attachment-workspace' : 'app'}>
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

          <nav aria-label="メインメニュー" className="nav-list">
            {WORKSPACES.map((workspace) => {
              const home = workspace.tabs[0].path;
              const active = currentWorkspace?.id === workspace.id;
              return (
                <Link
                  key={workspace.id}
                  aria-label={workspace.label}
                  title={workspace.label}
                  to={home}
                  className={active ? 'nav active' : 'nav'}
                  aria-current={active ? (pathname === home ? 'page' : 'true') : undefined}
                  onClick={() => setMobileCollapsed(true)}
                >
                  <svg className="rail-icon" width="20" height="20" viewBox="0 0 24 24" aria-hidden="true">
                    <path d={icons[workspace.id]} fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinejoin="round" />
                  </svg>
                  <span>{workspace.label}</span>
                  {workspace.id === 'overview' && urgentCount > 0 && (
                    <span className="nav-count" title={`期限超過・間近が${urgentCount}件`}>
                      {urgentCount}
                    </span>
                  )}
                  {'frozenNote' in workspace && <span className="badge badge-muted">凍結</span>}
                </Link>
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
          <WorkspaceTabs />
          <Outlet context={state} />
        </main>
      </div>
      <CommandPalette open={cmdOpen} onClose={() => setCmdOpen(false)} />
    </QuestionProvider></ToastProvider>
  );
}
