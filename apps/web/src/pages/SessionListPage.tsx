import { useCallback, useEffect, useState } from 'react';
import { Link, useNavigate } from 'react-router';
import { useApi } from '@/api/context';
import type { Page, SessionDto } from '@/api/types';

const PAGE_SIZE = 20;

function formatWhen(iso: string): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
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
    <div className="min-h-screen bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-6 py-3">
        <h1 className="text-lg font-semibold">会话</h1>
        <Link to="/account" className="text-sm text-brand-700">
          个人设置
        </Link>
      </header>
      <main className="mx-auto max-w-3xl p-6">
        <button
          className="mb-4 rounded-md bg-brand-500 px-4 py-2 text-white"
          onClick={() => void createSession()}
        >
          新建会话
        </button>
        {loadError ? <p className="mb-4 text-sm text-red-600">{loadError}</p> : null}
        {page && page.items.length === 0 ? (
          <p className="rounded-lg border border-dashed border-slate-300 p-8 text-center text-sm text-slate-500">
            还没有会话，点击“新建会话”开始
          </p>
        ) : null}
        <ul className="divide-y divide-slate-200 rounded-lg border border-slate-200 bg-surface">
          {(page?.items ?? []).map((s) => (
            <li key={s.id}>
              <Link
                to={`/sessions/${s.id}`}
                className="flex items-center justify-between px-4 py-3 hover:bg-brand-50"
              >
                <span className="truncate">{s.title.length > 0 ? s.title : '未命名会话'}</span>
                <time className="ml-4 shrink-0 text-xs text-slate-500">
                  {formatWhen(s.lastActiveAt)}
                </time>
              </Link>
            </li>
          ))}
        </ul>
        {page?.nextCursor != null ? (
          <button
            className="mt-4 w-full rounded-md border border-slate-300 py-2 text-sm"
            onClick={() => setCursor(page.nextCursor ?? '')}
          >
            下一页
          </button>
        ) : null}
      </main>
    </div>
  );
}
