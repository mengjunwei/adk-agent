// 定时任务页测试：列表渲染 / spec 三态摘要 / upsert 新建+编辑回填 / 暂停恢复 /
// 删除确认 / 门控。
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SchedulesPage } from '@/pages/tenant/SchedulesPage';
import {
  clickWhenReady,
  makeMeFixture,
  makeMultiTeamMe,
  makeMultiTenantMe,
  renderPage,
  resetMe,
  setupMe,
} from '@/test/tenantTeamTestHarness';
import { tokenStore } from '@/auth/tokenStore';

const PARAMS = { path: '/tenants/:tenantId/schedules', route: '/tenants/t-1/schedules' };

const ROWS = [
  {
    id: 'sched-1',
    spec: { kind: 'cron', expr: '0 9 * * 1-5', timezone: 'Asia/Shanghai' },
    missedPolicy: 'skip',
    paused: false,
    nextFireAt: '2026-12-17T01:00:00Z',
    revision: 2,
    targetSession: 'sess-abc',
    text: '早报触发',
  },
  {
    id: 'sched-2',
    spec: { kind: 'every', period_secs: 300 },
    missedPolicy: { catch_up: 3 },
    paused: true,
    nextFireAt: null,
    revision: 1,
    targetSession: 'sess-def',
    text: '轮询任务',
  },
];

beforeEach(() => {
  resetMe();
});

afterEach(() => {
  tokenStore.clear();
});

describe('SchedulesPage（三缺页 UI · 定时任务）', () => {
  it('渲染列表：spec 摘要/状态 Tag/目标会话/下次触发/修订', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'scheduler:manage'] }));
    const listSchedules = vi.fn().mockResolvedValue(ROWS);
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules } });
    await waitFor(() => expect(screen.getByText('cron：0 9 * * 1-5（Asia/Shanghai）')).toBeInTheDocument());
    expect(screen.getByText('间隔：每 300 秒')).toBeInTheDocument();
    expect(screen.getByText('运行中')).toBeInTheDocument();
    expect(screen.getByText('已暂停')).toBeInTheDocument();
    expect(screen.getByText('sess-abc')).toBeInTheDocument();
    expect(screen.getByText('早报触发')).toBeInTheDocument();
    expect(listSchedules).toHaveBeenCalledWith('t-1');
  });

  it('新建（cron）：提交 upsertSchedule 三态 spec 与 missedPolicy（无 id）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'scheduler:manage'] }));
    const upsertSchedule = vi.fn().mockResolvedValue(undefined);
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules: vi.fn().mockResolvedValue(ROWS), upsertSchedule } });
    await waitFor(() => expect(screen.getAllByRole('button', { name: '新建定时任务' }).length).toBeGreaterThan(0));
    await userEvent.click(screen.getAllByRole('button', { name: '新建定时任务' })[0]!);
    await waitFor(() => expect(screen.getByLabelText('Cron 表达式')).toBeInTheDocument());
    await userEvent.type(screen.getByLabelText('Cron 表达式'), '30 8 * * *');
    await userEvent.type(screen.getByLabelText('目标会话 ID'), 'sess-new');
    await userEvent.type(screen.getByLabelText('注入文本'), '日报触发');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    await waitFor(() =>
      expect(upsertSchedule).toHaveBeenCalledWith('t-1', {
        id: undefined,
        spec: { kind: 'cron', expr: '30 8 * * *', timezone: undefined },
        targetSessionId: 'sess-new',
        text: '日报触发',
        missedPolicy: 'skip',
        paused: false,
      }),
    );
    expect(await screen.findAllByText(/已创建/)).not.toHaveLength(0);
  });

  it('编辑（every）：行数据回填表单，保存 upsert 带原 id', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'scheduler:manage'] }));
    const upsertSchedule = vi.fn().mockResolvedValue(undefined);
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules: vi.fn().mockResolvedValue(ROWS), upsertSchedule } });
    await waitFor(() => expect(screen.getByRole('button', { name: '编辑 sched-2' })).toBeInTheDocument());
    // 偶发家族收口（遮罩时序）：Table loading 退场比行钮入 DOM 晚一帧（antd Spin 的 spinning 反相
    // 只落 effect，该帧 `.ant-spin-blur` = pointer-events:none 拒点）——按行钮祖先链等可点再点
    await clickWhenReady(() => screen.getByRole('button', { name: '编辑 sched-2' }));
    // 回填：every 间隔 300 / 目标会话 sess-def / 追赶限次 3
    await waitFor(() => expect(screen.getByLabelText('间隔（秒）')).toBeInTheDocument());
    expect((screen.getByLabelText('间隔（秒）') as HTMLInputElement).value).toBe('300');
    expect((screen.getByLabelText('目标会话 ID') as HTMLInputElement).value).toBe('sess-def');
    expect((screen.getByLabelText('注入文本') as HTMLInputElement).value).toBe('轮询任务');
    // 弹窗「保存」钮同样等非 loading（submitting）再点，防 innerLoading 未撤吞点击
    await clickWhenReady(() => screen.getByRole('button', { name: '保存' }));
    await waitFor(() =>
      expect(upsertSchedule).toHaveBeenCalledWith(
        't-1',
        expect.objectContaining({ id: 'sched-2', spec: { kind: 'every', period_secs: 300 }, missedPolicy: { catch_up: 3 } }),
      ),
    );
    expect(await screen.findAllByText(/已更新/)).not.toHaveLength(0);
  });

  it('暂停/恢复：行钮调 setSchedulePaused 传反相 paused', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'scheduler:manage'] }));
    const setSchedulePaused = vi.fn().mockResolvedValue(undefined);
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules: vi.fn().mockResolvedValue(ROWS), setSchedulePaused } });
    // 偶发家族收编（第 9 点位补漏）：等 Table loading 遮罩退场（ant-spin-blur 期 pointer-events:none 拒点）
    await waitFor(() => expect(document.querySelector('.ant-spin-blur')).toBeNull());
    await waitFor(() => expect(screen.getByRole('button', { name: '暂停' })).toBeInTheDocument());
    await userEvent.click(screen.getByRole('button', { name: '暂停' }));
    await waitFor(() => expect(setSchedulePaused).toHaveBeenCalledWith('t-1', 'sched-1', true));
    expect(await screen.findAllByText(/已暂停/)).not.toHaveLength(0);
  });

  it('删除：确认弹窗后调 deleteSchedule', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams', 'scheduler:manage'] }));
    const deleteSchedule = vi.fn().mockResolvedValue(undefined);
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules: vi.fn().mockResolvedValue(ROWS), deleteSchedule } });
    await waitFor(() => expect(screen.getByRole('button', { name: '删除 sched-1' })).toBeInTheDocument());
    // 偶发家族收口（遮罩时序）：同上，等行钮可点再点（Table loading 遮罩退场晚一帧）
    await clickWhenReady(() => screen.getByRole('button', { name: '删除 sched-1' }));
    await waitFor(() => expect(screen.getByRole('button', { name: '确认删除' })).toBeEnabled());
    await userEvent.click(screen.getByRole('button', { name: '确认删除' }));
    await waitFor(() => expect(deleteSchedule).toHaveBeenCalledWith('t-1', 'sched-1'));
    expect(await screen.findAllByText(/已删除/)).not.toHaveLength(0);
  });

  it('无 scheduler:manage：新建/行操作不渲染（列表照常）', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['menu:teams'] }));
    renderPage(<SchedulesPage />, { ...PARAMS, client: { listSchedules: vi.fn().mockResolvedValue(ROWS) } });
    await waitFor(() => expect(screen.getByText('早报触发')).toBeInTheDocument());
    expect(screen.queryByText('新建定时任务')).toBeNull();
    expect(screen.queryByRole('button', { name: '暂停' })).toBeNull();
    expect(screen.queryByRole('button', { name: '编辑 sched-1' })).toBeNull();
  });
});
describe('SchedulesPage 归属列三档（E 件归属标注①）', () => {
  beforeEach(() => {
    resetMe();
  });

  afterEach(() => {
    tokenStore.clear();
  });

  const row = (id: string, teamId: string | null) => ({
    id,
    spec: { kind: 'cron', expr: '0 0 * * *', timezone: 'Asia/Shanghai' },
    missedPolicy: 'skip',
    paused: false,
    nextFireAt: null,
    revision: 1,
    targetSession: 'sess-1',
    teamId,
    text: '例行注入',
  });

  const clientOf = (rows: ReturnType<typeof row>[]) => ({ listSchedules: vi.fn().mockResolvedValue(rows) });

  it('档① 多租户+多团队：团队列+租户列都在，行内 teamId join 取名', async () => {
    await setupMe(makeMultiTenantMe());
    renderPage(<SchedulesPage />, { ...PARAMS, client: clientOf([row('s-1', 'tm-1'), row('s-2', 'tm-2')]) });
    await waitFor(() => expect(screen.getByText('s-1')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '租户' })).toBeInTheDocument();
    expect(screen.getByText('团队一')).toBeInTheDocument();
    expect(screen.getByText('租户二')).toBeInTheDocument();
  });

  it('档② 单租户+多团队：仅团队列（租户列隐）', async () => {
    await setupMe(makeMultiTeamMe());
    renderPage(<SchedulesPage />, { ...PARAMS, client: clientOf([row('s-1', 'tm-1'), row('s-2', 'tm-2')]) });
    await waitFor(() => expect(screen.getByText('s-1')).toBeInTheDocument());
    expect(screen.getByRole('columnheader', { name: '团队' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
    expect(screen.getByText('团队二')).toBeInTheDocument();
  });

  it('档③ 单租户+单团队：双列都隐', async () => {
    await setupMe(makeMeFixture({ tenantPerms: ['scheduler:manage'] }));
    renderPage(<SchedulesPage />, { ...PARAMS, client: clientOf([row('s-1', 'tm-1')]) });
    await waitFor(() => expect(screen.getByText('s-1')).toBeInTheDocument());
    expect(screen.queryByRole('columnheader', { name: '团队' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: '租户' })).not.toBeInTheDocument();
  });

  it('幽灵行 teamId null：不误显团队/租户名（join fallback —）', async () => {
    await setupMe(makeMultiTenantMe());
    renderPage(<SchedulesPage />, { ...PARAMS, client: clientOf([row('s-ghost', null)]) });
    await waitFor(() => expect(screen.getByText('s-ghost')).toBeInTheDocument());
    expect(screen.queryByText('团队一')).not.toBeInTheDocument();
    expect(screen.queryByText('租户二')).not.toBeInTheDocument();
  });
});
