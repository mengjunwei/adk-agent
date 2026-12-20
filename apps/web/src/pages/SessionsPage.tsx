// 会话管理页（会话导航重设计形态①——owner 拍板 cortex 同款）：左侧菜单「会话」
// 入口 → 右侧列表页。数据面=GLOBALVIEW 聚合 GET /api/sessions（用户团队集 × 行级
// 可见性）+ 聚合项目清单 join 取名；FilterBar 关键词+团队/项目筛选；表格列=标题/
// 团队/项目/最后活跃/操作列（打开·重命名·删除）；新建会话=三字段弹窗（团队/项目/
// 供应商必选——v8 供应商必选语义；单飞闸+15s 竞速防挂起同侧栏原语义）。侧栏会话
// 区随批退役（导航归页面、侧栏只管导航）。冻结边界：ChatPage 会话内交互不动。
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { Alert, Button, Form, Input, Modal, Select, Table } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { ProjectDto, SessionDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe } from '@/auth/meStore';
import { EmptyState } from '@/components/EmptyState';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { Icon } from '@/components/feIcons';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

/** 新建会话记忆上次团队（与侧栏原共享键一致——跨入口语义统一） */
const LAST_CREATE_TEAM_KEY = 'adk.lastCreateTeam';

/** 新建会话表单值（团队/项目/供应商三段必选——v8 供应商必选语义） */
interface CreateValues {
  teamId: string;
  projectId: string;
  providerId: string;
}

export function SessionsPage() {
  const client = useApi();
  const navigate = useNavigate();
  const { me } = useMe();
  const hasTeams = (me?.teams.length ?? 0) > 0;
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const teamNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.name ?? '—';
  // 租户列 join：SessionDto 只带 teamId——经 me.teams 反查 tenantName（Skills/Mcp 同款先例）
  const tenantNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.tenantName ?? '—';

  const [sessions, setSessions] = useState<SessionDto[] | null>(null);
  const [allProjects, setAllProjects] = useState<ProjectDto[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // 团队/项目筛选（''=全部；AND 叠加关键词）
  const [teamFilter, setTeamFilter] = useState<string>('');
  const [projectFilter, setProjectFilter] = useState<string>('');

  // 行操作（侧栏原语义迁表格）
  const [renaming, setRenaming] = useState<SessionDto | null>(null);
  const [renameForm] = Form.useForm<{ title: string }>();
  const [renamingBusy, setRenamingBusy] = useState(false);
  const [removing, setRemoving] = useState<SessionDto | null>(null);
  // 删除在途行锚（按行隔离，不全局锁）：只锚当前确认行的 id——确认钮 loading 仅对
  // 被删行生效；复位走 finally（成功/失败/超时三路都清），防陈旧 busy 卡死后续删除
  // （终验缺陷：成功路只关弹窗不复位 busy，第二个会话确认钮卡 loading）
  const [removingBusyId, setRemovingBusyId] = useState<string | null>(null);

  // 创建弹窗（三段必选+单飞闸+15s 竞速——侧栏原语义，直建快路径不迁移：管理页
  // 语义=显式弹窗，零选择负担由预选默认项目/首启用供应商承担）
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<CreateValues>();
  const [creatingBusy, setCreatingBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [createTeamId, setCreateTeamId] = useState<string | undefined>(undefined);
  const [createProjects, setCreateProjects] = useState<ProjectDto[] | null>(null);
  const [createProviders, setCreateProviders] = useState<Array<{ id: string; name: string }> | null>(null);
  const createSeqRef = useRef(0);

  const load = useCallback(() => {
    if (!me) return;
    void client
      .listAllSessions('', 200)
      .then((pg) => {
        setLoadError(null);
        setSessions(pg.items ?? []);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '会话列表加载失败');
        setSessions([]);
      });
    void client
      .listAllProjects(true)
      .then((pg) => setAllProjects(pg.items ?? []))
      .catch(() => setAllProjects([]));
  }, [client, me]);

  useEffect(() => {
    load();
  }, [load]);

  const projectNameOf = (id: string | null) =>
    id ? (allProjects.find((p) => p.id === id)?.name ?? '未分组') : '未分组';

  const filtered = useMemo(() => {
    const rows = sessions ?? [];
    const k = keyword.trim().toLowerCase();
    return rows.filter((s) => {
      if (teamFilter && s.teamId !== teamFilter) return false;
      if (projectFilter && s.projectId !== projectFilter) return false;
      if (k && !(s.title ?? '').toLowerCase().includes(k)) return false;
      return true;
    });
  }, [sessions, keyword, teamFilter, projectFilter]);

  const pager = useClientPage(filtered);

  const openCreate = () => {
    if (!hasTeams) return;
    if (creatingBusy) return;
    // 记忆上次创建团队（漂移回落当前/首个）
    const teams = me?.teams ?? [];
    let last: string | null = null;
    try {
      last = localStorage.getItem(LAST_CREATE_TEAM_KEY);
    } catch {
      // 存储不可用忽略
    }
    const initial =
      (last && teams.some((tm) => tm.id === last) && last) ||
      teams[0]?.id;
    setCreateTeamId(initial);
    setCreateError(null);
    setCreating(true);
  };

  // 选团队联动：拉项目/供应商清单（弹窗内重载同侧栏 loadListsFor 语义；
  // 清空旧清单在 onChange 处理器完成——effect 内禁同步 setState）
  useEffect(() => {
    if (!creating || !createTeamId) return;
    void client
      .listProjects(createTeamId, { includeArchived: false })
      .then((rows) => setCreateProjects(rows))
      .catch(() => setCreateProjects([]));
    void client
      .listProviders(createTeamId)
      .then((rows) => setCreateProviders(rows.filter((p) => p.enabled)))
      .catch(() => setCreateProviders([]));
  }, [creating, createTeamId, client]);

  const submitCreate = async (vals: CreateValues) => {
    if (creatingBusy) return;
    setCreatingBusy(true);
    setCreateError(null);
    const seq = ++createSeqRef.current;
    try {
      const created = await Promise.race([
        client.httpFetch<SessionDto>(`/api/teams/${vals.teamId}/sessions`, {
          json: { source: 1, projectId: vals.projectId, providerId: vals.providerId },
        }),
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('创建超时，请稍后重试')), 15000),
        ),
      ]);
      if (seq !== createSeqRef.current) return;
      try {
        localStorage.setItem(LAST_CREATE_TEAM_KEY, vals.teamId);
      } catch {
        // 存储不可用忽略
      }
      msg.success('会话已创建');
      setCreating(false);
      if (created?.id) navigate(`/sessions/${created.id}`);
      else load();
    } catch (e: unknown) {
      setCreateError(e instanceof Error ? e.message : '创建会话失败，请稍后重试');
    } finally {
      setCreatingBusy(false);
    }
  };

  const submitRename = async (vals: { title: string }) => {
    if (!renaming) return;
    const trimmed = (vals.title ?? '').trim();
    if (renamingBusy) return;
    setRenamingBusy(true);
    try {
      await client.httpFetch(`/api/sessions/${renaming.id}`, {
        method: 'PATCH',
        json: { title: trimmed.length > 0 ? trimmed : '未命名' },
      });
      msg.success('会话已重命名');
      setRenaming(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '重命名失败');
    } finally {
      setRenamingBusy(false);
    }
  };

  const confirmRemove = async () => {
    if (!removing) return;
    setRemovingBusyId(removing.id);
    try {
      await client.httpFetch(`/api/sessions/${removing.id}`, { method: 'DELETE', json: {} });
      msg.success('会话已删除');
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除会话失败');
    } finally {
      setRemovingBusyId(null);
    }
  };

  const columns: ColumnsType<SessionDto> = [
    {
      title: '标题',
      key: 'title',
      minWidth: 240,
      ellipsis: true,
      render: (_, s) => (
        <Link to={`/sessions/${s.id}`} className="cell-title underline-offset-2 hover:underline">
          {s.title || '未命名'}
        </Link>
      ),
    },
    ...(multiTeam
      ? [
          {
            title: '团队',
            key: 'team',
            width: 140,
            render: (_, s) => <span className="text-xs">{teamNameOf(s.teamId)}</span>,
          } as ColumnsType<SessionDto>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            width: 140,
            render: (_, s) => <span className="text-xs">{tenantNameOf(s.teamId)}</span>,
          } as ColumnsType<SessionDto>[number],
        ]
      : []),
    {
      title: '项目',
      key: 'project',
      width: 160,
      render: (_, s) => <span className="text-xs">{projectNameOf(s.projectId)}</span>,
    },
    {
      title: '最后活跃',
      dataIndex: 'lastActiveAt',
      width: 170,
      render: (_, s) => <span className="cell-muted">{formatTime(s.lastActiveAt)}</span>,
    },
    {
      title: '操作',
      width: 170,
      align: 'center',
      key: 'actions',
      render: (_, s) => (
        <div className="flex items-center justify-center gap-1" onClick={(e) => e.stopPropagation()}>
          <Button type="link" size="small" onClick={() => navigate(`/sessions/${s.id}`)}>
            打开
          </Button>
          <Button
            type="link"
            size="small"
            onClick={() => {
              setRenaming(s);
              renameForm.setFieldsValue({ title: s.title ?? '' });
            }}
          >
            重命名
          </Button>
          <Button type="link" danger size="small" onClick={() => setRemoving(s)}>
            删除
          </Button>
        </div>
      ),
    },
  ];

  const projectOptions = useMemo(
    () =>
      (teamFilter
        ? allProjects.filter((p) => p.teamId === teamFilter)
        : allProjects
      ).map((p) => ({ value: p.id, label: p.name })),
    [allProjects, teamFilter],
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>会话</h2>
        </div>
        <div className="header-right">
          <Link to="/" className="header-link">
            ← 主页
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
                placeholder="搜索会话标题…"
                style={{ width: 320 }}
              />
              {multiTeam ? (
                <Select
                  aria-label="按团队筛选"
                  className="min-w-36"
                  virtual={false}
                  allowClear
                  value={teamFilter || undefined}
                  onChange={(v) => {
                    setTeamFilter(v ?? '');
                    setProjectFilter('');
                    pager.reset();
                  }}
                  placeholder="全部团队"
                  options={(me?.teams ?? []).map((t) => ({ value: t.id, label: t.name }))}
                />
              ) : null}
              <Select
                aria-label="按项目筛选"
                className="min-w-36"
                virtual={false}
                allowClear
                value={projectFilter || undefined}
                onChange={(v) => {
                  setProjectFilter(v ?? '');
                  pager.reset();
                }}
                placeholder="全部项目"
                options={projectOptions}
              />
              <span className="text-xs text-[var(--muted)]">共 {filtered.length} 个</span>
            </>
          }
          right={
            <RequirePerm code="session:create" scope="team">
              <Button type="primary" onClick={openCreate}>
                新建会话
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={hasTeams ? (sessions === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={hasTeams ? sessions === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="inbox"
                  variant={keyword || teamFilter || projectFilter ? 'no-match' : 'no-data'}
                  title={
                    keyword || teamFilter || projectFilter
                      ? '没有匹配的会话'
                      : hasTeams
                        ? '暂无会话'
                        : '选择租户与团队后查看'
                  }
                  hint={
                    keyword || teamFilter || projectFilter
                      ? '换个关键词或调整筛选条件试试'
                      : hasTeams
                        ? '点击「新建会话」开始交流'
                        : '在顶部切换器选择租户与团队后开始交流'
                  }
                  action={
                    !keyword && hasTeams ? (
                      <RequirePerm code="session:create" scope="team">
                        <Button type="primary" onClick={openCreate}>
                          新建会话
                        </Button>
                      </RequirePerm>
                    ) : undefined
                  }
                />
              ),
            }}
          />
        </div>
        <Pager pager={pager} />
      </main>

      {/* 新建会话弹窗（团队/项目/供应商三段必选——v8 语义；创建中锁定关闭防竞写，
          cortex 同款） */}
      <Modal
        open={creating}
        title="新建会话"
        destroyOnHidden
        closable={!creatingBusy}
        keyboard={!creatingBusy}
        maskClosable={false}
        onCancel={() => {
          if (creatingBusy) return;
          setCreating(false);
          setCreateError(null);
        }}
        footer={
          <Button
            type="primary"
            loading={creatingBusy}
            disabled={!createProjects || !createProviders}
            onClick={() => createForm.submit()}
          >
            创建
          </Button>
        }
      >
        <Form form={createForm} layout="vertical" onFinish={submitCreate} initialValues={{ teamId: createTeamId }}>
          {createError ? <Alert type="error" showIcon message={createError} className="!mb-3" /> : null}
          <Form.Item label="所属团队" name="teamId" rules={[{ required: true, message: '请选择所属团队' }]}>
            <Select
              aria-label="所属团队"
              placeholder="选择团队"
              options={(me?.teams ?? []).map((t) => ({ value: t.id, label: t.name }))}
              onChange={(v: string) => {
                setCreateTeamId(v);
                setCreateProjects(null);
                setCreateProviders(null);
                createForm.setFieldsValue({ projectId: undefined, providerId: undefined });
              }}
            />
          </Form.Item>
          <Form.Item label="项目" name="projectId" rules={[{ required: true, message: '请选择项目' }]}>
            <Select
              aria-label="项目"
              placeholder={createProjects === null ? '清单加载中…' : '选择项目'}
              loading={createProjects === null}
              options={(createProjects ?? []).map((p) => ({ value: p.id, label: p.name }))}
            />
          </Form.Item>
          <Form.Item
            label="模型供应商"
            name="providerId"
            rules={[{ required: true, message: '请选择模型供应商' }]}
            extra={
              createProviders != null && createProviders.length === 0
                ? '该团队未配置启用的模型供应商——请先在「模型供应商」页配置'
                : undefined
            }
          >
            <Select
              aria-label="模型供应商"
              placeholder={createProviders === null ? '清单加载中…' : '选择模型供应商'}
              loading={createProviders === null}
              options={(createProviders ?? []).map((p) => ({ value: p.id, label: p.name }))}
            />
          </Form.Item>
        </Form>
      </Modal>

      {/* 重命名弹窗（空标题落「未命名」回退——侧栏原语义） */}
      <Modal
        open={renaming != null}
        title="重命名会话"
        destroyOnHidden
        onCancel={() => setRenaming(null)}
        footer={
          <Button type="primary" loading={renamingBusy} onClick={() => renameForm.submit()}>
            保存
          </Button>
        }
      >
        <Form form={renameForm} layout="vertical" onFinish={submitRename}>
          <Form.Item label="会话标题" name="title" extra="留空保存为「未命名」。">
            <Input placeholder="会话标题" />
          </Form.Item>
        </Form>
      </Modal>

      {/* 删除确认（物理清除——侧栏原语义；confirmLoading 按行锚定 removingBusyId，
          陈旧 busy 不会锁到下一行的确认钮） */}
      <Modal
        open={removing != null}
        title="删除会话"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={removingBusyId === (removing?.id ?? null)}
        onOk={() => void confirmRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除会话「${removing?.title || '未命名'}」？会话将被物理清除，不可恢复。`}
        </p>
      </Modal>
    </div>
  );
}
