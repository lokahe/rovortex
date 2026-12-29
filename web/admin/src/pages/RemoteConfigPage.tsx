import { Button, Card, Form, Input, InputNumber, Modal, Popconfirm, Select, Space, Switch, Table, Tag, Typography } from 'antd'
import { PlusOutlined, ReloadOutlined } from '@ant-design/icons'
import { useEffect, useState } from 'react'
import { adminApi, apiError } from '../api'
import type { RemoteConfigItem, RemoteConfigWrite } from '../api'
import { App as AntApp } from 'antd'

const VALUE_TYPES = ['string', 'int', 'bool', 'json'] as const
const PLATFORMS = ['all', 'android', 'web', 'admin', 'ios']

/** 表单值（value_type 切换控件）→ 下发载荷：bool/int 转字符串。 */
function toPayload(form: {
  value: string | number | boolean
  value_type: string
  platform: string
  group_name: string
  description: string
  enabled: boolean
}): RemoteConfigWrite {
  const raw = form.value
  let value: string
  if (form.value_type === 'bool') value = raw === true || raw === 'true' ? 'true' : 'false'
  else if (form.value_type === 'int') value = String(raw)
  else value = String(raw ?? '')
  return {
    value,
    value_type: form.value_type,
    platform: form.platform,
    group_name: form.group_name,
    description: form.description,
    enabled: form.enabled,
  }
}

interface FormValues {
  key?: string
  value: string | number | boolean
  value_type: (typeof VALUE_TYPES)[number]
  platform: string
  group_name: string
  description: string
  enabled: boolean
}

export default function RemoteConfigPage() {
  const { message } = AntApp.useApp()
  const [items, setItems] = useState<RemoteConfigItem[]>([])
  const [revision, setRevision] = useState<number | null>(null)
  const [editing, setEditing] = useState<RemoteConfigItem | null>(null)
  const [creating, setCreating] = useState(false)
  const [form] = Form.useForm<FormValues>()

  const reload = () =>
    adminApi
      .remoteConfigs()
      .then((r) => {
        setItems(r.items)
        setRevision(r.revision)
      })
      .catch((err) => message.error(apiError(err)))

  useEffect(() => {
    reload()
  }, [])

  const openCreate = () => {
    form.setFieldsValue({
      key: '',
      value: '',
      value_type: 'string',
      platform: 'all',
      group_name: 'general',
      description: '',
      enabled: true,
    })
    setCreating(true)
  }

  const openEdit = (item: RemoteConfigItem) => {
    form.setFieldsValue({
      key: item.key,
      value:
        item.value_type === 'bool' ? item.value === 'true' : item.value_type === 'int' ? Number(item.value) : item.value,
      value_type: item.value_type,
      platform: item.platform,
      group_name: item.group_name,
      description: item.description,
      enabled: item.enabled,
    })
    setEditing(item)
  }

  const submit = async () => {
    const values = await form.validateFields()
    const payload = toPayload(values)
    try {
      if (creating) {
        const key = (values.key ?? '').trim().toLowerCase()
        const r = await adminApi.createRemoteConfig({ key, ...payload })
        message.success(`已创建，revision → ${r.revision}`)
      } else if (editing) {
        const r = await adminApi.updateRemoteConfig(editing.key, payload)
        message.success(`已更新，revision → ${r.revision}`)
      }
      setCreating(false)
      setEditing(null)
      reload()
    } catch (err) {
      message.error(apiError(err))
    }
  }

  const toggle = async (item: RemoteConfigItem, enabled: boolean) => {
    try {
      const r = await adminApi.updateRemoteConfig(item.key, {
        value: item.value,
        value_type: item.value_type,
        platform: item.platform,
        group_name: item.group_name,
        description: item.description,
        enabled,
      })
      message.success(`${item.key} 已${enabled ? '启用' : '停用'}，revision → ${r.revision}`)
      reload()
    } catch (err) {
      message.error(apiError(err))
    }
  }

  const remove = async (item: RemoteConfigItem) => {
    try {
      await adminApi.deleteRemoteConfig(item.key)
      message.success(`${item.key} 已删除`)
      reload()
    } catch (err) {
      message.error(apiError(err))
    }
  }

  const valueType = Form.useWatch('value_type', form)

  const columns = [
    { title: 'Key', dataIndex: 'key', key: 'key', render: (k: string) => <Typography.Text code>{k}</Typography.Text> },
    { title: '值', dataIndex: 'value', key: 'value', ellipsis: true, render: (v: string) => <Typography.Text code>{v}</Typography.Text> },
    { title: '类型', dataIndex: 'value_type', key: 'value_type', width: 80, render: (t: string) => <Tag>{t}</Tag> },
    { title: '平台', dataIndex: 'platform', key: 'platform', width: 90, render: (p: string) => <Tag color={p === 'all' ? 'geekblue' : 'cyan'}>{p}</Tag> },
    { title: '分组', dataIndex: 'group_name', key: 'group_name', width: 100 },
    {
      title: '启用',
      dataIndex: 'enabled',
      key: 'enabled',
      width: 80,
      render: (on: boolean, item: RemoteConfigItem) => <Switch size="small" checked={on} onChange={(v) => toggle(item, v)} />,
    },
    { title: '说明', dataIndex: 'description', key: 'description', ellipsis: true },
    { title: '更新人', dataIndex: 'updated_by', key: 'updated_by', width: 120, ellipsis: true, render: (u: string) => <Typography.Text type="secondary" style={{ fontSize: 12 }}>{u.slice(0, 8)}</Typography.Text> },
    {
      title: '操作',
      key: 'actions',
      width: 130,
      render: (_: unknown, item: RemoteConfigItem) => (
        <Space>
          <Button size="small" onClick={() => openEdit(item)}>编辑</Button>
          <Popconfirm title={`删除 ${item.key}？`} onConfirm={() => remove(item)}>
            <Button size="small" danger>删除</Button>
          </Popconfirm>
        </Space>
      ),
    },
  ]

  return (
    <Card
      title={
        <Space>
          远程配置
          <Typography.Text type="secondary">revision {revision ?? '-'}</Typography.Text>
        </Space>
      }
      extra={
        <Space>
          <Button icon={<ReloadOutlined />} onClick={reload}>刷新</Button>
          <Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>新增参数</Button>
        </Space>
      }
    >
      <Typography.Paragraph type="secondary" style={{ marginTop: 0 }}>
        下发给各端的运行期参数（改完即时生效，客户端经 /api/config 拉取 + SSE 收 revision 回拉）。
        platform 是「谁能看见」——同 key 一行一值，不同端要不同值时拆 key（如 xxx.android）。
        密钥/连接串等 secret 请到「服务配置」（.env，改后需重启）。
      </Typography.Paragraph>
      <Table
        rowKey="key"
        size="small"
        columns={columns}
        dataSource={items}
        pagination={false}
        expandable={{
          rowExpandable: (item) => item.description.length > 0 || item.value.length > 60,
          expandedRowRender: (item) => (
            <Typography.Text style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>
              {item.value.length > 60 ? item.value : item.description}
            </Typography.Text>
          ),
        }}
      />

      <Modal
        title={creating ? '新增参数' : `编辑 ${editing?.key}`}
        open={creating || editing !== null}
        onOk={submit}
        onCancel={() => {
          setCreating(false)
          setEditing(null)
        }}
        destroyOnClose
      >
        <Form form={form} layout="vertical">
          {creating && (
            <Form.Item name="key" label="Key" rules={[{ required: true, pattern: /^[a-z0-9_]+(\.[a-z0-9_]+)*$/, message: '小写字母/数字/下划线，可用 . 分组（如 crash.breadcrumbs）' }]}>
              <Input placeholder="crash.breadcrumbs" />
            </Form.Item>
          )}
          <Form.Item name="value_type" label="类型" rules={[{ required: true }]}>
            <Select options={VALUE_TYPES.map((t) => ({ value: t, label: t }))} />
          </Form.Item>
          <Form.Item name="value" label="值" rules={[{ required: true, message: '值不能为空' }]}>
            {valueType === 'bool' ? (
              <Switch checkedChildren="true" unCheckedChildren="false" />
            ) : valueType === 'int' ? (
              <InputNumber style={{ width: '100%' }} precision={0} />
            ) : valueType === 'json' ? (
              <Input.TextArea rows={4} placeholder='{"enabled":true}' />
            ) : (
              <Input />
            )}
          </Form.Item>
          <Form.Item name="platform" label="平台" rules={[{ required: true }]}>
            <Select options={PLATFORMS.map((p) => ({ value: p, label: p === 'all' ? 'all（全部平台）' : p }))} />
          </Form.Item>
          <Form.Item name="group_name" label="分组" rules={[{ required: true, pattern: /^[a-z0-9_]+(\.[a-z0-9_]+)*$/, message: '小写字母/数字/下划线' }]}>
            <Input placeholder="general" />
          </Form.Item>
          <Form.Item name="description" label="说明">
            <Input.TextArea rows={2} placeholder="用途、取值含义（面向未来维护者）" />
          </Form.Item>
          <Form.Item name="enabled" label="启用" valuePropName="checked">
            <Switch />
          </Form.Item>
        </Form>
      </Modal>
    </Card>
  )
}
