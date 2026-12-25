import {NavLink, Outlet, useLocation} from 'react-router-dom';

const areas = [
  {to: '/', label: 'Operations', match: (path: string) => path === '/' || path === '/operations'},
  {to: '/automation', label: 'Automation'},
  {to: '/integrations', label: 'Integrations'},
  {to: '/discord', label: 'Discord'}
];

const titles: Record<string, {eyebrow: string; title: string; description: string}> = {
  '/': {
    eyebrow: 'Factory Floor',
    title: 'Operations',
    description: 'Follow active work, inspect immutable lineage, and handle pending approvals.'
  },
  '/operations': {
    eyebrow: 'Factory Floor',
    title: 'Operations',
    description: 'Follow active work, inspect immutable lineage, and handle pending approvals.'
  },
  '/automation': {
    eyebrow: 'Factory Floor',
    title: 'Automation',
    description:
      'Choose the target repository, pin the workflow, and select a Discord channel for approvals.'
  },
  '/integrations': {
    eyebrow: 'Factory Floor',
    title: 'Integrations',
    description: 'Manage least-privilege GitHub identities and model-provider connections.'
  },
  '/discord': {
    eyebrow: 'Factory Floor / Trust',
    title: 'Discord',
    description: 'Configure allowlisted destinations, trusted humans, and reaction evidence.'
  }
};

export function AppShell() {
  const {pathname} = useLocation();
  const page = titles[pathname] ?? titles['/'];

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <NavLink className="brand" to="/" aria-label="Autofactum operations">
          <span className="brand-mark" aria-hidden="true">
            AF
          </span>
          <span>
            <strong>Autofactum</strong>
            <small>Operator console</small>
          </span>
        </NavLink>
        <nav className="primary-nav" aria-label="Primary">
          {areas.map((area) => (
            <NavLink
              key={area.to}
              to={area.to}
              className={({isActive}) =>
                isActive || area.match?.(pathname) ? 'nav-link active' : 'nav-link'
              }
              end={area.to === '/'}
            >
              {area.label}
            </NavLink>
          ))}
        </nav>
        <div className="roadmap-note">
          <span className="status-dot" aria-hidden="true" />
          <span>
            <strong>System online</strong>
            <small>Catalog and designer arrive in later slices.</small>
          </span>
        </div>
      </aside>
      <div className="app-content">
        <header className="page-header">
          <div>
            <p className="eyebrow">{page.eyebrow}</p>
            <h1>{page.title}</h1>
            <p className="page-description">{page.description}</p>
          </div>
        </header>
        <Outlet />
      </div>
    </div>
  );
}
