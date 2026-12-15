// 项目管理（FE3 · 团队域第九页 →批5-1 antd 换装）：列表（未归档默认 + 归档查看
// 开关）/新建/改名/归档（软删 antd Modal 危险确认）。默认项目保护 = 服务端 1001
// 文案透出（前端不做名字判断）。
// 隔离口径同 FE2/FE3 全域（teamId 锚 = currentTeam；无团队空态不发请求）。
// 门控：project:read / project:manage。恢复端点后端 V1 未提供——如实不做恢复操作。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Collapse, Empty, Form, Input, Modal, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { ProjectDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function ProjectsPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  const teamId = me?.teams.find((t) => t.id === currentTeam?.id)?.id ?? currentTeam?.id ?? null;

  const [projects, setProjects] = useState<ProjectDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [showArchived, setShowArchived] = useState(false);
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{ name: string; description?: string }>();
  const [renameForm] = Form.useForm<{ name: string }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [renaming, setRenaming] = useState<ProjectDto | null>(null);
  const [archiving, setArchiving] = useState<ProjectDto | null>(null);
  // 删除影响面（QA-DEF-P2-10）：null = 统计中；数组 = 绑定会话清单（空数组 = 无绑定）
  const [archivingBindings, setArchivingBindings] = useState<
    Array<{ id: string; title: string; lastActiveAt: string }> | null
  >(null);

  const load = useCallback(() => {
    if (!teamId) return;
    void client
      .listProjects(teamId, { includeArchived: showArchived })
      .then((rows) => {
        setLoadError(null);
        setProjects(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '项目清单加载失败');
        setProjects([]);
      });
  }, [client, teamId, showArchived]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = projects ?? [];
    const k = keyword.trim().toLowerCase();
    if (!k) return rows;
    return rows.filter(
      (p) =>
        p.name.toLowerCase().includes(k) ||
        (p.description ?? '').toLowerCase().includes(k),
    );
  }, [projects, keyword]);

  const pager = useClientPage(filtered);

  const columnsFinal: ColumnsType<ProjectDto> = [
    {
      title: '项目',
      dataIndex: 'name',
      ellipsis: true,
      render: (_, p) => (
        <span className="cell-title">
          {p.name}
          {p.archivedAt != null ? <span className="ml-2 align-middle"><Tag>已归档</Tag></span> : null}
        </span>
      ),
    },
    {
      title: '描述',
      dataIndex: 'description',
      ellipsis: { showTitle: true },
      render: (_, p) => <span className="truncate text-[13px] text-[var(--muted)]">{p.description ?? '—'}</span>,
    },
    {
      title: '创建时间',
      dataIndex: 'createdAt',
      width: 176,
      render: (_, p) => <span className="cell-muted">{formatTime(p.createdAt)}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 128,
      align: 'center',
      render: (_, p) => (
        <RequirePerm code="project:manage" scope="team">
          <span className="inline-flex justify-center gap-1">
            <Button
              type="text"
              size="small"
              title={p.archivedAt != null ? '查看（归档行仅可查）' : '改名'}
              aria-label={p.archivedAt != null ? '查看（归档行仅可查）' : '改名'}
              icon={<Icon name="pencil" size={15} />}
              onClick={() => {
                if (p.archivedAt != null) {
                  msg.success('归档行仅可查看；恢复端点后端 V1 未提供（已登记候选）');
                  return;
                }
                setRenaming(p);
                setDialogError(null);
              }}
            />
            {p.archivedAt == null ? (
              <Button
                type="text"
                size="small"
                danger
                disabled={p.name === '默认项目'}
                title={p.name === '默认项目' ? '默认项目不可删除' : '删除'}
                aria-label="删除"
                icon={<Icon name="archive" size={15} />}
                onClick={() => {
                  setArchiving(p);
                  setArchivingBindings(null);
                  // 删除影响面统计（QA-DEF-P2-10）：失败降级为无计数基础确认（不阻塞删除）
                  void client
                    .listProjectBoundSessions(teamId!, p.id)
                    .then(setArchivingBindings)
                    .catch(() => setArchivingBindings([]));
                }}
              />
            ) : null}
          </span>
        </RequirePerm>
      ),
    },
  ];

  const submitCreate = async (values: { name: string; description?: string }) => {
    const trimmed = values.name.trim();
    if (!teamId || trimmed.length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createProject(teamId, {
        name: trimmed,
        description: (values.description ?? '').trim() || undefined,
      });
      setCreating(false);
      createForm.resetFields();
      msg.success(`项目「${trimmed}」已创建`);
      load();
    } catch (e: unknown) {
      // 重名 1001「名称已存在」/ 默认项目保护等服务端文案直接透出
      setDialogError(e instanceof Error ? e.message : '创建项目失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitRename = async (values: { name: string }) => {
    const trimmed = values.name.trim();
    if (!teamId || !renaming || trimmed.length === 0 || trimmed === renaming.name || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.updateProject(teamId, renaming.id, { name: trimmed });
      setRenaming(null);
      msg.success('项目已改名');
      load();
    } catch (e: unknown) {
      // 默认项目改名拒（边界格 A：1001「默认项目不可改名」）——透出
      setDialogError(e instanceof Error ? e.message : '改名失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const submitArchive = async () => {
    if (!teamId || !archiving || submitting) return;
    setSubmitting(true);
    try {
      // QA-DEF-P2-10 新契约：回执 movedSessions = 服务端确认的迁移清单（比前端预估权威）
      const { movedSessions } = await client.archiveProject(teamId, archiving.id);
      const moved = movedSessions.length;
      // 成功提示带影响数（服务端确认口径）
      msg.success(
        `项目「${archiving.name}」已删除${moved > 0 ? `（${moved} 个会话已移入团队默认项目）` : ''}`,
      );
      setArchiving(null);
      load();
    } catch (e: unknown) {
      // 默认项目归档拒（边界格 A）——透出
      msg.error(e instanceof Error ? e.message : '归档失败');
      setArchiving(null);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>项目管理</h2>
          {currentTeam ? <Tag color="processing">{currentTeam.name}</Tag> : null}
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
          left={
            <>
              <Input
                allowClear
                prefix={<Icon name="search" size={14} className="text-[var(--muted)]" />}
                value={keyword}
                onChange={(e) => {
                  setKeyword(e.target.value);
                  pager.reset();
                }}
                placeholder="搜索项目名称或描述…"
                style={{ width: 224 }}
              />
              <Tag color="processing">共 {projects?.length ?? 0} 个</Tag>
            </>
          }
          right={
            <>
              <Checkbox
                checked={showArchived}
                onChange={(e) => {
                  setShowArchived(e.target.checked);
                  pager.reset();
                }}
              >
                含已归档
              </Checkbox>
              <RequirePerm code="project:manage" scope="team">
                <Button type="primary" onClick={() => setCreating(true)}>
                  新建项目
                </Button>
              </RequirePerm>
            </>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columnsFinal}
            dataSource={teamId ? (projects === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={teamId ? projects === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的项目' : !teamId ? '选择租户与团队后查看' : showArchived ? '暂无项目（含归档）' : '本团队暂无项目'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword
                          ? '换个关键词试试'
                          : teamId
                            ? '会话新建时必须选择项目（必选语义）；每个团队自带「默认项目」兜底'
                            : '在顶部切换器选择租户与团队后管理本团队的项目'}
                      </div>
                    </>
                  }
                >
                  {!keyword && teamId ? (
                    <RequirePerm code="project:manage" scope="team">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建项目
                      </Button>
                    </RequirePerm>
                  ) : null}
                </Empty>
              ),
            }}
          />
        </div>
        <Pager pager={pager} />
      </main>

      <Modal
        open={creating}
        title="新建项目"
        destroyOnHidden
        onCancel={() => {
          setCreating(false);
          setDialogError(null);
        }}
        footer={
          <Button type="primary" loading={submitting} onClick={() => createForm.submit()}>
            创建
          </Button>
        }
      >
        <Form form={createForm} layout="vertical" onFinish={submitCreate}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="项目名称" name="name" rules={[{ required: true, whitespace: true, message: '项目名称必填' }]} extra="本团队内唯一（归档行同占名）；会话新建时将以此选择。">
            <Input placeholder="例如：官网重构" />
          </Form.Item>
          <Form.Item label="描述" name="description" extra="可选。">
            <Input />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={renaming != null}
        title="项目改名"
        destroyOnHidden
        onCancel={() => setRenaming(null)}
        footer={
          <Button type="primary" loading={submitting} onClick={() => renameForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={renameForm} layout="vertical" onFinish={submitRename}>
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="新名称" name="name" initialValue={renaming?.name} rules={[{ required: true, whitespace: true, message: '名称必填' }]}>
            <Input />
          </Form.Item>
        </Form>
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={archiving != null}
        title="删除项目"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitArchive()}
        onCancel={() => setArchiving(null)}
      >
        <div className="space-y-2">
          <p className="text-sm leading-6 text-[var(--text)]">
            {`删除「${archiving?.name}」？`}
          </p>
          {/* QA-DEF-P2-10 删除影响面：计数 + 可展开明细 + 透明告知（会话移入默认项目，不丢不拦） */}
          {archivingBindings == null ? (
            <p className="text-xs text-[var(--muted)]">正在统计绑定的会话…</p>
          ) : archivingBindings.length > 0 ? (
            <>
              <Alert
                type="warning"
                showIcon
                message={`该项目有 ${archivingBindings.length} 个会话`}
                description="删除后这些会话将移入团队默认项目，可正常继续使用。"
              />
              <Collapse
                size="small"
                items={[
                  {
                    key: 'bound-list',
                    label: `查看绑定会话明细（${archivingBindings.length}）`,
                    children: (
                      <div className="space-y-1">
                        {archivingBindings.map((s) => (
                          <div key={s.id} className="flex items-center justify-between gap-2 text-[13px]">
                            <span className="truncate">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                            <span className="cell-muted shrink-0 font-mono text-xs">
                              {formatTime(s.lastActiveAt)}
                            </span>
                          </div>
                        ))}
                      </div>
                    ),
                  },
                ]}
              />
            </>
          ) : null}
        </div>
      </Modal>
    </div>
  );
}
