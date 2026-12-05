import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { App } from '@/App';

describe('App 骨架', () => {
  it('渲染应用标识', () => {
    render(<App />);
    expect(screen.getByText('adk-agent')).toBeInTheDocument();
  });
});
