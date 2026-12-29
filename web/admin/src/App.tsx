import { useState } from 'react'
import { Layout, Menu, Switch } from 'antd'
import {
  BugOutlined,
  DashboardOutlined,
  DatabaseOutlined,
  FileTextOutlined,
  LogoutOutlined,
  ScheduleOutlined,
  SettingOutlined,
  CloudDownloadOutlined,
  TeamOutlined,
} from '@ant-design/icons'
import { Navigate, Route, Routes, useLocation, useNavigate } from 'react-router-dom'
import CrashPage from './pages/CrashPage'
import DashboardPage from './pages/DashboardPage'
import DbPage from './pages/DbPage'
import JobsPage from './pages/JobsPage'
import LoginPage from './pages/LoginPage'
import LogsPage from './pages/LogsPage'
import RemoteConfigPage from './pages/RemoteConfigPage'
import SettingsPage from './pages/SettingsPage'
import UsersPage from './pages/UsersPage'
import { useTheme } from './theme'
import { tokens } from './api'

function RequireAuth({ children }: { children: React.ReactNode }) {
  if (!tokens.access) return <Navigate to="/login" replace />
  return <>{children}</>
}

function Shell({ children }: { children: React.ReactNode }) {
  const nav = useNavigate()
  const loc = useLocation()
  const { mode, toggle } = useTheme()
  const [collapsed, setCollapsed] = useState(false)
  const selected =
    loc.pathname.startsWith('/users') ? ['users']
    : loc.pathname.startsWith('/db') ? ['db']
    : loc.pathname.startsWith('/logs') ? ['logs']
    : loc.pathname.startsWith('/jobs') ? ['jobs']
    : loc.pathname.startsWith('/crash') ? ['crash']
    : loc.pathname.startsWith('/remote-config') ? ['remote-config']
    : loc.pathname.startsWith('/settings') ? ['settings']
    : loc.pathname.startsWith('/login') ? []
    : ['dashboard']

  return (
    <Layout style={{ height: '100vh', overflow: 'hidden' }}>
      <Layout.Sider
        theme="dark"
        width={200}
        collapsedWidth={48}
        collapsible
        collapsed={collapsed}
        onCollapse={setCollapsed}
      >
        <div
          style={{
            color: '#fff',
            padding: '18px 16px',
            fontWeight: 600,
            fontSize: 16,
            whiteSpace: 'nowrap',
            overflow: 'hidden',
            display: collapsed ? 'none' : 'block',
          }}
        >
          Rovortex Admin
        </div>
        <Menu
          theme="dark"
          mode="inline"
          selectedKeys={selected}
          items={[
            { key: 'dashboard', icon: <DashboardOutlined />, label: '仪表盘' },
            { key: 'users', icon: <TeamOutlined />, label: '用户管理' },
            { key: 'crash', icon: <BugOutlined />, label: '崩溃报告' },
            { key: 'logs', icon: <FileTextOutlined />, label: '日志' },
            { key: 'jobs', icon: <ScheduleOutlined />, label: '定时任务' },
            { key: 'db', icon: <DatabaseOutlined />, label: '数据库' },
            { key: 'remote-config', icon: <CloudDownloadOutlined />, label: '远程配置' },
            { key: 'settings', icon: <SettingOutlined />, label: '服务配置' },
          ]}
          onClick={({ key }) => nav(key === 'dashboard' ? '/' : `/${key}`)}
        />
        <Menu
          theme="dark"
          mode="inline"
          selectable={false}
          style={{ position: 'absolute', bottom: 96, width: '100%' }}
          items={[{ key: 'logout', icon: <LogoutOutlined />, label: '退出登录' }]}
          onClick={() => {
            tokens.clear()
            nav('/login')
          }}
        />
        <div
          style={{
            position: 'absolute',
            bottom: 48,
            width: '100%',
            padding: '12px 16px',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          {collapsed ? (
            <Switch size="small" checked={mode === 'dark'} onChange={toggle} />
          ) : (
            <>
              <span style={{ color: 'rgba(255,255,255,0.65)', fontSize: 12 }}>暗色</span>
              <Switch size="small" checked={mode === 'dark'} onChange={toggle} />
            </>
          )}
        </div>
      </Layout.Sider>
      <Layout.Content style={{ padding: 24, overflowY: 'auto' }}>{children}</Layout.Content>
    </Layout>
  )
}

export default function App() {
  return (
    <Routes>
      <Route path="/login" element={<LoginPage />} />
      <Route
        path="/"
        element={
          <RequireAuth>
            <Shell>
              <DashboardPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/users"
        element={
          <RequireAuth>
            <Shell>
              <UsersPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/db"
        element={
          <RequireAuth>
            <Shell>
              <DbPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/logs"
        element={
          <RequireAuth>
            <Shell>
              <LogsPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/crash"
        element={
          <RequireAuth>
            <Shell>
              <CrashPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/jobs"
        element={
          <RequireAuth>
            <Shell>
              <JobsPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/remote-config"
        element={
          <RequireAuth>
            <Shell>
              <RemoteConfigPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route
        path="/settings"
        element={
          <RequireAuth>
            <Shell>
              <SettingsPage />
            </Shell>
          </RequireAuth>
        }
      />
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  )
}
