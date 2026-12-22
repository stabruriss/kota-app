import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import type { ComponentProps } from 'react';
import { InputBar } from '../src/chrome/InputBar';
import { Stage } from '../src/chrome/Stage';
import { foldSoloMarkers, mergeSyncedNativeMessages } from '../src/chrome/VioletRoomPanel';
import * as ptyClient from '../src/pty-client';
import type { VioletChatMessage } from '../src/pty-client';

afterEach(() => vi.restoreAllMocks());

const HINT = 'Solo mode: when on, this agent will not send or receive messages from other agents.';

describe('Solo switch in the composer', () => {
  const bar = (props: Partial<ComponentProps<typeof InputBar>> = {}) => (
    <InputBar value="" onChange={() => {}} targetAgent="alice" onSoloToggle={() => {}} {...props} />
  );

  it('shows the state of the current target and needs a single target', () => {
    const onSoloToggle = vi.fn();
    const view = render(bar({ onSoloToggle }));
    const button = screen.getByRole('button', { name: HINT });
    expect(button).toHaveAttribute('title', HINT);
    expect(button).toHaveAttribute('aria-pressed', 'false');
    expect(view.container.querySelector('.solo-tag')).toBeNull();
    fireEvent.click(button);
    expect(onSoloToggle).toHaveBeenCalledOnce();

    view.rerender(bar({ soloMode: true }));
    expect(button).toHaveAttribute('aria-pressed', 'true');
    expect(within(screen.getByTestId('ib-target-pill')).getByText('SOLO')).toBeInTheDocument();
    expect(view.container.querySelector('.input-bar')).toHaveClass('solo');

    for (const props of [{ broadcastMode: true, broadcastRecipientCount: 2 }, { danceMode: true }, { targetAgent: null }]) {
      view.rerender(bar({ soloMode: true, ...props }));
      expect(button).toBeDisabled();
      expect(view.container.querySelector('.input-bar')).not.toHaveClass('solo');
    }
    view.rerender(bar({ variant: 'embedded' }));
    expect(screen.queryByTestId('ib-solo-tool')).toBeNull();
  });
});

describe('messages Solo mode held back', () => {
  let clock = 0;
  const row = (agentId: string, nativeEventId: string, text: string, extra: Partial<VioletChatMessage> = {}): VioletChatMessage => ({
    id: nativeEventId, sessionId: `actor-${agentId}`, agentId, shell: 'system', role: 'assistant', kind: 'message', text,
    timestamp: new Date(Date.UTC(2026, 5, 6) + ++clock * 1000).toISOString(),
    sourcePath: null, nativeEventId, targetAgentIds: ['alice'], ...extra,
  });
  const marker = (of: VioletChatMessage, released = false) => row(of.agentId, `${of.nativeEventId}:solo${released ? '-delivered' : ''}`,
    released ? 'Delivered after Solo mode ended.' : 'Not delivered: Alice is in Solo mode.',
    { actorIntent: released ? 'delivery-solo-released' : 'delivery-solo' });
  const bus = row('bob', 'agentbus-bob-alice-1', 'Hand-in ready.', { actorIntent: 'handoff' });
  const bbs = row('bbs', 'bbs-mention:1', 'You are replying to a Kota BBS thread from this project.\n\nThread: thread-fable01\nPath: x', { actorIntent: 'bbs-thread' });

  async function room(messages: VioletChatMessage[], props: Partial<ComponentProps<typeof Stage>>) {
    vi.spyOn(ptyClient, 'readVioletRoomCache').mockResolvedValue({
      messages, sources: [], workEvents: [], agentBusReceipts: [], rawLogDir: '', chathistoryDir: '', syncedAt: '2026-06-06T12:00:00.000Z',
    });
    const all: ComponentProps<typeof Stage> = {
      sceneKey: 'conversation', liveAgents: new Set(), tableSlots: ['alice', 'bob'], targetAgent: null, onOpenAgent: vi.fn(),
      centerpiece: 'fire', roomTheme: 'classic', onChangeCenter: vi.fn(), onChangeRoomTheme: vi.fn(),
      projectRoot: `/tmp/fable-solo-${clock}`, groupChatOpen: true, agentMeta: { alice: { name: 'Alice v. Fable', emoji: '', role: '', hue: '' } },
      ...props,
    };
    const view = render(<Stage {...all} />);
    await screen.findByText('Hand-in ready.');
    return { ...view, update: (next: Partial<ComponentProps<typeof Stage>>) => view.rerender(<Stage {...all} {...next} />) };
  }

  it('leaves a room without markers untouched and pairs markers by event id', () => {
    const plain = [bus, bbs];
    expect(foldSoloMarkers(plain).messages).toBe(plain);
    const folded = foldSoloMarkers([bus, marker(bus), bbs, marker(bbs), marker(bus, true)]);
    expect(folded.messages).toEqual([bus, bbs]);
    expect([...folded.held]).toEqual(['bbs-mention:1']);
  });

  it('keeps the markers of two messages sent moments apart', () => {
    const next = row('bob', 'agentbus-bob-alice-2', 'One more question.', { actorIntent: 'handoff' });
    const markers = [marker(bus), marker(next), marker(bus, true), marker(next, true)];
    expect(mergeSyncedNativeMessages([], [bus, next, ...markers])).toHaveLength(6);
  });

  it('offers to deliver each held message, worded by whether Solo is still on', async () => {
    let finish = () => {};
    const onReleaseSolo = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
    const onOpenBbsThread = vi.fn();
    const view = await room([bus, marker(bus), bbs, marker(bbs)], { soloAgents: new Set(['alice']), onReleaseSolo, onOpenBbsThread });
    expect(screen.queryByText('Not delivered: Alice is in Solo mode.')).toBeNull();
    expect(screen.getByText('Not delivered · Alice is in Solo mode')).toBeInTheDocument();
    expect(screen.getByText('BBS thread asks for Alice, but Alice is in Solo mode')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Check BBS' }));
    expect(onOpenBbsThread).toHaveBeenCalledWith('thread-fable01');

    const deliver = screen.getByRole('button', { name: 'Turn off Solo and deliver' });
    fireEvent.click(deliver);
    fireEvent.click(deliver);
    expect(onReleaseSolo.mock.calls).toEqual([['agentbus-bob-alice-1']]);
    await act(async () => finish());
    fireEvent.click(screen.getByRole('button', { name: 'Turn off Solo for Alice and deliver' }));
    expect(onReleaseSolo).toHaveBeenLastCalledWith('bbs-mention:1');
    await act(async () => finish());

    view.update({ soloAgents: new Set(), onReleaseSolo, onOpenBbsThread });
    expect(screen.getByText('Not delivered')).toBeInTheDocument();
    expect(screen.getByText('BBS thread asks for Alice · not delivered')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Deliver now' })).toHaveLength(2);
  });

  it('shows released messages like any other', async () => {
    const view = await room([bus, marker(bus), bbs, marker(bbs), marker(bus, true), marker(bbs, true)], { soloAgents: new Set() });
    expect(screen.getByText('Check this BBS Thread')).toBeInTheDocument();
    expect(view.container.querySelector('.solo-row-btn, .solo-held')).toBeNull();
    expect(screen.queryByText('Delivered after Solo mode ended.')).toBeNull();
  });
});
