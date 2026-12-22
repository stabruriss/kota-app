/** The room owns the artwork, seat cards and centerpiece. Terminal windows
 *  stay in viewport coordinates in the sibling AgentWindowsLayer. */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { AnimatePresence, motion } from 'framer-motion';
import type { Agent, AgentId, SeatState } from '../types/scene';
import { AGENTS, SCENES, SEAT_IDS, type SceneKey } from '../mock/fixtures';
import { Hearth, type Centerpiece } from './Hearth';
import { ColorPicker } from './ColorPicker';
import { glassFinish, RoomArea } from './RoomView';
import { cameraSetting, computeRoomLayout, DEFAULT_ROOM_VIEW, getRoom, type RoomTheme, type RoomView } from '../lib/room-layout';
import { AgentRibbon } from './AgentRibbon';
import { PrivacyPopover } from './PrivacyPopover';
import type { AgentAtTable, OffTableAgent, WorkingHero } from '../types/agentbar';
import { WorkingHeroPicker } from './WorkingHeroPicker';
import { AgentCommendButton } from './AgentCommendButton';
import { projectAgentNameFields } from './ProjectAgentName';
import { getTitleDef } from '../lib/agent-titles';
import { ProviderBadge } from './ProviderBadge';
import { VioletRoomPanel, trimVioletRoomHistoryCache, type VioletComposerRetryRequest } from './VioletRoomPanel';
import { VioletRoomSearch } from './VioletRoomSearch';
import { ProjectRulesMedal } from './ProjectRulesMedal';
import { ProjectSettings } from './ProjectSettings';
import type { ProjectAgentCommendSource, ProjectAgentRecord, WorkspaceProject } from '../pty-client';
import { avatarClassForAgentFallback, avatarImageStyleForId } from '../lib/hero-avatars';
import { useFileTreeAgentHover } from '../lib/file-tree-agent-hover';
import { MAX_AGENT_SLOTS } from '../lib/agent-slots';
import type { RoomQuoteInsertResult, RoomQuoteReference } from '../lib/room-quote';
import { StageComposerRailHost } from './SidebarRailCollapse';

const ROOM_RESTORE_OVERLAY_DELAY_MS = 500;
const ROOM_RESTORE_PROGRESS_DELAY_MS = 3000;
const SEAT_DRAG_THRESHOLD_PX = 5;
const SEAT_DRAG_HIT_RADIUS_PX = 95;
const EMPTY_UNSUPPORTED_AGENT_PROVIDERS: ReadonlyMap<AgentId, string> = new Map();

function SeatFace({ id, agent, unsupportedProvider }: {
  id: AgentId;
  agent: Agent;
  unsupportedProvider?: string;
}) {
  const fields = agent.nameFields ?? projectAgentNameFields(agent.name);
  const title = getTitleDef(fields.titleId)?.abbr;
  return (
    <div className="seat-front">
      <span
        className={`seat-avatar tavern-avatar-art ${agent.avatarClass ?? providerAvatarClass(id)}`}
        style={avatarImageStyleForId(agent.avatarId)}
        aria-hidden
      />
      <div className="seat-name">
        <span>{title && `${title} `}{fields.given}</span>
        {fields.middle && <span>{fields.middle}</span>}
        {fields.surname && <span>{fields.surname}</span>}
      </div>
      {unsupportedProvider
        ? <span className="seat-unsupported">Unsupported · {unsupportedProvider}</span>
        : <ProviderBadge provider={agent.provider} size={16} />}
    </div>
  );
}

function resetSeatTilt(event: ReactPointerEvent<HTMLDivElement>) {
  event.currentTarget.style.removeProperty('--seat-turn');
}

function tiltSeat(event: ReactPointerEvent<HTMLDivElement>) {
  if (event.pointerType !== 'mouse' || event.buttons) return;
  const card = event.currentTarget;
  const rect = card.getBoundingClientRect();
  const turn = ((event.clientX - rect.left) / rect.width * 2 - 1) * 20;
  card.style.setProperty('--seat-turn', `${turn.toFixed(2)}deg`);
}

function seatReturnPhase() {
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches ? '' : 'returning';
}

function SeatCard({
  id,
  slotId,
  pos,
  state,
  onClick,
  onDoubleClick,
  pill,
  recruitPickerOpen,
  workingHeroes,
  agentMeta,
  liveAgents,
  unavailableHeroIds,
  onOpenRecruitPicker,
  onOpenRecruitDialog,
  onCloseRecruitPicker,
  onIncarnateHero,
  onContextMenu,
  onCommend,
  record,
  fileTreeHover,
  working,
  dreaming,
  unsupportedProvider,
  seatIndex,
  dragging,
}: {
  id: AgentId;
  slotId: string;
  pos: CSSProperties;
  state: SeatState;
  onClick: () => void;
  onDoubleClick?: () => void;
  pill?: boolean;
  recruitPickerOpen?: boolean;
  workingHeroes?: readonly WorkingHero[];
  agentMeta?: Readonly<Record<AgentId, Agent>>;
  liveAgents?: ReadonlySet<AgentId>;
  unavailableHeroIds?: ReadonlySet<AgentId>;
  onOpenRecruitPicker?: () => void;
  onOpenRecruitDialog?: () => void;
  onCloseRecruitPicker?: () => void;
  onIncarnateHero?: (hero: WorkingHero) => void;
  onContextMenu?: (id: AgentId, point: { x: number; y: number }) => void;
  onCommend?: (id: AgentId, source: ProjectAgentCommendSource) => void;
  record?: ProjectAgentRecord;
  fileTreeHover?: boolean;
  working?: boolean;
  dreaming?: boolean;
  unsupportedProvider?: string;
  seatIndex?: number;
  dragging?: 'origin' | 'target-swap' | 'target-move' | null;
}) {
  const [phase, setPhase] = useState<'' | 'resting' | 'returning'>('');
  const resting = phase === 'resting';
  useEffect(() => {
    if (!resting) return;
    const timer = window.setTimeout(() => setPhase(seatReturnPhase()), 2500);
    return () => window.clearTimeout(timer);
  }, [resting]);

  if (state === 'empty') {
    return (
      <div
        className={`seat empty ${recruitPickerOpen ? 'picker-open' : ''} ${dragging === 'target-move' ? 'drop-target drop-move' : ''}`}
        style={recruitPickerOpen ? { ...pos, zIndex: MAX_AGENT_SLOTS + 1 } : pos}
        data-seat-index={seatIndex}
        onMouseEnter={onOpenRecruitDialog ? undefined : onOpenRecruitPicker}
        onMouseLeave={onCloseRecruitPicker}
        onKeyDown={(event) => {
          if (event.key === 'Escape') onCloseRecruitPicker?.();
        }}
      >
        <button
          type="button"
          className="seat-add"
          aria-label="Open seat (add agent)"
          aria-expanded={!!recruitPickerOpen}
          data-testid={`seat-${slotId}`}
          onClick={(event) => {
            event.stopPropagation();
            (onOpenRecruitDialog ?? onOpenRecruitPicker)?.();
          }}
        >
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" aria-hidden>
            <path d="M12 3.5v17M3.5 12h17" />
          </svg>
        </button>
        {!onOpenRecruitDialog && recruitPickerOpen && workingHeroes && onIncarnateHero && (
          <WorkingHeroPicker
            heroes={workingHeroes}
            unavailableHeroIds={unavailableHeroIds ?? liveAgents}
            onSelect={onIncarnateHero}
            testIdPrefix={`incarnate-seat-${slotId}`}
          />
        )}
      </div>
    );
  }
  const agent = agentMeta?.[id] ?? AGENTS[id] ?? {
    name: id,
    emoji: '◇',
    role: 'Working agent',
    hue: 'var(--brass-bright)',
  };
  const effectiveState = working ? 'thinking' : state;
  const unsupported = !!unsupportedProvider;
  const card = (
    <div
      className={[
        'seat',
        phase,
        effectiveState,
        working ? 'working' : '',
        dreaming ? 'dreaming' : '',
        unsupported ? 'unsupported' : '',
        fileTreeHover ? 'file-tree-hover' : '',
        dragging === 'origin' ? 'drag-origin' : '',
        dragging === 'target-swap' ? 'drop-target drop-swap' : '',
        dragging === 'target-move' ? 'drop-target drop-move' : '',
      ].filter(Boolean).join(' ')}
      style={pos}
      {...(resting && { inert: '' })}
      onPointerMove={tiltSeat}
      onPointerDown={resetSeatTilt}
      onPointerLeave={resetSeatTilt}
      data-seat-index={seatIndex}
      onClick={unsupported ? undefined : onClick}
      onDoubleClick={unsupported ? undefined : onDoubleClick}
      onContextMenu={(event) => {
        if (unsupported) {
          event.preventDefault();
          event.stopPropagation();
          return;
        }
        if (!onContextMenu) return;
        event.preventDefault();
        event.stopPropagation();
        onContextMenu(id, { x: event.clientX, y: event.clientY });
      }}
      role="button"
      aria-disabled={unsupported || undefined}
      aria-label={unsupported
        ? `${agent.name} (Unsupported provider: ${unsupportedProvider})`
        : pill
          ? `Switch focus to ${agent.name}`
          : `Open ${agent.name}'s terminal`}
      title={unsupported
        ? `${agent.name} · Unsupported provider: ${unsupportedProvider}`
        : agent.name}
      data-pill={pill ? 'true' : 'false'}
      data-working={working ? 'true' : 'false'}
      data-dreaming={dreaming ? 'true' : 'false'}
      data-testid={`seat-${slotId}`}
    >
      <SeatFace id={id} agent={agent} unsupportedProvider={unsupportedProvider} />
      {!unsupported && (
        <AgentCommendButton
          agentId={id}
          agentName={agent.name}
          source="table-card"
          count={record?.commends}
          onCommend={onCommend}
        />
      )}
    </div>
  );
  // The light is a sibling, so it stays accessible while the card is inert
  // and can't initiate a drag or open the terminal.
  return (
    <>
      {card}
      <div className="seat-light-anchor" style={pos}>
        <button
          type="button"
          className={`seat-light ${phase}`}
          aria-label={`${resting ? 'Restore' : 'Collapse'} ${agent.name}’s card`}
          onClick={() => setPhase(resting ? seatReturnPhase() : 'resting')}
          onAnimationEnd={(event) => {
            if (event.animationName === 'seatBurst') setPhase('');
          }}
        />
      </div>
    </>
  );
}

function useRoomLayout(theme: RoomTheme) {
  const ref = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const area = ref.current!;
    const update = () => {
      const { width, height } = area.getBoundingClientRect();
      setSize(prev => prev.width === width && prev.height === height ? prev : { width, height });
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(area);
    return () => observer.disconnect();
  }, []);
  const room = getRoom(theme);
  const layout = useMemo(
    () => computeRoomLayout(room.data, size.width, size.height),
    [room, size],
  );
  return { ref, room, layout };
}

const ghostTransform = (x: number, y: number) =>
  `translate(${x}px, ${y}px) translate(-50%, -60%) scale(var(--ghost-scale))`;

// ─────────────────────────────────────────────── Stage root ─────
export interface StageProps {
  sceneKey: SceneKey;
  /** Live terminals can be focused directly from the corresponding seat. */
  liveAgents: Set<AgentId>;
  workingAgents?: ReadonlySet<AgentId>;
  workingStartedAt?: ReadonlyMap<AgentId, string>;
  dreamingStatusAgents?: ReadonlySet<AgentId>;
  agentsHydrating?: boolean;
  suppressRoomRestoreOverlay?: boolean;
  agentHydrationProgress?: { completed: number; total: number } | null;
  agentHydrationFailed?: boolean;
  onRetryAgentHydration?: () => void;
  /** W4 — minimized agents for the AgentRibbon taskbar. */
  minimizedAgents?: ReadonlySet<AgentId>;
  /** W4 — recruit-order list for ⌘N shortcuts. */
  shortcutAgentsOrdered?: readonly (AgentId | null)[];
  tableSlots?: readonly (AgentId | null)[];
  offTableAgents?: readonly AgentId[];
  targetAgent: AgentId | null;
  chatFilterTargetAgents?: readonly AgentId[];
  chatFilterOpenRequest?: { agentId: AgentId; nonce: number } | null;
  privateAgents?: ReadonlySet<AgentId>;
  privacyControlsEnabled?: boolean;
  soloAgents?: ReadonlySet<AgentId>;
  onReleaseSolo?: (eventId: string) => Promise<void>;
  onOpenBbsThread?: (threadId: string | null) => void;
  onOpenAgent: (id: AgentId) => void;
  onOpenRibbonAgent?: (id: AgentId) => void;
  onTogglePrivacyAgent?: (id: AgentId) => void;
  onToggleAllPrivacy?: () => void;
  onAgentContextMenu?: (
    id: AgentId,
    point: { x: number; y: number },
    source?: ProjectAgentCommendSource,
  ) => void;
  onCommendAgent?: (id: AgentId, source: ProjectAgentCommendSource) => void;
  centerpiece: Centerpiece;
  roomTheme: RoomTheme;
  roomView?: RoomView;
  onChangeRoomView?: (view: RoomView) => void;
  onChangeCenter: (c: Centerpiece) => void;
  onChangeRoomTheme: (theme: RoomTheme) => void;
  workingHeroes?: readonly WorkingHero[];
  agentMeta?: Readonly<Record<AgentId, Agent>>;
  unsupportedAgentProviders?: ReadonlyMap<AgentId, string>;
  agentRecords?: Readonly<Record<AgentId, ProjectAgentRecord>>;
  projectName?: string | null;
  projectId?: string;
  workspace?: WorkspaceProject | null;
  onIncarnateHero?: (hero: WorkingHero, seatIndex?: number) => void;
  onOpenAgentAdd?: () => void;
  onOpenAgentSlotAdd?: (seatIndex: number) => void;
  /** Drag one seat card onto another to swap their positions. */
  onSwapSeats?: (fromIndex: number, toIndex: number) => void;
  unavailableHeroIds?: ReadonlySet<AgentId>;
  recruitSeatIndex?: number | null;
  onRecruitSeatIndexChange?: (index: number | null) => void;
  /** Double-click seat / ribbon → focus terminal. */
  onDblClickAgent?: (id: AgentId) => void;
  onOpenAgentTerminal?: (id: AgentId) => void;
  onOpenLocalWorkbench?: (id: AgentId, section?: 'queue') => void;
  localQueueGuards?: ReadonlySet<string>;
  onRefreshAgentSession?: (id: AgentId) => void;
  onRetryComposerMessage?: (request: VioletComposerRetryRequest) => boolean | void | Promise<boolean | void>;
  onQuoteMessage?: (quote: RoomQuoteReference) => RoomQuoteInsertResult;
  /** Group chat overlay. */
  groupChatOpen?: boolean;
  danceActive?: boolean;
  chatFilterActive?: boolean;
  showAgentToAgentMessages?: boolean;
  groupChatUnreadCount?: number;
  unreadAgentIds?: ReadonlySet<AgentId>;
  onToggleGroupChat?: () => void;
  onChatFilterActiveChange?: (active: boolean) => void;
  onShowAgentToAgentMessagesChange?: (show: boolean) => void;
  projectRoot?: string | null;
  projectRulesDir?: string | null;
  children?: ReactNode;
  composer?: ReactNode;
  composerFooter?: ReactNode;
  broadcastPopover?: ReactNode;
}

export function Stage({
  sceneKey,
  liveAgents,
  workingAgents,
  workingStartedAt,
  dreamingStatusAgents,
  agentsHydrating = false,
  suppressRoomRestoreOverlay = false,
  agentHydrationProgress,
  agentHydrationFailed = false,
  onRetryAgentHydration,
  minimizedAgents,
  shortcutAgentsOrdered,
  tableSlots: tableSlotsProp,
  offTableAgents: offTableAgentsProp,
  targetAgent,
  chatFilterTargetAgents = [],
  chatFilterOpenRequest,
  privateAgents,
  privacyControlsEnabled = false,
  soloAgents,
  onReleaseSolo,
  onOpenBbsThread,
  onOpenAgent,
  onOpenRibbonAgent,
  onTogglePrivacyAgent,
  onToggleAllPrivacy,
  onAgentContextMenu,
  onCommendAgent,
  centerpiece,
  roomTheme,
  roomView = DEFAULT_ROOM_VIEW,
  onChangeRoomView,
  onChangeCenter,
  onChangeRoomTheme,
  workingHeroes = [],
  agentMeta,
  unsupportedAgentProviders = EMPTY_UNSUPPORTED_AGENT_PROVIDERS,
  agentRecords,
  projectName,
  projectId,
  workspace,
  onIncarnateHero,
  onOpenAgentAdd,
  onOpenAgentSlotAdd,
  onSwapSeats,
  unavailableHeroIds,
  recruitSeatIndex: recruitSeatIndexProp,
  onRecruitSeatIndexChange,
  onDblClickAgent,
  onOpenAgentTerminal,
  onOpenLocalWorkbench,
  localQueueGuards,
  onRefreshAgentSession,
  onRetryComposerMessage,
  onQuoteMessage,
  groupChatOpen = false,
  danceActive = false,
  chatFilterActive: chatFilterActiveProp,
  showAgentToAgentMessages: showAgentToAgentMessagesProp,
  groupChatUnreadCount = 0,
  unreadAgentIds,
  onToggleGroupChat,
  onChatFilterActiveChange,
  onShowAgentToAgentMessagesChange,
  projectRoot,
  projectRulesDir,
  children,
  composer,
  composerFooter,
  broadcastPopover,
}: StageProps) {
  // Stage stays mounted when the room is minimized. Only a project change
  // releases its expanded history, not Cmd+9, filters, scrolling or Latest.
  const previousRoomProject = useRef(projectRoot);
  useLayoutEffect(() => {
    if (previousRoomProject.current !== projectRoot) {
      trimVioletRoomHistoryCache(previousRoomProject.current);
      previousRoomProject.current = projectRoot;
    }
  }, [projectRoot]);
  const [privacyOpen, setPrivacyOpen] = useState(false);
  const danceSeatClick = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancelDanceSeatClick = useCallback(() => {
    if (danceSeatClick.current) clearTimeout(danceSeatClick.current);
    danceSeatClick.current = null;
  }, []);
  useEffect(() => cancelDanceSeatClick, [danceActive, projectRoot, cancelDanceSeatClick]);
  const openSeatAgent = (id: AgentId) => {
    if (agentsHydrating) return;
    if (!danceActive) { onOpenAgent(id); return; }
    cancelDanceSeatClick();
    danceSeatClick.current = setTimeout(() => { danceSeatClick.current = null; onOpenAgent(id); }, 220);
  };
  const [projectRulesOpen, setProjectRulesOpen] = useState(false);
  // The room unmounts on Cmd+9; its search session belongs to the project, not that view.
  const [searchScope, setSearchScope] = useState<string | null>(null);
  useEffect(() => setSearchScope(null), [projectRoot]);
  useEffect(() => {
    if (!groupChatOpen || !projectRoot || searchScope) return;
    const openSearch = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey || event.repeat
        || event.defaultPrevented || event.isComposing || event.key.toLowerCase() !== 'f') return;
      if (event.target instanceof Element
        && event.target.closest('[role="dialog"], [role="menu"], .win-ime-capture')) return;
      event.preventDefault();
      setSearchScope(projectRoot);
    };
    window.addEventListener('keydown', openSearch);
    return () => window.removeEventListener('keydown', openSearch);
  }, [groupChatOpen, projectRoot, searchScope]);
  const [internalRecruitSeatIndex, setInternalRecruitSeatIndex] = useState<number | null>(null);
  const [roomRestoreOverlayVisible, setRoomRestoreOverlayVisible] = useState(false);
  const [roomRestoreProgressVisible, setRoomRestoreProgressVisible] = useState(false);
  const privacyWrapRef = useRef<HTMLDivElement | null>(null);
  const fileTreeHoveredAgent = useFileTreeAgentHover();
  const scene = SCENES[sceneKey]!;
  const { ref: roomRef, room, layout } = useRoomLayout(roomTheme);
  const tableSlots = tableSlotsProp ?? SEAT_IDS.map((id) => (
    scene.seatStates[id] && scene.seatStates[id] !== 'empty' ? id : null
  ));

  // Seat drag-swap. Press a seated card, move past the threshold to lift it,
  // drop on another seat (occupied = swap, empty = move). Ghost position is
  // driven imperatively; only over-target changes go through React state.
  const [seatDrag, setSeatDrag] = useState<{ fromIndex: number; overIndex: number; x: number; y: number } | null>(null);
  const seatPressRef = useRef<{ index: number; x: number; y: number } | null>(null);
  type SeatTarget = { index: number; x: number; y: number };
  const seatDragRunRef = useRef<{ fromIndex: number; overIndex: number; targets: SeatTarget[] } | null>(null);
  const seatGhostRef = useRef<HTMLDivElement | null>(null);
  const suppressSeatClickRef = useRef(false);
  const seatRingRef = useRef<HTMLDivElement | null>(null);
  const seatDragEnabled = !!onSwapSeats && !agentsHydrating;

  const endSeatDrag = useCallback((commit: boolean) => {
    const run = seatDragRunRef.current;
    seatPressRef.current = null;
    seatDragRunRef.current = null;
    if (!run) return;
    if (commit && run.overIndex >= 0 && run.overIndex !== run.fromIndex) {
      onSwapSeats?.(run.fromIndex, run.overIndex);
    }
    suppressSeatClickRef.current = true;
    setSeatDrag(null);
  }, [onSwapSeats]);

  useEffect(() => {
    const positionGhost = (x: number, y: number) => {
      const node = seatGhostRef.current;
      if (node) {
        node.style.transform = ghostTransform(x, y);
      }
    };
    const onMove = (event: PointerEvent) => {
      const press = seatPressRef.current;
      if (press && !seatDragRunRef.current) {
        if (Math.hypot(event.clientX - press.x, event.clientY - press.y) < SEAT_DRAG_THRESHOLD_PX) return;
        const ring = seatRingRef.current;
        if (!ring) {
          seatPressRef.current = null;
          return;
        }
        // Snapshot both ways to aim at a vacancy: the old card center and the visible +.
        const targets: SeatTarget[] = [];
        function addTarget(index: number, node: Element) {
          const { left, top, width, height } = node.getBoundingClientRect();
          targets.push({ index, x: left + width / 2, y: top + height / 2 });
        }
        ring.querySelectorAll<HTMLElement>('[data-seat-index]').forEach((node) => {
          const index = Number(node.dataset.seatIndex);
          if (index === press.index) return;
          addTarget(index, node);
          const add = node.querySelector('.seat-add');
          if (add) addTarget(index, add);
        });
        seatDragRunRef.current = { fromIndex: press.index, overIndex: -1, targets };
        seatPressRef.current = null;
        setSeatDrag({ fromIndex: press.index, overIndex: -1, x: event.clientX, y: event.clientY });
      }
      const run = seatDragRunRef.current;
      if (!run) return;
      positionGhost(event.clientX, event.clientY);
      let over = -1;
      let best = Number.POSITIVE_INFINITY;
      run.targets.forEach(({ index, x, y }) => {
        const distance = Math.hypot(event.clientX - x, event.clientY - y);
        if (distance < SEAT_DRAG_HIT_RADIUS_PX && distance < best) {
          best = distance;
          over = index;
        }
      });
      if (over !== run.overIndex) {
        run.overIndex = over;
        setSeatDrag((prev) => (prev ? { ...prev, overIndex: over } : prev));
      }
    };
    const onUp = () => {
      if (seatDragRunRef.current) endSeatDrag(true);
      else seatPressRef.current = null;
    };
    const onCancel = () => endSeatDrag(false);
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && seatDragRunRef.current) endSeatDrag(false);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [endSeatDrag]);

  const onSeatRingPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (!seatDragEnabled || event.button !== 0) return;
    const target = event.target instanceof Element ? event.target.closest('[data-seat-index]') : null;
    if (!(target instanceof HTMLElement)) return;
    const index = Number(target.dataset.seatIndex);
    const agentId = tableSlots[index];
    if (!Number.isInteger(index) || !agentId || unsupportedAgentProviders.has(agentId)) return;
    seatPressRef.current = { index, x: event.clientX, y: event.clientY };
  };
  const onSeatRingClickCapture = (event: { preventDefault: () => void; stopPropagation: () => void }) => {
    if (!suppressSeatClickRef.current) return;
    suppressSeatClickRef.current = false;
    event.preventDefault();
    event.stopPropagation();
  };

  // S10 — derive the project-local table agent row. The current
  // product model has no user-visible off-table agents: one project can
  // expose at most MAX_AGENT_SLOTS active agents in the UI.
  const stateForAgent = (id: AgentId): Exclude<SeatState, 'empty'> => {
    const state = scene.seatStates[id];
    return state && state !== 'empty' ? state : 'idle';
  };
  const onTable: AgentAtTable[] = tableSlots
    .filter((id): id is AgentId => !!id)
    .map((id) => ({
      id,
      state: stateForAgent(id),
      captain: !!(agentMeta?.[id]?.captain ?? AGENTS[id]?.captain),
    }));
  const offTableIds: readonly AgentId[] = offTableAgentsProp ?? [];
  const groupChatAgentIds = onTable
    .map((agent) => agent.id)
    .filter((agentId) => !unsupportedAgentProviders.has(agentId));
  const groupChatAgentIdsKey = groupChatAgentIds.join('|');
  const offTable: OffTableAgent[] = offTableIds.map((id) => ({
    id,
    live: scene.strip.some((s) => s.ownerId === id && s.live),
  }));
  const privacySet = privateAgents ?? new Set<AgentId>();
  const hasPrivateAgents = privacySet.size > 0;
  const recruitSeatControlled = recruitSeatIndexProp !== undefined;
  const recruitSeatIndex = recruitSeatControlled ? recruitSeatIndexProp : internalRecruitSeatIndex;
  const chatFilterControlled = chatFilterActiveProp !== undefined;
  const [internalChatFilterActive, setInternalChatFilterActive] = useState(false);
  const chatFilterActive = chatFilterControlled ? !!chatFilterActiveProp : internalChatFilterActive;
  const setChatFilterActive = (active: boolean) => {
    if (!chatFilterControlled) setInternalChatFilterActive(active);
    onChatFilterActiveChange?.(active);
  };
  const [internalShowAgentToAgentMessages, setInternalShowAgentToAgentMessages] = useState(true);
  const showAgentToAgentMessages = showAgentToAgentMessagesProp ?? internalShowAgentToAgentMessages;
  const setShowAgentToAgentMessages = (show: boolean) => {
    if (showAgentToAgentMessagesProp === undefined) setInternalShowAgentToAgentMessages(show);
    onShowAgentToAgentMessagesChange?.(show);
    if (!groupChatOpen) onToggleGroupChat?.();
  };
  const chatFilterTargetIds = useMemo(() => (
    chatFilterTargetAgents.filter((id, index, ids) => (
      groupChatAgentIds.includes(id) && ids.indexOf(id) === index
    ))
  ), [chatFilterTargetAgents, groupChatAgentIdsKey]);
  const chatFilterEffectiveActive = chatFilterActive && chatFilterTargetIds.length > 0;
  const setRecruitSeatIndex = (index: number | null) => {
    if (!recruitSeatControlled) setInternalRecruitSeatIndex(index);
    onRecruitSeatIndexChange?.(index);
  };

  const toggleChatFilterMode = () => {
    const next = !chatFilterEffectiveActive;
    setChatFilterActive(next);
    if (!groupChatOpen) onToggleGroupChat?.();
  };

  useEffect(() => {
    if (!chatFilterOpenRequest) return;
    if (!chatFilterTargetIds.includes(chatFilterOpenRequest.agentId)) return;
    setChatFilterActive(true);
    if (!groupChatOpen) onToggleGroupChat?.();
  }, [
    chatFilterOpenRequest?.agentId,
    chatFilterOpenRequest?.nonce,
    chatFilterTargetIds,
    groupChatOpen,
    onToggleGroupChat,
  ]);

  useEffect(() => {
    if (!privacyOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setPrivacyOpen(false);
      }
    };
    const onMouseDown = (e: MouseEvent) => {
      if (!privacyWrapRef.current?.contains(e.target as Node)) setPrivacyOpen(false);
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('mousedown', onMouseDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('mousedown', onMouseDown);
    };
  }, [privacyOpen]);

  useEffect(() => {
    if (!privacyControlsEnabled && privacyOpen) setPrivacyOpen(false);
  }, [privacyControlsEnabled, privacyOpen]);

  useEffect(() => {
    setRoomRestoreOverlayVisible(false);
    setRoomRestoreProgressVisible(false);
    if (!agentsHydrating || suppressRoomRestoreOverlay) return undefined;

    const overlayTimer = window.setTimeout(() => {
      setRoomRestoreOverlayVisible(true);
    }, ROOM_RESTORE_OVERLAY_DELAY_MS);
    const progressTimer = window.setTimeout(() => {
      setRoomRestoreProgressVisible(true);
    }, ROOM_RESTORE_PROGRESS_DELAY_MS);

    return () => {
      window.clearTimeout(overlayTimer);
      window.clearTimeout(progressTimer);
    };
  }, [agentsHydrating, projectRoot, suppressRoomRestoreOverlay]);

  useEffect(() => {
    if (recruitSeatIndex === null) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof HTMLElement && target.closest('.seat.empty.picker-open')) return;
      setRecruitSeatIndex(null);
    };
    window.addEventListener('pointerdown', onPointerDown);
    return () => window.removeEventListener('pointerdown', onPointerDown);
  }, [recruitSeatIndex]);

  return (
    <div
      className={[
        'stage',
        agentsHydrating ? 'agents-hydrating' : '',
      ].join(' ')}
      aria-busy={agentsHydrating ? 'true' : undefined}
      style={{ '--seat-black': `${room.data.cardBlackPercent}%` } as CSSProperties}
    >
      <RoomArea areaRef={roomRef} camera={layout.camera} view={roomView} onChange={onChangeRoomView}>
        <div className="room-art" aria-hidden>
          <img
            src={room.image} alt="" draggable={false}
            style={{ ...layout.image, transformOrigin: `${room.data.center[0] * 100}% ${room.data.center[1] * 100}%` }}
          />
        </div>
        <div className="stage-tools">
          <ColorPicker
            roomTheme={roomTheme}
            centerpiece={centerpiece}
            onChangeRoomTheme={onChangeRoomTheme}
            onChangeCenter={onChangeCenter}
          />
          {projectId && <ProjectSettings key={projectId} projectId={projectId} projectName={projectName ?? projectId} workspace={workspace} />}
          {privacyControlsEnabled && (
            <div ref={privacyWrapRef} className="privacy-drawer">
              <button
                type="button"
                className={[
                  'picker-trigger',
                  'privacy-trigger',
                  privacyOpen ? 'open' : '',
                  hasPrivateAgents ? 'has-active' : '',
                ].filter(Boolean).join(' ')}
                aria-label="Privacy"
                title="Privacy"
                aria-expanded={privacyOpen}
                data-testid="privacy-trigger"
                onClick={() => setPrivacyOpen((v) => !v)}
              >
                <PrivacyIcon active={hasPrivateAgents} />
                {hasPrivateAgents && <span className="privacy-trigger-dot" aria-hidden />}
              </button>
              {privacyOpen && onTogglePrivacyAgent && onToggleAllPrivacy && (
                <PrivacyPopover
                  agents={onTable}
                  privateAgents={privacySet}
                  liveAgents={liveAgents}
                  agentMeta={agentMeta}
                  onToggleAgent={onTogglePrivacyAgent}
                  onToggleAll={onToggleAllPrivacy}
                />
              )}
            </div>
          )}
        </div>

        <div className="stage-floating-tools">
          <button
            type="button"
            className={`picker-trigger project-rules-trigger ${projectRulesOpen ? 'open' : ''}`}
            aria-label="Open project rules"
            title="Project rules"
            data-testid="project-rules-trigger"
            onClick={() => setProjectRulesOpen((open) => !open)}
          >
            <WhistleIcon />
          </button>
          {onToggleGroupChat && (
            <button
              type="button"
              className={`picker-trigger group-chat-trigger ${groupChatUnreadCount > 0 ? 'has-unread' : ''}`}
              aria-label={`Open Violet room${groupChatUnreadCount > 0 ? `, ${groupChatUnreadCount} updates` : ''}`}
              title={groupChatUnreadCount > 0
                ? `Violet room · ${groupChatUnreadCount} update${groupChatUnreadCount === 1 ? '' : 's'}`
                : 'Violet room'}
              data-testid="group-chat-trigger"
              onClick={onToggleGroupChat}
            >
              <span className="group-chat-trigger-icon" aria-hidden />
              {groupChatUnreadCount > 0 && <span className="group-chat-unread-dot" aria-hidden />}
            </button>
          )}
        </div>

        <div className="rt-stage">
          <div
            className="seat-ring"
            style={{ transformOrigin: `${layout.camera.x}px ${layout.camera.y}px` }}
            ref={seatRingRef}
            onPointerDown={onSeatRingPointerDown}
            onClickCapture={onSeatRingClickCapture}
          >
            <div id="hearth-anim-slot" className="rt-hearth-slot" style={layout.slot} aria-hidden>
              <AnimatePresence mode="sync">
                <motion.div
                  key={centerpiece}
                  className="rt-hearth-fade"
                  initial={{ opacity: 0 }}
                  animate={{ opacity: 1 }}
                  exit={{ opacity: 0 }}
                  transition={{ duration: 0.22, ease: 'easeOut' }}
                >
                  <Hearth centerpiece={centerpiece} />
                </motion.div>
              </AnimatePresence>
            </div>
            {layout.seats.map((pos, index) => {
              const slotId = SEAT_IDS[index];
              const agentId = tableSlots[index] ?? null;
              return (
                <SeatCard
                  key={`${projectRoot}:${slotId}:${agentId}`}
                  id={agentId ?? slotId}
                  slotId={slotId}
                  seatIndex={index}
                  dragging={seatDrag
                    ? (index === seatDrag.fromIndex
                      ? 'origin'
                      : index === seatDrag.overIndex
                        ? (agentId ? 'target-swap' : 'target-move')
                        : null)
                    : null}
                  pos={pos}
                  state={agentId ? stateForAgent(agentId) : 'empty'}
                  onClick={() => {
                    if (agentId) openSeatAgent(agentId);
                  }}
                  onDoubleClick={agentId && !agentsHydrating ? () => { cancelDanceSeatClick(); onDblClickAgent?.(agentId); } : undefined}
                  onContextMenu={
                    agentId && onAgentContextMenu && !agentsHydrating
                      ? (id, point) => { cancelDanceSeatClick(); onAgentContextMenu(id, point, 'table-card'); }
                      : undefined
                  }
                  onCommend={agentId && !agentsHydrating ? onCommendAgent : undefined}
                  record={agentId ? agentRecords?.[agentId] : undefined}
                  pill={agentId ? liveAgents.has(agentId) : false}
                  fileTreeHover={agentId ? fileTreeHoveredAgent === agentId : false}
                  working={agentId ? workingAgents?.has(agentId) : false}
                  dreaming={agentId ? dreamingStatusAgents?.has(agentId) : false}
                  unsupportedProvider={agentId
                    ? unsupportedAgentProviders.get(agentId)
                    : undefined}
                  recruitPickerOpen={!agentId && recruitSeatIndex === index}
                  workingHeroes={workingHeroes}
                  agentMeta={agentMeta}
                  liveAgents={liveAgents}
                  unavailableHeroIds={unavailableHeroIds}
                  onOpenRecruitDialog={!agentId && onOpenAgentSlotAdd ? () => {
                    if (!agentsHydrating && !seatDragRunRef.current) onOpenAgentSlotAdd(index);
                  } : undefined}
                  onOpenRecruitPicker={() => {
                    if (agentsHydrating) return;
                    // A drag pointer passes through the ghost onto empty
                    // seats; hovering a drop target must not pop recruit.
                    if (seatDragRunRef.current) return;
                    if (!agentId) setRecruitSeatIndex(index);
                    else onOpenAgent(agentId);
                  }}
                  onCloseRecruitPicker={() => {
                    if (recruitSeatIndex === index) setRecruitSeatIndex(null);
                  }}
                  onIncarnateHero={(hero) => {
                    if (agentsHydrating) return;
                    setRecruitSeatIndex(null);
                    onIncarnateHero?.(hero, index);
                  }}
                />
              );
            })}
            {seatDrag && (() => {
              const ghostId = tableSlots[seatDrag.fromIndex] ?? null;
              if (!ghostId) return null;
              const ghostAgent = agentMeta?.[ghostId] ?? AGENTS[ghostId] ?? {
                name: ghostId,
                emoji: '◇',
                role: 'Working agent',
                hue: 'var(--brass-bright)',
              };
              // Keep the drag preview above the clipped room and its tools.
              return createPortal(
                <div
                  className={`seat seat-drag-ghost${seatDrag.overIndex >= 0 && !tableSlots[seatDrag.overIndex] ? ' over-empty' : ''}`}
                  data-glass={glassFinish(roomView.card)}
                  ref={seatGhostRef}
                  style={{
                    '--seat-black': `${room.data.cardBlackPercent}%`,
                    '--seat-glass': roomView.card / 100,
                    '--ghost-scale': cameraSetting(layout.camera, roomView.camera).cardScale * 1.06,
                    transform: ghostTransform(seatDrag.x, seatDrag.y),
                  } as CSSProperties}
                  aria-hidden
                >
                  <SeatFace id={ghostId} agent={ghostAgent} />
                </div>,
                document.body,
              );
            })()}
          </div>
        </div>

        {children}

        {groupChatOpen && (
          <div
            className={[
              'group-chat-overlay',
              chatFilterEffectiveActive ? 'chat-filter-active' : '',
            ].filter(Boolean).join(' ')}
            data-testid="group-chat-overlay"
            data-chat-filter-agents={chatFilterEffectiveActive ? chatFilterTargetIds.join('|') : undefined}
          >
            <VioletRoomPanel
              projectRoot={projectRoot}
              agentIds={groupChatAgentIds}
              chatFilterActive={chatFilterEffectiveActive}
              chatFilterAgentIds={chatFilterTargetIds}
              showAgentToAgentMessages={showAgentToAgentMessages}
              agentMeta={agentMeta}
              agentRecords={agentRecords}
              onAgentContextMenu={onAgentContextMenu}
              onCommendAgent={onCommendAgent}
              onOpenAgentTerminal={onOpenAgentTerminal}
              onOpenLocalWorkbench={onOpenLocalWorkbench}
              localQueueGuards={localQueueGuards}
              soloAgents={soloAgents}
              onReleaseSolo={onReleaseSolo}
              onOpenBbsThread={onOpenBbsThread}
              onRefreshAgentSession={onRefreshAgentSession}
              onRetryComposerMessage={onRetryComposerMessage}
              onQuoteMessage={onQuoteMessage}
              onClose={onToggleGroupChat}
              onSearch={projectRoot ? () => setSearchScope(projectRoot) : undefined}
            />
          </div>
        )}
        {searchScope && searchScope === projectRoot && (
          <VioletRoomSearch
            key={searchScope}
            projectRoot={searchScope}
            projectName={projectName}
            agentMeta={agentMeta}
            onQuoteMessage={onQuoteMessage}
            onClose={() => setSearchScope(null)}
          />
        )}
        {projectRulesOpen && (
          <ProjectRulesMedal
            projectName={projectName}
            projectRoot={projectRoot}
            rulesDir={projectRulesDir}
            onClose={() => setProjectRulesOpen(false)}
          />
        )}
        {agentsHydrating && !suppressRoomRestoreOverlay && roomRestoreOverlayVisible && (
          <div className="room-restore-overlay" data-testid="room-restore-overlay">
            <div className="room-restore-status" role="status" aria-live="polite">
              <span className="room-restore-spinner" aria-hidden />
              <span className="room-restore-copy">
                <span className="room-restore-title">Restoring Room...</span>
                {roomRestoreProgressVisible && (agentHydrationProgress?.total ?? 0) > 0 && (
                  <span className="room-restore-progress" data-testid="room-restore-progress">
                    Restoring agents · {Math.min(
                      agentHydrationProgress?.completed ?? 0,
                      agentHydrationProgress?.total ?? 0,
                    )}/{agentHydrationProgress?.total ?? 0}
                  </span>
                )}
              </span>
            </div>
          </div>
        )}
        {agentHydrationFailed && !agentsHydrating && (
          <div
            className="room-restore-degraded"
            data-testid="room-restore-degraded"
            role="alert"
          >
            <span className="room-restore-degraded-dot" aria-hidden />
            <span className="room-restore-degraded-copy">Agent roster unavailable</span>
            <button type="button" onClick={onRetryAgentHydration}>Retry</button>
          </div>
        )}
      </RoomArea>

      <div className="stage-bottom-dock">
        <AgentRibbon
          danceActive={danceActive}
          onTable={onTable}
          offTable={offTable}
          targetAgent={targetAgent}
          privateAgents={privacySet}
          soloAgents={soloAgents}
          chatFilterActive={chatFilterEffectiveActive}
          chatFilterTargetAgents={chatFilterTargetIds}
          showAgentToAgentMessages={showAgentToAgentMessages}
          onShowAgentToAgentMessagesChange={setShowAgentToAgentMessages}
          unreadAgentIds={unreadAgentIds}
          onOpenAgent={onOpenRibbonAgent ?? onOpenAgent}
          onToggleChatFilter={toggleChatFilterMode}
          liveAgents={liveAgents}
          workingAgents={workingAgents}
          workingStartedAt={workingStartedAt}
          dreamingStatusAgents={dreamingStatusAgents}
          minimized={minimizedAgents}
          shortcutOrder={shortcutAgentsOrdered}
          agentsHydrating={agentsHydrating}
          agentMeta={agentMeta}
          unsupportedAgentProviders={unsupportedAgentProviders}
          workingHeroes={workingHeroes}
          unavailableHeroIds={unavailableHeroIds}
          onIncarnateHero={(hero) => onIncarnateHero?.(hero)}
          onAddAgent={onOpenAgentAdd}
          onOpenSlotAdd={onOpenAgentSlotAdd}
          tableFull={tableSlots.slice(0, MAX_AGENT_SLOTS).every(Boolean)}
          onDblClickAgent={onDblClickAgent}
          onAgentContextMenu={
            onAgentContextMenu
              ? (id, point) => onAgentContextMenu(id, point, 'agent-bar')
              : undefined
          }
          onCommendAgent={onCommendAgent}
          agentRecords={agentRecords}
        />
        <div className="stage-composer-stack">
          {composer ? <StageComposerRailHost>{composer}</StageComposerRailHost> : null}
          {composerFooter}
          {broadcastPopover}
        </div>
      </div>

    </div>
  );
}

function PrivacyIcon({ active }: { active?: boolean }) {
  return (
    <svg viewBox="0 0 18 18" fill="none" aria-hidden>
      <path
        d={active ? 'M6.2 7.6V5.9c0-2 1.2-3.3 3-3.3 1.3 0 2.3.7 2.8 1.8' : 'M5.8 7.6V5.9c0-2 1.3-3.3 3.2-3.3s3.2 1.3 3.2 3.3v1.7'}
        stroke="currentColor"
        strokeWidth="1.45"
        strokeLinecap="round"
      />
      <rect
        x="4.1"
        y="7.2"
        width="9.8"
        height="7.2"
        rx="1.7"
        stroke="currentColor"
        strokeWidth="1.45"
      />
      <path d="M9 10.1v2" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" />
    </svg>
  );
}

function WhistleIcon() {
  return (
    <svg viewBox="0 0 512 512" aria-hidden>
      <path
        fill="currentColor"
        d="M93.75 81.443c-5.38 0-12.368 2.49-22.358 8.967 3.966 4.682 8.167 9.687 16.47 19.256 5.782 6.663 11.618 13.29 16.026 18.088.038.042.055.055.092.096l30.894-17.932-14.652-14.148c-11.292-9.404-18.644-13.866-25.418-14.293-.345-.022-.696-.034-1.055-.034zm120.08 15.082c-.885-.01-1.767-.006-2.643.01-10.46.193-20.2 2.23-26.742 5.424l-67.262 39.038c2.45.544 4.885 1.196 7.287 2.02 17.275 5.923 33.093 18.223 49.568 34.7l216.44 213.5 80.978-44.433L258.54 111.38c-8.656-7.84-22.49-12.908-36.693-14.394-2.677-.28-5.363-.43-8.018-.46zM58.192 102.74c-17.543 20.723-20.57 37.186-15.326 57.004.692 2.618 3.057 6.357 6.373 10.47 2.195-3.144 4.55-6.304 7.086-9.478 3.99-4.995 8.385-9.183 13.085-12.558l-.106-.2 2.768-1.61c1.354-.862 2.73-1.66 4.13-2.393l11.868-6.89c-4.175-4.618-8.94-10.017-13.803-15.622-5.956-6.864-11.732-13.62-16.074-18.723zm184.093 13.438l58.415 61.67c-46.086-5.037-56.79 13.2-69.027 34.2l-57.334-59.304 67.946-36.566zM103.702 157.23c-.714-.016-1.43-.016-2.15.002-6.976.18-14.207 2.058-22.252 5.885-3.035 2.29-5.99 5.196-8.91 8.852-25.77 32.264-30.45 59.135-25.484 83.477 4.965 24.343 20.536 46.656 37.916 66.455 13.314 15.168 28.86 23.992 48.472 27.93 19.614 3.94 43.438 2.708 71.98-3.475 33.246-7.2 66.01 8.42 95.81 27.665 26.118 16.868 50.676 37.09 70.98 49.95l8.79-18.935-217.52-214.57-.022-.022c-15.524-15.524-29.565-25.905-42.682-30.402-5.02-1.722-9.925-2.695-14.928-2.813zm367.08 210.456l-73.45 40.304-10.48 22.567 70.833-38.41 13.096-24.46z"
      />
    </svg>
  );
}

function providerAvatarClass(id: AgentId): string {
  const baseId = id.replace(/-bunshin.*$/i, '').replace(/-\d+$/, '');
  return avatarClassForAgentFallback(null, baseId);
}
