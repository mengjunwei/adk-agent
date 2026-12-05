import js from '@eslint/js';
import globals from 'globals';
import reactHooks from 'eslint-plugin-react-hooks';
import reactRefresh from 'eslint-plugin-react-refresh';
import tseslint from 'typescript-eslint';

export default tseslint.config(
  { ignores: ['dist', 'src/api/types'] },
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ['**/*.{ts,tsx}'],
    languageOptions: { ecmaVersion: 2022, globals: globals.browser },
    plugins: { 'react-hooks': reactHooks, 'react-refresh': reactRefresh },
    rules: {
      ...reactHooks.configs.recommended.rules,
      'react-refresh/only-export-components': 'off',
      // 硬规则：业务代码零 Tauri API 依赖，唯一例外 main.tsx
      'no-restricted-imports': [
        'error',
        {
          paths: [
            {
              name: '@tauri-apps/api/core',
              message: '禁止在业务代码 import Tauri API；桌面开关统一用 main.tsx 导出的 desktopMode',
            },
          ],
          patterns: ['@tauri-apps/api/*'],
        },
      ],
    },
  },
  // 唯一豁免：main.tsx 是全工程唯一允许 import @tauri-apps/api 的位置（Global Constraints）
  {
    files: ['src/main.tsx'],
    rules: { 'no-restricted-imports': 'off' },
  },
);
