import { render, screen } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router';
import { describe, expect, it } from 'vitest';
import { RequireAuth } from '@/router';
import { tokenStore } from '@/auth/tokenStore';

describe('RequireAuth 路由守卫', () => {
  it('未登录访问受保护路由重定向 /login', () => {
    tokenStore.clear();
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('登录页')).toBeInTheDocument();
    expect(screen.queryByText('列表页')).not.toBeInTheDocument();
  });

  it('已登录时渲染 Outlet', () => {
    tokenStore.save('a', 'r');
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/login" element={<div>登录页</div>} />
          <Route element={<RequireAuth />}>
            <Route path="/" element={<div>列表页</div>} />
          </Route>
        </Routes>
      </MemoryRouter>,
    );
    expect(screen.getByText('列表页')).toBeInTheDocument();
  });
});
