import { NavLink, useLocation } from 'react-router-dom';
import { extraTabsOf, findWorkspace } from '../lib/workspaces.js';

/** 画面上部の水平タブ(リンク)。帳票ルートでは出さない。 */
export function WorkspaceTabs() {
  const { pathname } = useLocation();
  const workspace = findWorkspace(pathname);
  if (!workspace || !pathname.toLowerCase().startsWith(`/work/${workspace.id}/`)) return null;

  const extras = extraTabsOf(workspace.id);
  return (
    <>
      {workspace.tabs.length > 1 && (
        <nav className="ws-tabs" aria-label={`${workspace.label}の画面切替`}>
          {workspace.tabs.map((tab) => (
            <NavLink
              key={tab.path}
              to={tab.path}
              className={({ isActive }) => (isActive ? 'ws-tab active' : 'ws-tab')}
            >
              {tab.label}
            </NavLink>
          ))}
        </nav>
      )}
      {extras.length > 0 && (
        <nav className="ws-tabs ws-tabs-extra" aria-label={`${workspace.label}の追加画面`}>
          {extras.map((tab) => (
            <NavLink
              key={tab.path}
              to={tab.path}
              className={({ isActive }) => (isActive ? 'ws-tab active' : 'ws-tab')}
            >
              {tab.label}
            </NavLink>
          ))}
        </nav>
      )}
      {'frozenNote' in workspace && <p className="ws-frozen-note">{workspace.frozenNote}</p>}
    </>
  );
}
