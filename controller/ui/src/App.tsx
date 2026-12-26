import { lazy, Suspense } from 'react'
import { BrowserRouter, Routes, Route, Navigate, Link } from 'react-router-dom'
import { AuthProvider, RequireAuth } from './auth/AuthContext'
import LoginPage from './auth/LoginPage'
import AppLayout from './layouts/AppLayout'

// Lazy-loaded route pages
const Dashboard  = lazy(() => import('./pages/Dashboard'))
const Nodes      = lazy(() => import('./pages/Nodes'))
const NodeDetail = lazy(() => import('./pages/NodeDetail'))
const Scenarios  = lazy(() => import('./pages/Scenarios'))
const Audio      = lazy(() => import('./pages/Audio'))
const Streaming  = lazy(() => import('./pages/Streaming'))
const Controls   = lazy(() => import('./pages/Controls'))
const RGB        = lazy(() => import('./pages/RGB'))
const Settings   = lazy(() => import('./pages/Settings'))
const Streams    = lazy(() => import('./pages/StreamsPage'))
const Setup      = lazy(() => import('./pages/SetupPage'))
const Help       = lazy(() => import('./pages/HelpPage'))
const RemoteApps  = lazy(() => import('./pages/RemoteAppsPage'))
const RemoteAppWindow = lazy(() => import('./pages/RemoteAppWindowPage'))
const Media = lazy(() => import('./pages/MediaPage'))

function PageFallback() {
  return (
    <div className="flex items-center justify-center h-screen bg-oz-bg text-oz-muted font-mono text-sm">
      Loading…
    </div>
  )
}

export default function App() {
  return (
    <BrowserRouter basename="/ui">
      <AuthProvider>
        <Suspense fallback={<PageFallback />}>
          <Routes>
            {/* Public route */}
            <Route path="/login" element={<LoginPage />} />

            {/* All product routes share the application shell and require auth. */}
            <Route element={<RequireAuth><AppLayout /></RequireAuth>}>
              <Route index element={<Dashboard />} />
              <Route path="nodes" element={<Nodes />} />
              <Route path="nodes/:id" element={<NodeDetail />} />
              <Route path="scenarios" element={<Scenarios />} />
              <Route path="audio" element={<Audio />} />
              <Route path="streaming" element={<Streaming />} />
              <Route path="media" element={<Media />} />
              <Route path="controls" element={<Controls />} />
              <Route path="routing-graph" element={
                <section className="text-oz-text">
                  <h1>Routing Graph is unavailable</h1>
                  <p>This version of the controller does not include a routing graph.</p>
                  <Link to="/help" className="underline">Help and setup guide</Link>
                </section>
              } />
              <Route path="rgb" element={<RGB />} />
              <Route path="streams" element={<Streams />} />
              <Route path="setup" element={<Setup />} />
              <Route path="help" element={<Help />} />
              <Route path="settings" element={<Settings />} />
              <Route path="apps" element={<RemoteApps />} />
              <Route path="*" element={<Navigate to="/" replace />} />
            </Route>
            <Route
              path="/apps/:appId/windows/:windowId"
              element={<RequireAuth><RemoteAppWindow /></RequireAuth>}
            />
          </Routes>
        </Suspense>
      </AuthProvider>
    </BrowserRouter>
  )
}
