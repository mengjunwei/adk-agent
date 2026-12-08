import { useRef, useState } from 'react';
import { useApi } from '@/api/context';
import type { SessionDto } from '@/api/types';

/**
 * 会话标题（header 中央）：默认纯展示；点击进入内联编辑（参照实现
 * header-center 可点击改名形态——PenLine 图标 hover 显现 + tooltip）。
 * Enter/blur 提交、Esc 取消；PATCH /api/sessions/{id}（SessionPatch 只带
 * title——model_id/settings 传 null 走 serde Option None 语义不动原值），
 * 成功后以回包 title 回显；空白/未变不发起请求；会话切换复位本地覆盖。
 */
export function SessionTitle(props: { sessionId: string; title: string | null }) {
  const client = useApi();
  const fallback = `会话 ${props.sessionId.slice(0, 8)}`;
  // 本地覆盖（PATCH 成功回显——hook 内 session state 不经 reload 即时反映新名）。
  // 键控判别自动失效（useSession 装载结果同款模式，无 effect 同步 setState）：
  // override 携带 {sid, baseTitle} 键——会话切换（sid 失配）或重装载（props.title
  // 变化与 baseTitle 失配，回放结果为准）时回落 props.title/fallback
  const [override, setOverride] = useState<{
    sid: string;
    baseTitle: string | null;
    name: string;
  } | null>(null);
  const display =
    override && override.sid === props.sessionId && override.baseTitle === props.title
      ? override.name
      : props.title && props.title.length > 0
        ? props.title
        : fallback;
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const startEdit = () => {
    setDraft(display === fallback ? '' : display);
    setEditing(true);
  };
  const commit = () => {
    if (!editing) return;
    setEditing(false);
    const trimmed = draft.trim().slice(0, 256);
    if (!trimmed || trimmed === display) return;
    void client
      .httpFetch<SessionDto>(`/api/sessions/${props.sessionId}`, {
        method: 'PATCH',
        json: { title: trimmed, modelId: null, settings: null },
      })
      .then((dto) =>
        setOverride({ sid: props.sessionId, baseTitle: props.title, name: dto.title ?? trimmed }),
      )
      .catch(() => {
        // 改名失败静默：回显不变（服务端标题为准，重进会话即恢复）
      });
  };
  if (editing) {
    return (
      <input
        ref={inputRef}
        className="min-w-0 max-w-[420px] flex-1 rounded-[var(--radius-sm)] border border-[var(--accent)] bg-[var(--tool-inset-bg)] px-2 py-0.5 text-center text-[13px] font-medium text-[var(--text)] outline-none"
        data-testid="session-title-input"
        value={draft}
        maxLength={256}
        autoFocus
        onFocus={(e) => e.currentTarget.select()}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'Escape') setEditing(false);
        }}
      />
    );
  }
  return (
    <button
      type="button"
      className="group/title mx-auto flex min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-[var(--radius-sm)] px-2 py-0.5 text-[13px] font-medium text-[var(--text)] transition-colors hover:bg-[var(--tool-head-hover)]"
      title="点击修改会话名"
      data-testid="session-title"
      onClick={startEdit}
    >
      <span className="truncate">{display}</span>
      {/* PenLine 编辑图标（参照 title-edit-icon：默认隐藏，hover 显现） */}
      <svg
        className="h-3 w-3 shrink-0 text-[var(--muted)] opacity-0 transition-opacity group-hover/title:opacity-100"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <path d="M12 20h9" />
        <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" />
      </svg>
    </button>
  );
}
