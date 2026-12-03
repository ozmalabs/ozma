import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from 'react';
import { Navigate, useLocation } from 'react-router-dom';
import {
  clearToken,
  getToken,
  setToken,
  startExpiryWatcher,
  stopExpiryWatcher,
} from './tokenStorage';

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export interface UserInfo {
  id: string;
  username: string;
  display_name: string;
  role: string;
  auth_enabled: boolean;
}

interface AuthContextValue {
  user: UserInfo | null;
  isAuthenticated: boolean;
  authReady: boolean;
  login: (password: string, username?: string) => Promise<void>;
  logout: () => void;
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

const AuthContext = createContext<AuthContextValue | null>(null);

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [user, setUser] = useState<UserInfo | null>(null);
  const [authReady, setAuthReady] = useState(false);

  // A controller explicitly configured without auth returns an anonymous profile.
  const isAuthenticated = user !== null && (user.auth_enabled === false || getToken() !== null);

  const logout = useCallback(() => {
    clearToken();
    stopExpiryWatcher();
    setUser(null);
    if (typeof BroadcastChannel !== 'undefined') {
      const channel = new BroadcastChannel('ozma-auth-session');
      channel.postMessage({ type: 'logout' });
      channel.close();
    }
  }, []);

  const login = useCallback(
    async (password: string, username = '') => {
      const res = await fetch('/api/v1/auth/token', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password, username }),
      });

      if (!res.ok) {
        const body = await res.json().catch(() => ({}));
        throw new Error(body?.detail ?? body?.error ?? 'Login failed');
      }

      const data = await res.json();
      const token: string = data.token;
      const expiresIn: number | undefined = data.expires_in;

      setToken(token, expiresIn);
      startExpiryWatcher(logout);

      // Fetch the current user profile so we can populate the context.
      const meRes = await fetch('/api/v1/users/me', {
        headers: { Authorization: `Bearer ${token}` },
      });

      if (meRes.ok) {
        const me: UserInfo = await meRes.json();
        setUser(me);
      } else {
        // Auth is on but /me failed — still mark as logged in with minimal info.
        setUser({
          id: '',
          username: username || 'admin',
          display_name: 'Admin',
          role: 'owner',
          auth_enabled: true,
        });
      }
      setAuthReady(true);
    },
    [logout],
  );

  // Pop-up app windows are separate browser contexts. Share the current
  // in-memory login with same-origin windows without writing it to storage.
  useEffect(() => {
    let live = true;
    let receivedSession = false;
    const channel = typeof BroadcastChannel !== 'undefined'
      ? new BroadcastChannel('ozma-auth-session')
      : null;
    const timer = window.setTimeout(async () => {
      if (receivedSession) return;
      try {
        const res = await fetch('/api/v1/users/me');
        if (res.ok && live) {
          const me: UserInfo = await res.json();
          if (me.auth_enabled === false) setUser(current => current ?? me);
        }
      } catch {
        // Leave the user unauthenticated; the guarded route shows login.
      } finally {
        if (live) setAuthReady(true);
      }
    }, window.opener ? 1000 : 0);
    if (channel) {
      channel.onmessage = (event: MessageEvent) => {
        const data = event.data as { type?: string; token?: string; user?: UserInfo };
        if (data.type === 'session-request') {
          const token = getToken();
          if (token && user) channel.postMessage({ type: 'session', token, user });
        } else if (data.type === 'session' && data.token) {
          receivedSession = true;
          if (getToken() !== data.token) setToken(data.token);
          if (data.user && !user) setUser(data.user);
          setAuthReady(true);
        } else if (data.type === 'logout') {
          clearToken();
          setUser(null);
          setAuthReady(true);
        }
      };
      channel.postMessage({ type: 'session-request' });
    }
    return () => {
      live = false;
      window.clearTimeout(timer);
      channel?.close();
    };
  }, [user]);

  const value = useMemo<AuthContextValue>(
    () => ({ user, isAuthenticated, authReady, login, logout }),
    [user, isAuthenticated, authReady, login, logout],
  );

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}

// ---------------------------------------------------------------------------
// Hook
// ---------------------------------------------------------------------------

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth must be used inside <AuthProvider>');
  return ctx;
}

// ---------------------------------------------------------------------------
// Guard component
// ---------------------------------------------------------------------------

export function RequireAuth({ children }: { children: React.ReactNode }) {
  const { isAuthenticated, authReady } = useAuth();
  const location = useLocation();

  if (!authReady) {
    return <div className="flex min-h-screen items-center justify-center bg-zinc-950 text-sm text-zinc-400">Opening Ozma session…</div>;
  }
  if (!isAuthenticated) {
    return <Navigate to="/login" state={{ from: location }} replace />;
  }

  return <>{children}</>;
}
