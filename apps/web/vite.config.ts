import { fileURLToPath, URL } from 'node:url';

import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
// vitest 5 起官方推荐从 vitest/config 导入 defineConfig（自带 test 字段类型）
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
  },
  build: { outDir: 'dist', sourcemap: true },
  server: {
    port: 5173,
    strictPort: true,
    // 全接口监听：vite v8 默认 localhost 解析为 IPv6 ::1（浏览器访问 127.0.0.1
    // IPv4 直连失败——dev server 重启后实测踩坑），显式放开双栈。
    host: true,
    // dev /api 代理：转发到本地后端（服务器模式示例端口 8080；ADK_DEV_API_TARGET 可覆盖）。
    // 无代理时 vite SPA fallback 会把 /api/* 以 200 HTML 兜底，sameOriginHealthy 探测
    // 会被误判为同源后端可达，发现链错误归 same-origin。
    proxy: {
      '/api': {
        target: process.env.ADK_DEV_API_TARGET ?? 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
    // 性能基准单独文件，见 Task 10；普通 test 不跑 bench
    exclude: ['src/**/*.bench.{ts,tsx}', 'node_modules/**'],
  },
});
