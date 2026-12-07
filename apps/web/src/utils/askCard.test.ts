// askCard 纯函数单测：双形态 args 解析（questions JSON 串数组 / 单 question 直挂）、
// 选项双形态归一、提交文本组装组合规则、空校验、拒绝固定文案（真机 DB 实证形态口径）。
import { describe, expect, it } from 'vitest';
import {
  ASK_DECLINED_ANSWER,
  askSubmitReady,
  composeAskAnswer,
  parseAskQuestions,
} from '@/utils/askCard';

describe('parseAskQuestions 双形态解析', () => {
  it('questions JSON 串数组形态：question/header/options[{label,description}]/allow_free_text 全键（真机 DB 形态）', () => {
    const args = {
      questions:
        '[{"question": "这次调研的重点方向是什么?", "header": "调研方向", "options": [{"label": "技术调研", "description": "偏底层实现"}, {"label": "市场调研", "description": "偏用户访谈"}], "allow_free_text": true}]',
    };
    expect(parseAskQuestions(args)).toEqual([
      {
        question: '这次调研的重点方向是什么?',
        header: '调研方向',
        options: [
          { label: '技术调研', description: '偏底层实现' },
          { label: '市场调研', description: '偏用户访谈' },
        ],
        allowFreeText: true,
      },
    ]);
  });

  it('单 question 直挂形态：无标题无选项、恒允许自由文本（schema 声明面/等待表 preview）', () => {
    expect(parseAskQuestions({ question: '周三几点开会？' })).toEqual([
      { question: '周三几点开会？', header: '', options: [], allowFreeText: true },
    ]);
  });

  it('多问队列顺序渲染：逐项保留序（formatPreview 多问顺序展示口径）', () => {
    const args = {
      questions: '[{"question": "第一问"},{"question": "第二问"},{"question": "第三问"}]',
    };
    expect(parseAskQuestions(args).map((q) => q.question)).toEqual(['第一问', '第二问', '第三问']);
  });

  it('questions 直接数组（非串）防御性支持', () => {
    expect(
      parseAskQuestions({ questions: [{ question: '直挂数组' }] }).map((q) => q.question),
    ).toEqual(['直挂数组']);
  });

  it('纯字符串选项归一 {label, description:""}（cortex 运行态 string[] 形态）', () => {
    const args = { questions: '[{"question": "选哪个?", "options": ["甲", "乙"]}]' };
    expect(parseAskQuestions(args)[0]?.options).toEqual([
      { label: '甲', description: '' },
      { label: '乙', description: '' },
    ]);
  });

  it('allow_free_text 缺省 true、显式 false 保留（placeholder 双文案判定锚）', () => {
    const qs = parseAskQuestions({
      questions:
        '[{"question": "只许选"}, {"question": "随意", "allow_free_text": false}, {"question": "默认", "allow_free_text": true}]',
    });
    expect(qs.map((q) => q.allowFreeText)).toEqual([true, false, true]);
  });

  it('questions 坏串不吞 question 直挂兜底；全空返回空数组', () => {
    expect(parseAskQuestions({ questions: '{not-json', question: '兜底问' }).map((q) => q.question)).toEqual([
      '兜底问',
    ]);
    expect(parseAskQuestions({ questions: '[{"question":""}]', question: '' })).toEqual([]);
  });

  it('null / 空对象 / 无关键返回空数组（回落纯文本形态的判空锚）', () => {
    expect(parseAskQuestions(null)).toEqual([]);
    expect(parseAskQuestions({})).toEqual([]);
    expect(parseAskQuestions({ other: 1 })).toEqual([]);
  });
});

describe('composeAskAnswer 提交文本组装（后端仅收字符串的组合规则）', () => {
  const opt = { label: '标准版', description: '' };
  it('选项 + 补充说明 → 「label；说明」单串（任务示例口径）', () => {
    expect(composeAskAnswer(opt, ' 面向学生 ')).toBe('标准版；面向学生');
  });
  it('仅选项 → label；仅补充说明 → trim 后说明（补充说明独立回答）', () => {
    expect(composeAskAnswer(opt, '  ')).toBe('标准版');
    expect(composeAskAnswer(null, ' 都不是，用方案 C ')).toBe('都不是，用方案 C');
  });
  it('两者皆空 → null（提交禁用——与后端空白 4101 拒收口径对称）', () => {
    expect(composeAskAnswer(null, '   ')).toBeNull();
    expect(composeAskAnswer(null, '')).toBeNull();
  });
});

describe('askSubmitReady 空校验', () => {
  it('选了选项或写了说明即就绪；两者皆空禁用', () => {
    expect(askSubmitReady(null, '')).toBe(false);
    expect(askSubmitReady(null, '  ')).toBe(false);
    expect(askSubmitReady({ label: 'A', description: '' }, '')).toBe(true);
    expect(askSubmitReady(null, '自由文本')).toBe(true);
  });
});

describe('ASK_DECLINED_ANSWER 拒绝固定文案', () => {
  it('非空白固定串（经 approve 通道注入模型语义可接受）', () => {
    expect(ASK_DECLINED_ANSWER.trim().length).toBeGreaterThan(0);
    expect(ASK_DECLINED_ANSWER).toBe('（用户选择不回答此问题）');
  });
});
