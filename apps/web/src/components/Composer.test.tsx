import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Composer } from '@/components/Composer';
import type { UploadAck } from '@/api/types';
import type { MessageAttachment } from '@/state/chat';

function setup(running = false) {
  const onSend = vi.fn();
  const onSteer = vi.fn();
  const onCancel = vi.fn();
  render(<Composer running={running} onSend={onSend} onSteer={onSteer} onCancel={onCancel} />);
  return { onSend, onSteer };
}

describe('Composer Enter 发送', () => {
  it('Enter 无 Shift 触发发送并清空输入', async () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
    await userEvent.type(box, '你好{Enter}');
    expect(onSend).toHaveBeenCalledWith('你好');
    expect(box.value).toBe('');
  });

  it('Shift+Enter 换行不发送', async () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
    await userEvent.type(box, '第一行{Shift>}{Enter}{/Shift}');
    expect(onSend).not.toHaveBeenCalled();
    expect(box.value).toBe('第一行\n');
  });

  it('IME 组合期内 Enter 只确认候选词，不触发发送', () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    fireEvent.change(box, { target: { value: 'nihao' } });
    fireEvent.keyDown(box, { key: 'Enter', isComposing: true });
    expect(onSend).not.toHaveBeenCalled();
  });

  it('运行中 Enter 走 steer 通道', async () => {
    const { onSteer } = setup(true);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '换个思路{Enter}');
    expect(onSteer).toHaveBeenCalledWith('换个思路');
  });
});

// ---- 附件上传链 ----

// jsdom 未实现 objectURL：补最小 stub（createObjectURL 返回伪 blob 串；只补缺不覆盖
// URL 构造器，防 new URL 派生用法被 stubGlobal 连坐）
let blobSeq = 0;
if (typeof URL.createObjectURL !== 'function') {
  Object.assign(URL, {
    createObjectURL: () => `blob:mock-${++blobSeq}`,
    revokeObjectURL: () => {},
  });
}

const ACK: UploadAck = { id: 'u-1', kind: 1, mime: 'image/png', size: 12n, digest: 'd' };

/** 可手动落定的上传通道（断言在途/落定两态）。 */
function deferredUpload() {
  let resolveAck!: (ack: UploadAck) => void;
  let rejectErr!: (e: unknown) => void;
  const upload = vi.fn(
    () =>
      new Promise<UploadAck>((res, rej) => {
        resolveAck = res;
        rejectErr = rej;
      }),
  );
  return {
    upload,
    resolveAck: () => resolveAck(ACK),
    rejectErr: () => rejectErr(new Error('上传失败')),
  };
}

function renderWithUpload(upload?: (file: File) => Promise<UploadAck>) {
  const onSend = vi.fn();
  render(
    <Composer running={false} onSend={onSend} onSteer={vi.fn()} onCancel={vi.fn()} upload={upload} />,
  );
  return { onSend };
}

function pickFile(name: string, type: string) {
  const input = screen.getByTestId('attachment-input') as HTMLInputElement;
  fireEvent.change(input, { target: { files: [new File(['x'], name, { type })] } });
}

describe('Composer 附件上传链', () => {
  it('选文件即触发上传，chip 上传中态 → 落定 ✓，落定前发送被阻断', async () => {
    const { upload, resolveAck } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    fireEvent.click(screen.getByRole('button', { name: '添加附件' }));
    pickFile('截图.png', 'image/png');
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    const chip = screen.getByTestId('attachment-chips');
    expect(chip.textContent).toContain('截图.png');
    expect(chip.textContent).toContain('上传中');
    // 在途：发送禁用，Enter 不触发
    expect((screen.getByRole('button', { name: '发送' }) as HTMLButtonElement).disabled).toBe(true);
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '等附件{Enter}');
    expect(onSend).not.toHaveBeenCalled();
    // 落定：✓ 替代上传中，发送解禁
    resolveAck();
    await waitFor(() => {
      expect(screen.getByTestId('attachment-chips').textContent).toContain('✓');
    });
    expect(screen.getByTestId('attachment-chips').textContent).not.toContain('上传中');
    expect((screen.getByRole('button', { name: '发送' }) as HTMLButtonElement).disabled).toBe(false);
  });

  it('移除附件 chip 后不再随发送携带（发送退回单参纯文本形态）', async () => {
    const { upload, resolveAck } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    pickFile('doc.pdf', 'application/pdf');
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    fireEvent.click(screen.getByRole('button', { name: '移除附件 doc.pdf' }));
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '纯文本{Enter}');
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend).toHaveBeenCalledWith('纯文本');
  });

  it('发送携带已上传附件元数据（onSend 双参：id 来自 UploadAck 回执）', async () => {
    const { upload, resolveAck } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    pickFile('截图.png', 'image/png');
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '看这张图{Enter}');
    expect(onSend).toHaveBeenCalledTimes(1);
    const atts = onSend.mock.calls[0]?.[1] as MessageAttachment[];
    expect(atts).toHaveLength(1);
    expect(atts[0]).toMatchObject({ id: 'u-1', name: '截图.png', kind: 1, size: 1 });
  });

  it('上传失败 chip 标红且发送不携带（退回纯文本形态）', async () => {
    const { upload, rejectErr } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    pickFile('坏文件.bin', '');
    rejectErr();
    await waitFor(() =>
      expect(screen.getByTestId('attachment-chips').textContent).toContain('上传失败'),
    );
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '忽略附件{Enter}');
    expect(onSend).toHaveBeenCalledWith('忽略附件');
  });

  it('未注入 upload 通道时附件按钮不渲染（纯文本形态无附件入口）', () => {
    renderWithUpload(undefined);
    expect(screen.queryByRole('button', { name: '添加附件' })).not.toBeInTheDocument();
    expect(screen.queryByTestId('attachment-input')).not.toBeInTheDocument();
  });
});
