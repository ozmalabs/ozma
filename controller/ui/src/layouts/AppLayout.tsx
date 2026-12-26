import { Outlet, useMatch, useNavigate } from 'react-router-dom';
import { useAuth } from '../auth/AuthContext';
import Sidebar from '../components/Sidebar';
import TopBar from '../components/TopBar';

interface AppLayoutProps {
  activeNodeName?: string;
}

export default function AppLayout({ activeNodeName }: AppLayoutProps) {
  const navigate = useNavigate();
  const setup = useMatch('/setup');
  const { logout } = useAuth();

  function handleLogout() {
    logout();
    navigate('/login');
  }

  return (
    <div className={`flex h-screen bg-zinc-950 text-zinc-100 overflow-hidden max-md:flex-col ${setup ? '' : 'max-md:h-dvh'}`}>
      <Sidebar narrow className={setup ? '' : 'max-md:[&>a]:py-3'} />
      <div className="flex flex-col flex-1 min-w-0 max-md:min-h-0">
        <TopBar activeNodeName={activeNodeName} onLogout={handleLogout} />
        <main className={`relative flex-1 overflow-y-auto p-6 ${setup ? '' : 'max-md:p-3 max-md:[overflow-wrap:anywhere]'}`}>
          <Outlet />
        </main>
      </div>
    </div>
  );
}
