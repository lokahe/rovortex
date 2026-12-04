import { Alert, Button, Card, Modal, Table, Tag, Tooltip, Typography } from 'antd'
import type { ColumnsType, TablePaginationConfig } from 'antd/es/table'
import { BugOutlined } from '@ant-design/icons'
import { useEffect, useState } from 'react'
import { adminApi, apiError } from '../api'
import { App as AntApp } from 'antd'

interface CrashReportRow {
  id: string
  fingerprint: string
  app_name: string
  app_version: string
  client_ip: string
  user_id: string | null
  received_at: string
  crash_event_count: number
}

interface CrashReportPayload {
  crash_event?: { seq: number; text: string }[]
  timeline?: { seq: number; text: string }[]
  final_state?: { key: string; value: string }[]
  app?: { key: string; value: string }[]
}

function fmtTime(at: string): string {
  const d = new Date(at)
  if (Number.isNaN(d.getTime())) return at
  return d.toLocaleString('zh-CN', { hour12: false })
}

/// fingerprint 太长，列表里显示前 12 位
function shortFp(fp: string): string {
  return fp.length > 12 ? `${fp.slice(0, 12)}…` : fp
}

export default function CrashPage() {
  const { message } = AntApp.useApp()
  const [rows, setRows] = useState<CrashReportRow[]>([])
  const [total, setTotal] = useState(0)
  const [page, setPage] = useState(1)
  const [perPage] = useState(20)
  const [loading, setLoading] = useState(false)
  const [detail, setDetail] = useState<CrashReportPayload | null>(null)
  const [detailOpen, setDetailOpen] = useState(false)

  const reload = (p: number) => {
    setLoading(true)
    adminApi
      .crashReports(p, perPage)
      .then((r) => {
        setRows(r.reports)
        setTotal(r.total)
        setPage(r.page)
      })
      .catch((err) => message.error(apiError(err)))
      .finally(() => setLoading(false))
  }

  useEffect(() => {
    reload(1)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const openDetail = async (id: string) => {
    try {
      const payload = await adminApi.crashReportDetail(id)
      setDetail(payload as CrashReportPayload)
      setDetailOpen(true)
    } catch (err) {
      message.error(apiError(err))
    }
  }

  const columns: ColumnsType<CrashReportRow> = [
    {
      title: '收到时间',
      dataIndex: 'received_at',
      width: 170,
      render: fmtTime,
    },
    {
      title: 'App',
      width: 160,
      render: (_, r) =>
        r.app_name ? (
          <span>
            {r.app_name}
            {r.app_version && (
              <Typography.Text type="secondary" style={{ marginLeft: 6 }}>
                v{r.app_version}
              </Typography.Text>
            )}
          </span>
        ) : (
          <Typography.Text type="secondary">—</Typography.Text>
        ),
    },
    {
      title: '崩溃事件',
      dataIndex: 'crash_event_count',
      width: 100,
      render: (n: number) =>
        n > 0 ? <Tag color="red">{n} 条</Tag> : <Tag>仅面包屑</Tag>,
    },
    {
      title: '指纹',
      dataIndex: 'fingerprint',
      width: 140,
      render: (fp: string) => (
        <Tooltip title={fp}>
          <code style={{ fontSize: 12 }}>{shortFp(fp)}</code>
        </Tooltip>
      ),
    },
    {
      title: '来源 IP',
      dataIndex: 'client_ip',
      width: 130,
      render: (ip: string) => ip || <Typography.Text type="secondary">—</Typography.Text>,
    },
    {
      title: '关联用户',
      dataIndex: 'user_id',
      width: 110,
      render: (uid: string | null) =>
        uid ? (
          <Tooltip title={uid}>
            <Tag color="blue">已关联</Tag>
          </Tooltip>
        ) : (
          <Tag>匿名</Tag>
        ),
    },
    {
      title: '',
      width: 80,
      render: (_, r) => (
        <Button size="small" type="link" onClick={() => openDetail(r.id)}>
          详情
        </Button>
      ),
    },
  ]

  const onTableChange = (pagination: TablePaginationConfig) => {
    if (pagination.current && pagination.current !== page) reload(pagination.current)
  }

  const section = (title: string, entries: { seq: number; text: string }[] | undefined, color: string) =>
    detail && (
      <Card size="small" title={title} style={{ marginBottom: 12 }}>
        {entries && entries.length > 0 ? (
          entries.map((e) => (
            <div key={e.seq} style={{ fontFamily: 'monospace', fontSize: 12 }}>
              <Tag color={color} style={{ marginRight: 8 }}>{e.seq}</Tag>
              {e.text}
            </div>
          ))
        ) : (
          <Typography.Text type="secondary">空</Typography.Text>
        )}
      </Card>
    )

  return (
    <>
      {total === 0 && !loading && (
        <Alert
          type="info"
          showIcon
          icon={<BugOutlined />}
          message="还没有收到崩溃报告"
          description="客户端（rustkv 遗言引擎）上报后会出现在这里。上报端点：POST /api/crash（匿名可报，指纹去重）。"
          style={{ marginBottom: 16 }}
        />
      )}
      <Table<CrashReportRow>
        rowKey="id"
        size="small"
        loading={loading}
        columns={columns}
        dataSource={rows}
        pagination={{ current: page, pageSize: perPage, total, showSizeChanger: false }}
        onChange={onTableChange}
      />
      <Modal
        open={detailOpen}
        title="崩溃报告详情"
        width={720}
        footer={null}
        onCancel={() => setDetailOpen(false)}
      >
        {detail && (
          <div style={{ maxHeight: '65vh', overflowY: 'auto' }}>
            {section('崩溃事件（SIG / panic）', detail.crash_event, 'red')}
            {section('面包屑时间线（KV 操作）', detail.timeline, 'blue')}
            {detail.final_state && detail.final_state.length > 0 && (
              <Card size="small" title="KV 终态快照" style={{ marginBottom: 12 }}>
                {detail.final_state.map((s) => (
                  <div key={s.key} style={{ fontFamily: 'monospace', fontSize: 12 }}>
                    <code style={{ color: '#1677ff' }}>{s.key}</code>
                    {' = '}
                    <span style={{ wordBreak: 'break-all' }}>{s.value}</span>
                  </div>
                ))}
              </Card>
            )}
            {detail.app && detail.app.length > 0 && (
              <Card size="small" title="App 信息">
                {detail.app.map((s) => (
                  <div key={s.key} style={{ fontFamily: 'monospace', fontSize: 12 }}>
                    {s.key} = {s.value}
                  </div>
                ))}
              </Card>
            )}
          </div>
        )}
      </Modal>
    </>
  )
}
