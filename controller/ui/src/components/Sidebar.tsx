import { useLayoutEffect, useRef } from 'react';
import { NavLink, useLocation } from 'react-router-dom';

interface NavItem {
  to: string;
  label: string;
  unavailable?: boolean;
  icon?: string;
}

const NAV_ITEMS: NavItem[] = [
  { to: '/',          label: 'Dashboard' },
  { to: '/setup',     label: 'Set up Ozma' },
  { to: '/help',      label: 'Help' },
  { to: '/nodes',     label: 'Nodes' },
  { to: '/apps',      label: 'Remote Apps' },
  { to: '/scenarios', label: 'Scenarios' },
  { to: '/streaming', label: 'Streaming' },
  { to: '/media',     label: 'Media' },
  { to: '/streams',   label: 'Streams & Cameras' },
  { to: '/audio',     label: 'Audio' },
  { to: '/rgb',       label: 'RGB' },
  { to: '/controls',       label: 'Controls' },
  { to: '/routing-graph',  label: 'Routing Graph', unavailable: true },
  { to: '/settings',       label: 'Settings' },
];

interface SidebarProps {
  className?: string;
  narrow?: boolean;
}

export default function Sidebar({ className = '', narrow = false }: SidebarProps) {
  const ref = useRef<HTMLElement>(null);
  const { pathname } = useLocation();
  useLayoutEffect(() => {
    const nav = ref.current;
    if (!nav || !narrow) return;
    const reveal = (event?: Event) => {
      if (nav.scrollWidth <= nav.clientWidth && nav.scrollHeight <= nav.clientHeight) return;
      // Repositioning a pointer-focused link before mouseup can redirect the
      // release to its neighbour. Only keyboard focus needs an immediate reveal.
      const focused = nav.querySelector('a:focus-visible');
      if (event?.type === 'focusin' && !focused) return;
      const link = focused ?? nav.querySelector('a[aria-current="page"]');
      if (!link) return;
      if (nav.scrollHeight > nav.clientHeight) {
        // Reveal inside the short sidebar without moving the shell or content pane.
        const r = link.getBoundingClientRect(), box = nav.getBoundingClientRect();
        if (r.top < box.top + 5) nav.scrollTop += r.top - box.top - 5;
        else if (r.bottom > box.bottom - 5) nav.scrollTop += r.bottom - box.bottom + 5;
      } else link.scrollIntoView({ inline: 'center', block: 'nearest' });
    };
    const leave = (event: FocusEvent) => {
      // Back may leave keyboard focus on the previous route. Restore the
      // current route once focus leaves the row, never between adjacent links.
      if (event.relatedTarget instanceof Node && nav.contains(event.relatedTarget)) return;
      reveal();
    };
    reveal();
    window.addEventListener('resize', reveal);
    nav.addEventListener('focusin', reveal);
    nav.addEventListener('focusout', leave);
    return () => {
      window.removeEventListener('resize', reveal);
      nav.removeEventListener('focusin', reveal);
      nav.removeEventListener('focusout', leave);
    };
  }, [narrow, pathname]);

  return (
    <nav
      ref={ref}
      className={`flex flex-col w-56 bg-zinc-900 border-r border-zinc-800 py-6 px-3 gap-1 ${className} ${narrow ? 'md:overflow-y-auto md:overscroll-y-contain max-md:w-full max-md:flex-row max-md:shrink-0 max-md:overflow-x-auto max-md:whitespace-nowrap max-md:py-2 max-md:[&>div]:hidden' : ''}`}
    >
      <div className="px-3 mb-6">
        <span className="text-emerald-400 font-bold text-lg tracking-tight">ozma</span>
      </div>
      {NAV_ITEMS.map((item) => item.unavailable ? (
        <span key={item.to} className="rounded-md px-3 py-2 text-sm text-zinc-400">
          {item.label} (unavailable)
        </span>
      ) : (
        <NavLink
          key={item.to}
          to={item.to}
          end={item.to === '/'}
          className={({ isActive }) =>
            [
              'rounded-md px-3 py-2 text-sm transition-colors',
              isActive
                ? 'bg-emerald-400/10 text-emerald-400 font-medium'
                : 'text-zinc-400 hover:text-zinc-100 hover:bg-zinc-800',
            ].join(' ')
          }
        >
          {item.label}
        </NavLink>
      ))}
    </nav>
  );
}
