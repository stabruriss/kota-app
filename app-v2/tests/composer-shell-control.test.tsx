import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ComposerShellControl } from '../src/chrome/ComposerShellControl';
import { useShellSwitch } from '../src/hooks/useShellSwitch';
import * as pty from '../src/pty-client';
import * as auth from '../src/lib/local-auth';
import * as magpie from '../src/lib/local-magpie';
import type { AgentStatusEvent } from '../src/types/agent-pty';

vi.hoisted(() => { import.meta.env.VITE_KOTA_LOCAL_ENABLED = '1'; });
const id = 'agent-copper', root = '/fixture/shells';
const detail = { agentId: id, provider: 'claude', model: 'opus', effort: 'high', displayName: 'Copper', nameFields: { given: 'Copper' },
  avatarId: 'a1', skills: ['one'], ghost: 'Ghost', shellRevision: 'r1' } as unknown as pty.ProjectAgentDetail;
const startFresh = vi.fn<(id: string) => Promise<boolean>>(), focusComposer = vi.fn();
let report: (phase: AgentStatusEvent['phase'], cli?: AgentStatusEvent['cli']) => void;

/** The control on the real switch hook, as App joins them. */
function Seat() {
  const [shell, setShell] = useState('claude');
  const [status, setStatus] = useState<Map<string, AgentStatusEvent>>(new Map([[id, { agentId: id, cli: 'claude', cwd: root, running: true, phase: 'firstBytes' }]]));
  report = (phase, cli = 'codex') => act(() => setStatus(new Map([[id, { agentId: id, cli, cwd: root, running: true, phase }]])));
  const { startingShell, switchShell } = useShellSwitch({ projectRoot: root, status, live: new Set([id]), onSaved: next => setShell(next.provider), startFresh });
  return <ComposerShellControl shell={shell} name="Copper" starting={startingShell(id)} onFocusComposer={focusComposer}
    onSwitch={(next, local) => switchShell(id, shell, next, local)} />;
}
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'performance'] });
  startFresh.mockReset().mockImplementation(async () => { report('spawned'); return true; }); focusComposer.mockReset();
  document.elementFromPoint = () => null;
  vi.spyOn(pty, 'supportedShellsStatus').mockResolvedValue([{ id: 'claude', installed: true }, { id: 'codex', installed: true }, { id: 'kimi', installed: false }] as pty.SupportedShellStatus[]);
  vi.spyOn(pty, 'loadProjectAgentDetail').mockResolvedValue(detail);
  vi.spyOn(pty, 'saveProjectAgentDetail').mockImplementation(async request => ({ ...detail, provider: request.provider! }));
  vi.spyOn(auth, 'readLocalAuthAvailability').mockResolvedValue({ schema: 1, summary: 'ready', providers: [] });
  vi.spyOn(auth, 'readLocalModelCatalog').mockResolvedValue({ schema: 1, providers: [
    { providerId: 'fixture', linked: true, models: [{ modelId: 'base', name: 'Base', thinkingLevels: ['off', 'high'] }] }] });
  vi.spyOn(magpie, 'probeMagpie').mockResolvedValue({ settings: { mode: 'local', ip: '', port: 0 }, linked: false, keySaved: false, modelCount: 0, defaultKey: 'fixture' });
  vi.spyOn(window, 'alert').mockImplementation(() => {}); vi.spyOn(window, 'confirm');
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

const settle = () => act(async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); });
const pass = async (ms: number) => { await act(async () => { vi.advanceTimersByTime(ms); }); await settle(); };
const row = (name: string) => screen.getByRole('menuitemradio', { name: new RegExp(`^${name}\\.`) });
const pointer = { pointerId: 1, isPrimary: true, button: 0, buttons: 1, clientX: 10, clientY: 10 };
async function openFan() {
  render(<Seat />); await settle();
  fireEvent.click(screen.getByRole('button', { name: 'Shell: Claude Code' }), { detail: 1 }); await settle();
}

it('lists installed shells and Kota Local, and drops a hold that is let go, leaves its row, or loses the window', async () => {
  await openFan();
  expect(screen.getAllByRole('menuitemradio').map(item => item.querySelector('.composer-shell-name')!.textContent)).toEqual(['Claude Code', 'Codex', 'Kota Local']);
  for (const drop of [() => fireEvent.pointerUp(window, pointer), () => fireEvent.pointerMove(window, { ...pointer, clientX: 90 }), () => fireEvent.blur(window)]) {
    fireEvent.pointerDown(row('Codex'), pointer); await pass(1700);
    expect(row('Codex')).toHaveClass('holding'); expect(row('Codex')).toHaveFocus();
    drop(); expect(row('Codex')).not.toHaveClass('holding');
    await pass(3000);
  }
  fireEvent.keyDown(row('Codex'), { key: 'Enter' }); await pass(1700); fireEvent.keyUp(row('Codex'), { key: 'Enter' }); await pass(3000);
  // The key that opened the fan is still down: its repeats land on a row but are no press of their own.
  fireEvent.keyDown(row('Codex'), { key: 'Enter', repeat: true }); await pass(3000);
  expect(pty.saveProjectAgentDetail).not.toHaveBeenCalled(); expect(startFresh).not.toHaveBeenCalled();
});

it('saves the held shell with its defaults, starts one fresh session, and shows Starting until the first output', async () => {
  let launched!: () => void; startFresh.mockImplementation(() => new Promise(resolve => { launched = () => { report('spawned'); resolve(true); }; }));
  await openFan();
  fireEvent.pointerDown(row('Codex'), pointer); await pass(1900);
  expect(screen.getByRole('button', { name: 'Starting Codex…' })).toBeDisabled();
  launched(); await settle();
  expect(screen.queryByRole('menu')).not.toBeInTheDocument(); expect(focusComposer).toHaveBeenCalledTimes(1);
  expect(pty.saveProjectAgentDetail).toHaveBeenCalledExactlyOnceWith({ agentId: id, projectRoot: root, provider: 'codex', model: 'default', effort: null, restoreShell: true,
    shellRevision: 'r1', displayName: 'Copper', nameFields: { given: 'Copper' }, avatarId: 'a1', skills: ['one'], ghost: 'Ghost' });
  expect(startFresh).toHaveBeenCalledExactlyOnceWith(id);
  expect(screen.getByRole('button', { name: 'Starting Codex…' })).toBeDisabled();
  report('firstBytes'); expect(screen.getByRole('button', { name: 'Shell: Codex' })).toBeEnabled();
  expect(window.confirm).not.toHaveBeenCalled(); expect(window.alert).not.toHaveBeenCalled(); expect(focusComposer).toHaveBeenCalledTimes(1);
});

it('only restarts when the current shell is held', async () => {
  await openFan();
  fireEvent.keyDown(row('Claude Code'), { key: ' ' }); await pass(1900);
  expect(pty.saveProjectAgentDetail).not.toHaveBeenCalled(); expect(startFresh).toHaveBeenCalledExactlyOnceWith(id);
  report('firstBytes', 'claude'); expect(screen.getByRole('button', { name: 'Shell: Claude Code' })).toBeEnabled();
});

it('reports a refused save, keeps the shell and its session, and returns to the composer', async () => {
  vi.mocked(pty.saveProjectAgentDetail).mockRejectedValue('local_config_changed');
  await openFan();
  fireEvent.pointerDown(row('Codex'), pointer); await pass(1900);
  expect(window.alert).toHaveBeenCalledExactlyOnceWith('Switch to Codex failed: local_config_changed');
  expect(startFresh).not.toHaveBeenCalled(); expect(focusComposer).toHaveBeenCalledTimes(2);
  expect(screen.getByRole('button', { name: 'Shell: Claude Code' })).toBeEnabled();
});

it('asks for a model on the first switch to Kota Local, and closing that changes nothing', async () => {
  vi.mocked(pty.saveProjectAgentDetail).mockRejectedValueOnce('model_required').mockRejectedValueOnce('model_required');
  startFresh.mockResolvedValue(true);
  await openFan();
  fireEvent.pointerDown(row('Kota Local'), pointer); await pass(1900);
  fireEvent.click(screen.getByRole('button', { name: 'Close model picker' }));
  expect(window.alert).not.toHaveBeenCalled(); expect(startFresh).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Shell: Claude Code' }), { detail: 1 }); await settle();
  fireEvent.pointerDown(row('Kota Local'), pointer); await pass(1900);
  expect(screen.queryByText('Auto String', { exact: true })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('option', { name: /Base/ })); await settle();
  expect(pty.saveProjectAgentDetail).toHaveBeenLastCalledWith(expect.objectContaining({ provider: 'kota-local', model: 'fixture/base', effort: 'high' }));
  expect(pty.saveProjectAgentDetail).not.toHaveBeenLastCalledWith(expect.objectContaining({ restoreShell: true }));
  expect(startFresh).toHaveBeenCalledExactlyOnceWith(id);
  // The status still held is the replaced Claude Code session's, long past its first output.
  expect(screen.getByRole('button', { name: 'Starting Kota Local…' })).toBeDisabled();
  report('spawned', 'kota-local'); expect(screen.getByRole('button', { name: 'Shell: Kota Local' })).toBeEnabled();
});
