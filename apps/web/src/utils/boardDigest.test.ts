// 留言板注入内容识别单测：摘要两种形态（纯摘要行/尾部拼接）+ 误伤防线（普通文本
// 含关键句式不剥离）+ 非字符串安全回落（终验 D-2 修复锁定）+ 来信信封解析（格式
// 取自 crates/board/src/envelope.rs 渲染函数；落库 parts 按 `\n` 拼接——
// crates/session-store/src/codec.rs event_to_row）。
import { describe, expect, it } from 'vitest';
import { isBoardDigestOnly, splitBoardDigest, splitBoardInjected } from '@/utils/boardDigest';

const DIGEST =
  'Message board: 1 channels, 0 unread notices. Use get_channels/list_threads to browse.';
const READY =
  'The message board is ready (no channels yet). Use the post tool to publish messages in a channel for other sessions to subscribe to, or create one with create_channel.';

describe('splitBoardDigest 留言板摘要剥离', () => {
  it('纯摘要行（resume 空轮独立 user 行——真机 01a2535a ordinal 32）：digest 全文，userText 空', () => {
    const r = splitBoardDigest(DIGEST);
    expect(r.digest).toBe(DIGEST);
    expect(r.userText).toBe('');
  });

  it('零频道形态（The message board is ready 开头）同样识别', () => {
    const r = splitBoardDigest(READY);
    expect(r.digest).toBe(READY);
    expect(r.userText).toBe('');
  });

  it('尾部拼接形态（用户文本+digest 无分隔同行——落库 parts 拼接口径）：剥离摘要保留用户原文', () => {
    const r = splitBoardDigest(`帮我写调研报告${DIGEST}`);
    expect(r.digest).toBe(DIGEST);
    expect(r.userText).toBe('帮我写调研报告');
  });

  it('普通文本含"Message board"字样但非句式开头：不剥离（照常用户气泡）', () => {
    const t = '请帮我把这段话发到 Message board 频道里';
    expect(splitBoardDigest(t).digest).toBeNull();
    expect(splitBoardDigest(t).userText).toBe('');
  });

  it('摘要后带换行内容：只剥离摘要行，换行后的非信封内容保留在 userText（不误删）', () => {
    const t = `开始\n${DIGEST}\n[channel] 某信封正文`;
    const r = splitBoardDigest(t);
    expect(r.digest).toBe(DIGEST);
    expect(r.userText).toBe('开始\n[channel] 某信封正文');
  });

  it('非字符串/空串安全回落 null', () => {
    expect(splitBoardDigest(null).digest).toBeNull();
    expect(splitBoardDigest(42).digest).toBeNull();
    expect(splitBoardDigest('').digest).toBeNull();
  });
});

describe('isBoardDigestOnly 纯摘要行判定（派生层整行滤除）', () => {
  it('纯摘要行（两条固定文案）为真', () => {
    expect(isBoardDigestOnly(DIGEST)).toBe(true);
    expect(isBoardDigestOnly(READY)).toBe(true);
  });

  it('带用户发言 / 摘要后有信封正文：为假（剥离后仍有用户侧内容）', () => {
    expect(isBoardDigestOnly(`帮我写调研报告${DIGEST}`)).toBe(false);
    expect(isBoardDigestOnly(`\n${DIGEST}\n[channel] 某信封正文`)).toBe(false);
  });

  it('无摘要的普通文本 / 非字符串：为假', () => {
    expect(isBoardDigestOnly('帮我写调研报告')).toBe(false);
    expect(isBoardDigestOnly('')).toBe(false);
    expect(isBoardDigestOnly(undefined)).toBe(false);
  });

  it('摘要后来信（本轮无用户发言）：为假——来信行要渲染，派生层不得整行滤除', () => {
    const t = `${DIGEST}\n[board/general] 01a25dfa-ee08-71b5-a34c-55271f2ec483 posted a new message: 接口文档已更新`;
    expect(isBoardDigestOnly(t)).toBe(false);
  });
});

describe('splitBoardInjected 来信信封剥离（留言板来信不渲染在用户气泡里）', () => {
  const AUTHOR = '01a25dfa-ee08-71b5-a34c-55271f2ec483';
  const LETTER = `[board/general] ${AUTHOR} posted a new message: 接口文档已更新\n请 review 后合并`;
  const LETTER2 = `[board/ops] 01a25dfa-ee1c-717c-9e08-94c442a77147 posted a new message: 今晚 22:00 例行发布`;

  it('用户文本 + 摘要 + 多封来信（落库形态）：信封逐封解析出列，气泡只剩用户原文', () => {
    const t = `帮我看看频道里有什么\n${DIGEST}\n${LETTER}\n${LETTER2}`;
    const r = splitBoardInjected(t);
    expect(r.digest).toBe(DIGEST);
    expect(r.userText).toBe('帮我看看频道里有什么');
    expect(r.envelopes).toEqual([
      {
        kind: 'board',
        target: 'general',
        author: AUTHOR,
        // 预览 = 首行冒号后的正文 + 续行
        preview: '接口文档已更新\n请 review 后合并',
        raw: LETTER,
      },
      {
        kind: 'board',
        target: 'ops',
        author: '01a25dfa-ee1c-717c-9e08-94c442a77147',
        preview: '今晚 22:00 例行发布',
        raw: LETTER2,
      },
    ]);
  });

  it('只有来信的行（无用户发言、无摘要）：userText 空、不出气泡', () => {
    const r = splitBoardInjected(`${LETTER}\n${LETTER2}`);
    expect(r.digest).toBeNull();
    expect(r.userText).toBe('');
    expect(r.envelopes.map((e) => e.target)).toEqual(['general', 'ops']);
  });

  it('线程回复形态 `[thread {root}] {author} replied:`（envelope.rs 第二渲染函数）', () => {
    const t = `[thread 42] ${AUTHOR} replied: 同意，按方案 A 走\n补充：下周一前完成`;
    const r = splitBoardInjected(t);
    expect(r.envelopes).toEqual([
      {
        kind: 'thread',
        target: '42',
        author: AUTHOR,
        preview: '同意，按方案 A 走\n补充：下周一前完成',
        raw: t,
      },
    ]);
    expect(r.userText).toBe('');
  });

  it('预览续行原样归入该封信封（多行正文 / 超长截断标记行）——不串到用户原文也不串到下一封', () => {
    const long = `第一段\n[...truncated. Use read_post for the rest.]\n末段`;
    const t = `帮我看看\n${DIGEST}\n[board/general] ${AUTHOR} posted a new message: ${long}\n${LETTER2}`;
    const r = splitBoardInjected(t);
    expect(r.userText).toBe('帮我看看');
    expect(r.envelopes[0]?.preview).toBe(long);
    expect(r.envelopes[1]?.preview).toBe('今晚 22:00 例行发布');
  });

  it('首封信封之后的普通行归末封信封的预览（信封无终止标记；落库序信封恒在尾部——其后只会是信封正文）', () => {
    const t = `${LETTER2}\n用户追加的一行`;
    const r = splitBoardInjected(t);
    expect(r.userText).toBe('');
    expect(r.envelopes[0]?.preview).toBe('今晚 22:00 例行发布\n用户追加的一行');
  });

  it('误伤防线：句式出现在行中而非行首 / 频道名含方括号时不误判', () => {
    const quoted = `我看到日志里写着 [board/x] someone posted a new message: hi，这是什么`;
    const r = splitBoardInjected(quoted);
    expect(r.envelopes).toEqual([]);
    expect(r.userText).toBe(quoted);
    // 频道名含 `]`：以「] {作者} posted」收口
    const odd = `[board/ann[ounce]] ${AUTHOR} posted a new message: hi`;
    expect(splitBoardInjected(odd).envelopes[0]?.target).toBe('ann[ounce]');
  });

  it('普通消息（无任何注入）：userText 即原文，envelopes 空', () => {
    const r = splitBoardInjected('  帮我写调研报告\n第二行  ');
    expect(r).toEqual({ userText: '帮我写调研报告\n第二行', digest: null, envelopes: [] });
  });

  it('splitBoardDigest 兼容口径：无摘要返回空 userText（调用方回落原文）；有摘要时信封同剥', () => {
    expect(splitBoardDigest('普通文本')).toEqual({ userText: '', digest: null });
    expect(splitBoardDigest(`${LETTER}`).digest).toBeNull();
    const r = splitBoardDigest(`问题\n${DIGEST}\n${LETTER}`);
    expect(r).toEqual({ userText: '问题', digest: DIGEST });
  });

  it('非字符串安全回落', () => {
    for (const v of [null, undefined, 42, '']) {
      expect(splitBoardInjected(v)).toEqual({ userText: '', digest: null, envelopes: [] });
    }
  });
});
