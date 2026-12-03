import { Card, Col, Row, Segmented, Select, Statistic, Switch, Table, Tag, Typography } from 'antd'
import { useEffect, useMemo, useRef, useState } from 'react'
import { adminApi, apiError, tokens } from '../api'
import { App as AntApp } from 'antd'

interface Stats {
  since: string
  total_users: number
  events: [string, number][]
}

interface Point {
  ts: number
  total: number
  errors: number
  avg_ms: number
  p50_ms: number
  p95_ms: number
  p99_ms: number
  client_errors: number
  server_errors: number
}

const ACTION_LABELS: Record<string, string> = {
  register: '注册',
  login_success: '登录成功',
  login_failure: '登录失败',
  logout: '登出',
  refresh_success: '刷新成功',
  refresh_failure: '刷新失败',
  password_changed: '密码变更',
  email_verification_requested: '验证邮件请求',
  email_verified: '邮箱已验证',
  email_change_requested: '改邮箱请求',
  email_changed: '邮箱已变更',
  magic_link_requested: 'Magic Link 请求',
}

/** 图表显示模式：请求量 / 错误数（4xx+5xx）/ 延迟分位。 */
type ChartMode = 'traffic' | 'errors' | 'latency'

const MODE_SERIES: Record<ChartMode, { label: string; color: string }[]> = {
  traffic: [{ label: '请求', color: '#6366f1' }],
  errors: [
    { label: '4xx', color: '#f59e0b' },
    { label: '5xx', color: '#f87171' },
  ],
  latency: [
    { label: 'P50', color: '#6366f1' },
    { label: 'P95', color: '#f59e0b' },
    { label: 'P99', color: '#f87171' },
  ],
}

/** 多线 SVG 折线：网格 + 悬停提示；不引第三方图表库。 */
function LineChart({ points, mode }: { points: Point[]; mode: ChartMode }) {
  const [hover, setHover] = useState<number | null>(null)
  const W = 860
  const H = 180
  const P = { l: 34, r: 10, t: 10, b: 18 }
  const iw = W - P.l - P.r
  const ih = H - P.t - P.b

  const series = useMemo(
    () =>
      MODE_SERIES[mode].map(({ label }) => ({
        label,
        vals: points.map((p) =>
          mode === 'traffic'
            ? p.total
            : mode === 'errors'
              ? label === '4xx'
                ? p.client_errors
                : p.server_errors
              : label === 'P50'
                ? p.p50_ms
                : label === 'P95'
                  ? p.p95_ms
                  : p.p99_ms,
        ),
      })),
    [points, mode],
  )
  const max = Math.max(1, ...series.flatMap((s) => s.vals))
  const x = (i: number) => P.l + (points.length <= 1 ? iw / 2 : (i * iw) / (points.length - 1))
  const y = (v: number) => P.t + ih - (v / max) * ih

  const fmtTime = (ts: number) =>
    new Date(ts * 1000).toLocaleTimeString('zh-CN', { hour12: false, hour: '2-digit', minute: '2-digit' })

  const gridYs = [0, 0.5, 1].map((f) => P.t + ih - f * ih)
  const gridVals = [0, max / 2, max]

  // 横轴刻度：均分取样（≤8 个），首尾对齐边缘避免文字溢出。
  const tickCount = Math.min(points.length, 8)
  const tickIdxs =
    points.length <= 1
      ? [0]
      : Array.from({ length: tickCount }, (_, i) =>
          Math.round((i * (points.length - 1)) / (tickCount - 1)),
        )

  const tooltip = (() => {
    if (hover === null || !points[hover]) return null
    const p = points[hover]
    const main =
      mode === 'traffic'
        ? `请求 ${p.total}`
        : mode === 'errors'
          ? `4xx ${p.client_errors} · 5xx ${p.server_errors}`
          : `P50 ${p.p50_ms} · P95 ${p.p95_ms} · P99 ${p.p99_ms}ms`
    return `${fmtTime(p.ts)} · ${main} · 均 ${p.avg_ms}ms`
  })()

  return (
    <div style={{ position: 'relative' }}>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        style={{ width: '100%', display: 'block' }}
        onMouseLeave={() => setHover(null)}
        onMouseMove={(e) => {
          const rect = (e.target as SVGElement).ownerSVGElement?.getBoundingClientRect() ??
            (e.currentTarget as unknown as SVGElement).getBoundingClientRect()
          const px = ((e.clientX - rect.left) / rect.width) * W
          const idx = Math.round(((px - P.l) / iw) * (points.length - 1))
          setHover(Math.max(0, Math.min(points.length - 1, idx)))
        }}
      >
        {gridYs.map((gy, i) => (
          <g key={i}>
            <line x1={P.l} x2={W - P.r} y1={gy} y2={gy} stroke="rgba(128,128,128,0.2)" strokeDasharray="3,4" />
            <text x={P.l - 6} y={gy + 4} textAnchor="end" fontSize={10} fill="rgba(128,128,128,0.8)">
              {Math.round(gridVals[i])}
            </text>
          </g>
        ))}
        {points.length > 1 &&
          series.map(({ label, vals }, si) => {
            const path = vals.map((v, i) => `${i === 0 ? 'M' : 'L'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join(' ')
            const color = MODE_SERIES[mode][si].color
            const only = series.length === 1
            return (
              <g key={label}>
                {only && <path d={`${path} L${x(points.length - 1).toFixed(1)},${(P.t + ih).toFixed(1)} L${x(0).toFixed(1)},${(P.t + ih).toFixed(1)} Z`} fill={color} opacity={0.12} />}
                <path d={path} fill="none" stroke={color} strokeWidth={1.6} />
              </g>
            )
          })}
        {hover !== null && points[hover] && (
          <g>
            <line x1={x(hover)} x2={x(hover)} y1={P.t} y2={P.t + ih} stroke="rgba(128,128,128,0.5)" />
            {series.map(({ vals }, si) => (
              <circle
                key={si}
                cx={x(hover)}
                cy={y(vals[hover])}
                r={3}
                fill={MODE_SERIES[mode][si].color}
              />
            ))}
          </g>
        )}
        {points.length > 0 &&
          tickIdxs.map((i) => (
            <text
              key={i}
              x={x(i)}
              y={H - 4}
              fontSize={10}
              textAnchor={i === 0 ? 'start' : i === points.length - 1 ? 'end' : 'middle'}
              fill="rgba(128,128,128,0.8)"
            >
              {fmtTime(points[i].ts)}
            </text>
          ))}
      </svg>
      <div style={{ position: 'absolute', top: 4, left: 44, display: 'flex', gap: 12, fontSize: 11 }}>
        {MODE_SERIES[mode].map(({ label, color }) => (
          <span key={label} style={{ color }}>
            <span
              style={{ display: 'inline-block', width: 10, height: 2, background: color, verticalAlign: 3, marginRight: 4 }}
            />
            {label}
          </span>
        ))}
      </div>
      {tooltip && (
        <div
          style={{
            position: 'absolute',
            top: 4,
            right: 12,
            fontSize: 12,
            fontFamily: 'monospace',
            background: 'rgba(0,0,0,0.55)',
            color: '#fff',
            padding: '2px 8px',
            borderRadius: 4,
            pointerEvents: 'none',
          }}
        >
          {tooltip}
        </div>
      )}
    </div>
  )
}

/** 仪表盘请求折线：history 拉底 + SSE live 追加当前分钟点。 */
function TrafficChart() {
  const { message } = AntApp.useApp()
  const [minutes, setMinutes] = useState(60)
  const [points, setPoints] = useState<Point[]>([])
  const [live, setLive] = useState(true)
  const [mode, setMode] = useState<ChartMode>('traffic')
  const esRef = useRef<EventSource | null>(null)

  useEffect(() => {
    adminApi
      .metricsHistory(minutes)
      .then((d) => setPoints(d.points))
      .catch((err) => message.error(apiError(err)))
  }, [minutes, message])

  useEffect(() => {
    if (!live) {
      esRef.current?.close()
      esRef.current = null
      return
    }
    const base = import.meta.env.VITE_API_BASE ?? 'http://localhost:8080'
    const es = new EventSource(
      `${base}/api/admin/metrics/live?access_token=${encodeURIComponent(tokens.access ?? '')}`,
    )
    es.addEventListener('point', (ev) => {
      const p = JSON.parse((ev as MessageEvent).data) as Point
      setPoints((prev) => {
        // 当前分钟点已在（history 末尾含当前桶）则替换，否则追加。
        if (prev.length && prev[prev.length - 1].ts === p.ts) {
          return [...prev.slice(0, -1), p]
        }
        const next = [...prev, p]
        return next.length > minutes ? next.slice(next.length - minutes) : next
      })
    })
    esRef.current = es
    return () => es.close()
  }, [live, minutes])

  // history 末尾可能含「当前桶」+ live 追加同 ts 点，按 ts 去重合并。
  const merged = useMemo(() => {
    const m = new Map<number, Point>()
    for (const p of points) m.set(p.ts, p)
    return [...m.values()].sort((a, b) => a.ts - b.ts)
  }, [points])

  const totalRecent = merged.reduce((s, p) => s + p.total, 0)
  const err5xx = merged.reduce((s, p) => s + p.server_errors, 0)
  const err4xx = merged.reduce((s, p) => s + p.client_errors, 0)

  return (
    <Card
      size="small"
      title={
        <span style={{ fontSize: 13, fontWeight: 400 }}>HTTP 请求（每分钟，进程内存指标，重启清零）</span>
      }
      extra={
        <span style={{ display: 'inline-flex', gap: 16, alignItems: 'center', fontSize: 12 }}>
          <Segmented
            size="small"
            value={mode}
            onChange={(v) => setMode(v as ChartMode)}
            options={[
              { value: 'traffic', label: '请求' },
              { value: 'errors', label: '错误' },
              { value: 'latency', label: '延迟分位' },
            ]}
          />
          <span>
            实时 <Switch size="small" checked={live} onChange={setLive} />
          </span>
          <Select
            size="small"
            value={minutes}
            onChange={setMinutes}
            style={{ width: 84 }}
            options={[
              { value: 60, label: '1 小时' },
              { value: 360, label: '6 小时' },
              { value: 1440, label: '24 小时' },
            ]}
          />
        </span>
      }
    >
      <div style={{ display: 'flex', gap: 24, marginBottom: 8 }}>
        <Statistic title={`窗口请求`} value={totalRecent} />
        <Statistic
          title="窗口 5xx"
          value={err5xx}
          valueStyle={err5xx > 0 ? { color: '#f87171' } : undefined}
        />
        <Statistic
          title="窗口 4xx"
          value={err4xx}
          valueStyle={err4xx > 0 ? { color: '#f59e0b' } : undefined}
        />
      </div>
      <LineChart points={merged} mode={mode} />
    </Card>
  )
}

/** 定时任务最近运行状态：成功绿 / 失败红 / 未运行灰。 */
function JobStatusCard() {
  const [jobs, setJobs] = useState<
    {
      name: string
      doc: string
      interval_secs: number
      enabled: boolean
      last_run: { at: string; elapsed_ms: number; ok?: string; err?: string } | null
    }[]
  >([])

  const load = () => {
    adminApi
      .jobStatuses()
      .then(setJobs)
      .catch(() => setJobs([]))
  }

  useEffect(load, [])

  const fmtAgo = (at: string) => {
    const s = Math.max(0, Math.floor((Date.now() - new Date(at).getTime()) / 1000))
    if (s < 60) return `${s} 秒前`
    if (s < 3600) return `${Math.floor(s / 60)} 分钟前`
    if (s < 86400) return `${Math.floor(s / 3600)} 小时前`
    return `${Math.floor(s / 86400)} 天前`
  }

  return (
    <Card
      size="small"
      title={<span style={{ fontSize: 13, fontWeight: 400 }}>定时任务最近运行（详情见「定时任务」页）</span>}
      extra={
        <a style={{ fontSize: 12 }} onClick={load}>
          刷新
        </a>
      }
    >
      {jobs.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          暂无任务
        </Typography.Text>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, fontSize: 12 }}>
          {jobs.map((j) => {
            const ok = j.last_run ? j.last_run.err === undefined || j.last_run.err === null : null
            return (
              <div key={j.name} style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <Tag
                  color={ok === null ? 'default' : ok ? 'success' : 'error'}
                  style={{ marginInlineEnd: 0 }}
                >
                  {ok === null ? '未运行' : ok ? '成功' : '失败'}
                </Tag>
                <span style={{ fontWeight: 500 }}>{j.name}</span>
                {!j.enabled && <Tag style={{ marginInlineEnd: 0 }}>已停用</Tag>}
                <span style={{ color: 'rgba(128,128,128,0.9)', flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {j.last_run
                    ? `${fmtAgo(j.last_run.at)} · ${j.last_run.elapsed_ms}ms · ${j.last_run.ok ?? j.last_run.err ?? ''}`
                    : j.doc}
                </span>
              </div>
            )
          })}
        </div>
      )}
    </Card>
  )
}

export default function DashboardPage() {
  const { message } = AntApp.useApp()
  const [stats, setStats] = useState<Stats | null>(null)

  useEffect(() => {
    adminApi
      .stats()
      .then(setStats)
      .catch((err) => message.error(apiError(err)))
  }, [message])

  return (
    <>
      <Typography.Title level={4}>仪表盘</Typography.Title>
      <Row gutter={16}>
        <Col span={8}>
          <Card>
            <Statistic title="用户总数" value={stats?.total_users ?? '—'} />
          </Card>
        </Col>
        <Col span={8}>
          <Card>
            <Statistic
              title="统计窗口起点"
              value={stats ? new Date(stats.since).toLocaleString() : '—'}
              formatter={(v) => <span style={{ fontSize: 18 }}>{v}</span>}
            />
          </Card>
        </Col>
      </Row>
      <div style={{ marginTop: 24 }}>
        <TrafficChart />
      </div>
      <div style={{ marginTop: 16 }}>
        <JobStatusCard />
      </div>
      <Typography.Title level={4} style={{ marginTop: 24 }}>
        近 7 天事件
      </Typography.Title>
      <Card>
        <Table
          rowKey="action"
          pagination={false}
          dataSource={stats?.events.map(([action, count]) => ({ action, count })) ?? []}
          columns={[
            { title: '事件', dataIndex: 'action', render: (a: string) => ACTION_LABELS[a] ?? a },
            { title: '次数', dataIndex: 'count' },
          ]}
        />
      </Card>
    </>
  )
}
