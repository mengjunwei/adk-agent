import { useCallback, useEffect, useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { Page, SessionDto } from '@/api/types';

const PAGE_SIZE = 20;

/** 时间格式（对齐参考实现 fmtTime：YYYY-MM-DD HH:mm，mono 表达） */
function formatWhen(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '--';
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 会话空态图标（MessageSquare 线性 SVG，30px stroke 1.5） */
function MessageSquareIcon() {
  return (
    <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
    </svg>
  );
}

/** 新建 / 搜索图标（线性 SVG，无新依赖） */
function PlusIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M5 12h14" />
      <path d="M12 5v14" />
    </svg>
  );
}

export function SessionListPage() {
  const client = useApi();
  const navigate = useNavigate();
  const [page, setPage] = useState<Page<SessionDto> | null>(null);
  // 游标为 string（phase4 定稿 Option<String>）：首页空串，翻页透传上页 nextCursor
  const [cursor, setCursor] = useState('');
  const [loadError, setLoadError] = useState<string | null>(null);

  const load = useCallback(
    (nextCursor: string) => {
      void client
        // 后端游标参数名为 before（routes/sessions.rs ListQuery），值为 RFC3339 时间串：
        // 必须 encodeURIComponent——未编码的 '+' 会被 query 解码为空格致解析失败静默拉第一页
        .httpFetch<Page<SessionDto>>(
          `/api/sessions?before=${encodeURIComponent(nextCursor)}&limit=${PAGE_SIZE}`,
        )
        .then((data) => {
          // 清错误放在异步回调内：effect 体内同步 setState 会触发 react-hooks/set-state-in-effect
          setLoadError(null);
          setPage(data);
        })
        .catch(() => setLoadError('会话列表加载失败，请刷新重试'));
    },
    [client],
  );

  useEffect(() => {
    load(cursor);
  }, [load, cursor]);

  const createSession = async () => {
    try {
      const created = await client.httpFetch<SessionDto>('/api/sessions', {
        json: { source: 1 },
      });
      navigate(`/sessions/${created.id}`);
    } catch {
      setLoadError('新建会话失败，请稍后重试');
    }
  };

  return (
    <div className="flex min-h-screen flex-col">
      {/* 页面顶栏（main-header 语言：方块刻度 + 发丝线 + 玻璃底） */}
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>会话</h2>
        </div>
        <div className="header-right">
          <Link to="/account" className="header-link">
            个人设置
          </Link>
        </div>
      </header>

      {/* 内容区（page-content bare-mode：padding 20px 24px） */}
      <main className="flex-1 px-6 py-5">
        {/* 工具栏：左侧标题计数区，右侧主操作（btn-primary-action 位） */}
        <div className="page-toolbar">
          <div className="page-toolbar-left">
            {page ? (
              <span className="micro-label">
                会话 · {page.items.length}
                {page.nextCursor != null ? '+' : ''}
              </span>
            ) : null}
          </div>
          <div className="page-toolbar-right">
            <button type="button" className="btn-primary" onClick={() => void createSession()}>
              <PlusIcon /> 新建会话
            </button>
          </div>
        </div>

        {loadError ? (
          <div className="mb-3.5 rounded-[var(--radius-sm)] bg-[var(--error-dim)] px-3.5 py-2 text-sm text-[var(--error)]">
            {loadError}
          </div>
        ) : null}

        {/* 列表容器（data-list-wrapper 语言：card 底 + 发丝边 + 车削阴影） */}
        {page && page.items.length === 0 ? (
          <div className="data-list-wrapper">
            <div className="app-empty">
              <div className="app-empty-icon">
                <MessageSquareIcon />
              </div>
              <div className="app-empty-title">暂无会话</div>
              <div className="app-empty-hint">点击「新建会话」开始对话</div>
            </div>
          </div>
        ) : (
          <div className="data-list-wrapper">
            {(page?.items ?? []).map((s) => (
              <Link key={s.id} to={`/sessions/${s.id}`} className="list-row">
                <span className="cell-title">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                <time className="cell-muted" dateTime={s.lastActiveAt}>
                  {formatWhen(s.lastActiveAt)}
                </time>
              </Link>
            ))}
          </div>
        )}

        {/* 加载更多（游标分页：还有下一页时展示，朴素钮居中） */}
        {page?.nextCursor != null ? (
          <div className="mt-3.5 flex justify-center">
            <button
              type="button"
              className="btn-plain"
              onClick={() => setCursor(page.nextCursor ?? '')}
            >
              加载更多
            </button>
          </div>
        ) : null}
      </main>
    </div>
  );
}
