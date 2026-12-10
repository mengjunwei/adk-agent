// 留言板摘要信封识别单测：两种形态（纯摘要行/尾部拼接）+ 误伤防线（普通文本
// 含关键句式不剥离）+ 非字符串安全回落（终验 D-2 修复锁定）。
import { describe, expect, it } from 'vitest';
import { isBoardDigestOnly, splitBoardDigest } from '@/utils/boardDigest';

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

  it('摘要后带换行内容：只剥离摘要行，换行后内容保留在 userText（信封正文不误删）', () => {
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
});
