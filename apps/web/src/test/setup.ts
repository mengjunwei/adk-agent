import '@testing-library/jest-dom/vitest';
import { beforeEach } from 'vitest';

// 每个测试之间清空 localStorage，避免 token/baseURL 状态串扰
beforeEach(() => {
  localStorage.clear();
});
