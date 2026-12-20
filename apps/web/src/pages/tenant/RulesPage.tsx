// 规则页（三缺页 UI 笔2 → E 件归属标注④适配）：双 Tab——Shell 规则（命令拦截规则：
// priority/pattern/action 0拒绝·1询问·2允许/enabled）+ 审批规则（scope 0用户级·1会话级/
// tool/prefix/enabled），两 Tab 各带团队锚列（teamId null=租户全域）；新建弹窗带团队
// 选择器（可空=全域）。列表 + 新建弹窗 + 删除确认（V1 无单条启停/编辑端点——如实现态：
// disabled 规则走删除重建）。门控：rules:manage。骨架同管理页款。
import { useCallback, useEffect, useState } from 'react';
import { Link, useParams } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, InputNumber, Modal, Select, Table, Tabs, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { ApprovalRuleRow, ShellRuleRow } from '@/api/types';
import { useMe } from '@/auth/meStore';
import { RequirePerm } from '@/auth/RequirePerm';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';

const ACTION_LABEL: Record<number, { text: string; color: string }> = {
  0: { text: '拒绝', color: 'error' },
  1: { text: '询问', color: 'warning' },
  2: { text: '允许', color: 'success' },
};
const SCOPE_LABEL: Record<number, string> = { 0: '用户级', 1: '会话级' };

export function RulesPage() {
  const client = useApi();
  const { tenantId } = useParams<{ tenantId: string }>();
  const { me } = useMe();
  // 团队锚列三档显隐（me 投影双旗标口径）——teamId null = 租户全域规则（存量语义，
  // 任意团队会话参与裁决；非空 = 仅锚定团队会话参与，E 件归属标注④）
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const teamNameOf = (id: string | null) => (id ? me?.teams.find((t) => t.id === id)?.name ?? '—' : '—');
  const tenantNameOf = (id: string | null) =>
    id ? me?.teams.find((t) => t.id === id)?.tenantName ?? '—' : '—';
  const [shellRules, setShellRules] = useState<ShellRuleRow[] | null>(null);
  const [approvalRules, setApprovalRules] = useState<ApprovalRuleRow[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [creatingShell, setCreatingShell] = useState(false);
  const [creatingApproval, setCreatingApproval] = useState(false);
  const [removing, setRemoving] = useState<{ kind: 'shell' | 'approval'; id: string; label: string } | null>(null);
  const [shellForm] = Form.useForm<{ priority: number; pattern: string; action: number; enabled: boolean; teamId?: string }>();
  const [approvalForm] = Form.useForm<{ scope: number; tool?: string; prefix?: string; enabled: boolean; teamId?: string }>();
  // 团队锚选择器 options（两表单共用）：空值 = 租户全域
  const teamAnchorOptions = [
    { value: '', label: '全域（所有团队）' },
    ...(me?.teams ?? []).map((t) => ({ value: t.id, label: t.name })),
  ];

  const load = useCallback(() => {
    if (!tenantId) return;
    void client
      .listShellRules(tenantId)
      .then((rows) => {
        setShellRules(rows);
        setLoadError(null);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : 'Shell 规则加载失败');
        setShellRules([]);
      });
    void client
      .listApprovalRules(tenantId)
      .then(setApprovalRules)
      .catch(() => setApprovalRules([]));
  }, [client, tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const shellPager = useClientPage(shellRules ?? []);
  const approvalPager = useClientPage(approvalRules ?? []);

  const submitShellCreate = async (values: { priority: number; pattern: string; action: number; enabled: boolean; teamId?: string }) => {
    if (!tenantId || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createShellRule(tenantId, {
        priority: values.priority,
        pattern: values.pattern.trim(),
        action: values.action,
        enabled: values.enabled,
        // 团队锚：空 = 租户全域（存量语义）——空串归一 undefined 走可空 body
        teamId: values.teamId || undefined,
      });
      setCreatingShell(false);
      shellForm.resetFields();
      msg.success('Shell 规则已创建');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建 Shell 规则失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitApprovalCreate = async (values: { scope: number; tool?: string; prefix?: string; enabled: boolean; teamId?: string }) => {
    if (!tenantId || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createApprovalRule(tenantId, {
        scope: values.scope,
        tool: values.tool?.trim() || undefined,
        prefix: values.prefix?.trim() || undefined,
        enabled: values.enabled,
        // 团队锚：空 = 租户全域——空串归一 undefined 走可空 body
        teamId: values.teamId || undefined,
      });
      setCreatingApproval(false);
      approvalForm.resetFields();
      msg.success('审批规则已创建');
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建审批规则失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRemove = async () => {
    if (!tenantId || !removing || submitting) return;
    setSubmitting(true);
    try {
      if (removing.kind === 'shell') {
        await client.deleteShellRule(tenantId, removing.id);
        msg.success('Shell 规则已删除');
      } else {
        await client.deleteApprovalRule(tenantId, removing.id);
        msg.success('审批规则已删除');
      }
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除规则失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  const dialogErrorNode = dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null;

  const shellColumns: ColumnsType<ShellRuleRow> = [
    { title: '优先级', dataIndex: 'priority', width: 96, render: (_, r) => <span className="cell-muted font-mono">{r.priority}</span> },
    { title: '匹配模式', dataIndex: 'pattern', ellipsis: true, render: (_, r) => <span className="cell-title font-mono text-[13px]">{r.pattern}</span> },
    // 团队锚列（E 件归属标注④）——三档数据驱动；null = 租户全域
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 120,
            ellipsis: true,
            render: (_, r) =>
              r.teamId == null ? <Tag>全域</Tag> : <span className="text-xs">{teamNameOf(r.teamId)}</span>,
          } as ColumnsType<ShellRuleRow>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 120,
            ellipsis: true,
            render: (_, r) => <span className="text-xs">{tenantNameOf(r.teamId)}</span>,
          } as ColumnsType<ShellRuleRow>[number],
        ]
      : []),
    {
      title: '动作',
      dataIndex: 'action',
      width: 96,
      align: 'center',
      render: (_, r) => {
        const a = ACTION_LABEL[r.action] ?? { text: String(r.action), color: 'default' };
        return <Tag color={a.color}>{a.text}</Tag>;
      },
    },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 96,
      align: 'center',
      render: (_, r) => (r.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>),
    },
    {
      title: '操作',
      key: 'actions',
      width: 96,
      align: 'center',
      render: (_, r) => (
        <RequirePerm code="rules:manage" scope="tenant">
          <Button
            type="text"
            size="small"
            danger
            title="删除"
            aria-label={`删除 ${r.pattern}`}
            icon={<Icon name="trash" size={15} />}
            onClick={() => setRemoving({ kind: 'shell', id: r.id, label: r.pattern })}
          />
        </RequirePerm>
      ),
    },
  ];

  const approvalColumns: ColumnsType<ApprovalRuleRow> = [
    {
      title: '作用域',
      dataIndex: 'scope',
      width: 96,
      align: 'center',
      render: (_, r) => <Tag color="processing">{SCOPE_LABEL[r.scope] ?? String(r.scope)}</Tag>,
    },
    // 团队锚列（E 件归属标注④）——三档数据驱动；null = 租户全域
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 120,
            ellipsis: true,
            render: (_, r) =>
              r.teamId == null ? <Tag>全域</Tag> : <span className="text-xs">{teamNameOf(r.teamId)}</span>,
          } as ColumnsType<ApprovalRuleRow>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 120,
            ellipsis: true,
            render: (_, r) => <span className="text-xs">{tenantNameOf(r.teamId)}</span>,
          } as ColumnsType<ApprovalRuleRow>[number],
        ]
      : []),
    { title: '工具', dataIndex: 'tool', ellipsis: true, render: (_, r) => <span className="cell-title font-mono text-[13px]">{r.tool ?? '—'}</span> },
    { title: '命令前缀', dataIndex: 'prefix', ellipsis: true, render: (_, r) => <span className="cell-muted font-mono text-[13px]">{r.prefix ?? '—'}</span> },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 96,
      align: 'center',
      render: (_, r) => (r.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>),
    },
    {
      title: '操作',
      key: 'actions',
      width: 96,
      align: 'center',
      render: (_, r) => (
        <RequirePerm code="rules:manage" scope="tenant">
          <Button
            type="text"
            size="small"
            danger
            title="删除"
            aria-label={`删除 ${r.tool ?? r.prefix ?? r.id}`}
            icon={<Icon name="trash" size={15} />}
            onClick={() => setRemoving({ kind: 'approval', id: r.id, label: r.tool ?? r.prefix ?? r.id })}
          />
        </RequirePerm>
      ),
    },
  ];

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>规则管理</h2>
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 返回列表
          </Link>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col px-6 py-5">
        {loadError ? <Alert type="error" showIcon message={loadError} className="mb-3" /> : null}
        <Tabs
          defaultActiveKey="shell"
          items={[
            {
              key: 'shell',
              label: 'Shell 规则',
              children: (
                <>
                  <Toolbar
                    left={<Tag color="processing">共 {shellRules?.length ?? 0} 条</Tag>}
                    right={
                      <RequirePerm code="rules:manage" scope="tenant">
                        <Button
                          type="primary"
                          onClick={() => setCreatingShell(true)}
                        >
                          新建 Shell 规则
                        </Button>
                      </RequirePerm>
                    }
                  />
                  <div data-testid="data-table" className="flex-1 overflow-auto">
                    <Table
                      size="middle"
                      columns={shellColumns}
                      dataSource={shellRules === null ? undefined : shellPager.pageRows}
                      rowKey="id"
                      loading={shellRules === null}
                      pagination={false}
                      locale={{
                        emptyText: (
                          <EmptyState
                            icon="shield"
                            variant="no-data"
                            title="暂无 Shell 规则"
                            hint="Shell 规则控制会话内命令执行拦截：按优先级匹配 pattern，命中即按动作拒绝/询问/放行"
                            action={
                              <RequirePerm code="rules:manage" scope="tenant">
                                <Button type="primary" onClick={() => setCreatingShell(true)}>
                                  新建 Shell 规则
                                </Button>
                              </RequirePerm>
                            }
                          />
                        ),
                      }}
                    />
                  </div>
                  <Pager pager={shellPager} />
                </>
              ),
            },
            {
              key: 'approval',
              label: '审批规则',
              children: (
                <>
                  <Toolbar
                    left={<Tag color="processing">共 {approvalRules?.length ?? 0} 条</Tag>}
                    right={
                      <RequirePerm code="rules:manage" scope="tenant">
                        <Button type="primary" onClick={() => setCreatingApproval(true)}>
                          新建审批规则
                        </Button>
                      </RequirePerm>
                    }
                  />
                  <div data-testid="data-table" className="flex-1 overflow-auto">
                    <Table
                      size="middle"
                      columns={approvalColumns}
                      dataSource={approvalRules === null ? undefined : approvalPager.pageRows}
                      rowKey="id"
                      loading={approvalRules === null}
                      pagination={false}
                      locale={{
                        emptyText: (
                          <EmptyState
                            icon="shield"
                            variant="no-data"
                            title="暂无审批规则"
                            hint="审批规则声明哪些操作需人工审批：按用户级/会话级 + 工具名或命令前缀匹配"
                            action={
                              <RequirePerm code="rules:manage" scope="tenant">
                                <Button type="primary" onClick={() => setCreatingApproval(true)}>
                                  新建审批规则
                                </Button>
                              </RequirePerm>
                            }
                          />
                        ),
                      }}
                    />
                  </div>
                  <Pager pager={approvalPager} />
                </>
              ),
            },
          ]}
        />
      </main>

      <Modal
        open={creatingShell}
        destroyOnHidden
        title="新建 Shell 规则"
        onCancel={() => {
          setCreatingShell(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => shellForm.submit()}>
            创建
          </Button>
        }
      >
        <Form form={shellForm} layout="vertical" onFinish={submitShellCreate} initialValues={{ priority: 100, action: 1, enabled: true }}>
          {dialogErrorNode}
          <Form.Item label="优先级" name="priority" rules={[{ required: true, message: '优先级必填' }]} extra="数值越小越先匹配。">
            <InputNumber className="w-full" min={0} />
          </Form.Item>
          <Form.Item label="匹配模式" name="pattern" rules={[{ required: true, whitespace: true, message: '匹配模式必填' }]} extra="命令 pattern（如 git *）。">
            <Input className="font-mono text-xs" placeholder="例如：rm -rf *" />
          </Form.Item>
          <Form.Item label="团队锚" name="teamId" extra="可选；留空 = 租户全域（所有团队会话参与裁决），选定 = 仅该团队会话参与。">
            <Select className="w-full" virtual={false} allowClear placeholder="全域（所有团队）" options={teamAnchorOptions} />
          </Form.Item>
          <Form.Item label="动作" name="action" rules={[{ required: true, message: '请选择动作' }]}>
            <Select
              className="w-full"
              virtual={false}
              options={[
                { value: 0, label: '拒绝' },
                { value: 1, label: '询问' },
                { value: 2, label: '允许' },
              ]}
            />
          </Form.Item>
          <Form.Item label="启用" name="enabled" valuePropName="checked">
            <Checkbox>创建即启用</Checkbox>
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={creatingApproval}
        destroyOnHidden
        title="新建审批规则"
        onCancel={() => {
          setCreatingApproval(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => approvalForm.submit()}>
            创建
          </Button>
        }
      >
        <Form
          form={approvalForm}
          layout="vertical"
          onFinish={submitApprovalCreate}
          initialValues={{ scope: 1, enabled: true }}
        >
          {dialogErrorNode}
          <Form.Item label="作用域" name="scope" rules={[{ required: true, message: '请选择作用域' }]}>
            <Select
              className="w-full"
              virtual={false}
              options={[
                { value: 0, label: '用户级' },
                { value: 1, label: '会话级' },
              ]}
            />
          </Form.Item>
          <Form.Item label="团队锚" name="teamId" extra="可选；留空 = 租户全域（所有团队会话参与审批裁决），选定 = 仅该团队会话参与。">
            <Select className="w-full" virtual={false} allowClear placeholder="全域（所有团队）" options={teamAnchorOptions} />
          </Form.Item>
          <Form.Item label="工具名" name="tool" extra="可选；需审批的工具名。">
            <Input className="font-mono text-xs" placeholder="例如：shell" />
          </Form.Item>
          <Form.Item label="命令前缀" name="prefix" extra="可选；需审批的命令前缀。">
            <Input className="font-mono text-xs" placeholder="例如：sudo" />
          </Form.Item>
          <Form.Item label="启用" name="enabled" valuePropName="checked">
            <Checkbox>创建即启用</Checkbox>
          </Form.Item>
        </Form>
      </Modal>

      {/* 危险操作确认（同管理页款：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        destroyOnHidden
        title="删除规则"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除规则「${removing?.label ?? ''}」？删除后其拦截/审批效果立即失效。`}
        </p>
      </Modal>
    </div>
  );
}
