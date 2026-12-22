import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ComposerModelNote } from '../src/chrome/ComposerModelNote';
import { promptIsIdle, useLatestReply, type ShellModel } from '../src/hooks/useLatestReply';
import * as pty from '../src/pty-client';
import type { AgentStatusEvent, AgentWorkStateEvent } from '../src/types/agent-pty';

const id = 'agent-copper', root = '/fixture/note';
const opened = vi.fn<(command?: string) => void>();
let synced: (event: pty.VioletRoomSyncedEvent) => void;
const running = (phase: AgentStatusEvent['phase'] = 'firstBytes') => new Map<string, AgentStatusEvent>([[id, { agentId: id, cli: 'claude', cwd: root, running: true, phase }]]);

/** The label on the real lookup, as App joins them. */
function Seat({ shell = 'claude', status = started, saved, busy = false }: { shell?: string; status?: Map<string, AgentStatusEvent>; saved?: ShellModel; busy?: boolean }) {
  const latestReply = useLatestReply(root, status);
  const workState = new Map<string, AgentWorkStateEvent>(busy ? [[id, { agentId: id, state: 'working', timestamp: '2026-12-15T00:00:00Z' }]] : []);
  return <ComposerModelNote name="Copper" shell={shell} saved={saved} reply={latestReply(id, shell)}
    onOpenTerminal={command => opened(promptIsIdle({ liveAgents: new Set([id]), status, workState }, id, 'claude') ? command : undefined)} />;
}
const started = running(), untouched = { model: 'default', effort: null };
/** A room sync: the seat's session by its log, and one reply from `from`. */
const sync = (session: string, from = session, startedAt = performance.now()) => act(() => synced({ request: { projectRoot: root }, startedAt, state: {
  sources: [{ agentId: id, shell: 'claude', sessionId: session, status: 'synced' }],
  messages: [{ id: 'm1', agentId: id, shell: 'claude', sessionId: from, role: 'assistant', kind: 'message', timestamp: '2026-12-15T00:00:00Z', text: 'Done', model: 'claude-opus-5-5', effort: 'xhigh' }],
} as unknown as pty.VioletRoomState }));
const label = () => screen.getByRole('button', { name: /^(latest reply|set to) / }).textContent;

beforeEach(() => {
  opened.mockReset();
  vi.spyOn(pty, 'onVioletRoomSynced').mockImplementation(async listener => { synced = listener; return async () => {}; });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('shows nothing until a configuration is read, then that, then what the current session answered with', () => {
  const { rerender } = render(<Seat saved={{}} />);
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
  rerender(<Seat saved={untouched} />);
  expect(label()).toBe('set to default · default');
  rerender(<Seat saved={{ model: 'sonnet', effort: 'high' }} />);
  expect(label()).toBe('set to sonnet · high');
  sync('s1');
  expect(label()).toBe('latest reply claude-opus-5-5 · xhigh');
});

it('never shows a reply from another session, another shell, or before a restart', () => {
  const { rerender } = render(<Seat saved={untouched} />);
  sync('s2', 's1');
  expect(label()).toBe('set to default · default');
  sync('s1');
  rerender(<Seat shell="codex" saved={untouched} />);
  expect(label()).toBe('set to default · default');
  const beforeRestart = performance.now() - 1;
  rerender(<Seat status={running('spawned')} saved={untouched} />);
  expect(label()).toBe('set to default · default');
  // Asked for before the restart, answered after it: still the old session.
  sync('s1', 's1', beforeRestart);
  expect(label()).toBe('set to default · default');
  sync('s1');
  expect(label()).toBe('latest reply claude-opus-5-5 · xhigh');
});

it('shows what the harness reported by hook without a prefix, and is back to the reply without it', () => {
  const { rerender } = render(<Seat shell="codex" saved={untouched} />);
  const hooked = (at: string, hook: Partial<pty.VioletHookModel> | null, reply?: { at: string; model: string }) => act(() => synced({ request: { projectRoot: root }, startedAt: performance.now(), state: {
    sources: [{ agentId: id, shell: 'codex', sessionId: 's1', status: 'synced' }],
    hookModels: hook ? [{ agentId: id, shell: 'codex', at, model: 'gpt-a', ...hook }] : undefined,
    messages: reply ? [{ id: reply.at, agentId: id, shell: 'codex', sessionId: 's1', role: 'assistant', kind: 'message', timestamp: reply.at, text: 'Done', model: reply.model, effort: 'high' }] : [],
  } as unknown as pty.VioletRoomState }));
  const text = () => screen.getByRole('button').textContent;
  hooked('2026-12-16T00:00:01Z', {});
  expect(text()).toBe('gpt-a');
  // A reply of the same model, newer than the hook line of its turn: still no prefix. Codex's hook has no effort, so the reply's is shown.
  hooked('2026-12-16T00:00:01Z', {}, { at: '2026-12-16T00:00:02Z', model: 'gpt-a' });
  expect(text()).toBe('gpt-a · high');
  hooked('2026-12-16T00:00:01Z', {}, { at: '2026-12-16T00:00:03Z', model: 'gpt-b' });
  expect(text()).toBe('latest reply gpt-b · high');
  hooked('2026-12-16T00:00:04Z', { effort: 'low' });
  expect(text()).toBe('gpt-a · low');
  hooked('', null);
  expect(text()).toBe('latest reply gpt-b · high');
  hooked('2026-12-16T00:00:05Z', {});
  rerender(<Seat shell="codex" status={running('spawned')} saved={untouched} />);
  expect(text()).toBe('set to default · default');
});

it('explains itself, and opens the terminal with the command of the shell', () => {
  const { rerender } = render(<Seat shell="antigravity" saved={untouched} />);
  fireEvent.click(screen.getByRole('button', { name: /^set to/ }));
  expect(screen.getByRole('dialog', { name: 'Copper is running in Antigravity CLI' })).toHaveTextContent('Change model with /model.');
  rerender(<Seat shell="opencode" saved={untouched} />);
  expect(screen.getByRole('dialog', { name: 'Copper is running in OpenCode CLI' })).toHaveTextContent('Change model with /models.');
  fireEvent.click(screen.getByRole('button', { name: 'Back' }));
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument(); expect(opened).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: /^set to/ }));
  fireEvent.click(screen.getByRole('button', { name: 'Open terminal' }));
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument(); expect(opened).toHaveBeenCalledExactlyOnceWith('/models');
});

it('types nothing while the agent is working or has not started up', () => {
  const { rerender } = render(<Seat busy saved={untouched} />);
  for (const next of [null, <Seat status={running('spawned')} saved={untouched} />]) {
    if (next) rerender(next);
    fireEvent.click(screen.getByRole('button', { name: /^set to/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Open terminal' }));
    expect(opened).toHaveBeenLastCalledWith(undefined);
  }
  expect(opened).toHaveBeenCalledTimes(2);
});
