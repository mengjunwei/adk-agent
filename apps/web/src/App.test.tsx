import { render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { AppRouter } from '@/router';
import { ApiClientProvider } from '@/api/context';
import { ApiClient } from '@/api/client';

describe('App 路由骨架', () => {
  it('未登录时默认进入登录页', () => {
    const client = new ApiClient({ baseURL: '' });
    render(
      <ApiClientProvider client={client}>
        <MemoryRouter initialEntries={['/']}>
          <AppRouter />
        </MemoryRouter>
      </ApiClientProvider>,
    );
    expect(screen.getByText('登录 adk-agent')).toBeInTheDocument();
  });
});
