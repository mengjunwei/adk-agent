// 会话附件抽屉（item 316 G7 F-4 / addendum §2.2）：ChatPage 顶栏「附件」按钮打开
// antd Drawer（宽 420，placement=right，destroyOnHidden）——不占 ?child= 分屏槽位。
// 数据面 = GET /api/sessions/{id}/attachments（S2：绑定行 ∪ 会话内标记行/锚候选 ∩
// 可读，G6 单源判定）；列表复用 AttachmentCard 的 list 形态（图标卡 + 归属 Tag +
// 来源会话 + 下载）。
// 刷新：每次打开首拉（destroyOnHidden 卸载面板、重挂即重拉）；抽屉开启期间
// refreshSeq（父级在 artifact_created / run_finished 时递增）变化 → 重拉第一页。
import { useEffect, useRef, useState } from 'react';
import { Alert, Button, Drawer, Select } from 'antd';
import { useApi } from '@/api/context';
import type { AttachmentDto } from '@/api/types';
import { useMe } from '@/auth/meStore';
import { AttachmentCard } from '@/components/AttachmentCard';
import { EmptyState } from '@/components/EmptyState';
import { isCollabAttachment, KIND_FILTER_OPTIONS } from '@/utils/attachmentView';

const PAGE_SIZE = 40;

function PanelSkeleton() {
  return (
    <div data-testid="chat-attachments-loading" className="flex flex-col gap-2">
      {Array.from({ length: 4 }).map((_, i) => (
        <div
          key={i}
          className="h-[68px] animate-pulse rounded-[var(--radius)] border border-[var(--border)] bg-[var(--tool-bg)]"
        />
      ))}
    </div>
  );
}

function SessionAttachmentsPanel(props: { sessionId: string; refreshSeq: number }) {
  const { sessionId, refreshSeq } = props;
  const client = useApi();
  const { me } = useMe();
  const [kind, setKind] = useState<number | undefined>(undefined);
  const [items, setItems] = useState<AttachmentDto[] | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);
  const seqRef = useRef(0);

  // 首拉 / 类型筛选变更 / refreshSeq 递增（artifact_created、run_finished）→ 重拉第一页
  useEffect(() => {
    let alive = true;
    const seq = ++seqRef.current;
    void client
      .listSessionAttachments(sessionId, {
        ...(kind !== undefined ? { kind } : {}),
        limit: PAGE_SIZE,
      })
      .then(
        (pg) => {
          if (!alive || seq !== seqRef.current) return;
          setItems(pg.items ?? []);
          setNextCursor(pg.nextCursor ?? null);
          setError(null);
          setLoadMoreError(null);
        },
        (e: unknown) => {
          if (!alive || seq !== seqRef.current) return;
          setError(e instanceof Error ? e.message : '会话附件加载失败');
          setItems([]);
          setNextCursor(null);
        },
      );
    return () => {
      alive = false;
    };
  }, [client, sessionId, kind, refreshSeq, reloadTick]);

  const loadMore = async () => {
    if (!nextCursor || loadingMore) return;
    setLoadingMore(true);
    const seq = seqRef.current;
    try {
      const pg = await client.listSessionAttachments(sessionId, {
        ...(kind !== undefined ? { kind } : {}),
        ...(nextCursor ? { before: nextCursor } : {}),
        limit: PAGE_SIZE,
      });
      if (seq !== seqRef.current) return;
      setItems((prev) => {
        const seen = new Set((prev ?? []).map((a) => a.id));
        return [...(prev ?? []), ...(pg.items ?? []).filter((a) => !seen.has(a.id))];
      });
      setNextCursor(pg.nextCursor ?? null);
      setLoadMoreError(null);
    } catch (e: unknown) {
      if (seq === seqRef.current) {
        setLoadMoreError(e instanceof Error ? e.message : '加载更多失败');
      }
    } finally {
      setLoadingMore(false);
    }
  };

  const retry = () => {
    setItems(null);
    setError(null);
    setLoadMoreError(null);
    setNextCursor(null);
    setReloadTick((v) => v + 1);
  };

  const meUserId = me?.user.id ?? null;

  return (
    <div data-testid="chat-attachments-drawer" className="flex h-full min-h-0 flex-col gap-3">
      <div className="flex items-center gap-2">
        <Select
          aria-label="按类型筛选"
          className="w-36"
          virtual={false}
          allowClear
          value={kind}
          onChange={(v) => {
            setKind(v === undefined || v === null ? undefined : Number(v));
            setItems(null);
            setNextCursor(null);
            setError(null);
            setLoadMoreError(null);
          }}
          placeholder="全部类型"
          options={KIND_FILTER_OPTIONS}
        />
        <span className="text-xs text-[var(--muted)]" data-testid="chat-attachments-count">
          已加载 {items?.length ?? 0} 项
        </span>
      </div>

      <div className="min-h-0 flex-1 overflow-auto">
        {error ? (
          <Alert
            type="error"
            showIcon
            message={error}
            data-testid="chat-attachments-error"
            action={
              <Button size="small" onClick={retry} data-testid="chat-attachments-retry">
                重试
              </Button>
            }
          />
        ) : items === null ? (
          <PanelSkeleton />
        ) : items.length === 0 ? (
          <div data-testid="chat-attachments-empty">
            {kind !== undefined ? (
              <EmptyState
                variant="no-match"
                icon="search"
                title="没有匹配的附件"
                hint="换个类型筛选条件试试"
              />
            ) : (
              <EmptyState
                icon="inbox"
                title="本会话还没有附件或产物"
                hint="在会话里上传文件或让模型生成产物后，会出现在这里"
              />
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-2">
            {items.map((att) => (
              <AttachmentCard
                key={att.id}
                att={att}
                view="list"
                collab={isCollabAttachment(att, meUserId)}
              />
            ))}
          </div>
        )}
      </div>

      {items !== null && items.length > 0 ? (
        <div className="flex flex-col items-center gap-2">
          {loadMoreError ? (
            <Alert
              type="error"
              showIcon
              message={loadMoreError}
              data-testid="chat-attachments-load-more-error"
            />
          ) : null}
          {nextCursor ? (
            <Button
              onClick={() => void loadMore()}
              loading={loadingMore}
              data-testid="chat-attachments-load-more"
            >
              加载更多
            </Button>
          ) : (
            <span className="text-xs text-[var(--muted)]" data-testid="chat-attachments-all-loaded">
              已显示全部
            </span>
          )}
        </div>
      ) : null}
    </div>
  );
}

export function SessionAttachmentsDrawer(props: {
  open: boolean;
  sessionId: string;
  /** 父级在 artifact_created / run_finished 时递增；变化时若抽屉开启则重拉 */
  refreshSeq: number;
  onClose(): void;
}) {
  return (
    <Drawer
      open={props.open}
      placement="right"
      width={420}
      title="会话附件"
      destroyOnHidden
      onClose={props.onClose}
    >
      <SessionAttachmentsPanel sessionId={props.sessionId} refreshSeq={props.refreshSeq} />
    </Drawer>
  );
}
