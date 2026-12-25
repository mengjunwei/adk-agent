// Skill 管理（FE2 →批5-1 antd 换装 →GLOBALVIEW 二期聚合）：跨团队聚合列表（GET
// /api/skills——行级可见性 TEAM∨own∨团队manage∨grant）；归属列数据驱动显隐（多团队
// 显团队列、多租户显租户列——经行内 teamId join me.teams 取名）；写路径 teamId 一律
// 取行内；新建弹窗显式选团队+记忆上次（单团队零负担隐藏）。同名 slug 跨团队天然
// 隔离（存储 (team_id, slug) 唯一）。门控：skill:read（列表）；写按行内团队码。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Form, Input, Modal, Select, Table, Tag, Upload } from 'antd';
import type { UploadFile } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { SkillDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { EmptyState } from '@/components/EmptyState';
import { FilterBar, matchStatus, type StatusFilter } from '@/components/FilterBar';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';
import { ARCHIVE_ACCEPT, validateArchiveFile } from '@/pages/team/archiveUpload';

/** 新建资源记忆上次团队（GLOBALVIEW 共享键——跨资源类一致语义） */
export const LAST_RESOURCE_TEAM_KEY = 'adk.lastResourceTeamId';

export function SkillsPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // 归属列数据驱动显隐（owner 裁定）：单租户隐租户列、单团队隐团队列
  const multiTeam = (me?.teams.length ?? 0) > 1;
  const multiTenant = (me?.tenants.length ?? 0) > 1;
  const hasTeams = (me?.teams.length ?? 0) > 0;
  const teamNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.name ?? '—';
  const tenantNameOf = (id: string) => me?.teams.find((t) => t.id === id)?.tenantName ?? '—';
  // 行级写码判定（聚合面行可跨团队——按钮显隐按行内团队 perms，服务端实闸兜底）
  const rowHasPerm = (teamId: string, code: string) =>
    me?.teams.find((t) => t.id === teamId)?.perms.includes(code) ?? false;
  // 新建弹窗初始团队：记忆上次（仍属我的团队集）→ 当前团队 → 首个团队
  const pickInitialTeamId = (): string | undefined => {
    const teams = me?.teams ?? [];
    let last: string | null = null;
    try {
      last = localStorage.getItem(LAST_RESOURCE_TEAM_KEY);
    } catch {
      // 存储不可用忽略
    }
    if (last && teams.some((t) => t.id === last)) return last;
    const cur = currentTeam?.id;
    if (cur && teams.some((t) => t.id === cur)) return cur;
    return teams[0]?.id;
  };

  const [skills, setSkills] = useState<SkillDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // 批5-4 筛选升级：状态 + 标签多选（AND 叠加关键词，前端过滤）
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('');
  const [tagSelection, setTagSelection] = useState<string[]>([]);
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{
    slug: string;
    displayName: string;
    content: string;
    teamId?: string;
  }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  // 查看弹窗（P3 打磨批升级为查看/编辑双态——owner 派单 Skill 编辑 UI：
  // 显示名可改、slug 不可改、content 可改；row 锚承载 PATCH 定址）
  const [viewing, setViewing] = useState<{ row: SkillDto; content: string } | null>(null);
  const [editingSkill, setEditingSkill] = useState(false);
  const [editForm] = Form.useForm<{ displayName: string; content: string }>();
  const [savingEdit, setSavingEdit] = useState(false);
  const [removing, setRemoving] = useState<SkillDto | null>(null);
  // 压缩包上传安装弹窗：拖拽/点击选包 + 归属团队预填 + replace 覆盖 + 错误信封 message 直透
  const [archiveOpen, setArchiveOpen] = useState(false);
  const [archiveFile, setArchiveFile] = useState<File | null>(null);
  const [archiveFileList, setArchiveFileList] = useState<UploadFile[]>([]);
  const [archiveTeamId, setArchiveTeamId] = useState<string | undefined>(undefined);
  const [archiveReplace, setArchiveReplace] = useState(false);
  const [archiveError, setArchiveError] = useState<string | null>(null);
  const [archiveBusy, setArchiveBusy] = useState(false);

  // GLOBALVIEW 二期：聚合数据面（me 未装载前不发请求；无团队用户服务端回空 items）
  const load = useCallback(() => {
    if (!me) return;
    void client
      .listAllSkills()
      .then((rows) => {
        setLoadError(null);
        setSkills(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : 'Skill 列表加载失败');
        setSkills([]);
      });
  }, [client, me]);

  useEffect(() => {
    load();
  }, [load]);

  // 弹窗开时注入初始团队（destroyOnHidden 重挂载后 effect 注入——initialValue
  // 跨重挂载不刷新，ProvidersPage 同款教训）
  useEffect(() => {
    if (creating) createForm.setFieldValue('teamId', pickInitialTeamId());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [creating, createForm]);

  const allTags = useMemo(() => {
    const set = new Set<string>();
    for (const s of skills ?? []) for (const t of s.tags) set.add(t);
    return [...set].sort();
  }, [skills]);

  const filtered = useMemo(() => {
    const rows = skills ?? [];
    const k = keyword.trim().toLowerCase();
    // 批5-4：关键词（slug/描述/标签模糊）+ 状态 + 标签多选（任一命中）AND 叠加
    return rows.filter(
      (s) =>
        (!k ||
          s.slug.toLowerCase().includes(k) ||
          s.displayName.toLowerCase().includes(k) ||
          s.description.toLowerCase().includes(k) ||
          s.tags.some((t) => t.toLowerCase().includes(k))) &&
        matchStatus(statusFilter, s.enabled) &&
        (tagSelection.length === 0 || tagSelection.some((t) => s.tags.includes(t))),
    );
  }, [skills, keyword, statusFilter, tagSelection]);

  const pager = useClientPage(filtered);

  const columns: ColumnsType<SkillDto> = [
    {
      title: 'Skill',
      dataIndex: 'slug',
      ellipsis: true,
      // 中文名称批：主列 displayName 优先（存量回填=slug 不丢信息），slug 小字辅助
      render: (_, s) => (
        <span className="cell-title">
          {s.displayName || s.slug}
          <span className="ml-1.5 text-[11px] text-[var(--muted)] font-mono">{s.slug}</span>
        </span>
      ),
    },
    // 归属列（GLOBALVIEW 二期）：数据驱动显隐——多团队才显团队列、多租户才显租户列
    ...(multiTeam
      ? [
          {
            title: '团队',
            dataIndex: 'teamId',
            width: 150,
            ellipsis: true,
            render: (_: unknown, s: SkillDto) => (
              <span className="cell-muted">{teamNameOf(s.teamId)}</span>
            ),
          },
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            dataIndex: 'teamId',
            width: 150,
            ellipsis: true,
            render: (_: unknown, s: SkillDto) => (
              <span className="cell-muted">{tenantNameOf(s.teamId)}</span>
            ),
          },
        ]
      : []),
    {
      title: '版本',
      dataIndex: 'version',
      width: 96,
      render: (_, s) => <span className="cell-muted">{s.version ?? '—'}</span>,
    },
    {
      title: '描述',
      dataIndex: 'description',
      ellipsis: true,
      render: (_, s) => (
        <span className="truncate text-[13px] text-[var(--muted)]">{s.description}</span>
      ),
    },
    {
      title: '标签',
      dataIndex: 'tags',
      width: 160,
      render: (_, s) =>
        s.tags.length > 0 ? (
          <span className="flex flex-wrap gap-1">
            {s.tags.slice(0, 3).map((t) => (
              <Tag key={t}>{t}</Tag>
            ))}
            {s.tags.length > 3 ? (
              <span className="text-xs text-[var(--muted)]">+{s.tags.length - 3}</span>
            ) : null}
          </span>
        ) : (
          <span className="text-xs text-[var(--muted)]">—</span>
        ),
    },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 96,
      align: 'center',
      render: (_, s) =>
        s.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>,
    },
    {
      title: '更新时间',
      dataIndex: 'updatedAt',
      width: 176,
      render: (_, s) => <span className="cell-muted">{formatTime(s.updatedAt)}</span>,
    },
    {
      title: '操作',
      key: 'actions',
      width: 112,
      align: 'center',
      render: (_, s) => (
        // GLOBALVIEW 聚合面：写钮显隐按行内团队码（跨团队行不再受当前团队码误杀；服务端实闸兜底）
        <span className="inline-flex justify-center gap-1">
          {rowHasPerm(s.teamId, 'skill:manage') ? (
            <>
              <Button
                type="text"
                size="small"
                danger={s.enabled}
                title={s.enabled ? '停用' : '启用'}
                aria-label={s.enabled ? '停用' : '启用'}
                icon={<Icon name="archive" size={15} />}
                onClick={() => void toggleEnabled(s)}
              />
              <Button
                type="text"
                size="small"
                danger
                title="删除"
                aria-label="删除"
                icon={<Icon name="trash" size={15} />}
                onClick={() => setRemoving(s)}
              />
            </>
          ) : null}
        </span>
      ),
    },
  ];

  const toggleEnabled = async (s: SkillDto) => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await client.updateSkill(s.teamId, s.id, { enabled: !s.enabled });
      msg.success(`Skill「${s.displayName || s.slug}」已${s.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const openArchiveModal = () => {
    setArchiveTeamId(pickInitialTeamId());
    setArchiveFile(null);
    setArchiveFileList([]);
    setArchiveReplace(false);
    setArchiveError(null);
    setArchiveBusy(false);
    setArchiveOpen(true);
  };

  const submitArchiveUpload = async () => {
    if (archiveBusy) return;
    if (!archiveFile) {
      setArchiveError('请先选择或拖入 .zip / .tar.gz / .tgz 压缩包');
      return;
    }
    const localErr = validateArchiveFile(archiveFile);
    if (localErr) {
      setArchiveError(localErr);
      return;
    }
    const tid = archiveTeamId ?? me?.teams[0]?.id;
    if (!tid) {
      setArchiveError('请选择归属团队');
      return;
    }
    setArchiveBusy(true);
    setArchiveError(null);
    try {
      const dto = await client.uploadSkillArchive(tid, archiveFile, { replace: archiveReplace });
      try {
        localStorage.setItem(LAST_RESOURCE_TEAM_KEY, tid);
      } catch {
        // 存储不可用忽略
      }
      msg.success(`Skill「${dto.displayName || dto.slug}」压缩包已安装`);
      setArchiveOpen(false);
      setArchiveFile(null);
      setArchiveFileList([]);
      setArchiveReplace(false);
      setArchiveError(null);
      load();
    } catch (e: unknown) {
      // 冲突（409）与缺 SKILL.md/Zip Slip/超限等后端 envelope.message 直接透出
      setArchiveError(e instanceof Error ? e.message : '压缩包安装失败，请稍后重试');
    } finally {
      setArchiveBusy(false);
    }
  };

  const submitCreate = async (values: {
    slug: string;
    displayName: string;
    content: string;
    teamId?: string;
  }) => {
    const trimmed = values.slug.trim();
    const displayName = values.displayName.trim();
    const tid = values.teamId ?? me?.teams[0]?.id ?? null;
    if (
      !tid ||
      trimmed.length === 0 ||
      displayName.length === 0 ||
      values.content.trim().length === 0 ||
      submitting
    )
      return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createSkill(tid, { slug: trimmed, displayName, content: values.content });
      // GLOBALVIEW：记忆上次创建团队（跨资源类共享键）
      try {
        localStorage.setItem(LAST_RESOURCE_TEAM_KEY, tid);
      } catch {
        // 存储不可用忽略
      }
      setCreating(false);
      createForm.resetFields();
      msg.success(`Skill「${displayName}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建 Skill 失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const openView = async (s: SkillDto) => {
    try {
      const { content } = await client.getSkillContent(s.teamId, s.id);
      setViewing({ row: s, content });
      setEditingSkill(false);
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '内容加载失败');
    }
  };

  // 编辑态进入（表单预填显示名+content——destroyOnHidden 下弹窗每次重挂，Form
  // initialValues 直绑即可；slug 只读展示不可改——后端 PATCH 结构忽略 slug）
  const openEdit = () => {
    if (!viewing) return;
    editForm.setFieldsValue({
      displayName: viewing.row.displayName || viewing.row.slug,
      content: viewing.content,
    });
    setEditingSkill(true);
  };

  const submitEdit = async (vals: { displayName: string; content: string }) => {
    if (!viewing) return;
    const { row } = viewing;
    setSavingEdit(true);
    try {
      await client.updateSkill(row.teamId, row.id, {
        displayName: (vals.displayName ?? '').trim(),
        content: vals.content,
      });
      msg.success(`Skill「${vals.displayName || row.slug}」已更新`);
      setEditingSkill(false);
      setViewing(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : 'Skill 更新失败');
    } finally {
      setSavingEdit(false);
    }
  };

  const submitRemove = async () => {
    if (!removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteSkill(removing.teamId, removing.id);
      msg.success(`Skill「${removing.displayName || removing.slug}」已删除`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '删除 Skill 失败');
      setRemoving(null);
    } finally {
      setSubmitting(false);
    }
  };

  // slug 列行点击查看（行点击语义保留：可点 slug 开内容弹窗）
  const columnsWithView: ColumnsType<SkillDto> = columns.map((c) =>
    'dataIndex' in c && c.dataIndex === 'slug'
      ? {
          ...c,
          render: (_, s) => (
            <span
              style={{ cursor: 'pointer' } as React.CSSProperties}
              onClick={() => void openView(s)}
              className="cell-title underline-offset-2 hover:underline"
            >
              {s.displayName || s.slug}
              <span className="ml-1.5 text-[11px] text-[var(--muted)] font-mono">{s.slug}</span>
              {s.builtin ? (
                <span className="ml-2 align-middle">
                  <Tag>内置</Tag>
                </span>
              ) : null}
              {s.pluginId ? (
                <span className="ml-2 align-middle">
                  <Tag>插件</Tag>
                </span>
              ) : null}
            </span>
          ),
        }
      : c,
  );

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>Skill 管理</h2>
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
            <FilterBar
              keyword={keyword}
              keywordPlaceholder="搜索显示名、slug、描述或标签…"
              onKeywordChange={(v) => {
                setKeyword(v);
                pager.reset();
              }}
              status={statusFilter}
              onStatusChange={(v) => {
                setStatusFilter(v);
                pager.reset();
              }}
              extra={
                <Select
                  mode="multiple"
                  aria-label="按标签筛选"
                  className="min-w-40"
                  virtual={false}
                  value={tagSelection}
                  onChange={(v) => {
                    setTagSelection(v);
                    pager.reset();
                  }}
                  placeholder="标签筛选"
                  options={allTags.map((t) => ({ value: t, label: t }))}
                  maxTagCount={2}
                />
              }
              resultCount={filtered.length}
            />
          }
          right={
            <RequirePerm code="skill:manage" scope="team">
              <div className="flex items-center gap-2">
                <Button onClick={openArchiveModal}>上传压缩包</Button>
                <Button type="primary" onClick={() => setCreating(true)}>
                  新建 Skill
                </Button>
              </div>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columnsWithView}
            dataSource={hasTeams ? (skills === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={hasTeams ? skills === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="file-text"
                  variant={keyword ? 'no-match' : 'no-data'}
                  title={
                    keyword ? '没有匹配的 Skill' : hasTeams ? '暂无 Skill' : '选择租户与团队后查看'
                  }
                  hint={
                    keyword
                      ? '换个关键词或调整筛选条件试试'
                      : hasTeams
                        ? '聚合展示你有权限的团队 Skill；点击「新建 Skill」上传 .md 全文并填显示名（建议中文）'
                        : '在顶部切换器选择租户与团队后管理 Skill 服务'
                  }
                  action={
                    !keyword && hasTeams ? (
                      <RequirePerm code="skill:manage" scope="team">
                        <Button type="primary" onClick={() => setCreating(true)}>
                          新建 Skill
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

      <Modal
        open={creating}
        title="新建 Skill"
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
          {dialogError ? (
            <Alert type="error" showIcon message={dialogError} className="!mb-3" />
          ) : null}
          {(me?.teams.length ?? 0) > 0 ? (
            // GLOBALVIEW：显式选目标团队（多团队才显示选择器，单团队零负担；
            // 记忆上次选择——成功创建与手动切换都落 localStorage 共享键）
            <Form.Item
              label="所属团队"
              name="teamId"
              hidden={(me?.teams.length ?? 0) <= 1}
              rules={[{ required: true, message: '请选择所属团队' }]}
              extra={
                multiTenant
                  ? 'Skill 归属团队；跨租户时按「租户 / 团队」展示，默认记忆上次选择'
                  : 'Skill 归属团队；默认记忆上次选择'
              }
            >
              <Select
                placeholder="选择 Skill 归属团队"
                options={(me?.teams ?? []).map((t) => ({
                  value: t.id,
                  label: multiTenant ? `${t.tenantName} / ${t.name}` : t.name,
                }))}
                onChange={(v: string) => {
                  try {
                    localStorage.setItem(LAST_RESOURCE_TEAM_KEY, v);
                  } catch {
                    // 存储不可用忽略
                  }
                }}
              />
            </Form.Item>
          ) : null}
          <Form.Item
            label="显示名"
            name="displayName"
            rules={[
              { required: true, whitespace: true, message: '显示名必填' },
              { max: 20, message: '显示名建议 20 字以内' },
            ]}
            extra="列表主列展示，建议中文；slug 仍作标识符（小写字母/数字/下划线）。"
          >
            <Input placeholder="例如：评审助手" />
          </Form.Item>
          <Form.Item
            label="slug"
            name="slug"
            rules={[
              { required: true, whitespace: true, message: 'slug 必填' },
              { pattern: /^[a-z0-9_-]{1,64}$/, message: 'slug 仅限小写字母、数字、下划线或连字符' },
            ]}
            extra="标识符（[a-z0-9-]），所选团队内唯一；跨团队同名互不影响。"
          >
            <Input placeholder="例如：review-helper" />
          </Form.Item>
          <Form.Item
            label="内容（.md 全文）"
            name="content"
            rules={[{ required: true, whitespace: true, message: '内容必填' }]}
            extra="frontmatter + body；创建后可经行点击查看/编辑。"
          >
            <Input.TextArea
              className="!min-h-48 font-mono text-xs"
              rows={10}
              placeholder={'---\nname: review-helper\ndescription: …\n---\n\n正文…'}
            />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={viewing != null}
        title={`Skill 内容 — ${viewing?.row.displayName || viewing?.row.slug || ''}`}
        destroyOnHidden
        onCancel={() => {
          setViewing(null);
          setEditingSkill(false);
        }}
        footer={
          editingSkill ? (
            <>
              <Button onClick={() => setEditingSkill(false)}>取消</Button>
              <Button type="primary" loading={savingEdit} onClick={() => editForm.submit()}>
                保存
              </Button>
            </>
          ) : (
            <RequirePerm code="skill:manage" scope="team">
              <Button type="primary" onClick={openEdit} data-testid="skill-edit-btn">
                编辑
              </Button>
            </RequirePerm>
          )
        }
      >
        {editingSkill && viewing ? (
          // 编辑态：显示名可改 + content 可改；slug 只读展示（后端 PATCH 结构忽略 slug
          // ——slug 是标识符不可改，QA 裁定核验过）
          <Form form={editForm} layout="vertical" onFinish={submitEdit}>
            <Form.Item
              label="显示名"
              name="displayName"
              rules={[
                { required: true, whitespace: true, message: '显示名必填' },
                { max: 20, message: '显示名建议 20 字以内' },
              ]}
            >
              <Input placeholder="例如：评审助手" />
            </Form.Item>
            <Form.Item label="slug（不可修改）">
              <Input value={viewing.row.slug} disabled />
            </Form.Item>
            <Form.Item
              label="内容（.md 全文）"
              name="content"
              rules={[{ required: true, whitespace: true, message: '内容必填' }]}
            >
              <Input.TextArea className="!min-h-48 font-mono text-xs" rows={10} />
            </Form.Item>
          </Form>
        ) : (
          <pre
            className="max-h-96 overflow-auto whitespace-pre-wrap rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--code-bg)] p-3 font-mono text-xs text-[var(--code-text)]"
            data-testid="skill-content-view"
          >
            {viewing?.content ?? ''}
          </pre>
        )}
      </Modal>

      {/* 危险操作确认（原 ConfirmDialog → antd Modal：danger ok + confirmLoading） */}
      <Modal
        open={removing != null}
        title="删除 Skill"
        okText="确认删除"
        cancelText="取消"
        okButtonProps={{ danger: true }}
        confirmLoading={submitting}
        onOk={() => void submitRemove()}
        onCancel={() => setRemoving(null)}
      >
        <p className="text-sm leading-6 text-[var(--text)]">
          {`删除「${removing?.slug}」？物化文件与表行将被清理，不可恢复；内置 Skill 会被拒绝。`}
        </p>
      </Modal>
      <Modal
        open={archiveOpen}
        title="上传技能压缩包"
        okText="上传安装"
        cancelText="取消"
        destroyOnHidden
        onCancel={() => {
          if (archiveBusy) return;
          setArchiveOpen(false);
          setArchiveError(null);
        }}
        onOk={() => void submitArchiveUpload()}
        confirmLoading={archiveBusy}
        okButtonProps={{ disabled: !archiveFile || !archiveTeamId }}
      >
        {archiveError ? (
          <Alert type="error" showIcon message={archiveError} className="!mb-3" />
        ) : null}
        <div className="mb-3 text-xs text-[var(--muted)]">
          支持 .zip / .tar.gz / .tgz（≤50MB），包内 SKILL.md（根级或单层目录包裹）及
          references/scripts/assets 等全部资源一并安装到目标团队。
        </div>
        <Upload.Dragger
          accept={ARCHIVE_ACCEPT}
          maxCount={1}
          fileList={archiveFileList}
          customRequest={() => undefined}
          beforeUpload={(file) => {
            const raw = file as unknown as File;
            const err = validateArchiveFile(raw);
            if (err) {
              setArchiveError(err);
              setArchiveFile(null);
              setArchiveFileList([]);
              return Upload.LIST_IGNORE;
            }
            setArchiveError(null);
            setArchiveFile(raw);
            setArchiveFileList([
              { uid: file.uid, name: file.name, size: file.size, originFileObj: file },
            ]);
            return false;
          }}
          onRemove={() => {
            setArchiveFile(null);
            setArchiveFileList([]);
          }}
        >
          <p className="ant-upload-text">点击或拖拽压缩包到此处</p>
          <p className="ant-upload-hint text-xs">.zip / .tar.gz / .tgz，单包不超过 50MB</p>
        </Upload.Dragger>
        <div className="mt-3">
          <div className="mb-1 text-xs text-[var(--muted)]">所属团队</div>
          <Select
            aria-label="压缩包所属团队"
            className="w-full"
            virtual={false}
            value={archiveTeamId}
            placeholder="选择技能归属团队"
            onChange={(v: string) => {
              setArchiveTeamId(v);
              try {
                localStorage.setItem(LAST_RESOURCE_TEAM_KEY, v);
              } catch {
                // 存储不可用忽略
              }
            }}
            options={(me?.teams ?? []).map((t) => ({
              value: t.id,
              label: multiTenant ? `${t.tenantName} / ${t.name}` : t.name,
            }))}
          />
        </div>
        <div className="mt-3">
          <Checkbox checked={archiveReplace} onChange={(e) => setArchiveReplace(e.target.checked)}>
            同名覆盖安装（replace=true，覆盖本团队同 slug 技能）
          </Checkbox>
        </div>
      </Modal>
    </div>
  );
}
