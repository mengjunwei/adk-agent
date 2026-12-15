// Skill 管理（FE2 →批5-1 antd 换装）：列表（摘要）/新建（.md 全文）/启停/删除/内容查看。
// 隔离口径（owner 硬性要求）：页面强绑定当前团队上下文——所有查询携带 teamId、
// 切团队即切数据源；同名 slug 跨团队天然隔离（存储 (team_id, slug) 唯一），前端
// 不做跨团队搜索/合并，结构上不可能串团队；无团队上下文空态不发请求（FE1 降级口径）。
// 门控：skill:read（菜单与列表）；写操作 skill:manage。
// 批5-1 表单内原生 textarea 保留（批5-2 随 Form 迁移换 antd）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Empty, Form, Input, Modal, Select, Table, Tag } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { SkillDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { Icon } from '@/components/feIcons';
import { FilterBar, matchStatus, type StatusFilter } from '@/components/FilterBar';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';

export function SkillsPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  // 团队上下文（隔离锚）：路由 teamId 优先，回退 me.teams 反查
  // 隔离锚 = 当前团队上下文（切换器状态），路由字符串不作锚——teamId 永来自 me/切换器
  const teamId = me?.teams.find((t) => t.id === currentTeam?.id)?.id ?? currentTeam?.id ?? null;

  const [skills, setSkills] = useState<SkillDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  // 批5-4 筛选升级：状态 + 标签多选（AND 叠加关键词，前端过滤）
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('');
  const [tagSelection, setTagSelection] = useState<string[]>([]);
  const [creating, setCreating] = useState(false);
  const [createForm] = Form.useForm<{ slug: string; content: string }>();
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [viewing, setViewing] = useState<{ name: string; content: string } | null>(null);
  const [removing, setRemoving] = useState<SkillDto | null>(null);

  const load = useCallback(() => {
    // 隔离口径：无团队上下文不发请求（空态引导，FE1 降级口径复用）
    if (!teamId) return;
    void client
      .listSkills(teamId)
      .then((rows) => {
        setLoadError(null);
        setSkills(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : 'Skill 列表加载失败');
        setSkills([]);
      });
  }, [client, teamId]);

  useEffect(() => {
    load();
  }, [load]);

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
      render: (_, s) => <span className="cell-title">{s.slug}</span>,
    },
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
      render: (_, s) => <span className="truncate text-[13px] text-[var(--muted)]">{s.description}</span>,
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
            {s.tags.length > 3 ? <span className="text-xs text-[var(--muted)]">+{s.tags.length - 3}</span> : null}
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
      render: (_, s) => (s.enabled ? <Tag color="success">启用</Tag> : <Tag color="error">已停用</Tag>),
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
        <RequirePerm code="skill:manage" scope="team">
          <span className="inline-flex justify-center gap-1">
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
          </span>
        </RequirePerm>
      ),
    },
  ];

  const toggleEnabled = async (s: SkillDto) => {
    if (!teamId || submitting) return;
    setSubmitting(true);
    try {
      await client.updateSkill(teamId, s.id, { enabled: !s.enabled });
      msg.success(`Skill「${s.slug}」已${s.enabled ? '停用' : '启用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '状态变更失败');
    } finally {
      setSubmitting(false);
    }
  };

  const submitCreate = async (values: { slug: string; content: string }) => {
    const trimmed = values.slug.trim();
    if (!teamId || trimmed.length === 0 || values.content.trim().length === 0 || submitting) return;
    setSubmitting(true);
    setDialogError(null);
    try {
      await client.createSkill(teamId, { slug: trimmed, content: values.content });
      setCreating(false);
      createForm.resetFields();
      msg.success(`Skill「${trimmed}」已创建`);
      load();
    } catch (e: unknown) {
      setDialogError(e instanceof Error ? e.message : '创建 Skill 失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  const openView = async (s: SkillDto) => {
    if (!teamId) return;
    try {
      const { content } = await client.getSkillContent(teamId, s.id);
      setViewing({ name: s.slug, content });
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '内容加载失败');
    }
  };

  const submitRemove = async () => {
    if (!teamId || !removing || submitting) return;
    setSubmitting(true);
    try {
      await client.deleteSkill(teamId, removing.id);
      msg.success(`Skill「${removing.slug}」已删除`);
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
              {s.slug}
              {s.builtin ? <span className="ml-2 align-middle"><Tag>内置</Tag></span> : null}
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
            <FilterBar
              keyword={keyword}
              keywordPlaceholder="搜索 slug、描述或标签…"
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
              <Button type="primary" onClick={() => setCreating(true)}>
                新建 Skill
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columnsWithView}
            dataSource={teamId ? (skills === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={teamId ? skills === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    <>
                      <div className="text-sm font-semibold text-[var(--text-h)]">
                        {keyword ? '没有匹配的 Skill' : teamId ? '本团队暂无 Skill' : '选择租户与团队后查看'}
                      </div>
                      <div className="mt-1 max-w-[340px] text-xs leading-6 text-[var(--muted)]">
                        {keyword
                          ? '换个关键词试试'
                          : teamId
                            ? '点击右上角「新建 Skill」上传 .md 全文；同名 slug 在本团队内唯一，跨团队互不可见'
                            : '在顶部切换器选择租户与团队后管理本团队的 Skill'}
                      </div>
                    </>
                  }
                >
                  {!keyword && teamId ? (
                    <RequirePerm code="skill:manage" scope="team">
                      <Button type="primary" onClick={() => setCreating(true)}>
                        新建 Skill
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
          {dialogError ? <Alert type="error" showIcon message={dialogError} className="!mb-3" /> : null}
          <Form.Item label="slug" name="slug" rules={[{ required: true, whitespace: true, message: 'slug 必填' }]} extra="标识符（[a-z0-9-]），本团队内唯一；跨团队同名互不影响。">
            <Input placeholder="例如：review-helper" />
          </Form.Item>
          <Form.Item label="内容（.md 全文）" name="content" rules={[{ required: true, whitespace: true, message: '内容必填' }]} extra="frontmatter + body；创建后可经行点击查看/编辑。">
            <Input.TextArea className="!min-h-48 font-mono text-xs" rows={10} placeholder={'---\nname: review-helper\ndescription: …\n---\n\n正文…'} />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={viewing != null}
        title={`Skill 内容 — ${viewing?.name ?? ''}`}
        destroyOnHidden
        onCancel={() => setViewing(null)}
        footer={null}
      >
        <pre className="max-h-96 overflow-auto whitespace-pre-wrap rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--code-bg)] p-3 font-mono text-xs text-[var(--code-text)]" data-testid="skill-content-view">
          {viewing?.content ?? ''}
        </pre>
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
    </div>
  );
}
