import type { ArtifactItem } from '@/state/chat';

/**
 * 产物卡（审计 P2）：artifact_created 事件的流式呈现——图标 + 文件名（objectKey
 * 末段派生：uploads/{tenant}/{user}/name 形态的安全化产物名）+ 摘要短哈希 +
 * 「产物已生成」语义行。参照 ArtifactCard 形态（图标 + 文件名 + meta + 操作钮），
 * 下载/在线打开钮待后端 objectKey 读取端点（现 /api/files/{id} 是 UUID 归址，
 * 与存储 key 不同空间）接入后补——登记后端联动排期。
 */
export function ArtifactCard(props: { item: ArtifactItem }) {
  const { item } = props;
  const filename = item.objectKey.split('/').filter(Boolean).pop() || item.objectKey;
  const shortDigest = item.digest.slice(0, 12);
  return (
    <div
      className="my-1.5 flex max-w-[88%] items-center gap-2.5 rounded-[var(--radius)] border border-[var(--border)] border-l-[3px] border-l-[var(--accent)] bg-[var(--tool-bg)] px-3.5 py-2 text-sm [box-shadow:var(--shadow-sm),var(--edge-hi)]"
      data-testid="artifact-card"
    >
      {/* 产物图标（淡 accent 底——盒装文件语义） */}
      <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md bg-[var(--accent-dim)] text-[var(--accent)]">
        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M21 8v13H3V8" />
          <path d="M1 3h22v5H1z" />
          <path d="M10 12h4" />
        </svg>
      </span>
      <div className="min-w-0 flex-1">
        <div className="truncate text-xs font-bold text-[var(--text-h)]" title={item.objectKey}>
          {filename}
        </div>
        <div className="text-[11px] text-[var(--muted)]" title={`摘要 ${item.digest}`}>
          产物已生成 · 摘要 {shortDigest}…
        </div>
      </div>
    </div>
  );
}
