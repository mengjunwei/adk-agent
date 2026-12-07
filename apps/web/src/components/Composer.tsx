import { useRef, useState } from 'react';
import type { UploadAck } from '@/api/types';
import type { MessageAttachment } from '@/state/chat';
import { formatSize } from '@/utils/attachments';

export interface ComposerProps {
  running: boolean;
  disabled?: boolean;
  /** 发送：attachments 为已上传附件元数据（无附件时以单参调用，兼容纯文本形态） */
  onSend(text: string, attachments?: MessageAttachment[]): void;
  onSteer(text: string): void;
  onCancel(): void;
  /** 附件上传通道（ChatPage 注入 client.upload）；缺省时附件按钮隐藏 */
  upload?: (file: File) => Promise<UploadAck>;
}

/** 附件草稿（chips 数据源）：ack=null 为上传在途，failed=true 为上传失败
 * （失败项不阻塞发送，仅成功项随 run 请求携带）。previewUrl 为图片本地预览
 * objectURL——发送后由 optimistic 气泡续用（不 revoke），移除未发送的 chip 才回收。 */
interface DraftAttachment {
  key: number;
  file: File;
  ack: UploadAck | null;
  failed: boolean;
  previewUrl?: string;
}

export function Composer(props: ComposerProps) {
  const [text, setText] = useState('');
  const [drafts, setDrafts] = useState<DraftAttachment[]>([]);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  // 草稿键序列（ref 持有——组件重渲染不得重置，防多次选文件的 key 冲突）
  const draftSeqRef = useRef(0);

  const uploading = drafts.some((d) => !d.ack && !d.failed);

  const removeDraft = (key: number) => {
    setDrafts((prev) => {
      const target = prev.find((d) => d.key === key);
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl);
      return prev.filter((d) => d.key !== key);
    });
  };

  const pickFiles = (files: FileList | null) => {
    if (!files || !props.upload) return;
    for (const file of Array.from(files)) {
      const key = ++draftSeqRef.current;
      const previewUrl = file.type.toLowerCase().startsWith('image/')
        ? URL.createObjectURL(file)
        : undefined;
      setDrafts((prev) => prev.concat({ key, file, ack: null, failed: false, previewUrl }));
      // 上传回执按 key 回填（chip 已被移除则映射落空，自然丢弃）
      props.upload(file).then(
        (ack) => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, ack } : d))),
        () => setDrafts((prev) => prev.map((d) => (d.key === key ? { ...d, failed: true } : d))),
      );
    }
    // 复位 input 允许重复选择同一文件
    if (fileInputRef.current) fileInputRef.current.value = '';
  };

  const submit = (mode: 'send' | 'steer') => {
    if (text.trim().length === 0) return;
    if (mode === 'send') {
      // 在途上传未落定：阻断发送（chips 全部落定后 Enter 再生效），防竞态漏带
      if (uploading) return;
      const attachments: MessageAttachment[] = drafts
        .filter((d) => d.ack !== null)
        .map((d) => ({
          id: (d.ack as UploadAck).id,
          name: d.file.name,
          mime: d.file.type,
          size: d.file.size,
          kind: (d.ack as UploadAck).kind,
          url: d.previewUrl,
        }));
      setDrafts([]);
      setText('');
      // 无附件保持单参调用形态（与纯文本 run 请求体逐字段一致）
      if (attachments.length > 0) props.onSend(text.trim(), attachments);
      else props.onSend(text.trim());
    } else {
      // steer 通道纯文本（SteerRequest 无附件字段），草稿保留待下轮发送
      props.onSteer(text.trim());
      setText('');
    }
  };

  return (
    <form
      className="flex shrink-0 flex-col gap-2.5 border-t border-[var(--border)] bg-[image:var(--input-area-bg)] px-5 py-3.5"
      onSubmit={(e) => {
        e.preventDefault();
        submit(props.running ? 'steer' : 'send');
      }}
    >
      {drafts.length > 0 ? (
        <div className="flex flex-wrap gap-2" data-testid="attachment-chips">
          {drafts.map((d) => (
            <span
              key={d.key}
              className={`flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs ${
                d.failed
                  ? 'border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] text-[var(--error)]'
                  : 'border-[var(--border)] bg-[var(--card)] text-[var(--text)]'
              }`}
            >
              {d.file.type.toLowerCase().startsWith('image/') ? '🖼' : '📄'} {d.file.name}{' '}
              {formatSize(d.file.size)}
              {d.ack !== null ? (
                <span className="text-[var(--done)]">✓</span>
              ) : d.failed ? (
                <span>上传失败</span>
              ) : (
                <span className="text-[var(--muted)]">上传中…</span>
              )}
              <button
                type="button"
                aria-label={`移除附件 ${d.file.name}`}
                className="cursor-pointer text-[var(--muted)] hover:text-[var(--text)]"
                onClick={() => removeDraft(d.key)}
              >
                ×
              </button>
            </span>
          ))}
        </div>
      ) : null}
      <div className="flex items-end gap-2">
        {/* 附件入口：隐藏 file input 多选，📎 触发；steer 通道纯文本故 running 期隐藏 */}
        {!props.running && props.upload ? (
          <>
            <input
              ref={fileInputRef}
              type="file"
              multiple
              className="hidden"
              aria-hidden
              data-testid="attachment-input"
              onChange={(e) => pickFiles(e.target.files)}
            />
            <button
              type="button"
              aria-label="添加附件"
              title="添加附件"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-3 py-2 text-sm text-[var(--muted)] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
              onClick={() => fileInputRef.current?.click()}
            >
              📎
            </button>
          </>
        ) : null}
        <textarea
          aria-label="消息输入框"
          className="max-h-40 min-h-[44px] flex-1 resize-y rounded-[var(--radius-sm)] border border-[var(--border)] bg-[var(--card)] px-3 py-2 text-sm text-[var(--text)] outline-none transition-[border-color] focus:border-[var(--accent)]"
          rows={2}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            // Enter 发送、Shift+Enter 换行；IME 组合期 Enter 是候选词确认，不触发
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              submit(props.running ? 'steer' : 'send');
            }
          }}
          placeholder={
            props.running
              ? '运行中：可输入指示调整方向，或点击打断'
              : '输入消息，Enter 发送'
          }
        />
        {props.running ? (
          <>
            <button
              type="button"
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(248,113,113,0.35)] bg-[rgba(248,113,113,0.08)] px-4 py-2 text-sm font-medium text-[var(--error)] transition-colors hover:border-[var(--error)] hover:bg-[rgba(248,113,113,0.14)]"
              onClick={props.onCancel}
            >
              打断
            </button>
            <button
              type="submit"
              disabled={props.disabled || text.trim().length === 0}
              className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(56,189,248,0.35)] bg-[rgba(56,189,248,0.08)] px-4 py-2 text-sm font-medium text-[var(--accent)] transition-colors hover:border-[var(--accent)] hover:bg-[rgba(56,189,248,0.14)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              插入指示
            </button>
          </>
        ) : (
          <button
            type="submit"
            disabled={props.disabled || text.trim().length === 0 || uploading}
            title={uploading ? '附件上传中，落定后可发送' : undefined}
            className="cursor-pointer rounded-[var(--radius-sm)] border border-[rgba(2,99,159,0.8)] [background-image:linear-gradient(180deg,#0a8fd0_0%,#02639f_100%)] px-6 py-2 text-sm font-medium text-white shadow-[inset_0_1px_0_rgba(255,255,255,0.22),0_1px_3px_rgba(2,6,12,0.5)] transition-all hover:[background-image:linear-gradient(180deg,#12a3e8_0%,#0374bd_100%)] hover:shadow-[inset_0_1px_0_rgba(255,255,255,0.26),0_2px_12px_rgba(2,6,12,0.55)] disabled:cursor-not-allowed disabled:opacity-50"
          >
            发送
          </button>
        )}
      </div>
    </form>
  );
}
