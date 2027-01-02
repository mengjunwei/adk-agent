import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Composer, type ComposerProps } from '@/components/Composer';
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

  it('运行中 Enter 走 steer 通道（默认去向=注入当前轮，第三参携带）', async () => {
    const { onSteer } = setup(true);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    await userEvent.type(box, '换个思路{Enter}');
    expect(onSteer).toHaveBeenCalledWith('换个思路', undefined, 'injectNow');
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

function renderWithUpload(upload?: (file: File) => Promise<UploadAck>, visionEnabled?: boolean) {
  const onSend = vi.fn();
  render(
    <Composer
      running={false}
      onSend={onSend}
      onSteer={vi.fn()}
      onCancel={vi.fn()}
      upload={upload}
      visionEnabled={visionEnabled}
    />,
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
    // 图片 chip 走 64px 缩略图形态：文件名在 img alt 上，状态注记覆盖 chip 下沿
    expect(screen.getByAltText('截图.png')).toBeInTheDocument();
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
    expect((screen.getByRole('button', { name: '发送' }) as HTMLButtonElement).disabled).toBe(
      false,
    );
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

// ---- 附件服务端删除触发点（uploads DELETE /api/files/{id} 配套） ----

describe('Composer 附件服务端删除', () => {
  /** 渲染带 deleteFile 通道的 Composer（upload 通道同款注入形态）。 */
  function renderWithDelete(
    upload: (file: File) => Promise<UploadAck>,
    deleteFile: (id: string) => Promise<void>,
  ) {
    const onSend = vi.fn();
    render(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        deleteFile={deleteFile}
      />,
    );
    return { onSend };
  }

  it('移除已上传未发送 chip 触发服务端删除（deleteFile 收 ack.id）且本地同步消失', async () => {
    const { upload, resolveAck } = deferredUpload();
    const deleteFile = vi.fn(() => Promise.resolve());
    renderWithDelete(upload, deleteFile);
    pickFile('doc.pdf', 'application/pdf');
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    fireEvent.click(screen.getByRole('button', { name: '移除附件 doc.pdf' }));
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    await waitFor(() => expect(deleteFile).toHaveBeenCalledTimes(1));
    expect(deleteFile).toHaveBeenCalledWith('u-1');
  });

  it('在途 chip 移除不触发服务端删除（无 ack 即无服务端行）', async () => {
    const { upload } = deferredUpload();
    const deleteFile = vi.fn(() => Promise.resolve());
    renderWithDelete(upload, deleteFile);
    pickFile('a.bin', '');
    fireEvent.click(screen.getByRole('button', { name: '移除附件 a.bin' }));
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 10));
    expect(deleteFile).not.toHaveBeenCalled();
  });

  it('deleteFile 拒绝不阻塞本地移除（吞错——孤儿残留服务端口径兜底，无 unhandled）', async () => {
    const { upload, resolveAck } = deferredUpload();
    const deleteFile = vi.fn(() => Promise.reject(new Error('net down')));
    renderWithDelete(upload, deleteFile);
    pickFile('doc.pdf', 'application/pdf');
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    fireEvent.click(screen.getByRole('button', { name: '移除附件 doc.pdf' }));
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 10));
    expect(deleteFile).toHaveBeenCalledTimes(1);
  });

  it('deleteFile 缺省时移除仅本地（旧行为兼容：不崩、发送退回纯文本形态）', async () => {
    const { upload, resolveAck } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    pickFile('doc.pdf', 'application/pdf');
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    fireEvent.click(screen.getByRole('button', { name: '移除附件 doc.pdf' }));
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    await userEvent.type(screen.getByRole('textbox', { name: '消息输入框' }), '纯文本{Enter}');
    expect(onSend).toHaveBeenCalledWith('纯文本');
  });
});

// ---- 形态细节（UI 细节对齐批） ----

describe('Composer composer 形态', () => {
  it('textarea 自动增高：输入后高度被脚本设置（min 40px，封顶内部滚动）', async () => {
    const onSend = vi.fn();
    render(<Composer running={false} onSend={onSend} onSteer={vi.fn()} onCancel={vi.fn()} />);
    const box = screen.getByRole('textbox', { name: '消息输入框' }) as HTMLTextAreaElement;
    // jsdom 无布局（scrollHeight 恒 0）→ 回落 min 高度 40px；关键断言是
    // 输入变化触发高度重算（style.height 由 effect 写入，而非依赖 rows 固定值）
    expect(box.style.minHeight).toBe('');
    await userEvent.type(box, '多行输入\n第二行');
    expect(box.style.height).not.toBe('');
    expect(Number.parseFloat(box.style.height)).toBeGreaterThanOrEqual(40);
  });

  it('运行中单钮两态：空文本=打断（stop-btn），输入文本=注入当前轮（pill-btn，默认去向回显）；空闲渲染发送（send-btn）', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />,
    );
    // 空文本：打断钮（红方块）
    expect(screen.getByRole('button', { name: '打断' }).className).toContain('stop-btn');
    expect(screen.queryByRole('button', { name: '注入当前轮' })).not.toBeInTheDocument();
    // 输入文本：钮切换为注入当前轮（默认去向=注入当前轮，纸飞机）——打断钮消失
    await user.type(screen.getByRole('textbox', { name: '消息输入框' }), '调整方向');
    expect(screen.getByRole('button', { name: '注入当前轮' }).className).toContain('pill-btn');
    expect(screen.queryByRole('button', { name: '打断' })).not.toBeInTheDocument();
    rerender(<Composer running={false} onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByRole('button', { name: '发送' }).className).toContain('send-btn');
  });

  it('发送/打断为纯图标钮（审计 P3 #18 对齐参考实现）：无文字内容、可访问名经 aria-label', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />,
    );
    // running 空文本：打断（Square 方块 svg）无文字子节点
    const stop = screen.getByRole('button', { name: '打断' });
    expect(stop.querySelector('svg')).not.toBeNull();
    expect(stop.textContent).toBe('');
    // 输入文本后钮切换：注入当前轮（纸飞机 svg）无文字子节点
    await user.type(screen.getByRole('textbox', { name: '消息输入框' }), '调整方向');
    const steer = screen.getByRole('button', { name: '注入当前轮' });
    expect(steer.querySelector('svg')).not.toBeNull();
    expect(steer.textContent).toBe('');
    rerender(<Composer running={false} onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />);
    const send = screen.getByRole('button', { name: '发送' });
    expect(send.querySelector('svg')).not.toBeNull();
    expect(send.textContent).toBe('');
    expect(send.getAttribute('title')).toContain('发送');
  });
});

// ---- steer 可见队列（P1 审计 #1：运行中发送的持久承载） ----

const QUEUE = [
  { id: 'q-1', text: '换个思路重试' },
  { id: 'q-2', text: '再看一下日志尾部' },
];

describe('Composer steer 可见队列', () => {
  it('队列条渲染待处理 N 条与逐条文本（发送后消息不再无承载消失）', () => {
    render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} steerQueue={QUEUE} />,
    );
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('待处理 2 条');
    const items = screen.getAllByTestId('steer-queue-item');
    expect(items).toHaveLength(2);
    expect(items[0]?.textContent).toContain('换个思路重试');
    expect(items[1]?.textContent).toContain('再看一下日志尾部');
  });

  it('无队列不渲染队列条（缺省 prop 同口径）', () => {
    render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} steerQueue={[]} />,
    );
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();
    render(<Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.queryByTestId('steer-queue')).not.toBeInTheDocument();
  });

  it('删除钮回调携带条目 id（从队列摘除不发送）', () => {
    const onRemoveSteer = vi.fn();
    render(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={QUEUE}
        onRemoveSteer={onRemoveSteer}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: '移除待处理 换个思路重试' }));
    expect(onRemoveSteer).toHaveBeenCalledWith('q-1');
  });

  it('「注入当前轮（不打断运行）」按钮：文案与 title 无打断语义，仅 canSteerNow 活跃轮渲染', () => {
    const onSteerNow = vi.fn();
    const base = { onSend: vi.fn(), onSteer: vi.fn(), onCancel: vi.fn(), steerQueue: QUEUE, onSteerNow };
    // 非活跃运行轮（空闲/非运行）不渲染注入入口（防 4101 无活跃轮误触）
    const { rerender } = render(<Composer running={false} {...base} canSteerNow={false} />);
    expect(screen.queryByTestId('steer-queue-insert-now')).not.toBeInTheDocument();
    // running 但未传 canSteerNow 默认 false 也不渲染
    rerender(<Composer running {...base} />);
    expect(screen.queryByTestId('steer-queue-insert-now')).not.toBeInTheDocument();

    rerender(<Composer running {...base} canSteerNow />);
    const btns = screen.getAllByTestId('steer-queue-insert-now');
    expect(btns[0]?.textContent).toBe('注入当前轮（不打断运行）');
    expect(btns[0]?.getAttribute('title')).toContain('注入当前轮（不打断运行）');
    expect(btns[0]?.getAttribute('title')).not.toContain('打断当前思路');
    fireEvent.click(btns[1] as HTMLElement);
    expect(onSteerNow).toHaveBeenCalledWith('q-2');
  });

  it('暂停态队列：显示「已暂停」去掉「下轮自动处理」，提供恢复队列与清空入口并回调', () => {
    const onResumeQueue = vi.fn();
    const onClearQueue = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={QUEUE}
        queuePaused
        onResumeQueue={onResumeQueue}
        onClearQueue={onClearQueue}
      />,
    );
    const count = screen.getByTestId('steer-queue-count');
    expect(count.textContent).toContain('待处理 2 条（已暂停）');
    expect(count.textContent).not.toContain('下轮自动处理');
    fireEvent.click(screen.getByTestId('steer-queue-resume'));
    expect(onResumeQueue).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByTestId('steer-queue-clear'));
    expect(onClearQueue).toHaveBeenCalledTimes(1);
  });
});

// ---- 粘贴附件上传（P1 审计 #2：截图 Ctrl+V 走「+」同链路） ----

/** 构造带文件项的 paste 事件（jsdom 无剪贴板——clipboardData 手工挂载）。 */
function pasteFiles(box: HTMLElement, files: File[]) {
  fireEvent.paste(box, {
    clipboardData: {
      items: files.map((f) => ({ kind: 'file', type: f.type, getAsFile: () => f })),
    },
  });
}

describe('Composer 粘贴上传', () => {
  it('粘贴图片文件触发上传并出现图片 chip（复用「+」同链路），落定后随发送携带', async () => {
    const { upload, resolveAck } = deferredUpload();
    const { onSend } = renderWithUpload(upload);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    pasteFiles(box, [new File(['png'], '剪贴板.png', { type: 'image/png' })]);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(screen.getByAltText('剪贴板.png')).toBeInTheDocument();
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    await userEvent.type(box, '看这张截图{Enter}');
    expect(onSend).toHaveBeenCalledTimes(1);
    const atts = onSend.mock.calls[0]?.[1] as MessageAttachment[];
    expect(atts[0]).toMatchObject({ id: 'u-1', name: '剪贴板.png' });
  });

  it('粘贴文档文件走文档胶囊 chip 链路（非图片分流）', async () => {
    const { upload, resolveAck } = deferredUpload();
    renderWithUpload(upload);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    pasteFiles(box, [new File(['pdf'], '报告.pdf', { type: 'application/pdf' })]);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    resolveAck();
    await waitFor(() => expect(screen.getByTestId('attachment-chips').textContent).toContain('✓'));
    expect(screen.getByTestId('attachment-chips').textContent).toContain('报告.pdf');
  });

  it('纯文本粘贴不拦截（无 file item——upload 不触发、无 chip）', () => {
    const { upload } = deferredUpload();
    renderWithUpload(upload);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    fireEvent.paste(box, {
      clipboardData: { items: [{ kind: 'string', type: 'text/plain', getAsFile: () => null }] },
    });
    expect(upload).not.toHaveBeenCalled();
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
  });

  it('多文件混合粘贴逐个上传（图片+文档同批分流）', async () => {
    // 多文件逐个独立回执（deferred 单句柄只落定最后一笔——此处用同步 resolve 通道）
    const upload = vi.fn((file: File) => Promise.resolve({ ...ACK, id: `u-${file.name}` }));
    renderWithUpload(upload);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    pasteFiles(box, [
      new File(['png'], 'a.png', { type: 'image/png' }),
      new File(['txt'], 'b.txt', { type: 'text/plain' }),
    ]);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(2));
    await waitFor(() => {
      // 图片条容器挂 testid；文档条在图片在途时无 testid（Composer 既有条件
      // testid 逻辑）——全文档断言 + 逐元素断言双口径
      expect(screen.getByAltText('a.png')).toBeInTheDocument();
      expect(screen.getByText(/b\.txt/)).toBeInTheDocument();
      expect(document.body.textContent).not.toContain('上传中');
    });
  });
});

// ---- 附件 vision 门控（审计 P3 #24：无 VL 模型拒收图片 + 提示行） ----

describe('Composer vision 门控', () => {
  it('visionEnabled=false：选图被拒收（upload 不触发、无 chip）、文档照常上传，提示行渲染', async () => {
    const { upload } = deferredUpload();
    renderWithUpload(upload, false);
    expect(screen.getByTestId('vision-hint')).toHaveTextContent('当前模型不支持图片输入');
    const input = screen.getByTestId('attachment-input') as HTMLInputElement;
    fireEvent.change(input, {
      target: { files: [new File(['png'], '截图.png', { type: 'image/png' })] },
    });
    expect(upload).not.toHaveBeenCalled();
    expect(screen.queryByAltText('截图.png')).not.toBeInTheDocument();
    // 文档不受门控
    fireEvent.change(input, {
      target: { files: [new File(['pdf'], '报告.pdf', { type: 'application/pdf' })] },
    });
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(screen.getByText(/报告\.pdf/)).toBeInTheDocument();
  });

  it('visionEnabled=false：粘贴纯图片被拦截（preventDefault 不上传、字节不进 textarea）', () => {
    const { upload } = deferredUpload();
    renderWithUpload(upload, false);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    pasteFiles(box, [new File(['png'], '剪贴板.png', { type: 'image/png' })]);
    expect(upload).not.toHaveBeenCalled();
    expect(box.textContent).toBe('');
  });

  it('visionEnabled=false：混合粘贴图片滤除、文档照常走上传', async () => {
    const upload = vi.fn((file: File) => Promise.resolve({ ...ACK, id: `u-${file.name}` }));
    renderWithUpload(upload, false);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    pasteFiles(box, [
      new File(['png'], 'a.png', { type: 'image/png' }),
      new File(['txt'], 'b.txt', { type: 'text/plain' }),
    ]);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(upload.mock.calls[0]?.[0]?.name).toBe('b.txt');
  });

  it('visionEnabled 缺省/true：图片照常上传、无提示行（能力未知不门控）', async () => {
    const { upload } = deferredUpload();
    renderWithUpload(upload);
    expect(screen.queryByTestId('vision-hint')).not.toBeInTheDocument();
    pasteFiles(screen.getByRole('textbox', { name: '消息输入框' }), [
      new File(['png'], '剪贴板.png', { type: 'image/png' }),
    ]);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(screen.getByAltText('剪贴板.png')).toBeInTheDocument();
  });
});

describe('Composer 拖拽文件注入（Z2 对齐参照实现）', () => {
  it('dropFiles 载荷（seq 触发）走 pickFiles 同链路：upload + chip', async () => {
    const upload = vi.fn((file: File) => Promise.resolve({ ...ACK, id: `u-${file.name}` }));
    const onSend = vi.fn();
    const { rerender } = render(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        dropFiles={{ files: [new File(['x'], '拖入.txt', { type: 'text/plain' })], seq: 1 }}
      />,
    );
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(upload.mock.calls[0]?.[0]?.name).toBe('拖入.txt');
    expect(screen.getByTestId('attachment-chips')).toBeInTheDocument();
    // 同 seq 不重放（重渲染幂等）
    rerender(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        dropFiles={{ files: [new File(['x'], '拖入.txt', { type: 'text/plain' })], seq: 1 }}
      />,
    );
    await new Promise((r) => setTimeout(r, 10));
    expect(upload).toHaveBeenCalledTimes(1);
  });

  it('seq 递增的后续拖入继续注入（多次拖拽逐批上传）', async () => {
    const upload = vi.fn((file: File) => Promise.resolve({ ...ACK, id: `u-${file.name}` }));
    const onSend = vi.fn();
    const { rerender } = render(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        dropFiles={null}
      />,
    );
    rerender(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        dropFiles={{ files: [new File(['x'], '批1.txt', { type: 'text/plain' })], seq: 1 }}
      />,
    );
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    rerender(
      <Composer
        running={false}
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        upload={upload}
        dropFiles={{ files: [new File(['x'], '批2.txt', { type: 'text/plain' })], seq: 2 }}
      />,
    );
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(2));
    expect(upload.mock.calls[1]?.[0]?.name).toBe('批2.txt');
  });
});

describe('Composer 附件失败重试与数量上限（Z9 对齐参照实现）', () => {
  it('失败 chip 带「重试」钮：点击重跑 upload 通道并回 uploading 态 → 落定 ✓', async () => {
    let call = 0;
    let failNow!: () => void;
    let okNow!: () => void;
    const upload = vi.fn(
      (file: File) =>
        new Promise<UploadAck>((res, rej) => {
          call += 1;
          if (call === 1) {
            failNow = () => rej(new Error('网络断'));
          } else {
            okNow = () => res({ ...ACK, id: `u-${file.name}` });
          }
        }),
    );
    renderWithUpload(upload);
    pickFile('报告.pdf', 'application/pdf');
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    failNow();
    await waitFor(() => expect(screen.getByText('上传失败')).toBeInTheDocument());
    // 重试：回到上传中，第二次落定 ✓
    fireEvent.click(screen.getByTestId('attachment-retry'));
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(2));
    expect(screen.getByTestId('attachment-chips').textContent).toContain('上传中');
    okNow();
    await waitFor(() => {
      expect(screen.getByTestId('attachment-chips').textContent).toContain('✓');
    });
    expect(screen.queryByTestId('attachment-retry')).not.toBeInTheDocument();
  });

  it('上限 8：已满 8 个再选即拦截（不新增上传）+ 提示行', async () => {
    const upload = vi.fn((file: File) =>
      Promise.resolve({ ...ACK, id: `u-${file.name}`, size: BigInt(file.size) }),
    );
    renderWithUpload(upload);
    const input = screen.getByTestId('attachment-input') as HTMLInputElement;
    const batch = Array.from(
      { length: 8 },
      (_, i) => new File(['x'], `f${i}.txt`, { type: 'text/plain' }),
    );
    fireEvent.change(input, { target: { files: batch } });
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(8));
    // 第 9 个：全量拦截
    fireEvent.change(input, {
      target: { files: [new File(['y'], 'f9.txt', { type: 'text/plain' })] },
    });
    expect(upload).toHaveBeenCalledTimes(8);
    expect(screen.getByTestId('attachment-limit-notice')).toBeInTheDocument();
    expect(screen.getByText('最多只能添加 8 个附件')).toBeInTheDocument();
  });

  it('上限 8：未满时超量截断（能放几个放几个）+ 提示行', async () => {
    const upload = vi.fn((file: File) =>
      Promise.resolve({ ...ACK, id: `u-${file.name}`, size: BigInt(file.size) }),
    );
    renderWithUpload(upload);
    const input = screen.getByTestId('attachment-input') as HTMLInputElement;
    const batch = Array.from(
      { length: 10 },
      (_, i) => new File(['x'], `g${i}.txt`, { type: 'text/plain' }),
    );
    fireEvent.change(input, { target: { files: batch } });
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(8));
    // 前 8 个收（文档胶囊文件名承载），后 2 个截断
    expect(screen.getByTestId('attachment-limit-notice')).toBeInTheDocument();
    const chips = screen.getByTestId('attachment-chips').textContent ?? '';
    expect(chips).toContain('g0.txt');
    expect(chips).toContain('g7.txt');
    expect(chips).not.toContain('g8.txt');
    expect(chips).not.toContain('g9.txt');
  });
});

// ---- 占位文案三态（参照 chat.placeholder）----

describe('Composer 占位文案三态', () => {
  function placeholderOf(props: Partial<ComposerProps>) {
    const view = render(
      <Composer running={false} onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} {...props} />,
    );
    const ph = view.getByRole('textbox', { name: '消息输入框' }).getAttribute('placeholder');
    view.unmount();
    return ph;
  }
  it('新任务「向 adk-agent 提问」/ 有历史「提出后续修改要求」/ 运行中「继续输入以排队后续修改」', () => {
    expect(placeholderOf({})).toBe('向 adk-agent 提问');
    expect(placeholderOf({ hasHistory: true })).toBe('提出后续修改要求');
    expect(placeholderOf({ running: true, hasHistory: true })).toBe('继续输入以排队后续修改');
  });
});

// ---- 粘贴判定（参照粘贴插件：文件转附件 / 表格形态豁免 / 超长纯文本转文本附件）----

describe('Composer 粘贴判定', () => {
  /** 返回 paste 事件是否被拦截（preventDefault）。 */
  function paste(
    data: { plain?: string; html?: string; files?: File[] },
    upload?: (file: File) => Promise<UploadAck>,
  ) {
    renderWithUpload(upload);
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    const files = data.files ?? [];
    return fireEvent.paste(box, {
      clipboardData: {
        getData: (type: string) => (type === 'text/html' ? (data.html ?? '') : (data.plain ?? '')),
        items: files.map((f) => ({ kind: 'file', type: f.type, getAsFile: () => f })),
      },
    });
  }

  it('含文件的普通粘贴拦截为附件上传（默认粘贴被阻止）', () => {
    const { upload } = deferredUpload();
    const notCanceled = paste(
      { files: [new File(['png'], 'a.png', { type: 'image/png' })] },
      upload,
    );
    expect(notCanceled).toBe(false);
    expect(upload).toHaveBeenCalledTimes(1);
  });

  it('表格形态豁免：文本含制表符 → 文件不转附件，保持默认粘贴', () => {
    const { upload } = deferredUpload();
    const notCanceled = paste(
      { plain: '甲\t乙', files: [new File(['png'], 'a.png', { type: 'image/png' })] },
      upload,
    );
    expect(notCanceled).toBe(true);
    expect(upload).not.toHaveBeenCalled();
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
  });

  it('表格形态豁免：HTML 是 <table> → 保持默认粘贴', () => {
    const tablePaste = paste(
      { plain: '1', html: '<table><tr><td>1</td></tr></table>', files: [new File(['x'], 'a.bin')] },
      deferredUpload().upload,
    );
    expect(tablePaste).toBe(true);
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
  });

  it('表格形态豁免：HTML 带 Excel 命名空间 → 保持默认粘贴', () => {
    const excelPaste = paste(
      { plain: '2', html: '<b>2</b><!-- urn:schemas-microsoft-com:office:excel -->' },
      deferredUpload().upload,
    );
    expect(excelPaste).toBe(true);
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
  });

  it('纯文本 ≥ 15360 字符 → 转文本附件「粘贴文本.txt」（不灌进输入框）', async () => {
    const upload = vi.fn((file: File) => Promise.resolve({ ...ACK, id: `u-${file.name}` }));
    const notCanceled = paste({ plain: '长'.repeat(15_360) }, upload);
    expect(notCanceled).toBe(false);
    expect(upload).toHaveBeenCalledTimes(1);
    const file = upload.mock.calls[0]?.[0] as File;
    expect(file.name).toBe('粘贴文本.txt');
    expect(file.type).toBe('text/plain');
    let content = '';
    await act(async () => {
      content = await file.text();
    });
    expect(content).toBe('长'.repeat(15_360));
    await waitFor(() =>
      expect(screen.getByTestId('attachment-chips').textContent).toContain('粘贴文本.txt'),
    );
  });

  it('阈值以下纯文本照常粘贴（15359 字符不转附件）', () => {
    const { upload } = deferredUpload();
    expect(paste({ plain: '短'.repeat(15_359) }, upload)).toBe(true);
    expect(upload).not.toHaveBeenCalled();
  });

  it('无 upload 通道时超长纯文本不拦截（回落默认粘贴）', () => {
    const { onSend } = setup();
    const box = screen.getByRole('textbox', { name: '消息输入框' });
    const notCanceled = fireEvent.paste(box, {
      clipboardData: {
        getData: (type: string) => (type === 'text/plain' ? '长'.repeat(20_000) : ''),
        items: [],
      },
    });
    expect(notCanceled).toBe(true);
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
    expect(onSend).not.toHaveBeenCalled();
  });
});

// ---- 模型快切富菜单（composer 控件 zcode 化批）----

describe('Composer 模型快切富菜单', () => {
  const modelSelector = {
    value: 'm-1' as string | null,
    label: 'GLM-5.4' as string | null,
    options: [
      { value: 'm-1', label: 'GLM-5.4', desc: '智谱 · 团队默认' },
      { value: 'm-2', label: 'Claude Opus', desc: 'Anthropic' },
    ],
    onModelChange: () => {},
  };

  it('触发器 pill 上墙（当前模型名）；running 期可见可改（快切只改 settings 下一轮生效，不打断在途轮）', async () => {
    const onModelChange = vi.fn();
    const { rerender } = render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        modelSelector={{ ...modelSelector, onModelChange }}
      />,
    );
    expect(screen.getByTestId('composer-model-menu-trigger')).toHaveTextContent('GLM-5.4');
    // running 期仍渲染且可操作（owner 裁定摘除 !props.running——运行中可见可改）
    rerender(
      <Composer
        running={true}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        modelSelector={{ ...modelSelector, onModelChange }}
      />,
    );
    expect(screen.getByTestId('composer-model-menu-trigger')).toHaveTextContent('GLM-5.4');
    await userEvent.click(screen.getByTestId('composer-model-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-model-menu-item-m-2'));
    expect(onModelChange).toHaveBeenCalledWith('m-2');
  });

  it('展开菜单：默认模型占位项+模型项（title+desc）在、当前项勾选；点模型项回调带 id', async () => {
    const onModelChange = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        modelSelector={{ ...modelSelector, onModelChange }}
      />,
    );
    await userEvent.click(screen.getByTestId('composer-model-menu-trigger'));
    expect(screen.getByRole('menu')).toBeInTheDocument();
    expect(screen.getByText('默认模型')).toBeInTheDocument();
    expect(screen.getByText('跟随团队默认设置')).toBeInTheDocument();
    expect(screen.getByText('智谱 · 团队默认')).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: /GLM-5.4/ })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await userEvent.click(screen.getByTestId('composer-model-menu-item-m-2'));
    expect(onModelChange).toHaveBeenCalledWith('m-2');
  });

  it('选「默认模型」占位项：回调带 null（回默认语义，ChatPage 译为默认锚显式绑定——item 218 F1）', async () => {
    const onModelChange = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        modelSelector={{ ...modelSelector, onModelChange }}
      />,
    );
    await userEvent.click(screen.getByTestId('composer-model-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-model-menu-item-default'));
    expect(onModelChange).toHaveBeenCalledWith(null);
  });
});

// ---- 会话配置选择器（四档快切批终态：气泡只留思考等级段——审批走右簇四档
//      快切唯一面，气泡不与快切重复）----

describe('Composer 会话配置选择器（思考等级段，审批段退役）', () => {
  const controls = {
    thinkingLevel: 'medium' as string | null,
    approvalPolicy: 'ask_when_needed' as string | null,
    onControlChange: () => {},
  };

  it('右簇触发器=「⚙ 会话配置」固定文案；running 期可见可改（思考等级运行中可调，下一轮生效）', async () => {
    const onControlChange = vi.fn();
    const { rerender } = render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        sessionControls={{ ...controls, onControlChange }}
      />,
    );
    expect(screen.getByTestId('composer-controls-menu-trigger')).toHaveTextContent('会话配置');
    // running 期仍渲染且可操作（owner 裁定摘除 !props.running——运行中可见可改）
    rerender(
      <Composer
        running={true}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        sessionControls={{ ...controls, onControlChange }}
      />,
    );
    expect(screen.getByTestId('composer-controls-menu-trigger')).toHaveTextContent('会话配置');
    await userEvent.click(screen.getByTestId('composer-controls-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-controls-menu-pill-thinkingLevel:low'));
    expect(onControlChange).toHaveBeenCalledWith({ thinkingLevel: 'low' });
  });

  it('菜单只留思考等级段：组头+当前值标签、选中 pill 高亮（aria-pressed）；审批策略段退役（快切唯一面）', async () => {
    const onControlChange = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        sessionControls={{ ...controls, onControlChange }}
      />,
    );
    await userEvent.click(screen.getByTestId('composer-controls-menu-trigger'));
    // 思考等级段组头+当前值标签（显式值）
    expect(screen.getByText('思考等级')).toBeInTheDocument();
    expect(screen.getByTestId('composer-controls-menu-group-思考等级')).toHaveTextContent('中');
    // 审批策略段退役（owner 裁定：审批走四档快切唯一面，气泡不与快切重复）
    expect(screen.queryByText('审批策略')).not.toBeInTheDocument();
    // 任务类型段退役（owner 裁定：内部机制不暴露 UI）
    expect(screen.queryByText('任务类型')).not.toBeInTheDocument();
    // 选中 pill 高亮（aria-pressed）
    expect(screen.getByTestId('composer-controls-menu-pill-thinkingLevel:medium')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByTestId('composer-controls-menu-pill-thinkingLevel:low')).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    // 无「跟随默认」占位（owner 裁定只留具体选项）
    expect(screen.queryByText('跟随默认')).not.toBeInTheDocument();
  });

  it('点 pill 即改即存：回调带 thinkingLevel patch；浮层保持开（连续调段）', async () => {
    const onControlChange = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        sessionControls={{ ...controls, onControlChange }}
      />,
    );
    await userEvent.click(screen.getByTestId('composer-controls-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-controls-menu-pill-thinkingLevel:low'));
    expect(onControlChange).toHaveBeenCalledWith({ thinkingLevel: 'low' });
    // pill 连续调节语义：浮层不关闭（点外/Esc 才关）
    expect(screen.getByRole('menu')).toBeInTheDocument();
  });

  it('B 档生效值回显：全局默认态选中高亮（思考=中，effective 数据源）；气泡无审批面', async () => {
    const onControlChange = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        sessionControls={{
          thinkingLevel: 'medium',
          approvalPolicy: 'ask_when_needed',
          onControlChange,
        }}
      />,
    );
    await userEvent.click(screen.getByTestId('composer-controls-menu-trigger'));
    // 全局默认值（Backend 定稿 medium）作为生效值回显=选中高亮
    expect(screen.getByTestId('composer-controls-menu-pill-thinkingLevel:medium')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    // 审批策略面在四档快切（不受气泡影响）：气泡内无审批 pill
    expect(screen.queryByTestId('composer-controls-menu-group-审批策略')).not.toBeInTheDocument();
  });
});

// ---- 审批策略四档快切（对齐 Claude Code：右簇模型选择旁独立控件，审批唯一面）----

describe('Composer 审批策略四档快切', () => {
  const controls = {
    thinkingLevel: 'medium' as string | null,
    approvalPolicy: 'ask_when_needed' as string | null,
    onControlChange: () => {},
  };

  function renderApproval(
    overrides?: Partial<typeof controls>,
    running = false,
  ): { onControlChange: ReturnType<typeof vi.fn> } {
    const onControlChange = vi.fn();
    render(
      <Composer
        running={running}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        // overrides 置后：注入自备 onControlChange 时覆盖 helper 内建 stub
        sessionControls={{ ...controls, onControlChange, ...overrides }}
      />,
    );
    return { onControlChange };
  }

  it('右簇触发器上墙（档名+图标）；展开=四档菜单项（icon+label+desc），当前档勾选高亮', async () => {
    renderApproval();
    const trigger = screen.getByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    expect(trigger.querySelector('svg')).not.toBeNull();
    await userEvent.click(trigger);
    const items = screen.getAllByRole('menuitem');
    expect(items).toHaveLength(4);
    // 当前档勾选（aria-checked），其余未选
    expect(
      screen.getByTestId('composer-approval-menu-item-ask_when_needed'),
    ).toHaveAttribute('aria-checked', 'true');
    expect(
      screen.getByTestId('composer-approval-menu-item-accept_edits'),
    ).toHaveAttribute('aria-checked', 'false');
    // 四档全部上墙且每项带 icon 与次级说明（词表=APPROVAL_QUICK_TIERS 单点维护）
    expect(screen.getByText('接受编辑')).toBeInTheDocument();
    expect(screen.getByText('替我批准')).toBeInTheDocument();
    expect(screen.getByText('完全访问')).toBeInTheDocument();
    expect(screen.getByText('文件编辑自动接受，其余操作仍确认')).toBeInTheDocument();
    for (const id of ['ask_when_needed', 'accept_edits', 'auto_approve', 'full_access']) {
      const item = screen.getByTestId(`composer-approval-menu-item-${id}`);
      expect(item.querySelector('svg')).not.toBeNull();
    }
  });

  it('点选写枚举值经 onControlChange：四档定案值原样上抛（1/2/3/4 档全走通）', async () => {
    const { onControlChange } = renderApproval();
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-accept_edits'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'accept_edits' });
    // menuitem 选中即关（基座语义）
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    // 3/4 档同样原样上抛（定案值 auto_approve / full_access——与 Backend 写侧白名单同域）
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-auto_approve'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'auto_approve' });
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-full_access'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'full_access' });
  });

  it('保存失败回退：PATCH 失败不 reload→受控值不漂移（无乐观更新），触发器回显原档且仍可操作', async () => {
    // ChatPage 契约：PATCH 失败只 toast 不 reload——props 原值不动，快切回显停原档
    //（四档定案后 UI 已无法产生白名单外值，本例为通用保存失败语义：网络失败/5xx 同落点）
    const onControlChange = vi.fn();
    renderApproval({ onControlChange });
    const trigger = screen.getByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-full_access'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'full_access' });
    // 未 reload：回显仍原档（天然回退），不炸 UI
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('请求批准');
    // 控件仍可操作：再开再选（失败恢复后同链路落定）
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-ask_when_needed'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'ask_when_needed' });
  });

  it('四档外存量值回显兜底：always_confirm 不选中任何档、触发器显存量标签（不伪造映射）', async () => {
    renderApproval({ approvalPolicy: 'always_confirm' });
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('总是确认');
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    for (const id of ['ask_when_needed', 'accept_edits', 'auto_approve', 'full_access']) {
      expect(screen.getByTestId(`composer-approval-menu-item-${id}`)).toHaveAttribute(
        'aria-checked',
        'false',
      );
    }
  });

  it('审批存量别名归一：历史显式值 if_needed 命中「请求批准」档高亮', async () => {
    renderApproval({ approvalPolicy: 'if_needed' });
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('请求批准');
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    expect(
      screen.getByTestId('composer-approval-menu-item-ask_when_needed'),
    ).toHaveAttribute('aria-checked', 'true');
  });

  it('未设置（null）：触发器显「审批策略」中性占位，无档选中', async () => {
    renderApproval({ approvalPolicy: null });
    expect(screen.getByTestId('composer-approval-menu-trigger')).toHaveTextContent('审批策略');
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    expect(
      screen.getByTestId('composer-approval-menu-item-ask_when_needed'),
    ).toHaveAttribute('aria-checked', 'false');
  });

  it('running 期可见可改：快切触发器在场且点选照常上抛（不打断在途轮，暂停钮保留）', async () => {
    const { onControlChange } = renderApproval({}, true);
    const trigger = screen.getByTestId('composer-approval-menu-trigger');
    expect(trigger).toHaveTextContent('请求批准');
    await userEvent.click(trigger);
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-accept_edits'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'accept_edits' });
    // 暂停（打断）钮保留不动：运行单钮语义不被新控件影响
    expect(screen.getByTestId('composer-stop')).toBeInTheDocument();
  });

  it('与 steer 队列/模型/会话配置并存（running 态三控件齐在场）：队列管消息、快切改 settings，互不影响', async () => {
    const onRemoveSteer = vi.fn();
    const onControlChange = vi.fn();
    render(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={QUEUE}
        onRemoveSteer={onRemoveSteer}
        sessionControls={{
          thinkingLevel: 'medium',
          approvalPolicy: 'ask_when_needed',
          onControlChange,
        }}
        modelSelector={{
          value: 'm-1',
          label: 'GLM-5.4',
          options: [{ value: 'm-1', label: 'GLM-5.4' }],
          onModelChange: vi.fn(),
        }}
      />,
    );
    // 队列在场（条目渲染不因新控件回归），摘除回调照常
    expect(screen.getAllByTestId('steer-queue-item')).toHaveLength(2);
    // 四个控件触发器并存（提交去向/会话配置/审批快切/模型快切——running 期全可见）
    expect(screen.getByTestId('composer-plan-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('composer-approval-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('composer-model-menu-trigger')).toBeInTheDocument();
    expect(screen.getByTestId('composer-controls-menu-trigger')).toBeInTheDocument();
    fireEvent.click(screen.getAllByTestId('steer-queue-remove')[0] as HTMLElement);
    expect(onRemoveSteer).toHaveBeenCalledWith('q-1');
    // 运行中快切照常可改（队列管消息、控件改 settings 并存无冲突）
    await userEvent.click(screen.getByTestId('composer-approval-menu-trigger'));
    await userEvent.click(screen.getByTestId('composer-approval-menu-item-auto_approve'));
    expect(onControlChange).toHaveBeenCalledWith({ approvalPolicy: 'auto_approve' });
  });
});

describe('Composer 模型选择器常驻（无模型空态引导）', () => {
  it('团队无模型：选择器常驻（触发器=默认模型占位），菜单含空态引导项，点击走 onGo 不调 onModelChange', async () => {
    const onModelChange = vi.fn();
    const onGo = vi.fn();
    render(
      <Composer
        running={false}
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        modelSelector={{
          value: null,
          label: null,
          options: [],
          onModelChange,
          emptyHint: { text: '该团队暂无可用模型——请在供应商管理为团队添加模型', onGo },
        }}
      />,
    );
    // 常驻：无模型也渲染（触发器 pill=默认模型占位）
    const trigger = screen.getByTestId('composer-model-menu-trigger');
    expect(trigger).toHaveTextContent('默认模型');
    await userEvent.click(trigger);
    expect(screen.getByRole('menuitem', { name: /默认模型/ })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    // 空态引导项上墙，点击走 onGo（不触发模型切换回调）
    await userEvent.click(screen.getByRole('menuitem', { name: /该团队暂无可用模型/ }));
    expect(onGo).toHaveBeenCalledTimes(1);
    expect(onModelChange).not.toHaveBeenCalled();
  });
});

// ---- 期B B3 steer 多模态（运行期补图走 POST /steer 注入当前轮） ----

describe('Composer steer 多模态', () => {
  function renderRunningWithUpload(upload: (file: File) => Promise<UploadAck>) {
    const onSend = vi.fn();
    const onSteer = vi.fn();
    render(
      <Composer
        running
        onSend={onSend}
        onSteer={onSteer}
        onCancel={vi.fn()}
        upload={upload}
      />,
    );
    return { onSend, onSteer };
  }

  it('运行期附件入口在场：带已上传图片草稿提交 → onSteer 携带附件元数据、草稿清空', async () => {
    const upload = vi.fn().mockResolvedValue({
      id: 'att-1',
      kind: 1,
      mime: 'image/png',
      size: 2n,
      digest: 'd',
    } satisfies UploadAck);
    const { onSend, onSteer } = renderRunningWithUpload(upload);
    // 运行期附件入口在场（B3 前附件钮 running 期隐藏）
    expect(screen.getByTestId('attachment-input')).toBeInTheDocument();
    const input = screen.getByTestId('attachment-input') as HTMLInputElement;
    fireEvent.change(input, { target: { files: [new File(['x'], 'steer.png', { type: 'image/png' })] } });
    // 等上传回执落定（chip ready）
    await waitFor(() => expect(screen.getByText('✓')).toBeInTheDocument());
    fireEvent.change(screen.getByLabelText('消息输入框'), { target: { value: '看这张补充图' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledTimes(1);
    const [text, atts] = onSteer.mock.calls[0] as unknown as [string, MessageAttachment[]];
    expect(text).toBe('看这张补充图');
    expect(atts).toHaveLength(1);
    expect(atts[0]?.id).toBe('att-1');
    expect(atts[0]?.kind).toBe(1);
    expect(onSend).not.toHaveBeenCalled();
    // 草稿随注入清空
    expect(screen.queryByTestId('attachment-chips')).not.toBeInTheDocument();
  });

  it('纯文本运行期提交走 onSteer（默认去向=注入当前轮第三参；附件恒双参 B3 形态不变）', () => {
    const { onSteer } = renderRunningWithUpload(vi.fn().mockResolvedValue({} as UploadAck));
    fireEvent.change(screen.getByLabelText('消息输入框'), { target: { value: '排队文本' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0]?.[0]).toBe('排队文本');
    expect(onSteer.mock.calls[0]?.[1]).toBeUndefined();
    expect(onSteer.mock.calls[0]?.[2]).toBe('injectNow');
  });
});

// ---- 提交去向菜单（item 331 Q1：chips 常驻行退役——发送钮旁去向菜单承载三态）----

describe('Composer 提交去向菜单（item 331 Q1）', () => {
  /** 打开去向菜单并点选目标项（testid 沿用 plan 值锚：composer-plan-menu-item-*）。 */
  function pickPlan(plan: string) {
    fireEvent.click(screen.getByTestId('composer-plan-menu-trigger'));
    fireEvent.click(screen.getByTestId(`composer-plan-menu-item-${plan}`));
  }

  it('运行期渲染去向菜单触发器（默认注入当前轮回显）；菜单三项词表在场（默认项勾选）；空闲不渲染', () => {
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />,
    );
    const trigger = screen.getByTestId('composer-plan-menu-trigger');
    expect(trigger).toHaveTextContent('注入当前轮');
    // 菜单展开：三项 = 注入当前轮（默认勾选）/ 排队 / 下一轮优先
    fireEvent.click(trigger);
    expect(screen.getByTestId('composer-plan-menu-item-injectNow')).toHaveAttribute(
      'aria-checked',
      'true',
    );
    expect(screen.getByTestId('composer-plan-menu-item-queue').textContent).toContain('排队');
    expect(screen.getByTestId('composer-plan-menu-item-nextRound').textContent).toContain(
      '下一轮优先',
    );
    // 空闲（send 通道）不渲染去向菜单
    rerender(<Composer running={false} onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.queryByTestId('composer-plan-menu-trigger')).not.toBeInTheDocument();
  });

  it('默认注入当前轮：运行中提交携带第三参 injectNow；选排队回单参（FIFO 兼容形态）；选下一轮优先携带 nextRound', () => {
    const onSteer = vi.fn();
    render(<Composer running onSend={vi.fn()} onSteer={onSteer} onCancel={vi.fn()} />);
    const box = screen.getByLabelText('消息输入框');
    // 默认注入当前轮：POST /steer（第三参携带）
    fireEvent.change(box, { target: { value: '注入文本' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledWith('注入文本', undefined, 'injectNow');
    // 选排队：单参（既有 FIFO 兼容形态）
    pickPlan('queue');
    fireEvent.change(box, { target: { value: '排队文本' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledWith('排队文本');
    // 选下一轮优先：第三参携带
    pickPlan('nextRound');
    fireEvent.change(box, { target: { value: '优先任务' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledWith('优先任务', undefined, 'nextRound');
  });

  it('粘性保持：rerender 不重置去向选择，触发器诚实回显当前选择', () => {
    const onSteer = vi.fn();
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={onSteer} onCancel={vi.fn()} />,
    );
    pickPlan('queue');
    rerender(<Composer running onSend={vi.fn()} onSteer={onSteer} onCancel={vi.fn()} />);
    expect(screen.getByTestId('composer-plan-menu-trigger')).toHaveTextContent('排队');
    fireEvent.change(screen.getByLabelText('消息输入框'), { target: { value: 'x' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledWith('x');
  });

  it('非默认去向徽标：显式选排队/下一轮优先时发送钮旁出现徽标并跟随切换；回默认注入即消失', () => {
    render(<Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />);
    // 默认注入当前轮：无徽标
    expect(screen.queryByTestId('composer-send-plan-badge')).not.toBeInTheDocument();
    // 选排队：徽标在场
    pickPlan('queue');
    expect(screen.getByTestId('composer-send-plan-badge')).toHaveTextContent('排队');
    // 切下一轮优先：徽标跟随
    pickPlan('nextRound');
    expect(screen.getByTestId('composer-send-plan-badge')).toHaveTextContent('下一轮优先');
    // 回默认：徽标消失
    pickPlan('injectNow');
    expect(screen.queryByTestId('composer-send-plan-badge')).not.toBeInTheDocument();
  });

  it('提交钮 label 随去向回显（注入当前轮/排队发送/下一轮优先直发）；与队列行注入钮全称互不冲突', () => {
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} />,
    );
    const box = screen.getByLabelText('消息输入框');
    fireEvent.change(box, { target: { value: 'x' } });
    expect(screen.getByRole('button', { name: '注入当前轮' })).toBeInTheDocument();
    pickPlan('nextRound');
    expect(screen.getByRole('button', { name: '下一轮优先直发' })).toBeInTheDocument();
    pickPlan('queue');
    expect(screen.getByRole('button', { name: '排队发送' })).toBeInTheDocument();
    // 队列行注入钮全称与提交钮短名互不冲突（getByRole 全串匹配）
    rerender(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={[{ id: 'q-1', text: '排队' }]}
        onSteerNow={vi.fn()}
        canSteerNow
      />,
    );
    expect(screen.getByRole('button', { name: '排队发送' })).toBeInTheDocument();
    expect(screen.getByTestId('steer-queue-insert-now')).toBeInTheDocument();
  });

  it('审批挂起降噪：去向菜单锁定强制排队（粘性注入被覆盖、提交单参不 steer）、占位/队列头文案分流、无徽标', () => {
    const onSteer = vi.fn();
    render(
      <Composer
        running
        approvalPending
        onSend={vi.fn()}
        onSteer={onSteer}
        onCancel={vi.fn()}
        steerQueue={[{ id: 'q-1', text: '排队A' }]}
      />,
    );
    // 触发器锁定：disabled + 强制排队文案回显（可访问名仍「发送去向」）
    const trigger = screen.getByTestId('composer-plan-menu-trigger') as HTMLButtonElement;
    expect(trigger.disabled).toBe(true);
    expect(trigger).toHaveTextContent('排队（审批结束后自动处理）');
    // 粘性 injectNow（默认）被强制 queue：提交单参（不携带 steer 第三参）
    fireEvent.change(screen.getByLabelText('消息输入框'), { target: { value: '挂起中提交' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledWith('挂起中提交');
    // 占位文案分流（审批口径）
    expect(
      (screen.getByLabelText('消息输入框') as HTMLTextAreaElement).placeholder,
    ).toBe('等待审批中——输入将排队，审批结束后自动处理');
    // 队列头文案分流（审批结束后自动处理）
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('审批结束后自动处理');
    // 挂起强制 queue 不是「选中」：无徽标
    expect(screen.queryByTestId('composer-send-plan-badge')).not.toBeInTheDocument();
  });

  it('审批 resolve 恢复：队列头回「下轮自动处理」、去向菜单解禁（粘性选择回到回显）', () => {
    const { rerender } = render(
      <Composer
        running
        approvalPending
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={[{ id: 'q-1', text: '排队A' }]}
      />,
    );
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('审批结束后自动处理');
    expect(
      (screen.getByTestId('composer-plan-menu-trigger') as HTMLButtonElement).disabled,
    ).toBe(true);
    rerender(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={[{ id: 'q-1', text: '排队A' }]}
      />,
    );
    expect(screen.getByTestId('steer-queue-count').textContent).toContain('下轮自动处理');
    expect(
      (screen.getByTestId('composer-plan-menu-trigger') as HTMLButtonElement).disabled,
    ).toBe(false);
    expect(screen.getByTestId('composer-plan-menu-trigger')).toHaveTextContent('注入当前轮');
  });

  it('附件草稿在场：触发器锁定显示「附件随本轮」（B3 诚实回显），不出徽标、提交恒双参', async () => {
    const onSteer = vi.fn();
    const upload = vi.fn().mockResolvedValue({
      id: 'att-9',
      kind: 2,
      mime: 'text/plain',
      size: 2n,
      digest: 'd',
    } satisfies UploadAck);
    render(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={onSteer}
        onCancel={vi.fn()}
        upload={upload}
      />,
    );
    fireEvent.change(screen.getByTestId('attachment-input') as HTMLInputElement, {
      target: { files: [new File(['x'], 'doc.txt', { type: 'text/plain' })] },
    });
    await waitFor(() => expect(screen.getByText('✓')).toBeInTheDocument());
    const trigger = screen.getByTestId('composer-plan-menu-trigger') as HTMLButtonElement;
    expect(trigger).toHaveTextContent('附件随本轮');
    expect(trigger.disabled).toBe(true);
    expect(screen.queryByTestId('composer-send-plan-badge')).not.toBeInTheDocument();
    // 提交：附件恒注入当前轮（既有双参形态——宿主页 attachments 臂直发，不读 plan）
    fireEvent.change(screen.getByLabelText('消息输入框'), { target: { value: '带附件' } });
    fireEvent.submit(screen.getByTestId('composer'));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0]?.[0]).toBe('带附件');
    expect((onSteer.mock.calls[0]?.[1] as MessageAttachment[]).length).toBe(1);
  });
});

describe('Composer 队列条目编辑回填（draftBackfill 通道）', () => {
  it('编辑钮回调携带条目 id；缺省回调不渲染', () => {
    const onEditSteer = vi.fn();
    const { rerender } = render(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        steerQueue={QUEUE}
        onEditSteer={onEditSteer}
      />,
    );
    const edits = screen.getAllByTestId('steer-queue-edit');
    expect(edits).toHaveLength(2);
    fireEvent.click(edits[1] as HTMLElement);
    expect(onEditSteer).toHaveBeenCalledWith('q-2');
    // 缺省回调：编辑钮不渲染（注入钮/删除钮不受影响）
    rerender(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} steerQueue={QUEUE} />,
    );
    expect(screen.queryByTestId('steer-queue-edit')).not.toBeInTheDocument();
    expect(screen.getAllByTestId('steer-queue-remove')).toHaveLength(2);
  });

  it('draftBackfill seq 递增触发回填+聚焦；同 seq 不重复（用户续改不被抹）', () => {
    const { rerender } = render(
      <Composer running onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} draftBackfill={null} />,
    );
    const box = screen.getByLabelText('消息输入框') as HTMLTextAreaElement;
    rerender(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        draftBackfill={{ text: '改后的草稿', seq: 1 }}
      />,
    );
    expect(box.value).toBe('改后的草稿');
    expect(document.activeElement).toBe(box);
    // 用户续改后旧 seq 重放不回滚
    fireEvent.change(box, { target: { value: '改后的草稿（续写）' } });
    rerender(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        draftBackfill={{ text: '改后的草稿', seq: 1 }}
      />,
    );
    expect(box.value).toBe('改后的草稿（续写）');
    // 新 seq 再次回填（替换式——编辑语义）
    rerender(
      <Composer
        running
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        draftBackfill={{ text: '第二条原文', seq: 2 }}
      />,
    );
    expect(box.value).toBe('第二条原文');
  });
});
