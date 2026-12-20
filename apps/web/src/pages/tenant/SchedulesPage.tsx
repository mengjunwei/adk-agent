// 定时任务页（三缺页 UI 笔3）：列表（spec 摘要/目标会话/文本/下次触发/paused Tag）
// + 新建/编辑弹窗（spec 三态 cron·at·every 条件字段 + missedPolicy 三态 + 暂停态）
// + 暂停/恢复行钮（PATCH set_paused）+ 删除确认。upsert 语义（id 省略=服务端生成）。
// 门控：scheduler:manage。骨架同管理页款。
import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, InputNumber, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { ScheduleRow, ScheduleSpec } from '@/api/types';
import { useMe } from '@/auth/meStore';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

interface ScheduleFormValues {
  kind: 'cron' | 'at' | 'every';
  expr?: string;
  timezone?: string;
  at?: string;
  periodSecs?: number;
  targetSessionId: string;
  text: string;
  missedKind: 'skip' | 'fire_once' | 'catch_up';
  catchUp?: number;
  paused: boolean;
}

/** 行 → spec 摘要文案（列表投影） */
function specSummary(spec: ScheduleSpec): string {
  if (spec.kind === 'cron') return `cron：${spec.expr ?? ''}${spec.timezone ? `（${spec.timezone}）` : ''}`;
  if (spec.kind === 'at') return `定时：${spec.at ?? ''}`;
  if (spec.kind === 'every') return `间隔：每 ${spec.period_secs ?? 0} 秒`;
  return spec.kind;
}

export function SchedulesPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { me } = useMe();
  // 归属列三档显隐（me 投影双旗标口径——Skills/Projects 存量同款）
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  // 行内 join：ScheduleRow.teamId 经 targetSession 派生（幽灵行 null → '—'）
  const teamNameOf = (id: string | null) => (id ? me?.teams.find((t) => t.id === id)?.name ?? '—' : '—');
  const tenantNameOf = (id: string | null) =>
    id ? me?.teams.find((t) => t.id === id)?.tenantName ?? '—' : '—';
  const [schedules, setSchedules] = useState<ScheduleRow[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [editing, setEditing] = useState<ScheduleRow | null>(null);
  const [creating, setCreating] = useState(false);
  const [removing, setRemoving] = useState<ScheduleRow | null>(null);
  const [schedForm] = Form.useForm<ScheduleFormValues>();

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listSchedules(tenantId)
      .then((rows) => {
        setLoadError(null);
        setSchedules(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '定时任务加载失败');
        setSchedules([]);
      });
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  // 弹窗开时回填（destroyOnHidden 重挂载后 effect 注入；编辑=行数据直填，新建=默认值）
  useEffect(() => {
    if (!creating && !editing) return;
    const r = editing;
    const missedKind =
      r == null ? 'skip' : typeof r.missedPolicy === 'string' ? r.missedPolicy : 'catch_up';
    schedForm.setFieldsValue({
      kind: (r?.spec.kind as ScheduleFormValues['kind']) ?? 'cron',
      expr: r?.spec.expr ?? '',
      timezone: r?.spec.timezone ?? '',
      at: r?.spec.at ?? '',
      periodSecs: r?.spec.period_secs ?? 60,
      targetSessionId: r?.targetSession ?? '',
      text: typeof r?.text === 'string' ? r.text : '',
      missedKind: missedKind as ScheduleFormValues['missedKind'],
      catchUp: typeof r?.missedPolicy === 'object' && r?.missedPolicy != null ? ((r.missedPolicy as { catch_up?: number }).catch_up ?? 1) : 1,
      paused: r?.paused ?? false,
    });
  }, [creating, editing, schedForm]);

  const closeDialog = () => {
    setCreating(false);
    setEditing(null);
    setDialogError(null);
  };

  const submitUpsert = async (values: ScheduleFormValues) => {
    if (!tenantId || submitting) return;
    // spec 三态组装
    let spec: ScheduleSpec;
    if (values.kind === 'cron') {
      if (!values.expr?.trim()) {
        setDialogError('cron 表达式必填');
        return;
      }
      spec = { kind: 'cron', expr: values.expr.trim(), timezone: values.timezone?.trim() || undefined };
    } else if (values.kind === 'at') {
      if (!values.at?.trim()) {
        setDialogError('触发时间（RFC3339）必填');
        return;
      }
      spec = { kind: 'at', at: values.at.trim() };
    } else {
      if (!values.periodSecs || values.periodSecs <= 0) {
        setDialogError('间隔秒数必填（>0）');
        return;
      }
      spec = { kind: 'every', period_secs: values.periodSecs };
    }
    const missedPolicy =
      values.missedKind === 'catch_up' ? { catch_up: values.catchUp ?? 1 } : values.missedKind;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.upsertSchedule(tenantId, {
        id: editing?.id,
        spec,
        targetSessionId: values.targetSessionId.trim(),
        text: values.text,
        missedPolicy,
        paused: values.paused,
      });
      closeDialog();
      msg.success(editing ? `定时任务「${editing.id}」已更新` : '定时任务已创建');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '保存定时任务失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const togglePaused = async (r: ScheduleRow) => {
    if (!tenantId || submitting) return;
    setSubmitting(true);
    try {
      await client.setSchedulePaused(tenantId, r.id, !r.paused);
      msg.success(`定时任务「${r.id}」已${r.paused ? '恢复' : '暂停'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!tenantId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteSchedule(tenantId, removing.id);
      msg.success(`定时任务「${removing.id}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除定时任务失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const columns: ColumnsType<ScheduleRow> = [
    { title: 'ID', dataIndex: 'id', width: 220, ellipsis: true, render: (_, r) => <span className="cell-title font-mono text-xs">{r.id}</span> },
    { title: '计划', key: 'spec', ellipsis: true, render: (_, r) => <span className="cell-muted font-mono text-[13px]">{specSummary(r.spec)}</span> },
    // 归属列（E 件归属标注①：teamId 经 targetSession join 派生）——三档数据驱动
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 130,
            ellipsis: true,
            render: (_, r) => <span className="text-xs">{teamNameOf(r.teamId)}</span>,
          } as ColumnsType<ScheduleRow>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 130,
            ellipsis: true,
            render: (_, r) => <span className="text-xs">{tenantNameOf(r.teamId)}</span>,
          } as ColumnsType<ScheduleRow>[number],
        ]
      : []),
    {
      title: '状态',
      dataIndex: 'paused',
      width: 96,
      align: 'center',
      render: (_, r) => (r.paused ? <Tag color="warning">已暂停</Tag> : <Tag color="success">运行中</Tag>),
    },
    { title: '目标会话', dataIndex: 'targetSession', ellipsis: true, render: (_, r) => <span className="cell-muted font-mono text-xs">{r.targetSession || '—'}</span> },
    { title: '注入文本', dataIndex: 'text', ellipsis: { showTitle: true }, render: (_, r) => <span className="cell-muted truncate text-[13px]">{typeof r.text === 'string' && r.text ? r.text : '—'}</span> },
    { title: '下次触发', dataIndex: 'nextFireAt', width: 176, render: (_, r) => <span className="cell-muted">{r.nextFireAt ? formatTime(r.nextFireAt) : '—'}</span> },
    { title: '修订', dataIndex: 'revision', width: 72, align: 'center', render: (_, r) => <span className="cell-muted font-mono text-xs">{r.revision}</span> },
    {
      title: '操作',
      key: 'actions',
      width: 160,
      align: 'center',
      render: (_, r) => (
        <RequirePerm code="scheduler:manage" scope="tenant">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              danger={!r.paused}
              title={r.paused ? '恢复' : '暂停'}
              aria-label={r.paused ? '恢复' : '暂停'}
              icon={<Icon name={r.paused ? 'power' : 'archive'} size={15} />}
              onClick={() => void togglePaused(r)}
            />
            <Button
              type="text"
              size="small"
              title="编辑"
              aria-label={`编辑 ${r.id}`}
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                setEditing(r);
                setDialogError(null);
              }}
            />
            <Button
              type="text"
              size="small"
              danger
              title="删除"
              aria-label={`删除 ${r.id}`}
              icon={<Icon name="trash" size={15} />}
              onClick={() => setRemoving(r)}
            />
          </span>
        </RequirePerm>
      ),
    },
  ];

  const dialogOpen = creating || editing != null;
  const selectedKind = Form.useWatch('kind', schedForm) ?? 'cron';
  const missedKind = Form.useWatch('missedKind', schedForm) ?? 'skip';

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>定时任务</h2>
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 返回列表
          </Link>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col px-6 py-5">
        {loadError ? <Alert type="error" showIcon message={loadError} className="mb-3" /> : null}
        <Toolbar
          left={<Tag color="processing">共 {schedules?.length ?? 0} 条</Tag>}
          right={
            <RequirePerm code="scheduler:manage" scope="tenant">
              <Button
                type="primary"
                onClick={() => {
                  setEditing(null);
                  setCreating(true);
                }}
              >
                新建定时任务
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={schedules === null ? undefined : schedules}
            rowKey="id"
            loading={schedules === null}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="archive"
                  variant="no-data"
                  title="暂无定时任务"
                  hint="定时任务按计划在目标会话上下文注入文本触发 run；支持 cron / 定时点 / 固定间隔三种计划"
                  action={
                    <RequirePerm code="scheduler:manage" scope="tenant">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建定时任务
                      </Button>
                    </RequirePerm>
                  }
                />
              ),
            }}
          />
        </div>
        <Pager pager={useClientPage(schedules ?? [])} />
      </main>

      <Modal
        open={dialogOpen}
        destroyOnHidden
        title={editing ? '编辑定时任务' : '新建定时任务'}
        onCancel={closeDialog}
        footer={
          <Button type="primary" loading={submitting} onClick={() => schedForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={schedForm} layout="vertical" onFinish={submitUpsert} initialValues={{ kind: 'cron', missedKind: 'skip', paused: false }}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          {editing ? (
            <p className="!mt-0 text-xs text-[var(--muted)]">
              编辑 {editing.id}（修订 {editing.revision}；id 不可改，保存即 upsert 至新修订）
            </p>
          ) : null}
          <Form.Item label="计划类型" name="kind" rules={[{ required: true, message: '请选择计划类型' }]}>
            <Select
              className="w-full"
              virtual={false}
              options={[
                { value: 'cron', label: 'Cron 表达式' },
                { value: 'at', label: '定时点（一次性）' },
                { value: 'every', label: '固定间隔' },
              ]}
            />
          </Form.Item>
          {selectedKind === 'cron' ? (
            <>
              <Form.Item label="Cron 表达式" name="expr" extra="标准五段式（分 时 日 月 周）。">
                <Input className="font-mono text-xs" placeholder="0 9 * * 1-5" />
              </Form.Item>
              <Form.Item label="时区" name="timezone" extra="可选（IANA 名称，如 Asia/Shanghai）。">
                <Input placeholder="Asia/Shanghai" />
              </Form.Item>
            </>
          ) : selectedKind === 'at' ? (
            <Form.Item label="触发时间" name="at" extra="RFC3339（如 2026-12-31T09:00:00Z）。">
              <Input className="font-mono text-xs" placeholder="2026-12-31T09:00:00Z" />
            </Form.Item>
          ) : (
            <Form.Item label="间隔（秒）" name="periodSecs" rules={[{ required: true, message: '间隔必填' }]}>
              <InputNumber className="w-full" min={1} />
            </Form.Item>
          )}
          <Form.Item label="目标会话 ID" name="targetSessionId" rules={[{ required: true, whitespace: true, message: '目标会话必填' }]} extra="触发时在该会话上下文注入文本触发 run。">
            <Input className="font-mono text-xs" placeholder="会话 UUID" />
          </Form.Item>
          <Form.Item label="注入文本" name="text" rules={[{ required: true, whitespace: true, message: '注入文本必填' }]}>
            <Input.TextArea className="!min-h-20 text-xs" rows={3} placeholder="触发时作为 user turn 注入的文本" />
          </Form.Item>
          <Form.Item label="错过触发策略" name="missedKind" extra="服务停摆期间错过的触发的补偿策略。">
            <Select
              className="w-full"
              virtual={false}
              options={[
                { value: 'skip', label: '跳过' },
                { value: 'fire_once', label: '补触发一次' },
                { value: 'catch_up', label: '追赶（限次）' },
              ]}
            />
          </Form.Item>
          {missedKind === 'catch_up' ? (
            <Form.Item label="追赶上限" name="catchUp" extra="最多补触发次数。">
              <InputNumber className="w-full" min={1} />
            </Form.Item>
          ) : null}
          <Form.Item label="暂停" name="paused" valuePropName="checked">
            <Checkbox>{editing ? '保存为暂停态' : '创建即暂停'}</Checkbox>
          </Form.Item>
        </Form>
      </Modal>

      {/* 危险操作确认（同管理页款：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        destroyOnHidden
        title="删除定时任务"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除定时任务「${removing?.id ?? ''}」？删除后不再触发；历史触发记录不受影响。`}
        </p>
      </Modal>
    </div>
  );
}
