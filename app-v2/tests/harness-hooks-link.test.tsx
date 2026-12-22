import { cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';
import { TavernModal } from '../src/chrome/TavernModal';
import * as pty from '../src/pty-client';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('turns reading harness status through hooks off and on from the Link page', async () => {
  vi.spyOn(pty, 'harnessHooksStatus').mockResolvedValue({ enabled: true });
  const save = vi.spyOn(pty, 'saveHarnessHooks').mockImplementation(async enabled => ({ enabled }));
  render(<TavernModal open onClose={() => {}} initialTab="link" />);
  const group = within(screen.getByRole('group', { name: 'Use Hook to read harness status for Codex, Claude Code and Antigravity CLI' }));
  expect(group.getByRole('button', { name: 'On' })).toHaveAttribute('aria-pressed', 'true');
  await userEvent.click(group.getByRole('button', { name: 'Off' }));
  expect(save).toHaveBeenCalledExactlyOnceWith(false);
  expect(await group.findByRole('button', { name: 'Off', pressed: true })).toBeInTheDocument();
});
