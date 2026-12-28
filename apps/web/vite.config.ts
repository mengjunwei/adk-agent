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
    // 全响应禁缓存：vite 对源码发 no-cache、对预打包依赖发 max-age=31536000
    // immutable——后者让浏览器把整站旧代码钉在磁盘缓存里，普通刷新零请求
    // 直连旧页面（用户实测：改完刷新仍旧）。dev 阶段一律 no-store，任何刷新
    // 都拿到全新代码（localhost 传输，无缓存性能损失可感）。
    headers: {
      'Cache-Control': 'no-store',
    },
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
  // preview 代理与 dev 代理保持完全一致：生产构建预览（pnpm preview）时后端
  // 联调行为一致，避免无代理时 /api/* 被 SPA fallback 兜底成 HTML、
  // sameOriginHealthy 探测误判为同源后端可达（与上方 dev 代理同因同解）。
  preview: {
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
    // item176 案C 实测负结果（2026-12-28，勿盲切）：pool: 'vmThreads' 全量跑 20 文件
    // 11 用例红（VM 上下文不注入 Node ReadableStream→SSE 面全红；VM 解析器过不了
    // pnpm .pnpm 符号链→ChatPage 面 Cannot find module khroma）——提速 50.7s→14.9s
    // 但过不了全绿；pool: 'forks' + isolate:false 更糟（202 用例红，跨文件状态泄漏）。
    // 复审条件：vitest 升级修掉 vmThreads 全局注入/解析两短板后单点重验。
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
    // 性能基准单独文件，见 Task 10；普通 test 不跑 bench
    exclude: ['src/**/*.bench.{ts,tsx}', 'node_modules/**'],
  },
});
