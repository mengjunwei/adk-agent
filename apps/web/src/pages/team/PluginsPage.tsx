// 插件管理（W-NEW-13 批 1 管理面）：团队域列表（GET /api/teams/{tid}/plugins——
// 后端五端点门控全复用 SKILL_MANAGE，无独立 plugin 码）。来源五格式 tag（cortex
// 形状发现：根 plugin.json $schema / .codex / .claude / .cursor / .codebuddy-plugin
// manifest）；启停=插件级先行（PATCH body enabled）；安装=FormData 上传 tar.gz
// ≤100MB（显式选团队+记忆上次）；详情 V1 查看弹窗显元数据（技能/MCP 名单后端
// detail 未展开——如实申报）；更新端点后端 V1 无（操作列不设更新钮）。安装后能力
// 不物化（cortex 路线：原地读，env 不落库）。
// 口径登记（item 45 BE-2 / D-1，owner 拍板维持现状）：插件聚合 GET /api/plugins 是
// 管理面特例——后端只聚合持 skill:manage 的团队（普通成员聚合面恒空），本页入口
// 已由 skill:manage 门控；不对齐其他五域 member 口径（design.md §2.3 / §5）。
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router';
import { Alert, Button, Checkbox, Modal, Select, Table, Tag, Upload } from 'antd';
import type { UploadFile } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { useApi } from '@/api/context';
import type { PluginDto } from '@/api/types';
import { RequirePerm } from '@/auth/RequirePerm';
import { useMe, usePerm } from '@/auth/meStore';
import { useOwnershipView } from '@/auth/ownershipView';
import { EmptyState } from '@/components/EmptyState';
import { FilterBar, matchStatus, type StatusFilter } from '@/components/FilterBar';
import { Pager, Toolbar, useClientPage } from '@/components/ui-data';
import { msg } from '@/feedback';
import { formatTime } from '@/utils/format';
import { LAST_RESOURCE_TEAM_KEY } from '@/pages/team/SkillsPage';
import { ARCHIVE_ACCEPT, validateArchiveFile } from '@/pages/team/archiveUpload';

/** 来源五格式中文标签（后端 source_format db_value） */
const SOURCE_LABELS: Record<string, string> = {
  'agent-plugins': 'Agent Plugins',
  codex: 'Codex',
  claude: 'Claude Code',
  cursor: 'Cursor',
  codebuddy: 'CodeBuddy',
  skill: '单技能包',
};

export function PluginsPage() {
  const client = useApi();
  const { me } = useMe();
  const { currentTeam } = usePerm();
  const hasTeams = (me?.teams.length ?? 0) > 0;
  // 归属判定件（item 45 FE-1 单源化）：行内 teamId 经共享 hook join 团队/租户名
  // （E 件二阶段口径），修旧 render 恒取 currentTeam 的串名隐患
  const { multiTeam, multiTenant, teamNameOf, tenantNameOf } = useOwnershipView();
  const canManage = (me?.teams.find((t) => t.id === currentTeam?.id)?.perms ?? []).includes(
    'skill:manage',
  );

  const [plugins, setPlugins] = useState<PluginDto[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [keyword, setKeyword] = useState('');
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('');
  // 来源筛选（五格式，单选 clearable——AND 叠加关键词与状态）
  const [sourceFilter, setSourceFilter] = useState<string>('');
  const [installing, setInstalling] = useState(false);
  const [installTeamId, setInstallTeamId] = useState<string | undefined>(undefined);
  const [installFile, setInstallFile] = useState<File | null>(null);
  const [installFileList, setInstallFileList] = useState<UploadFile[]>([]);
  const [installReplace, setInstallReplace] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [viewing, setViewing] = useState<PluginDto | null>(null);
  const [removing, setRemoving] = useState<PluginDto | null>(null);
  const [removingBusy, setRemoving_] = useState(false);
  // 启停在途行锚（防双击；状态切换乐观渲染由 reload 承担）
  const [togglingId, setTogglingId] = useState<string | null>(null);

  // 团队域数据面（me 未装载前不发请求；无团队空态不发——FE2 隔离口径）
  const load = useCallback(() => {
    const tid = currentTeam?.id;
    if (!me || !tid) return;
    void client
      .listPlugins(tid)
      .then((rows) => {
        setLoadError(null);
        setPlugins(rows);
      })
      .catch((e: unknown) => {
        setLoadError(e instanceof Error ? e.message : '插件列表加载失败');
        setPlugins([]);
      });
  }, [client, me, currentTeam?.id]);

  useEffect(() => {
    load();
  }, [load]);

  const filtered = useMemo(() => {
    const rows = plugins ?? [];
    const k = keyword.trim().toLowerCase();
    return rows.filter((p) => {
      if (k && !`${p.displayName}\n${p.name}\n${p.description}`.toLowerCase().includes(k)) {
        return false;
      }
      if (statusFilter && !matchStatus(statusFilter, p.status === 1)) return false;
      if (sourceFilter && p.sourceFormat !== sourceFilter) return false;
      return true;
    });
  }, [plugins, keyword, statusFilter, sourceFilter]);

  const pager = useClientPage(filtered);

  const openInstall = () => {
    const teams = me?.teams ?? [];
    let last: string | null = null;
    try {
      last = localStorage.getItem(LAST_RESOURCE_TEAM_KEY);
    } catch {
      // 存储不可用忽略
    }
    const initial =
      (last && teams.some((t) => t.id === last) && last) ||
      (currentTeam && teams.some((t) => t.id === currentTeam.id) ? currentTeam.id : undefined) ||
      teams[0]?.id;
    setInstallTeamId(initial);
    setInstallFile(null);
    setInstallFileList([]);
    setInstallReplace(false);
    setDialogError(null);
    setInstalling(true);
  };

  const submitInstall = async () => {
    if (uploading) return;
    const tid = installTeamId;
    if (!tid || !installFile) {
      setDialogError('请选择插件压缩包（.zip / .tar.gz / .tgz）与归属团队');
      return;
    }
    const localErr = validateArchiveFile(installFile);
    if (localErr) {
      setDialogError(localErr);
      return;
    }
    setUploading(true);
    setDialogError(null);
    try {
      const outcome = await client.uploadPlugin(tid, installFile, { replace: installReplace });
      const mcpNum = outcome.mcpCount ?? 0;
      msg.success(
        `插件「${outcome.displayName || outcome.name}」${outcome.replaced ? '覆盖' : ''}安装成功：已安装 ${outcome.skillsCount} 个技能、${mcpNum} 个 MCP`,
      );
      try {
        localStorage.setItem(LAST_RESOURCE_TEAM_KEY, tid);
      } catch {
        // 存储不可用忽略
      }
      setInstalling(false);
      setInstallFile(null);
      setInstallFileList([]);
      setInstallReplace(false);
      // 上传后始终刷新列表（若当前页正看其他团队亦同步刷新一次）
      load();
    } catch (e: unknown) {
      // 后端 envelope.message 直透（同名冲突提示勾选覆盖安装、缺少 SKILL.md、Zip Slip、超限等）
      setDialogError(e instanceof Error ? e.message : '插件安装失败');
    } finally {
      setUploading(false);
    }
  };

  const toggleStatus = async (p: PluginDto) => {
    const tid = p.teamId || currentTeam?.id;
    if (!tid || togglingId) return;
    setTogglingId(p.id);
    try {
      const next = p.status !== 1;
      await client.setPluginStatus(tid, p.id, next);
      msg.success(`插件「${p.displayName || p.name}」已${next ? '启用' : '停用'}`);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '启停失败');
    } finally {
      setTogglingId(null);
    }
  };

  const confirmRemove = async () => {
    const target = removing;
    const tid = target?.teamId || currentTeam?.id;
    if (!tid || !target) return;
    setRemoving_(true);
    try {
      await client.deletePlugin(tid, target.id);
      msg.success(`插件「${target.displayName || target.name}」已卸载`);
      setRemoving(null);
      load();
    } catch (e: unknown) {
      msg.error(e instanceof Error ? e.message : '卸载失败');
    } finally {
      setRemoving_(false);
    }
  };

  const columns: ColumnsType<PluginDto> = [
    {
      title: '名称',
      dataIndex: 'displayName',
      key: 'name',
      minWidth: 200,
      render: (_, p) => (
        <span>
          <button
            type="button"
            onClick={() => setViewing(p)}
            className="cell-title underline-offset-2 hover:underline"
          >
            {p.displayName || p.name}
            <span className="ml-1.5 text-[11px] text-[var(--muted)] font-mono">{p.name}</span>
          </button>
          {p.version ? (
            <span className="ml-2 align-middle">
              <Tag>v{p.version}</Tag>
            </span>
          ) : null}
        </span>
      ),
    },
    {
      title: '来源',
      width: 130,
      key: 'source',
      render: (_, p) => <Tag>{SOURCE_LABELS[p.sourceFormat] ?? p.sourceFormat}</Tag>,
    },
    {
      title: '描述',
      key: 'desc',
      ellipsis: true,
      render: (_, p) => (
        <span className={p.description ? '' : 'text-[var(--muted)]'}>{p.description || '—'}</span>
      ),
    },
    ...(multiTeam
      ? [
          {
            title: '所属团队',
            key: 'team',
            render: (_, p) => <span className="text-xs">{teamNameOf(p.teamId)}</span>,
          } as ColumnsType<PluginDto>[number],
        ]
      : []),
    ...(multiTenant
      ? [
          {
            title: '租户',
            key: 'tenant',
            render: (_, p) => <span className="text-xs">{tenantNameOf(p.teamId)}</span>,
          } as ColumnsType<PluginDto>[number],
        ]
      : []),
    {
      title: '状态',
      width: 80,
      align: 'center',
      key: 'status',
      render: (_, p) => (p.status === 1 ? <Tag color="success">启用</Tag> : <Tag>停用</Tag>),
    },
    {
      title: '安装时间',
      width: 150,
      key: 'installedAt',
      render: (_, p) => (
        <span className="text-xs text-[var(--muted)]">{formatTime(p.installedAt)}</span>
      ),
    },
    {
      title: '操作',
      width: 150,
      align: 'center',
      key: 'actions',
      render: (_, p) =>
        canManage ? (
          <div className="flex items-center justify-center gap-1">
            <Button type="link" size="small" onClick={() => setViewing(p)}>
              详情
            </Button>
            <Button
              type="link"
              size="small"
              loading={togglingId === p.id}
              onClick={() => void toggleStatus(p)}
            >
              {p.status === 1 ? '停用' : '启用'}
            </Button>
            <Button type="link" danger size="small" onClick={() => setRemoving(p)}>
              卸载
            </Button>
          </div>
        ) : null,
    },
  ];

  return (
    <div className="flex h-full flex-col">
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>插件管理</h2>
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
              keywordPlaceholder="搜索显示名、名称或描述…"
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
                  aria-label="按来源筛选"
                  className="min-w-36"
                  virtual={false}
                  allowClear
                  value={sourceFilter || undefined}
                  onChange={(v) => {
                    setSourceFilter(v ?? '');
                    pager.reset();
                  }}
                  placeholder="来源"
                  options={Object.entries(SOURCE_LABELS).map(([value, label]) => ({
                    value,
                    label,
                  }))}
                />
              }
              resultCount={filtered.length}
            />
          }
          right={
            <RequirePerm code="skill:manage" scope="team">
              <Button type="primary" onClick={openInstall}>
                安装插件
              </Button>
            </RequirePerm>
          }
        />
        <div data-testid="data-table" className="flex-1 overflow-auto">
          <Table
            size="middle"
            columns={columns}
            dataSource={hasTeams ? (plugins === null ? undefined : pager.pageRows) : []}
            rowKey="id"
            loading={hasTeams ? plugins === null : false}
            pagination={false}
            locale={{
              emptyText: (
                <EmptyState
                  icon="file-text"
                  variant={keyword || sourceFilter ? 'no-match' : 'no-data'}
                  title={
                    keyword || sourceFilter
                      ? '没有匹配的插件'
                      : hasTeams
                        ? '暂无插件'
                        : '暂无可访问的团队'
                  }
                  hint={
                    keyword || sourceFilter
                      ? '换个关键词或调整筛选条件试试'
                      : hasTeams
                        ? '点击「安装插件」上传压缩包（.zip / .tar.gz / .tgz ≤50MB，支持多格式 manifest 与根级 SKILL.md）'
                        : '插件按所属团队聚合展示，加入团队后即可在此管理'
                  }
                  action={
                    !keyword && hasTeams ? (
                      <RequirePerm code="skill:manage" scope="team">
                        <Button type="primary" onClick={openInstall}>
                          安装插件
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

      {/* 安装弹窗：点击/拖拽上传 zip/tar.gz/tgz + 显式选团队（单团队默认预填）+ replace 覆盖 */}
      <Modal
        open={installing}
        title="上传插件压缩包"
        okText="上传"
        cancelText="取消"
        destroyOnHidden
        onCancel={() => {
          if (uploading) return;
          setInstalling(false);
          setDialogError(null);
        }}
        footer={
          <div className="flex justify-end gap-2">
            <Button
              disabled={uploading}
              onClick={() => {
                setInstalling(false);
                setDialogError(null);
              }}
            >
              取消
            </Button>
            <Button
              type="primary"
              loading={uploading}
              disabled={!installFile || !installTeamId}
              onClick={() => void submitInstall()}
            >
              上传
            </Button>
          </div>
        }
      >
        {dialogError ? (
          <Alert type="error" showIcon message={dialogError} className="!mb-3" />
        ) : null}
        <div className="mb-3 text-xs text-[var(--muted)]">
          支持 .zip / .tar.gz / .tgz（≤50MB）；自动识别 plugin.json（Agent Plugins / Claude Code /
          Codex / Cursor / CodeBuddy）或根级 SKILL.md，插件内技能与 MCP
          将真实安装到所选团队（外部命令型 stdio MCP 需 mcp:manage 权限）。
        </div>
        <Upload.Dragger
          accept={ARCHIVE_ACCEPT}
          maxCount={1}
          fileList={installFileList}
          beforeUpload={(file) => {
            const raw = file as unknown as File;
            const err = validateArchiveFile(raw);
            if (err) {
              setDialogError(err);
              setInstallFile(null);
              setInstallFileList([]);
              return Upload.LIST_IGNORE;
            }
            setDialogError(null);
            setInstallFile(raw);
            setInstallFileList([
              { uid: file.uid, name: file.name, size: file.size, originFileObj: file },
            ]);
            return false;
          }}
          onRemove={() => {
            setInstallFile(null);
            setInstallFileList([]);
          }}
          customRequest={() => undefined}
        >
          <p className="ant-upload-text">点击选择或拖拽插件压缩包到此处</p>
          <p className="ant-upload-hint text-xs">
            支持 .zip、.tar.gz、.tgz（不支持 .tar.xz，单包 ≤50MB）
          </p>
        </Upload.Dragger>
        <div className="mt-3">
          <Checkbox checked={installReplace} onChange={(e) => setInstallReplace(e.target.checked)}>
            覆盖安装同名插件（replace=true，同步替换其技能）
          </Checkbox>
        </div>
        <div className="mt-3 flex items-center gap-2">
          <span className="text-xs text-[var(--muted)]">所属团队</span>
          <Select
            aria-label="所属团队"
            className="min-w-52"
            virtual={false}
            value={installTeamId}
            onChange={(v: string) => {
              setInstallTeamId(v);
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
      </Modal>

      {/* 详情查看弹窗（V1 元数据；技能/MCP 名单待后端 detail 扩展批） */}
      <Modal
        open={viewing != null}
        title={`插件详情 — ${viewing?.displayName || viewing?.name || ''}`}
        destroyOnHidden
        footer={<Button onClick={() => setViewing(null)}>关闭</Button>}
        onCancel={() => setViewing(null)}
      >
        {viewing ? (
          <div className="flex flex-col gap-2 text-sm">
            <div>
              <span className="text-[var(--muted)]">名称：</span>
              <span className="font-mono">{viewing.name}</span>
              {viewing.version ? <Tag className="ml-2">v{viewing.version}</Tag> : null}
            </div>
            <div>
              <span className="text-[var(--muted)]">来源：</span>
              {SOURCE_LABELS[viewing.sourceFormat] ?? viewing.sourceFormat}
            </div>
            <div>
              <span className="text-[var(--muted)]">状态：</span>
              {viewing.status === 1 ? <Tag color="success">启用</Tag> : <Tag>停用</Tag>}
            </div>
            <div>
              <span className="text-[var(--muted)]">描述：</span>
              {viewing.description || '—'}
            </div>
            <div>
              <span className="text-[var(--muted)]">装入技能 / MCP：</span>
              {viewing.skillsCount ?? 0} 个技能、{viewing.mcpCount ?? 0} 个 MCP
            </div>
            <div className="break-all">
              <span className="text-[var(--muted)]">manifest 摘要：</span>
              <span className="font-mono text-xs">{viewing.manifestDigest || '—'}</span>
            </div>
            <div>
              <span className="text-[var(--muted)]">安装时间：</span>
              {formatTime(viewing.installedAt)}
            </div>
          </div>
        ) : null}
      </Modal>

      {/* 危险操作确认（卸载：目录+元数据一并删除） */}
      <Modal
        open={removing != null}
        title="确认卸载"
        destroyOnHidden
        onCancel={() => setRemoving(null)}
        footer={
          <>
            <Button onClick={() => setRemoving(null)}>取消</Button>
            <Button
              danger
              type="primary"
              loading={removingBusy}
              onClick={() => void confirmRemove()}
            >
              确认卸载
            </Button>
          </>
        }
      >
        <p>
          确定卸载插件「{removing?.displayName || removing?.name}」？将硬删其携带技能、归属 MCP
          与存储目录，不可恢复。
        </p>
      </Modal>
    </div>
  );
}
