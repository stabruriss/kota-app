import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent, MouseEvent, ReactNode, UIEvent } from 'react';
import { createPortal } from 'react-dom';
import { EMPTY_LOCAL_QUEUE_GUARDS, localQueueGuardKey } from '../lib/local-queue';
import {
  agentBusRetryDelivery,
  claudeNativeImagesForEvent,
  fileImageDataUrl,
  loadAccountUserIdentity,
  readVioletRoomCache,
  onVioletRoomSynced,
  violetCopyFilePath,
  violetOpenFileRef,
  violetRevealFileRef,
  violetResolveFileRef,
  type AgentBusReceipt,
  type AccountUserIdentity,
  type VioletChatMessage,
  type VioletFileRefResolveResult,
  type VioletRoomState,
  type ProjectAgentCommendSource,
  type ProjectAgentRecord,
} from '../pty-client';
import type { Agent, AgentId } from '../types/scene';
import { splitProjectAgentName } from './ProjectAgentName';
import {
  VIOLET_COMPOSER_AGENT_EXIT_REASON,
  VIOLET_COMPOSER_DELIVERY_EVENT,
  VIOLET_COMPOSER_SENT_EVENT,
  recordVioletComposerDelivery,
  violetComposerSentHistory,
  type VioletComposerDeliveryDetail,
  type VioletComposerSentDetail,
} from './violet-room-events';
import { ProjectAgentName } from './ProjectAgentName';
import { HumanBadge, ProviderBadge } from './ProviderBadge';
import { VioletTemporalDivider } from './VioletTemporalDivider';
import { withoutDanceNativeEchoes } from '../lib/puppeteer-dance';
import { restoreDanceDelivery, type DanceDelivery } from '../lib/dance-composer';
import { HUMAN_MODEL, humanEffort } from '../lib/human-effort';
import { providerIconForId } from '../lib/provider-icons';
import { avatarClassForId, avatarImageStyleForId } from '../lib/hero-avatars';
import { AgentCommendButton } from './AgentCommendButton';
import { isHumanTelegramTarget } from '../ember-config';
import {
  hasLeadingTemporalGap,
  normalizeForDedupe,
  prepareComposerDeliveryDedupeText,
  prepareDedupeText,
  preparedDedupeTextsMatch,
  splitLeadingEnvelopePrefix,
  stripLeadingTemporalGapForDisplay,
  timestampsWithinComposerConfirmationWindow,
  type PreparedDedupeText,
} from '../lib/violet-message-dedupe';
import {
  extractRoomQuoteAssets,
  parseRoomQuotePrompt,
  roomQuoteProjectKey,
  truncateRoomQuoteExcerpt,
  type RoomQuoteInsertResult,
  type RoomQuoteReference,
} from '../lib/room-quote';
import { RoomQuoteMark } from '../lib/room-quote-mark';
import subagentUpdateIconUrl from '../assets/tavern/icons/subagent-update.png';
import noteUpdateIconUrl from '../assets/tavern/icons/note-update.svg';
import { filterAgentBusMessages } from '../lib/violet-message-filter';
import { HeroAvatarArt } from './HeroAvatarPicker';
import { MermaidBlock } from './MermaidBlock';
import { SearchMatchText, RoomSearchIcon, roomSearchDateLabel, VIOLET_DATE_MONTHS } from './room-search-elements';
import '../styles/violet-local-queue.css';

export {
  normalizeAttachmentInsensitive,
  normalizeForDedupe,
} from '../lib/violet-message-dedupe';

interface VioletRoomPanelProps {
  projectRoot?: string | null;
  agentIds?: readonly AgentId[];
  chatFilterActive?: boolean;
  chatFilterAgentIds?: readonly AgentId[];
  showAgentToAgentMessages?: boolean;
  agentMeta?: Readonly<Record<AgentId, Agent>>;
  agentRecords?: Readonly<Record<AgentId, ProjectAgentRecord>>;
  onAgentContextMenu?: (
    id: AgentId,
    point: { x: number; y: number },
    source?: ProjectAgentCommendSource,
  ) => void;
  onCommendAgent?: (id: AgentId, source: ProjectAgentCommendSource) => void;
  onOpenAgentTerminal?: (id: AgentId) => void;
  onRefreshAgentSession?: (id: AgentId) => void;
  /** Kota Local: open the agent's workbench at its queue. App owns the workbench. */
  onOpenLocalWorkbench?: (agentId: AgentId, section?: 'queue') => void;
  localQueueGuards?: ReadonlySet<string>;
  soloAgents?: ReadonlySet<AgentId>;
  /** Delivers one message Solo mode held back. */
  onReleaseSolo?: (eventId: string) => Promise<void>;
  onOpenBbsThread?: (threadId: string | null) => void;
  onRetryComposerMessage?: (request: VioletComposerRetryRequest) => boolean | void | Promise<boolean | void>;
  onQuoteMessage?: (quote: RoomQuoteReference) => RoomQuoteInsertResult;
  onClose?: () => void;
  onSearch?: () => void;
}

export interface VioletComposerRetryRequest {
  messageId?: string;
  text: string;
  targetAgentIds: AgentId[];
  privacy: boolean;
  mentions?: { agentId: AgentId; aka: string }[];
  danceDelivery?: DanceDelivery;
}

type VioletDeliveryStatus = 'failed' | 'unconfirmed' | 'retrying';

type VioletRoomMessage = VioletChatMessage & {
  local?: boolean;
  projectRoot?: string | null;
  targetAgentIds?: readonly string[];
  privacy?: boolean;
  composerMentions?: readonly { agentId: string; aka: string }[];
  deliveryStatus?: VioletDeliveryStatus;
  deliveryReason?: string;
  deliveryRetryTargetAgentIds?: readonly string[];
  // A cleared visual state is not enough: keep a tombstone so confirmed
  // messages never re-enter reconciliation after a project/room remount.
  deliveryTrackingComplete?: boolean;
  progressItems?: readonly string[];
  progressEntries?: readonly VioletProgressEntry[];
  /** Kota Local tool image paths folded into this reply (mergeLocalToolImages). */
  toolImagePaths?: readonly string[];
  ghostSasayaki?: boolean;
  ghostSasayakiSortTime?: number;
  quoteRefId?: string;
};

type AgentBusDeliveryState = {
  status: VioletDeliveryStatus;
  reason?: string;
  retryTargetAgentIds: readonly string[];
  attemptEventIds: readonly string[];
  lastAttemptAt: number;
};

type PreparedNativeUserMessage = {
  timestampMs: number;
  text: PreparedDedupeText;
};

type PreparedLocalComposerMessage = PreparedNativeUserMessage & {
  id: string;
  targetAgentIds: ReadonlySet<string>;
};

type MatchedNativeComposerMessage = {
  quoteRefId: string;
  violetSeq?: number | null;
  temporalGap?: VioletChatMessage['temporalGap'];
};

type PreparedVioletMessageSort<T extends VioletChatMessage> = {
  message: T;
  time: number;
  resolutionMs: number | null;
};

type ComposerDeliveryEvidence = {
  nativeUsersByAgent: ReadonlyMap<string, readonly PreparedNativeUserMessage[]>;
  latestAssistantAtByAgent: ReadonlyMap<string, number>;
};

type VioletProgressEntry = {
  agentId: string;
  shell: string;
  timestamp: string;
  text: string;
  messageOrigin?: string | null;
  agentDisplayName?: string | null;
  agentAvatarId?: string | null;
  agentProvider?: string | null;
  agentStatus?: string | null;
};

type ScrollAnchor = {
  id: string;
  top: number;
};

type PrependScrollSnapshot = {
  scrollTop: number;
  scrollHeight: number;
};

const VIOLET_ROOM_STATE_CACHE = new Map<string, VioletRoomState>();
const VIOLET_ROOM_HISTORY_EXPANDED_CACHE_KEYS = new Set<string>();
const BROADCAST_USER_GROUP_WINDOW_MS = 5000;
const GHOST_SASAYAKI_WINDOW_MS = 8000;
const DELIVERY_CONFIRM_TIMEOUT_MS = 180000;
const DELIVERY_CONFIRM_OBSERVE_GRACE_MS = 15000;
const EMPTY_COMPOSER_DELIVERY_EVIDENCE: ComposerDeliveryEvidence = {
  nativeUsersByAgent: new Map(),
  latestAssistantAtByAgent: new Map(),
};
// Agent Bus prompts can remain queued behind an active turn beyond the receipt timeout.
// Keep delivery tracking and retry wiring intact while hiding the misleading UI affordance.
const AGENT_BUS_RETRY_UI_ENABLED: boolean = false;
const VIOLET_ROOM_PAGE_SIZE = 30;
const VIOLET_ROOM_LIVE_LIMIT = 200;
const FILTER_AUTOFILL_PAGE_LIMIT = 4;
const VIOLET_TIME_FORMATTER = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
});

function violetRoomCacheKey(projectRoot?: string | null): string {
  return `${projectRoot ?? ''}::all`;
}

// Called only when Stage leaves a project, including with its room minimized.
// Retain delivery/source metadata and the newest message objects; disk history
// remains available through the existing older-page reader.
export function trimVioletRoomHistoryCache(projectRoot?: string | null): void {
  const key = violetRoomCacheKey(projectRoot);
  VIOLET_ROOM_HISTORY_EXPANDED_CACHE_KEYS.delete(key);
  const cached = VIOLET_ROOM_STATE_CACHE.get(key);
  if (cached && cached.messages.length > VIOLET_ROOM_LIVE_LIMIT) {
    VIOLET_ROOM_STATE_CACHE.set(key, {
      ...cached,
      messages: cached.messages.slice(-VIOLET_ROOM_LIVE_LIMIT),
    });
  }
}

// Room messages retain their identity across syncs. Cache only text-derived
// work: recipients, timestamps and other dedupe fields must stay current.
function memoizeMessageText<T>(prepare: (text: string) => T): (message: VioletChatMessage) => T {
  const cache = new WeakMap<VioletChatMessage, { text: string; value: T }>();
  return (message) => {
    const text = message.text;
    const cached = cache.get(message);
    if (cached?.text === text) return cached.value;
    const value = prepare(text);
    cache.set(message, { text, value });
    return value;
  };
}

const normalizedRoomMessageText = memoizeMessageText((text) => normalizeForDedupe(text).toLowerCase());
const preparedRoomMessageText = memoizeMessageText((text) => prepareDedupeText(text));
const preparedComposerDeliveryText = memoizeMessageText((text) => prepareComposerDeliveryDedupeText(text));

function useStableRoomMessages<T extends VioletChatMessage>(
  next: readonly T[],
  resetKey: string,
): T[] {
  const previousRef = useRef<readonly T[]>([]);
  const resetKeyRef = useRef(resetKey);
  const stable = useMemo(() => (
    reuseStableRoomMessages(resetKeyRef.current === resetKey ? previousRef.current : [], next)
  ), [next, resetKey]);

  useLayoutEffect(() => {
    resetKeyRef.current = resetKey;
    previousRef.current = stable;
  }, [resetKey, stable]);

  return stable;
}

export function VioletRoomPanel({
  projectRoot,
  agentIds = [],
  chatFilterActive,
  chatFilterAgentIds = [],
  showAgentToAgentMessages = true,
  agentMeta,
  agentRecords,
  onAgentContextMenu,
  onCommendAgent,
  onOpenAgentTerminal,
  onRefreshAgentSession,
  onOpenLocalWorkbench,
  localQueueGuards = EMPTY_LOCAL_QUEUE_GUARDS,
  soloAgents,
  onReleaseSolo,
  onOpenBbsThread,
  onRetryComposerMessage,
  onQuoteMessage,
  onClose,
  onSearch,
}: VioletRoomPanelProps) {
  const agentIdsKey = agentIds.join('|');
  const roomCacheKey = violetRoomCacheKey(projectRoot);
  // A new opening of A after A -> B -> A must not accept the first A's reads.
  // This lifetime only invalidates requests; minimizing never trims history.
  const roomRequest = useMemo(() => ({ active: false }), [roomCacheKey]);
  useLayoutEffect(() => {
    roomRequest.active = true;
    return () => { roomRequest.active = false; };
  }, [roomRequest]);
  const [state, setState] = useState<VioletRoomState | null>(() => (
    VIOLET_ROOM_STATE_CACHE.get(roomCacheKey) ?? null
  ));
  const [localMessages, setLocalMessages] = useState<VioletRoomMessage[]>([]);
  const [agentBusDeliveries, setAgentBusDeliveries] = useState<Record<string, AgentBusDeliveryState>>({});
  const [loading, setLoading] = useState(() => !VIOLET_ROOM_STATE_CACHE.has(roomCacheKey));
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [hasOlder, setHasOlder] = useState(true);
  const [showJumpToLatest, setShowJumpToLatest] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [humanTargetName, setHumanTargetName] = useState('User');
  const [quoteNotice, setQuoteNotice] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  const forceScrollBottomRef = useRef(false);
  const hasLoadedLatestRef = useRef(false);
  const historyExpandedRef = useRef(VIOLET_ROOM_HISTORY_EXPANDED_CACHE_KEYS.has(roomCacheKey));
  const filterAutofillRef = useRef({ roomCacheKey, key: '', pages: 0 });
  const scrollFrameRef = useRef<number | null>(null);
  const bottomSettleFrameRef = useRef<number | null>(null);
  const bottomSettleTimeoutRef = useRef<number | null>(null);
  const quoteNoticeTimeoutRef = useRef<number | null>(null);
  const pendingScrollElRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement | null>(null);
  const visibleAgentIds = useMemo(() => (
    agentIdsKey ? new Set(agentIdsKey.split('|')) : null
  ), [agentIdsKey]);
  const chatFilterAgentIdsKey = chatFilterAgentIds.join('|');
  const chatFilterAgentSet = useMemo(() => (
    new Set(chatFilterAgentIds)
  ), [chatFilterAgentIdsKey]);
  const chatFilterPageAgentIds = useMemo(() => (
    chatFilterActive ? normalizeAgentIds(chatFilterAgentIds) : []
  ), [chatFilterActive, chatFilterAgentIdsKey]);

  const insertRoomQuote = useCallback((quote: RoomQuoteReference) => {
    const result = onQuoteMessage?.(quote) ?? 'blocked';
    if (result === 'inserted') return;
    const notice = result === 'limit'
      ? '4 quotes max'
      : result === 'duplicate'
        ? 'Already quoted'
        : 'This quote cannot be used in the current project or recipient scope';
    setQuoteNotice(notice);
    if (quoteNoticeTimeoutRef.current !== null) {
      window.clearTimeout(quoteNoticeTimeoutRef.current);
    }
    quoteNoticeTimeoutRef.current = window.setTimeout(() => {
      quoteNoticeTimeoutRef.current = null;
      setQuoteNotice(null);
    }, 2200);
  }, [onQuoteMessage]);

  useEffect(() => () => {
    if (quoteNoticeTimeoutRef.current !== null) {
      window.clearTimeout(quoteNoticeTimeoutRef.current);
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    void loadAccountUserIdentity()
      .then((identity) => {
        if (cancelled) return;
        const name = identity.name.trim();
        if (name) setHumanTargetName(name);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  const commitRoomState = useCallback((next: VioletRoomState) => {
    setState((prev) => {
      if (!roomRequest.active) return prev;
      const merged = prev
        ? {
            ...next,
            messages: mergeSyncedNativeMessages(prev.messages, next.messages, {
              preserveLoadedHistory: historyExpandedRef.current,
            }),
            agentBusReceipts: mergeAgentBusReceipts(prev.agentBusReceipts, next.agentBusReceipts),
          }
        : next;
      if (
        prev &&
        sameRoomMessages(prev.messages, merged.messages) &&
        sameAgentBusReceipts(prev.agentBusReceipts, merged.agentBusReceipts) &&
        sameLocalPendingDeliveries(prev.localPendingDeliveries, merged.localPendingDeliveries)
      ) return prev;
      VIOLET_ROOM_STATE_CACHE.set(roomCacheKey, merged);
      return merged;
    });
  }, [roomCacheKey, roomRequest]);

  const commitRoomStatePreservingView = useCallback((next: VioletRoomState) => {
    const anchor = (!stickToBottomRef.current && !forceScrollBottomRef.current)
      ? captureScrollAnchor(scrollRef.current)
      : null;
    commitRoomState(next);
    restoreScrollAnchor(scrollRef.current, anchor);
  }, [commitRoomState]);

  const commitOlderRoomState = useCallback((older: VioletRoomState) => {
    setState((prev) => {
      if (!roomRequest.active) return prev;
      const merged = prev
        ? {
            ...prev,
            messages: mergeOlderRoomMessages(prev.messages, older.messages),
            agentBusReceipts: mergeAgentBusReceipts(prev.agentBusReceipts, older.agentBusReceipts),
            syncedAt: older.syncedAt,
          }
        : older;
      if (
        prev &&
        sameRoomMessages(prev.messages, merged.messages) &&
        sameAgentBusReceipts(prev.agentBusReceipts, merged.agentBusReceipts)
      ) return prev;
      VIOLET_ROOM_STATE_CACHE.set(roomCacheKey, merged);
      return merged;
    });
  }, [roomCacheKey, roomRequest]);

  const mergeExternalRoomState = useCallback((incoming: VioletRoomState) => {
    setState((prev) => {
      if (!roomRequest.active) return prev;
      const next: VioletRoomState = prev
        ? {
            ...prev,
            messages: mergeSyncedNativeMessages(prev.messages, incoming.messages, {
              preserveLoadedHistory: historyExpandedRef.current,
            }),
            agentBusReceipts: mergeAgentBusReceipts(prev.agentBusReceipts, incoming.agentBusReceipts),
            localPendingDeliveries: incoming.localPendingDeliveries,
            syncedAt: incoming.syncedAt,
          }
        : incoming;
      if (
        prev &&
        sameRoomMessages(prev.messages, next.messages) &&
        sameAgentBusReceipts(prev.agentBusReceipts, next.agentBusReceipts) &&
        sameLocalPendingDeliveries(prev.localPendingDeliveries, next.localPendingDeliveries)
      ) return prev;
      VIOLET_ROOM_STATE_CACHE.set(roomCacheKey, next);
      return next;
    });
  }, [roomCacheKey, roomRequest]);

  const mergeExternalRoomStatePreservingView = useCallback((incoming: VioletRoomState) => {
    const anchor = (!stickToBottomRef.current && !forceScrollBottomRef.current)
      ? captureScrollAnchor(scrollRef.current)
      : null;
    mergeExternalRoomState(incoming);
    restoreScrollAnchor(scrollRef.current, anchor);
  }, [mergeExternalRoomState]);

  const readCache = useCallback(async () => {
    try {
      const filteredAgentIds = chatFilterPageAgentIds.length > 0 ? chatFilterPageAgentIds : null;
      const next = await readVioletRoomCache({
        projectRoot: projectRoot ?? null,
        limit: VIOLET_ROOM_PAGE_SIZE,
        agentIds: filteredAgentIds,
      });
      if (!roomRequest.active) return;
      if (!hasLoadedLatestRef.current) forceScrollBottomRef.current = true;
      commitRoomStatePreservingView(next);
      hasLoadedLatestRef.current = true;
      const nextHasOlder = next.messages.length >= VIOLET_ROOM_PAGE_SIZE;
      setHasOlder((current) => (current === nextHasOlder ? current : nextHasOlder));
      setError((current) => (current === null ? current : null));
    } catch {
      // Cache reads are best-effort; background ingestion will publish fresh state.
    }
  }, [chatFilterPageAgentIds, commitRoomStatePreservingView, projectRoot, roomRequest]);

  useEffect(() => {
    let cancelled = false;
    const cached = VIOLET_ROOM_STATE_CACHE.get(roomCacheKey) ?? null;
    setState(cached);
    setLoading(!cached);
    setLoadingOlder(false);
    setHasOlder(true);
    setError(null);
    setAgentBusDeliveries({});
    historyExpandedRef.current = VIOLET_ROOM_HISTORY_EXPANDED_CACHE_KEYS.has(roomCacheKey);
    stickToBottomRef.current = true;
    forceScrollBottomRef.current = true;
    hasLoadedLatestRef.current = false;

    void readCache().finally(() => {
      if (!cancelled) setLoading(false);
    });
    return () => {
      cancelled = true;
    };
  }, [readCache, roomCacheKey, projectRoot]);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void onVioletRoomSynced((payload) => {
      if (cancelled) return;
      if (!violetSyncMatchesProject(projectRoot ?? null, payload.request.projectRoot ?? null)) {
        return;
      }
      const requestedIds = payload.request.agentIds?.filter(Boolean) ?? [];
      const exactAgentSet = sameAgentSet(requestedIds, agentIds);
      if (exactAgentSet || requestedIds.length === 0) {
        commitRoomStatePreservingView(payload.state);
        return;
      }
      if (visibleAgentIds && requestedIds.every((agentId) => visibleAgentIds.has(agentId))) {
        mergeExternalRoomStatePreservingView(payload.state);
        return;
      }
      // Same-project sync payloads are authoritative even when their requested
      // agent set does not line up with the current filter/table view. Dropping
      // them leaves the room stale until a later explicit cache read.
      mergeExternalRoomStatePreservingView(payload.state);
    }).then((nextUnlisten) => {
      if (cancelled) {
        void nextUnlisten();
        return;
      }
      unlisten = nextUnlisten;
    });
    return () => {
      cancelled = true;
      if (unlisten) void unlisten();
    };
  }, [
    agentIds,
    commitRoomStatePreservingView,
    mergeExternalRoomStatePreservingView,
    projectRoot,
    visibleAgentIds,
  ]);

  const buildComposerMessage = useCallback((detail: VioletComposerSentDetail): VioletRoomMessage | null => {
    if (!detail || detail.targetAgentIds.length === 0) return null;
    if (!violetProjectRootsEqual(projectRoot ?? null, detail.projectRoot ?? null)) return null;
    const targetAgentIds = visibleAgentIds
      ? detail.targetAgentIds.filter((agentId) => visibleAgentIds.has(agentId))
      : detail.targetAgentIds;
    if (targetAgentIds.length === 0) return null;
    const message: VioletRoomMessage = {
      id: detail.id,
      sessionId: 'composer',
      agentId: 'user',
      shell: 'composer',
      role: 'user',
      kind: 'message',
      timestamp: detail.timestamp,
      text: detail.text,
      sourcePath: null,
      nativeEventId: null,
      local: true,
      projectRoot: normalizeVioletProjectRoot(detail.projectRoot),
      targetAgentIds,
      privacy: detail.privacy,
      composerMentions: detail.mentions,
      temporalGap: detail.temporalGap,
      messageOrigin: detail.messageOrigin,
      quoteRefId: detail.temporalGap ? detail.id : undefined,
    };
    if (!detail.delivery) return message;
    if (detail.delivery.status === 'clear') return completeMessageDelivery(message);
    return setMessageDelivery(message, {
      status: detail.delivery.status,
      reason: detail.delivery.reason,
      retryTargetAgentIds: detail.delivery.retryTargetAgentIds,
    });
  }, [projectRoot, visibleAgentIds]);

  useEffect(() => {
    const seedMessages = violetComposerSentHistory(projectRoot ?? null)
      .map(buildComposerMessage)
      .filter((message): message is VioletRoomMessage => !!message)
      .slice(-80);
    setLocalMessages(seedMessages);

    const applyComposerSent = (detail: VioletComposerSentDetail) => {
      const message = buildComposerMessage(detail);
      if (!message) return;
      setLocalMessages((prev) => {
        const existing = prev.find((item) => item.id === detail.id);
        if (
          existing &&
          existing.text === message.text &&
          existing.timestamp === message.timestamp &&
          JSON.stringify(existing.temporalGap) === JSON.stringify(message.temporalGap) &&
          existing.targetAgentIds?.join('|') === message.targetAgentIds?.join('|')
        ) {
          return prev;
        }
        return [...prev.filter((item) => item.id !== detail.id), message].slice(-80);
      });
      stickToBottomRef.current = true;
    };
    const onComposerSent = (event: Event) => {
      applyComposerSent((event as CustomEvent<VioletComposerSentDetail>).detail);
    };
    window.addEventListener(VIOLET_COMPOSER_SENT_EVENT, onComposerSent);
    return () => window.removeEventListener(VIOLET_COMPOSER_SENT_EVENT, onComposerSent);
  }, [buildComposerMessage, projectRoot]);

  const applyComposerDelivery = useCallback((detail: VioletComposerDeliveryDetail) => {
    setLocalMessages((prev) => {
      let changed = false;
      const next = prev.map((message) => {
        if (message.id !== detail.id) return message;
        const updated = detail.status === 'clear'
          ? completeMessageDelivery(message)
          : setMessageDelivery(message, {
              status: detail.status,
              reason: detail.reason,
              retryTargetAgentIds: detail.retryTargetAgentIds,
            });
        if (updated !== message) changed = true;
        return updated;
      });
      return changed ? next : prev;
    });
  }, []);

  useEffect(() => {
    const onComposerDelivery = (event: Event) => {
      applyComposerDelivery((event as CustomEvent<VioletComposerDeliveryDetail>).detail);
    };
    window.addEventListener(VIOLET_COMPOSER_DELIVERY_EVENT, onComposerDelivery);
    return () => window.removeEventListener(VIOLET_COMPOSER_DELIVERY_EVENT, onComposerDelivery);
  }, [applyComposerDelivery]);

  useEffect(() => {
    for (const message of localMessages) {
      if (!message.local) continue;
      if (message.deliveryTrackingComplete) {
        recordVioletComposerDelivery({ id: message.id, status: 'clear' });
      } else if (message.deliveryStatus) {
        recordVioletComposerDelivery({
          id: message.id,
          status: message.deliveryStatus,
          reason: message.deliveryReason,
          retryTargetAgentIds: uniqueAgentIds(message.deliveryRetryTargetAgentIds ?? []),
        });
      }
    }
  }, [localMessages]);

  const hasComposerDeliveryEvidenceCandidates = useMemo(
    () => localMessages.some((message) => (
      shouldTrackComposerDelivery(message) &&
      message.deliveryStatus !== 'failed' &&
      message.deliveryStatus !== 'retrying'
    )),
    [localMessages],
  );
  const composerDeliveryEvidence = useMemo(
    () => hasComposerDeliveryEvidenceCandidates
      ? buildComposerDeliveryEvidence(state?.messages ?? [])
      : EMPTY_COMPOSER_DELIVERY_EVIDENCE,
    [hasComposerDeliveryEvidenceCandidates, state?.messages],
  );

  const localPendingDeliveryKeys = useMemo(
    () => localPendingDeliveryKeySet(state?.localPendingDeliveries),
    [state?.localPendingDeliveries],
  );
  const queueGuardsRef = useRef(localQueueGuards); queueGuardsRef.current = localQueueGuards;
  const confirmationLocalKeys = useMemo(() => {
    if (!localQueueGuards.size || !projectRoot) return localPendingDeliveryKeys;
    const keys = new Set(localPendingDeliveryKeys);
    for (const key of localQueueGuards) {
      const [root, messageId, target] = JSON.parse(key) as string[];
      if (root === projectRoot) keys.add(localPendingDeliveryKey(messageId!, target!));
    }
    return keys;
  }, [localQueueGuards, localPendingDeliveryKeys, projectRoot]);
  const visibleLocalPendingDeliveryKeys = useVisibleLocalPendingDeliveryKeys(
    projectRoot ?? null,
    localPendingDeliveryKeys,
  );

  const refreshComposerDelivery = useCallback(() => {
    const now = Date.now();
    setLocalMessages((prev) => {
      let changed = false;
      const next = prev.map((message) => {
        if (!shouldTrackComposerDelivery(message)) return message;
        if (message.deliveryStatus === 'failed') {
          const failedTargetAgentIds = message.deliveryRetryTargetAgentIds?.length
            ? uniqueAgentIds(message.deliveryRetryTargetAgentIds)
            : uniqueAgentIds(message.targetAgentIds ?? []);
          const updated = setMessageDelivery(message, {
            status: 'failed',
            reason: message.deliveryReason,
            retryTargetAgentIds: failedTargetAgentIds,
          });
          if (updated !== message) changed = true;
          return updated;
        }
        if (message.deliveryStatus === 'retrying') return message;
        const confirmationKeys = message.deliveryStatus ? localPendingDeliveryKeys : confirmationLocalKeys;
        const unconfirmedAgentIds = unconfirmedTargetAgentIds(message, composerDeliveryEvidence, confirmationKeys);
        // Assistant activity is only a grace signal while a prompt is still
        // pending. Once exit reconciliation queues it, only a matching native
        // user event may retire that retry affordance.
        const activeAgentIds = (
          message.deliveryStatus === 'unconfirmed' &&
          message.deliveryReason === VIOLET_COMPOSER_AGENT_EXIT_REASON
        )
          ? []
          : activeComposerTargetAgentIds(message, composerDeliveryEvidence);
        const retryTargetAgentIds = unconfirmedAgentIds.filter((agentId) => !activeAgentIds.includes(agentId));
        if (retryTargetAgentIds.length === 0) {
          // Kota Local still owns delivery to a target; keep tracking until it settles.
          if (hasLocalPendingDeliveryTarget(message, confirmationKeys)) return message;
          const updated = completeMessageDelivery(message);
          if (updated !== message) changed = true;
          return updated;
        }
        const sentAt = Date.parse(message.timestamp);
        if (!Number.isFinite(sentAt) || now - sentAt < DELIVERY_CONFIRM_TIMEOUT_MS) return message;
        const updated = setMessageDelivery(message, {
          status: 'unconfirmed',
          reason: 'Prompt was not confirmed in the provider log.',
          retryTargetAgentIds,
        });
        if (updated !== message) changed = true;
        return updated;
      });
      return changed ? next : prev;
    });
  }, [composerDeliveryEvidence, confirmationLocalKeys, localPendingDeliveryKeys]);

  useEffect(() => {
    refreshComposerDelivery();
    // Native room updates drive confirmation. Time contributes only one wakeup
    // at the earliest unresolved deadline; never rescan the room every second.
    const now = Date.now();
    const nextDeadline = localMessages.reduce((earliest, message) => {
      if (!shouldTrackComposerDelivery(message) || message.deliveryStatus) return earliest;
      const sentAt = Date.parse(message.timestamp);
      if (!Number.isFinite(sentAt)) return earliest;
      const deadline = sentAt + DELIVERY_CONFIRM_TIMEOUT_MS;
      if (deadline <= now) return earliest;
      return Math.min(earliest, deadline);
    }, Number.POSITIVE_INFINITY);
    if (!Number.isFinite(nextDeadline)) return undefined;
    const timer = window.setTimeout(refreshComposerDelivery, Math.max(0, nextDeadline - now));
    return () => window.clearTimeout(timer);
  }, [localMessages, refreshComposerDelivery]);

  const retryComposerMessage = useCallback(async (message: VioletRoomMessage) => {
    if (!onRetryComposerMessage || !shouldTrackComposerDelivery(message)) return;
    const retryTargetAgentIds = uniqueAgentIds(
      message.deliveryRetryTargetAgentIds?.length
        ? message.deliveryRetryTargetAgentIds
        : message.targetAgentIds ?? [],
    ).filter(id => !projectRoot || !queueGuardsRef.current.has(localQueueGuardKey(projectRoot, message.id, id)));
    if (retryTargetAgentIds.length === 0) return;
    recordVioletComposerDelivery({
      id: message.id,
      status: 'retrying',
      reason: message.deliveryReason,
      retryTargetAgentIds,
    });
    setLocalMessages((prev) => prev.map((item) => (
      item.id === message.id
        ? setMessageDelivery(item, {
            status: 'retrying',
            reason: item.deliveryReason,
            retryTargetAgentIds,
          })
        : item
    )));
    try {
      const result = await onRetryComposerMessage({
        ...(queueGuardsRef.current.size || message.messageOrigin === 'puppeteer' ? { messageId: message.id } : {}),
        ...(message.messageOrigin === 'puppeteer' ? { danceDelivery: restoreDanceDelivery(message.id, message.timestamp, message.targetAgentIds?.[0] ?? retryTargetAgentIds[0]!, message.text, message.temporalGap) } : {}),
        text: message.text,
        targetAgentIds: retryTargetAgentIds,
        privacy: !!message.privacy,
        mentions: uniqueComposerMentions(message.composerMentions),
      });
      recordVioletComposerDelivery(result === false
        ? {
            id: message.id,
            status: 'failed',
            reason: 'Prompt was not delivered.',
            retryTargetAgentIds,
          }
        : { id: message.id, status: 'clear' });
      setLocalMessages((prev) => prev.map((item) => (
        item.id === message.id
          ? result === false
            ? setMessageDelivery(item, {
                status: 'failed',
                reason: 'Prompt was not delivered.',
                retryTargetAgentIds,
              })
            : completeMessageDelivery(item)
          : item
      )));
    } catch {
      recordVioletComposerDelivery({
        id: message.id,
        status: 'failed',
        reason: 'Prompt was not delivered.',
        retryTargetAgentIds,
      });
      setLocalMessages((prev) => prev.map((item) => (
        item.id === message.id
          ? setMessageDelivery(item, {
              status: 'failed',
              reason: 'Prompt was not delivered.',
              retryTargetAgentIds,
            })
          : item
      )));
    }
  }, [onRetryComposerMessage, projectRoot]);

  const refreshAgentBusDelivery = useCallback((now: number) => {
    const nativeMessages = state?.messages ?? [];
    const receipts = state?.agentBusReceipts ?? [];
    setAgentBusDeliveries((prev) => reconcileAgentBusDeliveries(
      prev, nativeMessages, receipts, now, localPendingDeliveryKeys, confirmationLocalKeys,
    ));
  }, [confirmationLocalKeys, localPendingDeliveryKeys, state?.agentBusReceipts, state?.messages]);

  useEffect(() => {
    let timer: number | undefined;
    const refreshAndSchedule = () => {
      const now = Date.now();
      refreshAgentBusDelivery(now);
      const deadline = nextAgentBusDeliveryDeadline(state?.messages ?? [], agentBusDeliveries, now);
      if (!Number.isFinite(deadline)) return;
      // Keep scheduling even when confirmation leaves React state unchanged:
      // a later message can still have an unresolved deadline.
      timer = window.setTimeout(refreshAndSchedule, Math.max(0, deadline - now));
    };
    refreshAndSchedule();
    return () => window.clearTimeout(timer);
  }, [agentBusDeliveries, refreshAgentBusDelivery, roomCacheKey, state?.messages]);

  const retryAgentBusMessage = useCallback(async (message: VioletRoomMessage) => {
    if (!projectRoot || !shouldTrackAgentBusDelivery(message) || !message.nativeEventId) return;
    const retryTargetAgentIds = uniqueAgentIds(
      message.deliveryRetryTargetAgentIds?.length
        ? message.deliveryRetryTargetAgentIds
        : message.targetAgentIds ?? [],
    ).filter(id => !projectRoot || !queueGuardsRef.current.has(localQueueGuardKey(projectRoot, message.nativeEventId ?? message.id, id)));
    if (retryTargetAgentIds.length === 0) return;
    const now = Date.now();
    const attempts = retryTargetAgentIds.map((targetAgentId, index) => ({
      targetAgentId,
      eventId: `${message.nativeEventId}:retry:${now.toString(36)}-${index}-${Math.random().toString(36).slice(2, 8)}`,
    }));
    const attemptEventIds = attempts.map((attempt) => attempt.eventId);
    setAgentBusDeliveries((prev) => {
      const current = prev[message.id];
      return {
        ...prev,
        [message.id]: {
          status: 'retrying',
          reason: current?.reason,
          retryTargetAgentIds,
          attemptEventIds: uniqueStrings([
            message.nativeEventId ?? '',
            ...(current?.attemptEventIds ?? []),
            ...attemptEventIds,
          ]),
          lastAttemptAt: now,
        },
      };
    });
    try {
      const results = await Promise.all(attempts.map((attempt) => agentBusRetryDelivery({
        projectRoot,
        senderAgentId: message.agentId,
        senderName: message.agentDisplayName ?? null,
        targetAgentId: attempt.targetAgentId,
        intent: agentBusIntentForRetry(message),
        text: message.text,
        originalEventId: message.nativeEventId!,
        attemptEventId: attempt.eventId,
      })));
      const failedTargetAgentIds = results
        .filter((result) => !result.submitted)
        .map((result) => result.targetAgentId);
      if (failedTargetAgentIds.length > 0) {
        console.warn('[violet-room] agent bus retry delivery failed', failedTargetAgentIds);
      }
    } catch (err) {
      console.warn('[violet-room] agent bus retry delivery failed', err);
    }
  }, [projectRoot]);

  const localMessagesForProject = useMemo(
    () => localMessages.filter((message) => (
      !message.local || violetProjectRootsEqual(projectRoot ?? null, message.projectRoot ?? null)
    )),
    [localMessages, projectRoot],
  );

  const mergedMessages = useMemo(
    () => mergeRoomMessages(state?.messages ?? [], localMessagesForProject),
    [localMessagesForProject, state?.messages],
  );
  const solo = useMemo(() => foldSoloMarkers(mergedMessages), [mergedMessages]);
  const messagesWithAgentBusDelivery = useMemo(
    () => applyAgentBusDeliveryStates(solo.messages, agentBusDeliveries),
    [agentBusDeliveries, solo],
  );
  const guardedMessages = useMemo(() => applyLocalQueueRetryGuards(messagesWithAgentBusDelivery, projectRoot ?? null, localQueueGuards),
    [messagesWithAgentBusDelivery, projectRoot, localQueueGuards]);
  const messages = useStableRoomMessages(guardedMessages, roomCacheKey);
  const nextScopedMessages = useMemo(
    () => chatFilterActive
      ? messages.filter((message) => violetMessageMatchesAgentFilter(message, chatFilterAgentSet))
      : messages,
    [chatFilterActive, chatFilterAgentSet, messages],
  );
  const scopedMessages = useStableRoomMessages(
    nextScopedMessages,
    `${roomCacheKey}::${chatFilterActive ? chatFilterAgentIdsKey : 'all'}`,
  );
  const nextVisibleMessages = useMemo(
    () => {
      const displayMessages = mergeLocalToolImages(filterAgentBusMessages(scopedMessages, showAgentToAgentMessages));
      return chatFilterActive
        ? groupConsecutiveSameAgentProgressMessages(displayMessages)
        : groupAdjacentProgressRunMessages(displayMessages);
    },
    [chatFilterActive, scopedMessages, showAgentToAgentMessages],
  );
  const visibleMessages = useStableRoomMessages(
    nextVisibleMessages,
    `${roomCacheKey}::visible::${chatFilterActive ? chatFilterAgentIdsKey : 'all'}::bus:${showAgentToAgentMessages}`,
  );
  const localPendingTargetsByMessageId = useMemo(
    () => localPendingTargetsByMessage(visibleMessages, visibleLocalPendingDeliveryKeys),
    [visibleMessages, visibleLocalPendingDeliveryKeys],
  );
  const latestVisibleMessage = visibleMessages[visibleMessages.length - 1];
  const latestVisibleMessageKey = latestVisibleMessage
    ? [
        latestVisibleMessage.id,
        latestVisibleMessage.timestamp,
        latestVisibleMessage.kind,
        latestVisibleMessage.text.length,
      ].join('|')
    : '';
  const chatFilterNames = chatFilterAgentIds.map((id) => shortAgentLabel(id, agentMeta) ?? id);
  const chatFilterLabel = formatAgentList(chatFilterNames);

  const setJumpToLatestVisible = useCallback((visible: boolean) => {
    setShowJumpToLatest((prev) => (prev === visible ? prev : visible));
  }, []);

  const cancelBottomSettle = useCallback(() => {
    if (bottomSettleFrameRef.current !== null) {
      window.cancelAnimationFrame(bottomSettleFrameRef.current);
      bottomSettleFrameRef.current = null;
    }
    if (bottomSettleTimeoutRef.current !== null) {
      window.clearTimeout(bottomSettleTimeoutRef.current);
      bottomSettleTimeoutRef.current = null;
    }
  }, []);

  const restorePrependScrollPosition = useCallback((snapshot: PrependScrollSnapshot | null) => {
    if (!snapshot) return;
    let attempts = 0;
    const restore = () => {
      if (!roomRequest.active) return;
      const el = scrollRef.current;
      if (!el) return;
      const addedHeight = Math.max(0, el.scrollHeight - snapshot.scrollHeight);
      el.scrollTop = snapshot.scrollTop + addedHeight;
      const atBottom = isNearRoomBottom(el);
      stickToBottomRef.current = atBottom;
      setJumpToLatestVisible(visibleMessages.length > 0 && !atBottom);
      attempts += 1;
      if (attempts < 3) window.requestAnimationFrame(restore);
    };
    window.requestAnimationFrame(restore);
  }, [roomRequest, setJumpToLatestVisible, visibleMessages.length]);

  const loadOlder = useCallback(async () => {
    if (!roomRequest.active || loadingOlder || !hasOlder) return;
    const filteredAgentIds = chatFilterPageAgentIds.length > 0 ? chatFilterPageAgentIds : null;
    const before = filteredAgentIds
      ? scopedMessages[0]?.timestamp ?? state?.messages[0]?.timestamp
      : state?.messages[0]?.timestamp;
    if (!before) {
      setHasOlder(false);
      return;
    }
    cancelBottomSettle();
    const scrollEl = scrollRef.current;
    const snapshot = scrollEl
      ? {
          scrollTop: scrollEl.scrollTop,
          scrollHeight: scrollEl.scrollHeight,
        }
      : null;
    stickToBottomRef.current = false;
    forceScrollBottomRef.current = false;
    setLoadingOlder(true);
    try {
      const next = await readVioletRoomCache({
        projectRoot: projectRoot ?? null,
        limit: VIOLET_ROOM_PAGE_SIZE,
        before,
        agentIds: filteredAgentIds,
      });
      if (!roomRequest.active) return;
      setHasOlder(next.messages.length >= VIOLET_ROOM_PAGE_SIZE);
      if (next.messages.length > 0) {
        historyExpandedRef.current = true;
        VIOLET_ROOM_HISTORY_EXPANDED_CACHE_KEYS.add(roomCacheKey);
        commitOlderRoomState(next);
        restorePrependScrollPosition(snapshot);
      }
      setError(null);
    } catch {
      if (roomRequest.active) setError('Could not load older Violet messages.');
    } finally {
      if (roomRequest.active) setLoadingOlder(false);
    }
  }, [
    cancelBottomSettle,
    chatFilterPageAgentIds,
    commitOlderRoomState,
    hasOlder,
    loadingOlder,
    projectRoot,
    restorePrependScrollPosition,
    roomCacheKey,
    roomRequest,
    scopedMessages,
    state?.messages,
  ]);

  useEffect(() => {
    stickToBottomRef.current = true;
    forceScrollBottomRef.current = true;
    setHasOlder(true);
    setJumpToLatestVisible(false);
  }, [chatFilterActive, chatFilterAgentIdsKey, showAgentToAgentMessages, setJumpToLatestVisible]);

  useEffect(() => {
    const key = `${chatFilterActive ? chatFilterAgentIdsKey : ''}::bus:${showAgentToAgentMessages}`;
    const roomChanged = filterAutofillRef.current.roomCacheKey !== roomCacheKey;
    if (roomChanged || filterAutofillRef.current.key !== key) {
      filterAutofillRef.current = { roomCacheKey, key, pages: 0 };
    }
    if (
      // Let the room-load effect replace the previous room's messages/cursor first.
      roomChanged ||
      (!chatFilterActive && showAgentToAgentMessages) ||
      (chatFilterActive && chatFilterAgentSet.size === 0) ||
      loading ||
      loadingOlder ||
      !hasOlder ||
      visibleMessages.length > 0 ||
      !state?.messages[0]?.timestamp ||
      filterAutofillRef.current.pages >= FILTER_AUTOFILL_PAGE_LIMIT
    ) {
      return;
    }
    filterAutofillRef.current.pages += 1;
    void loadOlder();
  }, [
    chatFilterActive,
    chatFilterAgentIdsKey,
    chatFilterAgentSet.size,
    hasOlder,
    loadOlder,
    loading,
    loadingOlder,
    roomCacheKey,
    showAgentToAgentMessages,
    state?.messages,
    visibleMessages.length,
  ]);

  const settleScrollToBottom = useCallback(() => {
    cancelBottomSettle();
    let attempts = 0;
    const settle = () => {
      bottomSettleFrameRef.current = null;
      const current = scrollRef.current;
      if (!current) {
        forceScrollBottomRef.current = false;
        return;
      }
      current.scrollTop = current.scrollHeight;
      stickToBottomRef.current = true;
      setJumpToLatestVisible(false);
      attempts += 1;
      if (attempts < 10) {
        bottomSettleFrameRef.current = window.requestAnimationFrame(settle);
        return;
      }
      forceScrollBottomRef.current = false;
      setJumpToLatestVisible(visibleMessages.length > 0 && !isNearRoomBottom(current));
    };
    settle();
  }, [cancelBottomSettle, setJumpToLatestVisible, visibleMessages.length]);

  const jumpToLatest = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    cancelBottomSettle();
    stickToBottomRef.current = true;
    forceScrollBottomRef.current = true;
    setJumpToLatestVisible(false);
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    bottomSettleTimeoutRef.current = window.setTimeout(() => {
      bottomSettleTimeoutRef.current = null;
      settleScrollToBottom();
    }, 280);
  }, [cancelBottomSettle, settleScrollToBottom, setJumpToLatestVisible]);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el || (!stickToBottomRef.current && !forceScrollBottomRef.current)) return;
    settleScrollToBottom();
  }, [
    chatFilterActive,
    chatFilterAgentIdsKey,
    latestVisibleMessageKey,
    loading,
    showAgentToAgentMessages,
    settleScrollToBottom,
    visibleMessages.length,
  ]);

  useEffect(() => {
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === 'undefined') return undefined;
    let frame: number | null = null;
    const observer = new ResizeObserver(() => {
      if (!stickToBottomRef.current && !forceScrollBottomRef.current) return;
      if (frame !== null) return;
      frame = window.requestAnimationFrame(() => {
        frame = null;
        settleScrollToBottom();
      });
    });
    observer.observe(content);
    return () => {
      if (frame !== null) window.cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [settleScrollToBottom]);

  const handleScroll = useCallback((event: UIEvent<HTMLDivElement>) => {
    pendingScrollElRef.current = event.currentTarget;
    if (scrollFrameRef.current !== null) return;
    scrollFrameRef.current = window.requestAnimationFrame(() => {
      scrollFrameRef.current = null;
      const el = pendingScrollElRef.current;
      if (!el) return;
      const atBottom = isNearRoomBottom(el);
      if (!atBottom) {
        forceScrollBottomRef.current = false;
        cancelBottomSettle();
      }
      stickToBottomRef.current = atBottom;
      setJumpToLatestVisible(visibleMessages.length > 0 && !atBottom);
    });
  }, [cancelBottomSettle, setJumpToLatestVisible, visibleMessages.length]);

  useEffect(() => (
    () => {
      if (scrollFrameRef.current !== null) {
        window.cancelAnimationFrame(scrollFrameRef.current);
      }
      cancelBottomSettle();
    }
  ), [cancelBottomSettle]);

  return (
    <section
      className={[
        'violet-room-panel',
        chatFilterActive ? 'chat-filter-active' : '',
      ].filter(Boolean).join(' ')}
      aria-label={chatFilterActive ? `Violet room filtered to ${chatFilterLabel || 'current target'}` : 'Violet room'}
      data-chat-filter-agents={chatFilterActive ? chatFilterAgentIds.join('|') : undefined}
      data-show-agent-to-agent-messages={showAgentToAgentMessages}
    >
      {onSearch && (
        <button
          type="button"
          className="violet-room-minimize violet-room-search-open"
          onClick={onSearch}
          aria-label="Search room history"
          title="Search room history (⌘F)"
        >
          <RoomSearchIcon />
        </button>
      )}
      {onClose && (
        <button
          type="button"
          className="violet-room-minimize"
          onClick={onClose}
          aria-label="Minimize Violet room"
          title="Minimize"
        >
          −
        </button>
      )}

      <div
        ref={scrollRef}
        className="violet-room-scroll"
        onScroll={handleScroll}
      >
        <div ref={contentRef} className="violet-room-content">
          {(loadingOlder || hasOlder) && (visibleMessages.length > 0 || (!showAgentToAgentMessages && scopedMessages.length > 0)) && (
            <button
              type="button"
              className="violet-room-older"
              onClick={() => void loadOlder()}
              disabled={loadingOlder || !hasOlder}
            >
              {loadingOlder && <i aria-hidden />}
              <span>{loadingOlder ? 'Loading previous messages' : 'Load previous 30 messages'}</span>
            </button>
          )}
          {error && <div className="violet-room-state error">{error}</div>}
          {loading && messages.length === 0 && (
            <div className="violet-room-loading" aria-live="polite">
              <i aria-hidden />
              <span>Loading Violet room</span>
            </div>
          )}
          {!error && !loading && visibleMessages.length === 0 && (
            !showAgentToAgentMessages && scopedMessages.length > 0 ? (
              <div className="violet-room-state chat-filter">
                <b>No messages match these filters.</b>
                <span>Agent-to-agent messages are hidden.</span>
              </div>
            ) : chatFilterActive ? (
              <div className="violet-room-state chat-filter">
                <b>{chatFilterLabel ? `No messages for ${chatFilterLabel}.` : 'No target selected.'}</b>
                <span>This filter follows the current composer target and includes direct prompts, matching broadcasts, and selected agent replies.</span>
              </div>
            ) : (
              <div className="violet-room-state">
                <b>No room messages yet.</b>
                <span>Violet did not find provider native logs for this project, or they have not produced a turn.</span>
              </div>
            )
          )}
          {visibleMessages.map((message) => (
            <VioletMessageBubble
              key={message.id}
              message={message}
              projectRoot={projectRoot ?? null}
              agent={agentMeta?.[message.agentId]}
              agentMeta={agentMeta}
              humanTargetName={humanTargetName}
              record={agentRecords?.[message.agentId]}
              onAgentContextMenu={onAgentContextMenu}
              onCommendAgent={onCommendAgent}
              onOpenAgentTerminal={onOpenAgentTerminal}
              onRefreshAgentSession={onRefreshAgentSession}
              onRetryComposerMessage={retryComposerMessage}
              onRetryAgentBusMessage={retryAgentBusMessage}
              onQuoteMessage={onQuoteMessage ? insertRoomQuote : undefined}
              heldBySolo={solo.held.has(message.nativeEventId ?? '')
                ? (soloAgents?.has(message.targetAgentIds?.[0] ?? '') ? 'on' : 'ended')
                : undefined}
              onReleaseSolo={onReleaseSolo}
              onOpenBbsThread={onOpenBbsThread}
              localPendingAgentIds={localPendingTargetsByMessageId.get(message.id)}
              onOpenLocalWorkbench={localPendingTargetsByMessageId.has(message.id) ? onOpenLocalWorkbench : undefined}
            />
          ))}
        </div>
      </div>

      <button
        type="button"
        className={`violet-room-jump-latest ${showJumpToLatest ? 'visible' : ''}`}
        onClick={jumpToLatest}
        disabled={!showJumpToLatest}
        aria-hidden={!showJumpToLatest}
        aria-label="Jump to latest Violet message"
        title="Latest message"
        tabIndex={showJumpToLatest ? 0 : -1}
      >
        <span aria-hidden="true">↓</span>
        <span>Latest</span>
      </button>
      {quoteNotice && (
        <div className="violet-room-quote-toast" role="status" aria-live="polite">
          {quoteNotice}
        </div>
      )}
    </section>
  );
}

export const VioletMessageBubble = memo(function VioletMessageBubble({
  message,
  projectRoot,
  agent,
  agentMeta,
  humanTargetName,
  record,
  onAgentContextMenu,
  onCommendAgent,
  onOpenAgentTerminal,
  onRefreshAgentSession,
  onRetryComposerMessage,
  onRetryAgentBusMessage,
  onQuoteMessage,
  heldBySolo,
  onReleaseSolo,
  onOpenBbsThread,
  localPendingAgentIds,
  onOpenLocalWorkbench,
  searchResult,
}: {
  message: VioletRoomMessage;
  projectRoot?: string | null;
  agent?: Agent;
  agentMeta?: Readonly<Record<AgentId, Agent>>;
  humanTargetName: string;
  record?: ProjectAgentRecord;
  onAgentContextMenu?: (
    id: AgentId,
    point: { x: number; y: number },
    source?: ProjectAgentCommendSource,
  ) => void;
  onCommendAgent?: (id: AgentId, source: ProjectAgentCommendSource) => void;
  onOpenAgentTerminal?: (id: AgentId) => void;
  onRefreshAgentSession?: (id: AgentId) => void;
  onRetryComposerMessage?: (message: VioletRoomMessage) => void;
  onRetryAgentBusMessage?: (message: VioletRoomMessage) => void;
  onQuoteMessage?: (quote: RoomQuoteReference) => void;
  /** Undelivered because its target was in Solo mode, which is still on or has ended. */
  heldBySolo?: 'on' | 'ended';
  onReleaseSolo?: (eventId: string) => Promise<void>;
  onOpenBbsThread?: (threadId: string | null) => void;
  /** Kota Local targets of this message whose delivery the runtime still owns. */
  localPendingAgentIds?: readonly AgentId[];
  onOpenLocalWorkbench?: (agentId: AgentId, section?: 'queue') => void;
  searchResult?: {
    human: AccountUserIdentity;
    now: Date;
    terms: readonly string[];
    selected: boolean;
    onOpen: () => void;
  };
}) {
  if (message.kind === 'compaction') {
    return (
      <article className="violet-msg compaction" data-violet-message-id={message.id}>
        <span className="violet-compaction-chip">{message.text}</span>
      </article>
    );
  }
  if (isTurnInterruptMessage(message)) {
    return (
      <article className="violet-msg system-line interrupt" data-violet-message-id={message.id}>
        <span className="violet-system-line-text">
          <strong>{turnInterruptActorLabel(message, agentMeta)}</strong>
          {' '}
          interrupted the previous turn per human request
        </span>
      </article>
    );
  }
  if (message.actorIntent === 'sandbox-downgrade') {
    return (
      <article className="violet-msg system-line sandbox-downgrade" data-violet-message-id={message.id}>
        <span className="violet-system-line-text">
          <span className="violet-sandbox-notice-mark" aria-hidden="true" />
          <strong>{turnInterruptActorLabel(message, agentMeta)}</strong>
          {' lost room access after a Codex update — '}
          <button
            type="button"
            className="violet-sandbox-refresh"
            onClick={() => onRefreshAgentSession?.(message.agentId)}
          >
            Refresh session
          </button>
          {' to restore.'}
        </span>
      </article>
    );
  }
  // The host's row for marks/Dreams delivered with a message uses the same bubble.
  if (message.ghostSasayaki || (message.role === 'system' && message.kind === 'context')) {
    return <GhostSasayakiBubble message={message} projectRoot={projectRoot} />;
  }
  if (isBbsThreadPromptMessage(message)) {
    if (heldBySolo) {
      const threadId = /^Thread: (\S+)$/m.exec(message.text)?.[1] ?? null;
      const name = targetBadgeLabel(message.targetAgentIds?.[0] ?? '', agentMeta, humanTargetName);
      return (
        <article className="violet-msg user ghost-sasayaki bbs-thread-prompt" data-violet-message-id={message.id}>
          <details className="violet-ghost-sasayaki-details" open>
            <summary>
              <span>{heldBySolo === 'on'
                ? `BBS thread asks for ${name}, but ${name} is in Solo mode`
                : `BBS thread asks for ${name} · not delivered`}</span>
            </summary>
            <div className="violet-ghost-sasayaki-body">
              {threadId && <p className="solo-bbs-thread">{threadId}</p>}
              <div className="solo-row-actions">
                <SoloReleaseButton message={message} onRelease={onReleaseSolo}
                  label={heldBySolo === 'on' ? `Turn off Solo for ${name} and deliver` : 'Deliver now'} />
                <button type="button" className="solo-row-btn quiet" onClick={() => onOpenBbsThread?.(threadId)}>Check BBS</button>
              </div>
            </div>
          </details>
        </article>
      );
    }
    return <BbsThreadPromptBubble message={message} projectRoot={projectRoot} />;
  }
  const isCommentary = message.kind === 'commentary';
  const isProcess = message.kind === 'tool' || message.kind === 'thinking' || isCommentary;
  const isUser = message.role === 'user' && !isProcess;
  const isPuppeteer = isUser && message.messageOrigin === 'puppeteer';
  const isBartenderConflict = isBartenderConflictMessage(message);
  const localToolImages = localToolImagesParts(message);
  const isEmberDream = isEmberDreamMessage(message);
  const dreamEntryBody = emberDreamEntryBody(message);
  const showAvatar = isPuppeteer || (!isUser && (!isProcess || isCommentary));
  // End-turn only: keep the multi-agent Progress avatar stack and layout unchanged.
  const showProviderBadge = !isUser && message.kind === 'message' && !!providerIconForId(message.shell);
  const isHumanInput = message.kind === 'message' && (
    (isUser && !isPuppeteer) ||
    (message.agentId === 'laughing-man' && message.actorIntent === 'telegram')
  );
  const progressEntries = isCommentary ? progressEntriesForMessage(message) : [];
  const progressItems = progressEntries.map((entry) => entry.text);
  const latestProgressEntry = progressEntries[progressEntries.length - 1];
  const latestNoteLabel = noteProgressLabel(latestProgressEntry);
  const latestProgressText = latestProgressEntry?.text ?? message.text;
  const progressAgentIds = isCommentary ? distinctProgressAgentIds(progressEntries) : [];
  const progressSummaryCopy = progressSummary(
    progressItems.length,
    progressAgentIds.length,
    latestProgressText,
  );
  const isMultiAgentProgress = progressAgentIds.length > 1;
  const canOpenTerminal = (
    message.kind === 'control' && !isUser && !isProcess && !!onOpenAgentTerminal
  );
  const messageAgent = isMultiAgentProgress ? undefined : (agent ?? agentSnapshotFromMessage(message));
  const actorName = systemActorName(message.agentId);
  const actorDescription = systemActorDescription(message.agentId);
  const label = isPuppeteer ? 'Puppeteer' : isUser
    ? searchResult?.human.name || 'You'
    : isMultiAgentProgress
      ? `${progressAgentIds.length} agents`
      : messageAgent?.name ?? actorName ?? message.agentId;
  const lifecycle = isMultiAgentProgress
    ? null
    : projectAgentLifecycleStatus(
      agent ? agent.lifecycleStatus : (messageAgent?.lifecycleStatus ?? message.agentStatus),
    );
  const lifecycleLabel = lifecycle === 'archived' ? 'Archived' : lifecycle === 'left' ? 'Left' : null;
  const targetBadges = message.targetAgentIds?.length
    ? message.targetAgentIds
    : isUser
      ? [message.agentId].filter((id) => id !== 'user')
      : [];
  const avatarTitle = isPuppeteer ? 'Puppeteer' : isMultiAgentProgress
    ? progressAgentIds
      .map((agentId) => progressAgentLabel(
        agentId,
        agentMeta,
        progressEntries.find((entry) => entry.agentId === agentId),
      ))
      .join(', ')
    : messageAgent?.name ?? actorDescription ?? actorName ?? message.agentId;
  const showComposerRetry = (
    isUser &&
    !!onRetryComposerMessage &&
    (message.deliveryStatus === 'failed' || message.deliveryStatus === 'unconfirmed')
  );
  const showAgentBusRetry = (
    !isUser &&
    shouldTrackAgentBusDelivery(message) &&
    !!onRetryAgentBusMessage &&
    (message.deliveryStatus === 'failed' || message.deliveryStatus === 'unconfirmed')
  );
  const showRetry = showComposerRetry || (AGENT_BUS_RETRY_UI_ENABLED && showAgentBusRetry);
  const hasLocalPending = (localPendingAgentIds?.length ?? 0) > 0;
  const displayText = message.role === 'user'
    ? stripLeadingTemporalGapForDisplay(message.text)
    : message.text;
  const { prefix, rest } = splitLeadingEnvelopePrefix(displayText);
  const parsedQuote = parseRoomQuotePrompt(rest);
  const parsedQuotePrompt = { quotes: parsedQuote.quotes, body: prefix + parsedQuote.body };
  const canQuote = (
    !!onQuoteMessage &&
    !!(message.local ? message.quoteRefId : message.id) &&
    !!roomQuoteProjectKey(projectRoot) &&
    message.text.length > 0 &&
    isQuoteableRoomMessage(message)
  );
  if (searchResult) {
    // Reuse the room's identity, target and provider mapping; only the layout changes.
    const excerpt = [...parsedQuotePrompt.quotes.map((quote) => quote.excerpt), parsedQuotePrompt.body].join('\n');
    const date = new Date(message.timestamp);
    const validDate = !Number.isNaN(date.getTime());
    const clock = validDate ? VIOLET_TIME_FORMATTER.format(date) : '';
    return (
      <button
        type="button"
        className={`room-search-result${searchResult.selected ? ' selected' : ''}`}
        data-search-message-id={message.id}
        aria-current={searchResult.selected ? 'true' : undefined}
        onClick={searchResult.onOpen}
      >
        <time className={`room-search-when${validDate ? '' : ' invalid'}`} dateTime={message.timestamp}
          title={validDate ? `${formatLocalDateLabel(date)} ${clock}` : message.timestamp}>
          <span className="room-search-day">{roomSearchDateLabel(message.timestamp, searchResult.now)}</span>
          {clock && <span className="room-search-clock">{clock}</span>}
        </time>
        {isUser ? (
          <HeroAvatarArt className="room-search-avatar" avatarId={searchResult.human.avatarId} />
        ) : (
          <span className={`room-search-avatar tavern-avatar-art ${messageAgent?.avatarClass ?? providerAvatarClass(message.agentId, message.shell)}`} style={avatarImageStyleForId(messageAgent?.avatarId)} aria-hidden>
            <span /><i /><b />
          </span>
        )}
        <span className="room-search-result-copy">
          <span className="room-search-result-heading">
            <ProjectAgentName name={label} compact className={lifecycle ? 'inactive' : ''} />
            {lifecycleLabel && <em className="violet-agent-status-label">{lifecycleLabel}</em>}
            {targetBadges.map((id) => (
              <em key={id} className={`violet-target-badge ${isHumanTelegramTarget(id) ? 'human' : ''}`}>
                @{targetBadgeLabel(id, agentMeta, humanTargetName)}
              </em>
            ))}
          </span>
          <span className="room-search-excerpt"><SearchMatchText text={excerpt} terms={searchResult.terms} /></span>
          {showProviderBadge && (
            <span className="violet-msg-model">
              <ProviderBadge provider={message.shell} size={10} />
              {message.model && <span className="violet-msg-model-text">{message.route === 'auto' && 'Auto String · '}{message.model}{message.effort && ` • ${message.effort}`}</span>}
            </span>
          )}
        </span>
        <span className="room-search-result-arrow" aria-hidden>›</span>
      </button>
    );
  }
  const retryButton = showRetry && (
    <button
      type="button"
      className="violet-msg-retry-send"
      onClick={() => {
        if (showComposerRetry) {
          onRetryComposerMessage?.(message);
        } else {
          onRetryAgentBusMessage?.(message);
        }
      }}
      aria-label="Queued message — try sending now"
      title="Queued — try sending now"
    >
      <QueuedMessageIcon />
    </button>
  );
  const bubble = (
    <article
      className={[
        'violet-msg',
        isPuppeteer ? 'agent puppeteer-origin' : isUser ? 'user' : isProcess ? 'process' : 'agent',
        message.kind,
        showRetry ? 'delivery-issue' : '',
        heldBySolo ? 'solo-held' : '',
        hasLocalPending ? 'local-pending' : '',
        isEmberDream || dreamEntryBody !== null ? 'ember-dream' : '',
        dreamEntryBody !== null ? 'had-dreams' : '',
        isBartenderConflict ? 'bartender-conflict' : '',
        canQuote ? 'quoteable' : '',
        lifecycle ? 'inactive-agent' : '',
        lifecycle ? `inactive-${lifecycle}` : '',
      ].filter(Boolean).join(' ')}
      data-violet-message-id={message.id}
    >
      {showAvatar && (
        <span className={[
          'violet-msg-avatar-host',
          isCommentary ? '' : 'agent-commend-host',
        ].filter(Boolean).join(' ')}
        >
          {isMultiAgentProgress ? (
            <ProgressAvatarStack
              agentIds={progressAgentIds}
              agentMeta={agentMeta}
              entries={progressEntries}
              title={avatarTitle}
              onAgentContextMenu={onAgentContextMenu}
            />
          ) : (
            <span
              className={`violet-msg-avatar tavern-avatar-art ${isPuppeteer ? 'system-puppeteer' : messageAgent?.avatarClass ?? providerAvatarClass(message.agentId, message.shell)}`}
              style={isPuppeteer ? undefined : avatarImageStyleForId(messageAgent?.avatarId)}
              title={avatarTitle}
              aria-hidden
              onContextMenu={(event) => {
                if (isPuppeteer || !onAgentContextMenu) return;
                event.preventDefault();
                event.stopPropagation();
                onAgentContextMenu(message.agentId, { x: event.clientX, y: event.clientY }, 'violet-room');
              }}
            >
              <span />
              <i />
              <b />
            </span>
          )}
          {!isCommentary && !isPuppeteer && (
            <AgentCommendButton
              agentId={message.agentId}
              agentName={messageAgent?.name ?? message.agentId}
              source="violet-room"
              count={record?.commends}
              onCommend={onCommendAgent}
            />
          )}
        </span>
      )}
      {hasLocalPending ? (
        // Kota Local (D3): queue icons share the delivery-clock gutter; a
        // terminal target's retry stays visible above them.
        <span className="violet-msg-local-gutter">
          {retryButton}
          {localPendingAgentIds?.map((agentId) => (
            <LocalQueueButton
              key={agentId}
              agentId={agentId}
              name={agentMeta?.[agentId]?.name ?? agentId}
              onOpen={onOpenLocalWorkbench}
            />
          ))}
        </span>
      ) : retryButton}
      {canQuote && (
        <button
          type="button"
          className="violet-msg-quote"
          onClick={() => {
            const quote = roomQuoteReferenceForMessage(
              message,
              projectRoot,
              agentMeta,
              humanTargetName,
              label,
            );
            if (quote) onQuoteMessage?.(quote);
          }}
          aria-label={`Quote ${label}'s message`}
          title="Quote message"
        >
          <RoomQuoteMark />
        </button>
      )}
      <div className="violet-msg-content">
        {(!isUser || isPuppeteer) && (
          <div className="violet-msg-meta">
            <span className="violet-agent-name-group">
              <ProjectAgentName name={label} compact className={lifecycle ? 'inactive' : ''} />
              {lifecycleLabel && <em className="violet-agent-status-label">{lifecycleLabel}</em>}
            </span>
            {targetBadges.map((agentId) => (
              <em key={agentId} className={`violet-target-badge ${isHumanTelegramTarget(agentId) ? 'human' : ''}`.trim()}>
                @{targetBadgeLabel(agentId, agentMeta, humanTargetName)}
              </em>
            ))}
            {message.kind !== 'message' && !isCommentary && <b>{message.kind}</b>}
            <time>{formatTime(message.timestamp)}</time>
          </div>
        )}
        {isUser && !isPuppeteer && targetBadges.length > 0 && (
          <div className="violet-msg-targets">
            {targetBadges.map((agentId) => (
              <em key={agentId} className={`violet-target-badge ${isHumanTelegramTarget(agentId) ? 'human' : ''}`.trim()}>
                @{targetBadgeLabel(agentId, agentMeta, humanTargetName)}
              </em>
            ))}
            {message.privacy && <em className="violet-target-badge private">private</em>}
            <time>{formatTime(message.timestamp)}</time>
          </div>
        )}
        <div className="violet-msg-body">
          {message.toolImagePaths && message.toolImagePaths.length > 0 && (
            <details className="violet-tool-images-details">
              <summary>
                <span>{message.toolImagePaths.length === 1 ? '1 image' : `${message.toolImagePaths.length} images`}</span>
              </summary>
              <MarkdownText text={message.toolImagePaths.join('\n\n')} projectRoot={projectRoot} enableLocalFileRefs />
            </details>
          )}
          {isCommentary ? (
            <details className="violet-commentary-details">
              <summary>
                <span>Progress</span>
                <em>
                  {progressSummaryCopy.prefix && <>{progressSummaryCopy.prefix} · </>}
                  {isSubagentProgressEntry(latestProgressEntry) && (
                    <SubagentUpdateMark placement="summary" />
                  )}
                  {latestNoteLabel && <NoteUpdateMark placement="summary" label={latestNoteLabel} />}
                  {progressSummaryCopy.preview}
                </em>
              </summary>
              {progressEntries.length > 1 ? (
                <div className="violet-commentary-feed">
                  {progressEntries.map((entry, index) => (
                    <div key={`${message.id}-progress-${index}`} className="violet-commentary-entry">
                      {isMultiAgentProgress && (
                        <ProgressEntrySpeaker
                          entry={entry}
                          agentMeta={agentMeta}
                        />
                      )}
                      <ProgressEntryContent entry={entry} projectRoot={projectRoot} />
                    </div>
                  ))}
                </div>
              ) : (
                <ProgressEntryContent
                  entry={progressEntries[0] ?? progressEntryFromMessage(message, message.text)}
                  projectRoot={projectRoot}
                />
              )}
            </details>
          ) : dreamEntryBody !== null ? (
            <details className="violet-ember-dream-details violet-had-dreams-details">
              <summary>
                <span>Had dreams</span>
                <i className="violet-had-dreams-arrow" aria-hidden="true" />
              </summary>
              <div className="violet-had-dreams-text">{dreamEntryBody}</div>
            </details>
          ) : isEmberDream ? (
            <details className="violet-ember-dream-details">
              <summary>
                <span>{EMBER_DREAM_MESSAGE_TITLE}</span>
              </summary>
              <MarkdownText text={emberDreamMessageBody(message.text)} projectRoot={projectRoot} enableLocalFileRefs />
            </details>
          ) : isBartenderConflict ? (
            <details className="violet-bartender-conflict-details">
              <summary>
                <span>{bartenderConflictSummary(message, agentMeta)}</span>
              </summary>
              <MarkdownText text={message.text} projectRoot={projectRoot} enableLocalFileRefs />
            </details>
          ) : localToolImages ? (
            <details className="violet-tool-images-details">
              <summary>
                <span>{localToolImages.summary}</span>
              </summary>
              <MarkdownText text={localToolImages.body} projectRoot={projectRoot} enableLocalFileRefs />
            </details>
          ) : (
            <>
              {parsedQuotePrompt.quotes.length > 0 && (
                <RoomQuoteCards quotes={parsedQuotePrompt.quotes} />
              )}
              {parsedQuotePrompt.body && (
                <MarkdownText
                  text={parsedQuotePrompt.body}
                  projectRoot={projectRoot}
                  enableLocalFileRefs
                  nativeMessage={message}
                  // A human row's agentId is the agent it went to.
                  senderAgentId={message.role === 'assistant' ? message.agentId : undefined}
                />
              )}
            </>
          )}
          {message.role === 'assistant' && message.kind === 'message' && message.overflowPath && (
            <div className="violet-overflow-file">
              <LocalFileRef
                value={message.overflowPath}
                label="too long, see full response here."
                kind="file"
                projectRoot={projectRoot}
                enableLocalFileRefs
                showFileIcon
              />
            </div>
          )}
          {canOpenTerminal && (
            <button
              type="button"
              className="violet-msg-action"
              onClick={() => onOpenAgentTerminal?.(message.agentId)}
            >
              Open terminal
            </button>
          )}
        </div>
        {heldBySolo && (
          <div className={heldBySolo === 'on' ? 'solo-row-note' : 'solo-row-note plain'}>
            <i aria-hidden />
            <span>{heldBySolo === 'on'
              ? `Not delivered · ${targetBadgeLabel(message.targetAgentIds?.[0] ?? '', agentMeta, humanTargetName)} is in Solo mode`
              : 'Not delivered'}</span>
            <SoloReleaseButton message={message} onRelease={onReleaseSolo}
              label={heldBySolo === 'on' ? 'Turn off Solo and deliver' : 'Deliver now'} />
          </div>
        )}
        {showProviderBadge && (
          <div className="violet-msg-model">
            <ProviderBadge provider={message.shell} size={10} />
            {message.model && (
              <span className="violet-msg-model-text">
                {message.route === 'auto' && 'Auto String · '}
                {message.model}
                {message.effort && <span className="violet-msg-effort"> • {message.effort}</span>}
              </span>
            )}
          </div>
        )}
        {isHumanInput && (
          <HumanModelCaption body={parsedQuotePrompt.body} quoted={parsedQuotePrompt.quotes.length > 0} />
        )}
      </div>
    </article>
  );
  return (
    <>
      {isUser && message.agentId === 'user' && message.temporalGap && (
        <VioletTemporalDivider gap={message.temporalGap} agentMeta={agentMeta} />
      )}
      {bubble}
    </>
  );
});

const HumanModelCaption = memo(function HumanModelCaption({ body, quoted }: {
  body: string;
  quoted: boolean;
}) {
  return (
    <div className="violet-msg-model">
      <HumanBadge size={12} />
      <span className="violet-msg-model-text">
        {HUMAN_MODEL}
        <span className="violet-msg-effort"> • {humanEffort(body, quoted)}</span>
      </span>
    </div>
  );
});

const RoomQuoteCards = memo(function RoomQuoteCards({
  quotes,
}: {
  quotes: readonly RoomQuoteReference[];
}) {
  return (
    <div className="violet-room-quote-cards" data-testid="violet-room-quote-cards">
      {quotes.map((quote, index) => {
        const to = quote.to.map((party) => party.name).join(', ') || 'Room';
        return (
          <div
            key={`${quote.ref}-${index}`}
            className="violet-room-quote-card"
            title={quote.excerpt}
          >
            <span className="violet-room-quote-mark">
              <RoomQuoteMark />
            </span>
            <span className="violet-room-quote-card-copy">
              <span className="violet-room-quote-card-meta">
                {quote.from.name} → {to} · {formatTime(quote.at)}
                {!!quote.assets?.length && ` · ${quote.assets.length} ${quote.assets.length === 1 ? 'ref' : 'refs'}`}
              </span>
              <span className="violet-room-quote-card-excerpt">
                {quote.excerpt}
              </span>
            </span>
          </div>
        );
      })}
    </div>
  );
});

function roomQuoteReferenceForMessage(
  message: VioletRoomMessage,
  projectRoot: string | null | undefined,
  agentMeta: Readonly<Record<AgentId, Agent>> | undefined,
  humanTargetName: string,
  senderLabel: string,
): RoomQuoteReference | null {
  const ref = message.local ? message.quoteRefId : message.id;
  const project = roomQuoteProjectKey(projectRoot);
  const displayText = message.role === 'user'
    ? stripLeadingTemporalGapForDisplay(message.text)
    : message.text;
  const { prefix, rest } = splitLeadingEnvelopePrefix(displayText);
  const sourceText = prefix + parseRoomQuotePrompt(rest).body;
  const excerpt = truncateRoomQuoteExcerpt(sourceText);
  if (!ref || !project || !excerpt.excerpt || !isQuoteableRoomMessage(message)) return null;

  const explicitTargets = message.targetAgentIds ?? [];
  const targetIds = explicitTargets.length > 0
    ? explicitTargets
    : message.role === 'user' && message.agentId !== 'user'
      ? [message.agentId]
      : ['user'];
  const to = uniqueStrings(targetIds).map((id) => ({
    id,
    name: id === 'user' || isHumanTelegramTarget(id)
      ? humanTargetName
      : shortAgentLabel(id, agentMeta),
  }));
  const assets = extractRoomQuoteAssets(sourceText);
  return {
    ref,
    project,
    projectRoot: projectRoot ?? undefined,
    from: message.role === 'user'
      ? { id: 'user', name: 'You' }
      : { id: message.agentId, name: senderLabel },
    to,
    at: message.timestamp,
    ...excerpt,
    ...(assets.length ? { assets } : {}),
    ...(message.privacy ? { private: true } : {}),
    ...(message.privacy && targetIds.length ? { recipientIds: uniqueStrings(targetIds) } : {}),
  };
}

function isQuoteableRoomMessage(message: VioletRoomMessage): boolean {
  if (
    message.deliveryStatus === 'failed' ||
    message.kind === 'compaction' ||
    message.kind === 'commentary' ||
    message.kind === 'thinking' ||
    message.kind === 'tool' ||
    message.kind === 'control' ||
    message.kind === 'interrupt' ||
    message.ghostSasayaki ||
    isTurnInterruptMessage(message) ||
    isBbsThreadPromptMessage(message) ||
    isBartenderConflictMessage(message) ||
    isEmberDreamMessage(message) ||
    emberDreamEntryBody(message) !== null
  ) {
    return false;
  }
  if (message.kind === 'artifact') {
    return !message.local && message.role === 'assistant';
  }
  if (message.kind !== 'message') return false;
  if (message.role === 'user') {
    // Native provider echoes of Agent Bus/system envelopes are plumbing, not
    // human-authored user bubbles. The visible actor-side bubble is the stable
    // quote target for handoffs, Telegram, and Ember reminders.
    if (internalAgentBusEnvelopeEventId(message.text)) return false;
    return message.local ? !!message.quoteRefId : true;
  }
  if (message.role !== 'assistant' || message.local) return false;
  if (message.actorIntent === 'delivery-skipped' || message.nativeEventId?.includes(':skipped')) {
    return false;
  }
  if (message.shell !== 'system') return true;

  const systemActor = systemActorName(message.agentId);
  if (!systemActor) {
    return (
      message.actorIntent === 'handoff' ||
      message.actorIntent === 'message' ||
      !!message.nativeEventId?.startsWith('agentbus-')
    );
  }
  if (message.agentId === 'laughing-man') {
    return (
      message.actorIntent === 'telegram' ||
      !!message.nativeEventId?.startsWith('lm-update-')
    );
  }
  if (message.agentId === 'ember') {
    return (
      message.actorIntent === 'reminder' ||
      !!message.nativeEventId?.startsWith('ember-reminder-')
    );
  }
  return false;
}

function SoloReleaseButton({ message, label, onRelease }: {
  message: VioletRoomMessage;
  label: string;
  onRelease?: (eventId: string) => Promise<void>;
}) {
  const [releasing, setReleasing] = useState(false);
  return (
    <button
      type="button"
      className="solo-row-btn"
      disabled={releasing || !onRelease}
      onClick={() => {
        setReleasing(true);
        void onRelease?.(message.nativeEventId ?? '').finally(() => setReleasing(false));
      }}
    >
      {label}
    </button>
  );
}

function LocalQueueIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <path d="M3 5h15M3 10h11M3 15h7m4 2h7m-3-3 3 3-3 3" />
    </svg>
  );
}

function LocalQueueButton({
  agentId,
  name,
  onOpen,
}: {
  agentId: AgentId;
  name: string;
  onOpen?: (agentId: AgentId, section?: 'queue') => void;
}) {
  const label = `Queued for ${name}`;
  const tip = <span className="violet-msg-local-queue-tip" aria-hidden>{label}</span>;
  if (!onOpen) {
    return (
      <span className="violet-msg-local-queue" role="img" aria-label={label}>
        <LocalQueueIcon />
        {tip}
      </span>
    );
  }
  return (
    <button
      type="button"
      className="violet-msg-local-queue"
      aria-label={`${label}. Open message queue`}
      onClick={() => onOpen(agentId, 'queue')}
    >
      <LocalQueueIcon />
      {tip}
    </button>
  );
}

function QueuedMessageIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <circle cx="12" cy="12" r="9.5" />
      <path d="M12 7.6v4.9l3.1 1.85" />
    </svg>
  );
}

function NoteUpdateMark({ placement, label }: { placement: 'summary' | 'entry'; label: string }) {
  return <span className={`violet-note-origin violet-note-origin-${placement}`} role="img" aria-label={label}>
    <img src={noteUpdateIconUrl} alt="" aria-hidden draggable={false} />
    <span className="violet-note-origin-label">{label}</span>
  </span>;
}

function SubagentUpdateMark({ placement }: { placement: 'summary' | 'entry' }) {
  return (
    <span
      className={`violet-subagent-origin violet-subagent-origin-${placement}`}
      role="img"
      aria-label="Subagent update"
    >
      <img src={subagentUpdateIconUrl} alt="" aria-hidden draggable={false} />
      <span className="violet-subagent-origin-label">Subagent</span>
    </span>
  );
}

const GhostSasayakiBubble = memo(function GhostSasayakiBubble({
  message,
  projectRoot,
}: {
  message: VioletRoomMessage;
  projectRoot?: string | null;
}) {
  return (
    <article
      className="violet-msg user ghost-sasayaki"
      data-violet-message-id={message.id}
    >
      <details className="violet-ghost-sasayaki-details">
        <summary>
          <span>Ghost Sasayaki</span>
        </summary>
        <div className="violet-ghost-sasayaki-body">
          <MarkdownText
            text={message.text}
            projectRoot={projectRoot}
            enableLocalFileRefs
            nativeMessage={message}
          />
        </div>
      </details>
    </article>
  );
});

/* BBS prompts (reply/post wrappers sent from the BBS panel or composer)
   read as internal plumbing in the room — collapse them behind a pill. */
const BBS_PROMPT_PREFIXES = [
  'You are replying to a Kota BBS thread',
  'You are creating a Kota BBS thread',
] as const;

function isBbsThreadPromptMessage(message: VioletRoomMessage): boolean {
  if (message.kind !== 'message') return false;
  const text = trimTerminalEnvelopePadding(stripLeadingProviderAttachmentMarkers(message.text));
  const inner = text.startsWith('<KOTA_MESSAGE')
    ? text.replace(/^<KOTA_MESSAGE[^>]*>\s*/, '')
    : text;
  return BBS_PROMPT_PREFIXES.some((prefix) => inner.startsWith(prefix));
}

const BbsThreadPromptBubble = memo(function BbsThreadPromptBubble({
  message,
  projectRoot,
}: {
  message: VioletRoomMessage;
  projectRoot?: string | null;
}) {
  return (
    <article
      className="violet-msg user ghost-sasayaki bbs-thread-prompt"
      data-violet-message-id={message.id}
    >
      <details className="violet-ghost-sasayaki-details">
        <summary>
          <span>Check this BBS Thread</span>
        </summary>
        <div className="violet-ghost-sasayaki-body">
          <MarkdownText text={message.text} projectRoot={projectRoot} enableLocalFileRefs />
        </div>
      </details>
    </article>
  );
});

const EMBER_DREAM_MESSAGE_TITLE = "It's time to dream.";

const ProgressAvatarStack = memo(function ProgressAvatarStack({
  agentIds,
  agentMeta,
  entries,
  title,
  onAgentContextMenu,
}: {
  agentIds: readonly string[];
  agentMeta?: Readonly<Record<AgentId, Agent>>;
  entries: readonly VioletProgressEntry[];
  title: string;
  onAgentContextMenu?: (
    id: AgentId,
    point: { x: number; y: number },
    source?: ProjectAgentCommendSource,
  ) => void;
}) {
  const visibleAgentIds = agentIds.slice(0, 3);
  const overflow = Math.max(0, agentIds.length - visibleAgentIds.length);
  return (
    <span className="violet-progress-avatar-stack" title={title} aria-hidden>
      {visibleAgentIds.map((agentId) => {
        const agent = progressEntryAgent(agentId, entries, agentMeta);
        return (
          <span
            key={agentId}
            className={`violet-progress-avatar-mini tavern-avatar-art ${agent?.avatarClass ?? providerAvatarClass(agentId)}`}
            style={avatarImageStyleForId(agent?.avatarId)}
            onContextMenu={(event) => {
              if (!onAgentContextMenu) return;
              event.preventDefault();
              event.stopPropagation();
              onAgentContextMenu(agentId, { x: event.clientX, y: event.clientY }, 'violet-room');
            }}
          >
            <span />
            <i />
            <b />
          </span>
        );
      })}
      {overflow > 0 && <span className="violet-progress-avatar-more">+{overflow}</span>}
    </span>
  );
});

const ProgressEntrySpeaker = memo(function ProgressEntrySpeaker({
  entry,
  agentMeta,
}: {
  entry: VioletProgressEntry;
  agentMeta?: Readonly<Record<AgentId, Agent>>;
}) {
  const agent = progressEntryAgent(entry.agentId, [entry], agentMeta);
  const label = progressAgentLabel(entry.agentId, agentMeta, entry);
  return (
    <div className="violet-commentary-entry-speaker">
      <span
        className={`violet-commentary-entry-avatar tavern-avatar-art ${agent?.avatarClass ?? providerAvatarClass(entry.agentId, entry.shell)}`}
        style={avatarImageStyleForId(agent?.avatarId)}
        aria-hidden
      >
        <span />
        <i />
        <b />
      </span>
      <ProjectAgentName name={label} compact />
      <time>{formatTime(entry.timestamp)}</time>
    </div>
  );
});

const ProgressEntryContent = memo(function ProgressEntryContent({
  entry,
  projectRoot,
}: {
  entry: VioletProgressEntry;
  projectRoot?: string | null;
}) {
  const subagent = isSubagentProgressEntry(entry);
  const noteLabel = noteProgressLabel(entry);
  if (noteLabel) {
    return <div className="violet-commentary-entry-content note">
      <NoteUpdateMark placement="entry" label={noteLabel} />
      <MarkdownText text={entry.text} projectRoot={projectRoot} enableLocalFileRefs senderAgentId={entry.agentId} />
    </div>;
  }
  if (!subagent) {
    return <MarkdownText text={entry.text} projectRoot={projectRoot} enableLocalFileRefs senderAgentId={entry.agentId} />;
  }
  return (
    <div className="violet-commentary-entry-content subagent">
      <SubagentUpdateMark placement="entry" />
      <MarkdownText text={entry.text} projectRoot={projectRoot} enableLocalFileRefs senderAgentId={entry.agentId} />
    </div>
  );
});

function compactPreview(text: string): string {
  const value = text.replace(/\s+/g, ' ').trim();
  if (value.length <= 96) return value;
  return `${value.slice(0, 95)}...`;
}

function progressSummary(
  updateCount: number,
  agentCount: number,
  latestText: string,
): { prefix: string; preview: string } {
  const preview = compactPreview(latestText);
  const parts = [];
  if (updateCount > 1) parts.push(`${updateCount} updates`);
  if (agentCount > 1) parts.push(`${agentCount} agents`);
  return { prefix: parts.join(' · '), preview };
}

function isSubagentProgressEntry(entry?: VioletProgressEntry): boolean {
  return entry?.messageOrigin === 'subagent';
}

// A saved mark change, by the origin `kota-my-soul` gives its room row. `note` is an added
// mark: the only kind written before edits and deletes were reported.
const NOTE_PROGRESS_LABELS = new Map([['note', 'Add Note'], ['note_edit', 'Edit Note'], ['note_delete', 'Delete Note']]);

function noteProgressLabel(entry?: VioletProgressEntry): string | null {
  return (entry?.messageOrigin && NOTE_PROGRESS_LABELS.get(entry.messageOrigin)) || null;
}

function progressEntriesForMessage(message: VioletRoomMessage): readonly VioletProgressEntry[] {
  const structured = message.progressEntries?.filter((entry) => entry.text.trim().length > 0) ?? [];
  if (structured.length > 0) return structured;
  const textEntries = message.progressItems?.filter((item) => item.trim().length > 0) ?? [];
  const texts = textEntries.length > 0 ? textEntries : [message.text];
  return texts
    .filter((text) => text.trim().length > 0)
    .map((text) => progressEntryFromMessage(message, text));
}

function progressEntryFromMessage(message: VioletRoomMessage, text: string): VioletProgressEntry {
  return {
    agentId: message.agentId,
    shell: message.shell,
    timestamp: message.timestamp,
    text,
    messageOrigin: message.messageOrigin,
    agentDisplayName: message.agentDisplayName,
    agentAvatarId: message.agentAvatarId,
    agentProvider: message.agentProvider,
    agentStatus: message.agentStatus,
  };
}

function distinctProgressAgentIds(entries: readonly VioletProgressEntry[]): string[] {
  const out: string[] = [];
  for (const entry of entries) {
    if (!out.includes(entry.agentId)) out.push(entry.agentId);
  }
  return out;
}

function progressEntryAgent(
  agentId: string,
  entries: readonly VioletProgressEntry[],
  agentMeta?: Readonly<Record<AgentId, Agent>>,
): Agent | undefined {
  const liveAgent = agentMeta?.[agentId];
  if (liveAgent) return liveAgent;
  const entry = entries.find((item) => item.agentId === agentId);
  return entry ? agentSnapshotFromProgressEntry(entry) : undefined;
}

function progressAgentLabel(
  agentId: string,
  agentMeta?: Readonly<Record<AgentId, Agent>>,
  entry?: VioletProgressEntry,
): string {
  return agentMeta?.[agentId]?.name
    ?? entry?.agentDisplayName
    ?? systemActorName(agentId)
    ?? agentId;
}

// Kota Local tool images arrive as one artifact per tool result: a summary line,
// then the stored image paths. They stay folded until opened.
function localToolImagesParts(message: VioletRoomMessage): { summary: string; body: string } | null {
  if (message.role !== 'assistant' || message.kind !== 'artifact' || message.shell !== 'kota-local') {
    return null;
  }
  const split = message.text.indexOf('\n\n');
  if (split < 0) return null;
  return { summary: message.text.slice(0, split), body: message.text.slice(split + 2) };
}

// Each Kota Local tool image row joins the next reply of the same agent and shell, so a
// shell `system` Agent Bus row is never the host. This runs after both room filters; they
// keep or drop an image row together with its host, so every filter combination shows the
// same bubble. Rows with no later host stay where they are.
export function mergeLocalToolImages<T extends VioletRoomMessage>(messages: readonly T[]): readonly T[] {
  const waiting = new Map<string, number[]>();
  const rowPaths = new Map<number, string[]>();
  const hostPaths = new Map<number, string[]>();
  const merged = new Set<number>();
  messages.forEach((message, index) => {
    const key = `${message.agentId}\u001f${message.shell}`;
    const parts = localToolImagesParts(message);
    if (parts) {
      rowPaths.set(index, parts.body.split('\n').map((line) => line.trim()).filter(Boolean));
      const rows = waiting.get(key);
      if (rows) rows.push(index);
      else waiting.set(key, [index]);
      return;
    }
    const rows = message.role === 'assistant' && message.kind === 'message' ? waiting.get(key) : undefined;
    if (!rows) return;
    hostPaths.set(index, rows.flatMap((row) => rowPaths.get(row) ?? []));
    rows.forEach((row) => merged.add(row));
    waiting.delete(key);
  });
  if (hostPaths.size === 0) return messages;
  return messages.flatMap((message, index) => {
    if (merged.has(index)) return [];
    const toolImagePaths = hostPaths.get(index);
    return toolImagePaths ? [{ ...message, toolImagePaths }] : [message];
  });
}

function isBartenderConflictMessage(message: VioletRoomMessage): boolean {
  return (
    message.agentId === 'bartender' &&
    message.kind === 'message' &&
    !!message.nativeEventId?.startsWith('bartender-conflict:') &&
    message.text.includes('Git said:')
  );
}

function bartenderConflictSummary(
  message: VioletRoomMessage,
  agentMeta?: Readonly<Record<AgentId, Agent>>,
): string {
  const target = message.targetAgentIds?.[0];
  return target
    ? `@${shortAgentLabel(target, agentMeta)} resolving worktree conflict`
    : 'Resolve worktree conflict';
}

function isEmberDreamMessage(message: VioletRoomMessage): boolean {
  return (
    message.agentId === 'ember' &&
    message.kind === 'message' &&
    message.text.trimStart().startsWith(EMBER_DREAM_MESSAGE_TITLE)
  );
}

function emberDreamEntryBody(message: VioletRoomMessage): string | null {
  if (message.role !== 'assistant' || message.kind !== 'message' || message.agentId === 'ember') return null;
  const text = message.text.trim();
  const open = '<KOTA_DREAM_ENTRY>';
  const close = '</KOTA_DREAM_ENTRY>';
  // The complete message is the envelope. Empty or unexpected contents still count.
  if (!text.startsWith(open) || !text.endsWith(close)) return null;
  return text.slice(open.length, -close.length).trim();
}

function isTurnInterruptMessage(message: VioletRoomMessage): boolean {
  if (message.kind === 'interrupt') return true;
  const text = message.text.trim().toLowerCase();
  return (
    text.startsWith('<turn_aborted>') &&
    text.endsWith('</turn_aborted>') &&
    text.includes('interrupted the previous turn')
  );
}

function turnInterruptActorLabel(
  message: VioletRoomMessage,
  agentMeta?: Readonly<Record<AgentId, Agent>>,
): string {
  return agentMeta?.[message.agentId]?.name
    ?? message.agentDisplayName
    ?? systemActorName(message.agentId)
    ?? message.agentId;
}

function emberDreamMessageBody(text: string): string {
  const trimmed = text.trimStart();
  if (!trimmed.startsWith(EMBER_DREAM_MESSAGE_TITLE)) return text;
  return trimmed.slice(EMBER_DREAM_MESSAGE_TITLE.length).replace(/^\s+/, '');
}

type ClaudeNativeMessageRef = Pick<
  VioletChatMessage,
  'shell' | 'sourcePath' | 'nativeEventId'
>;

type ClaudeNativeImageRequestDescriptor = {
  key: string;
  sourcePath: string;
  nativeEventId: string;
  maxImages: number;
};

type ClaudeNativeImageRenderState = {
  cacheKeys: ReadonlyMap<string, string>;
  settled: boolean;
  request: () => void;
};

type MarkdownRenderOptions = {
  projectRoot?: string | null;
  senderAgentId?: string;
  previewImageRefs: ReadonlySet<string>;
  enableLocalFileRefs: boolean;
  claudeNativeImages: ClaudeNativeImageRenderState | null;
};

const VIOLET_INLINE_IMAGE_PREVIEW_LIMIT = 9;
const VIOLET_INLINE_IMAGE_CACHE_LIMIT = 50;
const VIOLET_INLINE_IMAGE_PRELOAD_MARGIN = '480px 0px';
const CLAUDE_NATIVE_IMAGE_MARKER_LIMIT = 16;
const CLAUDE_NATIVE_EVENT_RESULT_CACHE_LIMIT = 160;
const CLAUDE_NATIVE_SOURCE_PATH_PATTERN = /^\/.*\/\.claude\/projects\/.+\.jsonl$/;
const CLAUDE_NATIVE_EVENT_ID_PATTERN = /^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?::\d+)?$/i;
const CLAUDE_NATIVE_IMAGE_DATA_URL_PATTERN = /^data:image\/(?:png|jpeg|gif|webp);base64,/i;
const violetInlineImageDataUrlCache = new Map<string, string>();
const claudeNativeEventResultCache = new Map<string, ReadonlyMap<string, string>>();
const claudeNativeEventInFlight = new Map<string, Promise<ReadonlyMap<string, string>>>();
const EMPTY_IMAGE_REF_SET = new Set<string>();
const EMPTY_NATIVE_IMAGE_CACHE_KEYS = new Map<string, string>();
const DEFAULT_MARKDOWN_RENDER_OPTIONS: MarkdownRenderOptions = {
  projectRoot: null,
  previewImageRefs: EMPTY_IMAGE_REF_SET,
  enableLocalFileRefs: false,
  claudeNativeImages: null,
};

export const MarkdownText = memo(function MarkdownText({
  text,
  projectRoot,
  enableLocalFileRefs = false,
  nativeMessage,
  senderAgentId,
}: {
  text: string;
  projectRoot?: string | null;
  enableLocalFileRefs?: boolean;
  nativeMessage?: ClaudeNativeMessageRef | null;
  senderAgentId?: string;
}) {
  const blocks = useMemo(() => parseMarkdownBlocks(text), [text]);
  const previewImageRefs = useMemo(() => collectPreviewImageRefs(text), [text]);
  const claudeNativeRequest = useMemo(() => claudeNativeImageRequestDescriptor(
    text,
    nativeMessage,
    VIOLET_INLINE_IMAGE_PREVIEW_LIMIT - previewImageRefs.size,
  ), [
    nativeMessage?.nativeEventId,
    nativeMessage?.shell,
    nativeMessage?.sourcePath,
    previewImageRefs,
    text,
  ]);
  const claudeNativeImages = useClaudeNativeImages(claudeNativeRequest);
  const renderOptions = useMemo<MarkdownRenderOptions>(() => ({
    projectRoot: projectRoot ?? null,
    senderAgentId,
    previewImageRefs,
    enableLocalFileRefs,
    claudeNativeImages,
  }), [claudeNativeImages, enableLocalFileRefs, previewImageRefs, projectRoot, senderAgentId]);
  return (
    <div className="violet-msg-text">
      {blocks.map((block, index) => {
        if (block.kind === 'code') {
          if (block.lang === 'html') {
            return <HtmlDrawingBlock key={index} html={block.text} />;
          }
          if (block.lang === 'mermaid' && block.closed) {
            return <MermaidBlock key={index} source={block.text} />;
          }
          return (
            <pre key={index} className="violet-md-code">
              <code>{block.text}</code>
            </pre>
          );
        }
        if (block.kind === 'heading') {
          const Heading = `h${Math.min(block.level, 4)}` as keyof JSX.IntrinsicElements;
          return <Heading key={index} className="violet-md-heading">{renderInlineMarkdown(block.text, renderOptions)}</Heading>;
        }
        if (block.kind === 'quote') {
          return <blockquote key={index}>{renderInlineMarkdown(block.text, renderOptions)}</blockquote>;
        }
        if (block.kind === 'ul') {
          return <ul key={index}>{block.items.map((item, itemIndex) => <li key={itemIndex}>{renderInlineMarkdown(item, renderOptions)}</li>)}</ul>;
        }
        if (block.kind === 'ol') {
          return <ol key={index} start={block.start}>{block.items.map((item, itemIndex) => <li key={itemIndex}>{renderInlineMarkdown(item, renderOptions)}</li>)}</ol>;
        }
        if (block.kind === 'table') {
          return (
            <div key={index} className="violet-md-table-wrap">
              <table className="violet-md-table">
                <thead>
                  <tr>
                    {block.headers.map((header, cellIndex) => (
                      <th key={cellIndex}>{renderInlineMarkdown(header, renderOptions)}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {block.rows.map((row, rowIndex) => (
                    <tr key={rowIndex}>
                      {block.headers.map((_, cellIndex) => (
                        <td key={cellIndex}>{renderInlineMarkdown(row[cellIndex] ?? '', renderOptions)}</td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          );
        }
        if (block.kind === 'canvas') {
          return (
            <CanvasReferenceBlock
              key={index}
              snapshot={block.snapshot}
              editable={block.editable}
              note={block.note}
            />
          );
        }
        if (block.kind === 'paragraph') {
          return <p key={index}>{renderInlineMarkdown(block.text, renderOptions)}</p>;
        }
        return null;
      })}
    </div>
  );
});

function claudeNativeImageRequestDescriptor(
  text: string,
  nativeMessage: ClaudeNativeMessageRef | null | undefined,
  remainingPreviewSlots: number,
): ClaudeNativeImageRequestDescriptor | null {
  if (nativeMessage?.shell !== 'claude' || remainingPreviewSlots <= 0) return null;
  const sourcePath = nativeMessage.sourcePath?.trim();
  const nativeEventId = nativeMessage.nativeEventId?.trim();
  if (!sourcePath || !nativeEventId || !CLAUDE_NATIVE_SOURCE_PATH_PATTERN.test(sourcePath)) {
    return null;
  }
  const eventMatch = nativeEventId.match(CLAUDE_NATIVE_EVENT_ID_PATTERN);
  if (!eventMatch) return null;
  const markerIds = collectClaudeNativeImageMarkerIds(text);
  if (markerIds.length === 0) return null;
  const eventUuid = eventMatch[1]!.toLowerCase();
  return {
    key: JSON.stringify([sourcePath, eventUuid]),
    sourcePath,
    nativeEventId,
    maxImages: Math.min(
      remainingPreviewSlots,
      markerIds.length,
      VIOLET_INLINE_IMAGE_PREVIEW_LIMIT,
    ),
  };
}

function collectClaudeNativeImageMarkerIds(text: string): string[] {
  const ids: string[] = [];
  const seen = new Set<string>();
  for (const match of text.matchAll(/\[Image #(\d+)\]/g)) {
    const rawId = match[1] ?? '';
    const parsed = Number.parseInt(rawId, 10);
    if (!rawId || !Number.isSafeInteger(parsed) || parsed < 0 || parsed > 0xffff_ffff) continue;
    const id = String(parsed);
    if (seen.has(id)) continue;
    seen.add(id);
    ids.push(id);
    if (ids.length >= CLAUDE_NATIVE_IMAGE_MARKER_LIMIT) break;
  }
  return ids;
}

function cachedClaudeNativeEventResult(
  key: string,
): ReadonlyMap<string, string> | null {
  if (!claudeNativeEventResultCache.has(key)) return null;
  const result = claudeNativeEventResultCache.get(key) ?? EMPTY_NATIVE_IMAGE_CACHE_KEYS;
  const dataUrlsStillCached = result.size === 0 || Array.from(result.values()).every(
    (cacheKey) => violetInlineImageDataUrlCache.has(cacheKey),
  );
  if (!dataUrlsStillCached) {
    claudeNativeEventResultCache.delete(key);
    return null;
  }
  claudeNativeEventResultCache.delete(key);
  claudeNativeEventResultCache.set(key, result);
  return result;
}

function rememberClaudeNativeEventResult(
  key: string,
  result: ReadonlyMap<string, string>,
): void {
  claudeNativeEventResultCache.delete(key);
  claudeNativeEventResultCache.set(key, result);
  while (claudeNativeEventResultCache.size > CLAUDE_NATIVE_EVENT_RESULT_CACHE_LIMIT) {
    const oldest = claudeNativeEventResultCache.keys().next().value;
    if (!oldest) break;
    claudeNativeEventResultCache.delete(oldest);
  }
}

function loadClaudeNativeEventImages(
  request: ClaudeNativeImageRequestDescriptor,
): Promise<ReadonlyMap<string, string>> {
  const cached = cachedClaudeNativeEventResult(request.key);
  if (cached) return Promise.resolve(cached);
  const existing = claudeNativeEventInFlight.get(request.key);
  if (existing) return existing;

  const pending = claudeNativeImagesForEvent({
    sourcePath: request.sourcePath,
    nativeEventId: request.nativeEventId,
    maxImages: request.maxImages,
  })
    .then((images) => {
      const cacheKeys = new Map<string, string>();
      for (const [rawId, dataUrl] of Object.entries(images)) {
        if (cacheKeys.size >= request.maxImages) break;
        if (!/^\d+$/.test(rawId) || !CLAUDE_NATIVE_IMAGE_DATA_URL_PATTERN.test(dataUrl)) continue;
        const parsed = Number.parseInt(rawId, 10);
        if (!Number.isSafeInteger(parsed) || parsed < 0 || parsed > 0xffff_ffff) continue;
        const id = String(parsed);
        const cacheKey = `${request.key}:${id}`;
        rememberInlineImageDataUrl(cacheKey, dataUrl);
        cacheKeys.set(id, cacheKey);
      }
      rememberClaudeNativeEventResult(request.key, cacheKeys);
      return cacheKeys;
    })
    .catch(() => {
      rememberClaudeNativeEventResult(request.key, EMPTY_NATIVE_IMAGE_CACHE_KEYS);
      return EMPTY_NATIVE_IMAGE_CACHE_KEYS;
    });
  claudeNativeEventInFlight.set(request.key, pending);
  void pending.finally(() => {
    if (claudeNativeEventInFlight.get(request.key) === pending) {
      claudeNativeEventInFlight.delete(request.key);
    }
  });
  return pending;
}

function useClaudeNativeImages(
  request: ClaudeNativeImageRequestDescriptor | null,
): ClaudeNativeImageRenderState | null {
  const [result, setResult] = useState<{
    key: string;
    cacheKeys: ReadonlyMap<string, string>;
  } | null>(() => {
    if (!request) return null;
    const cached = cachedClaudeNativeEventResult(request.key);
    return cached ? { key: request.key, cacheKeys: cached } : null;
  });

  useEffect(() => {
    if (!request) {
      setResult(null);
      return;
    }
    const cached = cachedClaudeNativeEventResult(request.key);
    setResult((current) => {
      if (current?.key === request.key && current.cacheKeys === cached) return current;
      return cached ? { key: request.key, cacheKeys: cached } : null;
    });
  }, [request?.key]);

  const settled = !!request && result?.key === request.key;
  const requestImages = useCallback(() => {
    if (!request || settled) return;
    const key = request.key;
    void loadClaudeNativeEventImages(request).then((cacheKeys) => {
      setResult((current) => (
        current?.key === key && current.cacheKeys === cacheKeys
          ? current
          : { key, cacheKeys }
      ));
    });
  }, [request, settled]);

  return useMemo(() => request ? {
    cacheKeys: settled ? result?.cacheKeys ?? EMPTY_NATIVE_IMAGE_CACHE_KEYS : EMPTY_NATIVE_IMAGE_CACHE_KEYS,
    settled,
    request: requestImages,
  } : null, [request, requestImages, result?.cacheKeys, settled]);
}

const HTML_DRAWING_MIN_HEIGHT = 160;
const HTML_DRAWING_MAX_HEIGHT = 420;
const HTML_DRAWING_MAX_VIEWPORT_RATIO = 0.58;
const HTML_DRAWING_PREVIEW_STYLE_ID = 'kota-html-preview-spacing';
const HTML_DRAWING_PREVIEW_STYLE = `
:where(body.kota-html-preview-spacing) {
  overflow-wrap: anywhere;
}
:where(body.kota-html-preview-spacing > * + *) {
  margin-block-start: 12px;
}
:where(body.kota-html-preview-spacing :is(table, pre, figure, blockquote, ul, ol) + *) {
  margin-block-start: 14px;
}
`;

function clampHtmlDrawingHeight(height: number): number {
  const viewportMax = typeof window === 'undefined'
    ? HTML_DRAWING_MAX_HEIGHT
    : Math.floor(window.innerHeight * HTML_DRAWING_MAX_VIEWPORT_RATIO);
  const maxHeight = Math.max(
    HTML_DRAWING_MIN_HEIGHT,
    Math.min(HTML_DRAWING_MAX_HEIGHT, viewportMax),
  );
  return Math.min(maxHeight, Math.max(HTML_DRAWING_MIN_HEIGHT, Math.ceil(height)));
}

function readHtmlDrawingHeight(frame: HTMLIFrameElement | null): number | null {
  try {
    const document = frame?.contentDocument;
    if (!document) return null;
    const body = document.body;
    const root = document.documentElement;
    const height = Math.max(
      body?.scrollHeight ?? 0,
      body?.offsetHeight ?? 0,
      root?.scrollHeight ?? 0,
      root?.offsetHeight ?? 0,
    );
    return clampHtmlDrawingHeight(height);
  } catch {
    return null;
  }
}

function applyHtmlDrawingPreviewSpacing(document: Document | null) {
  if (!document?.documentElement) return;
  let style = document.getElementById(HTML_DRAWING_PREVIEW_STYLE_ID) as HTMLStyleElement | null;
  if (!style) {
    style = document.createElement('style');
    style.id = HTML_DRAWING_PREVIEW_STYLE_ID;
    style.textContent = HTML_DRAWING_PREVIEW_STYLE;
    (document.head ?? document.documentElement).appendChild(style);
  }
  document.body?.classList.add('kota-html-preview-spacing');
}

const HtmlDrawingBlock = memo(function HtmlDrawingBlock({ html }: { html: string }) {
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  const cleanupRef = useRef<(() => void) | null>(null);
  const [frameHeight, setFrameHeight] = useState(HTML_DRAWING_MIN_HEIGHT);

  const cleanupObservers = useCallback(() => {
    cleanupRef.current?.();
    cleanupRef.current = null;
  }, []);

  const measureHeight = useCallback(() => {
    const nextHeight = readHtmlDrawingHeight(iframeRef.current);
    if (nextHeight === null) return;
    setFrameHeight((currentHeight) => (
      currentHeight === nextHeight ? currentHeight : nextHeight
    ));
  }, []);

  const handleLoad = useCallback(() => {
    cleanupObservers();

    let document: Document | null = null;
    let frameWindow: Window | null = null;
    try {
      document = iframeRef.current?.contentDocument ?? null;
      frameWindow = iframeRef.current?.contentWindow ?? null;
    } catch {
      return;
    }
    applyHtmlDrawingPreviewSpacing(document);
    measureHeight();

    const cleanups: Array<() => void> = [];
    if (document && typeof ResizeObserver !== 'undefined') {
      const observer = new ResizeObserver(measureHeight);
      observer.observe(document.documentElement);
      if (document.body) observer.observe(document.body);
      cleanups.push(() => observer.disconnect());
    }

    const settleTimer = window.setTimeout(measureHeight, 80);
    cleanups.push(() => window.clearTimeout(settleTimer));

    if (frameWindow) {
      frameWindow.addEventListener('resize', measureHeight);
      cleanups.push(() => frameWindow.removeEventListener('resize', measureHeight));
    }

    cleanupRef.current = () => {
      cleanups.forEach((cleanup) => cleanup());
    };
  }, [cleanupObservers, measureHeight]);

  useEffect(() => {
    setFrameHeight(HTML_DRAWING_MIN_HEIGHT);
    cleanupObservers();
  }, [cleanupObservers, html]);

  useEffect(() => {
    window.addEventListener('resize', measureHeight);
    return () => window.removeEventListener('resize', measureHeight);
  }, [measureHeight]);

  useEffect(() => cleanupObservers, [cleanupObservers]);

  return (
    <div className="violet-html-drawing">
      <iframe
        ref={iframeRef}
        title="Agent HTML drawing"
        // Same-origin lets the parent measure srcDoc height; do not add allow-scripts.
        sandbox="allow-same-origin"
        srcDoc={html}
        style={{ height: frameHeight }}
        onLoad={handleLoad}
      />
      <details>
        <summary>HTML source</summary>
        <pre className="violet-md-code">
          <code>{html}</code>
        </pre>
      </details>
    </div>
  );
});

const RichInline = memo(function RichInline({
  text,
  options,
}: {
  text: string;
  options: MarkdownRenderOptions;
}) {
  const includeClaudeMarkers = !!options.claudeNativeImages;
  const parts = useMemo(
    () => splitRichText(text, includeClaudeMarkers),
    [includeClaudeMarkers, text],
  );
  return (
    <>
      {parts.map((part, index) => {
        if (part.kind === 'text') return <span key={index}>{part.value}</span>;
        if (part.kind === 'claude-image-marker') {
          return (
            <ClaudeNativeImageMarker
              key={index}
              label={part.value}
              markerId={part.markerId}
              state={options.claudeNativeImages!}
            />
          );
        }
        return (
          <LocalFileRef
            key={index}
            value={part.value}
            kind={part.kind}
            projectRoot={options.projectRoot}
            senderAgentId={options.senderAgentId}
            enableLocalFileRefs={options.enableLocalFileRefs}
            previewImage={part.kind === 'image' && options.previewImageRefs.has(part.value)}
          />
        );
      })}
    </>
  );
});

const ClaudeNativeImageMarker = memo(function ClaudeNativeImageMarker({
  label,
  markerId,
  state,
}: {
  label: string;
  markerId: string;
  state: ClaudeNativeImageRenderState;
}) {
  const triggerRef = useRef<HTMLSpanElement | null>(null);
  const cacheKey = state.cacheKeys.get(markerId) ?? null;
  const loadDataUrl = useCallback(() => {
    const dataUrl = cacheKey ? violetInlineImageDataUrlCache.get(cacheKey) : null;
    return dataUrl
      ? Promise.resolve(dataUrl)
      : Promise.reject(new Error('Claude native image is no longer cached.'));
  }, [cacheKey]);

  useEffect(() => {
    if (cacheKey || state.settled) return undefined;
    const target = triggerRef.current;
    if (!target || typeof IntersectionObserver === 'undefined') return undefined;
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      state.request();
      observer.disconnect();
    }, { rootMargin: VIOLET_INLINE_IMAGE_PRELOAD_MARGIN });
    observer.observe(target);
    return () => observer.disconnect();
  }, [cacheKey, state]);

  if (!cacheKey) {
    return <span ref={state.settled ? undefined : triggerRef}>{label}</span>;
  }
  return (
    <InlineImagePreview
      key={cacheKey}
      cacheKey={cacheKey}
      alt={label}
      loadDataUrl={loadDataUrl}
    />
  );
});

type MarkdownBlock =
  | { kind: 'paragraph'; text: string }
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'quote'; text: string }
  | { kind: 'ul'; items: string[] }
  | { kind: 'ol'; items: string[]; start?: number }
  | { kind: 'table'; headers: string[]; rows: string[][] }
  | { kind: 'code'; text: string; lang?: string; closed: boolean }
  | { kind: 'canvas'; snapshot?: string; editable?: string; note?: string };

function parseMarkdownBlocks(text: string): MarkdownBlock[] {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  const blocks: MarkdownBlock[] = [];
  let paragraph: string[] = [];
  const flushParagraph = () => {
    if (paragraph.length > 0) {
      blocks.push({ kind: 'paragraph', text: paragraph.join('\n') });
      paragraph = [];
    }
  };
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index] ?? '';
    const trimmed = line.trim();
    if (trimmed === '[canvas]') {
      flushParagraph();
      const canvasLines: string[] = [];
      let trailing = '';
      index += 1;
      while (index < lines.length) {
        const current = lines[index] ?? '';
        const closeIndex = current.indexOf('[/canvas]');
        if (closeIndex >= 0) {
          const beforeClose = current.slice(0, closeIndex);
          if (beforeClose.trim()) canvasLines.push(beforeClose);
          trailing = current.slice(closeIndex + '[/canvas]'.length).trim();
          break;
        }
        canvasLines.push(current);
        index += 1;
      }
      blocks.push(parseCanvasBlock(canvasLines));
      if (trailing) paragraph.push(trailing);
      continue;
    }
    if (trimmed.startsWith('```')) {
      flushParagraph();
      const lang = trimmed.slice(3).trim().split(/\s+/)[0]?.toLowerCase() || undefined;
      const codeLines: string[] = [];
      index += 1;
      while (index < lines.length && !(lines[index] ?? '').trim().startsWith('```')) {
        codeLines.push(lines[index] ?? '');
        index += 1;
      }
      blocks.push({ kind: 'code', text: codeLines.join('\n'), lang, closed: index < lines.length });
      continue;
    }
    if (!trimmed) {
      flushParagraph();
      continue;
    }
    if (isMarkdownTableStart(lines, index)) {
      flushParagraph();
      const headers = parseMarkdownTableRow(lines[index] ?? '');
      index += 2;
      const rows: string[][] = [];
      while (index < lines.length && isMarkdownTableRow(lines[index] ?? '')) {
        rows.push(parseMarkdownTableRow(lines[index] ?? ''));
        index += 1;
      }
      index -= 1;
      blocks.push({ kind: 'table', headers, rows });
      continue;
    }
    const heading = trimmed.match(/^(#{1,4})\s+(.+)$/);
    if (heading) {
      flushParagraph();
      blocks.push({ kind: 'heading', level: heading[1]!.length, text: heading[2]! });
      continue;
    }
    if (/^>\s?/.test(trimmed)) {
      flushParagraph();
      const quotes = [trimmed.replace(/^>\s?/, '')];
      while (index + 1 < lines.length && /^>\s?/.test((lines[index + 1] ?? '').trim())) {
        index += 1;
        quotes.push((lines[index] ?? '').trim().replace(/^>\s?/, ''));
      }
      blocks.push({ kind: 'quote', text: quotes.join('\n') });
      continue;
    }
    if (/^[-*+]\s+/.test(trimmed)) {
      flushParagraph();
      const items = [trimmed.replace(/^[-*+]\s+/, '')];
      while (index + 1 < lines.length && /^[-*+]\s+/.test((lines[index + 1] ?? '').trim())) {
        index += 1;
        items.push((lines[index] ?? '').trim().replace(/^[-*+]\s+/, ''));
      }
      blocks.push({ kind: 'ul', items });
      continue;
    }
    const orderedListMatch = trimmed.match(/^(\d+)[.)]\s+(.+)$/);
    if (orderedListMatch) {
      flushParagraph();
      const start = Number.parseInt(orderedListMatch[1] ?? '1', 10);
      const items = [orderedListMatch[2] ?? ''];
      while (index + 1 < lines.length && /^\d+[.)]\s+/.test((lines[index + 1] ?? '').trim())) {
        index += 1;
        items.push((lines[index] ?? '').trim().replace(/^\d+[.)]\s+/, ''));
      }
      blocks.push({ kind: 'ol', items, start: Number.isFinite(start) ? start : undefined });
      continue;
    }
    paragraph.push(line);
  }
  flushParagraph();
  return blocks.length > 0 ? blocks : [{ kind: 'paragraph', text }];
}

function parseCanvasBlock(lines: readonly string[]): MarkdownBlock {
  let snapshot: string | undefined;
  let editable: string | undefined;
  const note: string[] = [];
  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const snapshotMatch = trimmed.match(/^snapshot:\s*(.+)$/i);
    if (snapshotMatch) {
      snapshot = snapshotMatch[1]!.trim();
      continue;
    }
    const editableMatch = trimmed.match(/^editable:\s*(.+)$/i);
    if (editableMatch) {
      editable = editableMatch[1]!.trim();
      continue;
    }
    note.push(line);
  }
  return {
    kind: 'canvas',
    snapshot,
    editable,
    note: note.join('\n').trim() || undefined,
  };
}

function isMarkdownTableStart(lines: readonly string[], index: number): boolean {
  const header = lines[index] ?? '';
  const divider = lines[index + 1] ?? '';
  return isMarkdownTableRow(header) && isMarkdownTableDivider(divider);
}

function isMarkdownTableRow(line: string): boolean {
  return line.includes('|') && parseMarkdownTableRow(line).length >= 2;
}

function isMarkdownTableDivider(line: string): boolean {
  const cells = parseMarkdownTableRow(line);
  return cells.length >= 2 && cells.every((cell) => /^:?-{3,}:?$/.test(cell.trim()));
}

function parseMarkdownTableRow(line: string): string[] {
  let value = line.trim();
  if (value.startsWith('|')) value = value.slice(1);
  if (value.endsWith('|')) value = value.slice(0, -1);
  return value.split('|').map((cell) => cell.trim());
}

const MARKDOWN_LINK_TOKEN_PATTERN = /(!?)\[([^\]]*)\]\((<[^>\r\n]+>|[^)\r\n]+)\)/;
const INLINE_MARKDOWN_PATTERN = new RegExp(
  '(`[^`]+`|\\*\\*[^*]+\\*\\*|' + MARKDOWN_LINK_TOKEN_PATTERN.source + ')',
  'g',
);
const MARKDOWN_LINK_EXACT_PATTERN = new RegExp(`^${MARKDOWN_LINK_TOKEN_PATTERN.source}$`);

function renderInlineMarkdown(
  text: string,
  options: MarkdownRenderOptions = DEFAULT_MARKDOWN_RENDER_OPTIONS,
): ReactNode {
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  for (const match of text.matchAll(INLINE_MARKDOWN_PATTERN)) {
    const value = match[0];
    const index = match.index ?? 0;
    const link = parseMarkdownLinkToken(value);
    const escapePrefixLength = link ? markdownEscapePrefixLength(text, index) : 0;
    if (escapePrefixLength > 0) {
      const escapeStart = index - escapePrefixLength;
      if (escapeStart > lastIndex) {
        nodes.push(
          <RichInline
            key={`t-${escapeStart}`}
            text={text.slice(lastIndex, escapeStart)}
            options={options}
          />,
        );
      }
      const literalBackslashes = '\\'.repeat(Math.floor(escapePrefixLength / 2));
      if (literalBackslashes) {
        nodes.push(<span key={`e-${index}`}>{literalBackslashes}</span>);
      }
      lastIndex = index;
      if (escapePrefixLength % 2 === 1) {
        nodes.push(<span key={`l-${index}`}>{value}</span>);
        lastIndex = index + value.length;
        continue;
      }
    }
    if (index > lastIndex) nodes.push(<RichInline key={`t-${index}`} text={text.slice(lastIndex, index)} options={options} />);
    if (value.startsWith('`')) {
      const codeText = value.slice(1, -1);
      const codeFileRef = localFileRefFromInlineCode(codeText);
      nodes.push(codeFileRef
        ? (
          <LocalFileRef
            key={`c-${index}`}
            value={codeFileRef.value}
            label={codeText}
            kind={codeFileRef.kind}
            projectRoot={options.projectRoot}
            senderAgentId={options.senderAgentId}
            enableLocalFileRefs={options.enableLocalFileRefs}
            previewImage={options.previewImageRefs.has(codeFileRef.value)}
            inlineCode
          />
        )
        : <code key={`c-${index}`} className="violet-md-inline-code">{codeText}</code>);
    } else if (value.startsWith('**')) {
      nodes.push(<strong key={`b-${index}`}>{renderInlineMarkdown(value.slice(2, -2), options)}</strong>);
    } else if (link) {
      if (/^https?:\/\//i.test(link.destination)) {
        nodes.push(<a key={`a-${index}`} href={link.destination} target="_blank" rel="noreferrer">{link.label}</a>);
      } else {
        nodes.push(
          <LocalFileRef
            key={`a-${index}`}
            value={link.destination}
            label={link.label}
            rawText={value}
            kind={link.image || isImageFileRef(link.destination) ? 'image' : 'file'}
            projectRoot={options.projectRoot}
            senderAgentId={options.senderAgentId}
            enableLocalFileRefs={options.enableLocalFileRefs}
            previewImage={options.previewImageRefs.has(link.destination)}
          />,
        );
      }
    } else {
      nodes.push(<RichInline key={`x-${index}`} text={value} options={options} />);
    }
    lastIndex = index + value.length;
  }
  if (lastIndex < text.length) nodes.push(<RichInline key="tail" text={text.slice(lastIndex)} options={options} />);
  return nodes;
}

type MarkdownLinkToken = {
  destination: string;
  image: boolean;
  label: string;
};

function parseMarkdownLinkToken(value: string): MarkdownLinkToken | null {
  const match = value.match(MARKDOWN_LINK_EXACT_PATTERN);
  if (!match) return null;
  return {
    destination: normalizeMarkdownDestination(match[3] ?? ''),
    image: match[1] === '!',
    label: match[2] ?? '',
  };
}

function normalizeMarkdownDestination(value: string): string {
  const trimmed = value.trim();
  if (trimmed.startsWith('<') && trimmed.endsWith('>')) {
    return trimmed.slice(1, -1);
  }
  return trimmed;
}

function markdownEscapePrefixLength(text: string, index: number): number {
  let length = 0;
  for (let cursor = index - 1; cursor >= 0 && text[cursor] === '\\'; cursor -= 1) {
    length += 1;
  }
  return length;
}

type RichTextPart =
  | { kind: 'text' | 'file' | 'image'; value: string }
  | { kind: 'claude-image-marker'; value: string; markerId: string };

const LOCAL_FILE_REF_PATTERN_SOURCE = '(?:~\\/|\\/|\\.{1,2}\\/|[\\w@.-]+\\/)[^\\s"\'`<>()]+?\\.(?:tsx?|jsx?|rs|md|markdown|json|ya?ml|toml|css|scss|html?|png|jpe?g|webp|gif|svg|pdf|txt|log|csv|tsv|zip|dmg|app|command|sh|scpt|pkg|terminal|workflow)(?::\\d+)?';

function splitRichText(text: string, includeClaudeMarkers = false): RichTextPart[] {
  const pattern = new RegExp(
    includeClaudeMarkers
      ? `(\\[Image #(\\d+)\\]|${LOCAL_FILE_REF_PATTERN_SOURCE})`
      : `(${LOCAL_FILE_REF_PATTERN_SOURCE})`,
    'gi',
  );
  const out: RichTextPart[] = [];
  let lastIndex = 0;
  for (const match of text.matchAll(pattern)) {
    const value = match[0];
    const index = match.index ?? 0;
    if (index > lastIndex) out.push({ kind: 'text', value: text.slice(lastIndex, index) });
    const markerId = includeClaudeMarkers ? match[2] : undefined;
    if (markerId !== undefined && /^\[Image #\d+\]$/.test(value)) {
      out.push({
        kind: 'claude-image-marker',
        value,
        markerId: String(Number.parseInt(markerId, 10)),
      });
    } else if (markerId !== undefined) {
      out.push({ kind: 'text', value });
    } else {
      out.push({
        kind: isImageFileRef(value) ? 'image' : 'file',
        value,
      });
    }
    lastIndex = index + value.length;
  }
  if (lastIndex < text.length) out.push({ kind: 'text', value: text.slice(lastIndex) });
  return out;
}

function localFileRefFromInlineCode(value: string): { kind: 'file' | 'image'; value: string } | null {
  const parts = splitRichText(value);
  if (parts.length !== 1) return null;
  const [part] = parts;
  if (
    !part ||
    part.kind === 'text' ||
    part.kind === 'claude-image-marker' ||
    part.value !== value
  ) return null;
  return { kind: part.kind, value: part.value };
}

function collectPreviewImageRefs(text: string): ReadonlySet<string> {
  const refs = new Set<string>();
  const bareTextSegments: string[] = [];
  let lastIndex = 0;
  const markdownLinkPattern = new RegExp(MARKDOWN_LINK_TOKEN_PATTERN.source, 'g');
  for (const match of text.matchAll(markdownLinkPattern)) {
    const value = match[0];
    const index = match.index ?? 0;
    if (index > lastIndex) bareTextSegments.push(text.slice(lastIndex, index));
    lastIndex = index + value.length;
    const link = parseMarkdownLinkToken(value);
    if (!link || markdownEscapePrefixLength(text, index) % 2 === 1) continue;
    if (/^https?:\/\//i.test(link.destination) || !isPreviewableImageRef(link.destination)) continue;
    refs.add(link.destination);
    if (refs.size >= VIOLET_INLINE_IMAGE_PREVIEW_LIMIT) return refs;
  }
  if (lastIndex < text.length) bareTextSegments.push(text.slice(lastIndex));
  for (const segment of bareTextSegments) {
    for (const part of splitRichText(segment)) {
      if (part.kind !== 'image' || !isPreviewableImageRef(part.value)) continue;
      refs.add(part.value);
      if (refs.size >= VIOLET_INLINE_IMAGE_PREVIEW_LIMIT) return refs;
    }
  }
  return refs;
}

function isImageFileRef(value: string): boolean {
  return /\.(png|jpe?g|webp|gif|svg)(?::\d+)?$/i.test(stripLocalLineSuffix(value));
}

function isPreviewableImageRef(value: string): boolean {
  return /\.(png|jpe?g|webp|gif)$/i.test(stripLocalLineSuffix(value));
}

function stripLocalLineSuffix(value: string): string {
  return value.replace(/:\d+$/, '');
}

function rememberInlineImageDataUrl(path: string, dataUrl: string): void {
  if (violetInlineImageDataUrlCache.has(path)) {
    violetInlineImageDataUrlCache.delete(path);
  }
  violetInlineImageDataUrlCache.set(path, dataUrl);
  while (violetInlineImageDataUrlCache.size > VIOLET_INLINE_IMAGE_CACHE_LIMIT) {
    const oldest = violetInlineImageDataUrlCache.keys().next().value;
    if (!oldest) break;
    violetInlineImageDataUrlCache.delete(oldest);
  }
}

const LocalFileRef = memo(function LocalFileRef({
  value,
  label,
  rawText,
  kind,
  projectRoot,
  senderAgentId,
  enableLocalFileRefs,
  previewImage,
  inlineCode = false,
  showFileIcon = false,
}: {
  value: string;
  label?: string;
  rawText?: string;
  kind: 'file' | 'image';
  projectRoot?: string | null;
  senderAgentId?: string;
  enableLocalFileRefs?: boolean;
  previewImage?: boolean;
  inlineCode?: boolean;
  showFileIcon?: boolean;
}) {
  const [resolved, setResolved] = useState<VioletFileRefResolveResult | null>(null);
  const [fileContextMenu, setFileContextMenu] = useState<{ x: number; y: number; path: string } | null>(null);
  const pointerDownRef = useRef<{ x: number; y: number } | null>(null);
  const hadSelectionBeforeContextMenuRef = useRef<boolean | null>(null);
  const displayText = label ?? value;

  useEffect(() => {
    let cancelled = false;
    setResolved(null);
    setFileContextMenu(null);
    hadSelectionBeforeContextMenuRef.current = null;
    if (!enableLocalFileRefs) return undefined;
    void violetResolveFileRef({ projectRoot: projectRoot ?? null, path: value, senderAgentId })
      .then((result) => {
        if (cancelled) return;
        setResolved(result);
      })
      .catch(() => {
        if (cancelled) return;
        setResolved(null);
      });
    return () => {
      cancelled = true;
    };
  }, [enableLocalFileRefs, projectRoot, senderAgentId, value]);

  const openRef = useCallback(() => {
    if (!enableLocalFileRefs || !resolved) return;
    void violetOpenFileRef({ projectRoot: projectRoot ?? null, path: value, senderAgentId }).catch((err) => {
      console.warn('[violet-room] open file ref failed', err);
    });
  }, [enableLocalFileRefs, projectRoot, resolved, senderAgentId, value]);

  const handleMouseDown = useCallback((event: MouseEvent<HTMLElement>) => {
    // WebKit selects the clicked word before contextmenu. Preserve only a
    // selection that existed before the secondary mouse press.
    const selection = window.getSelection();
    const isContextClick = event.button === 2 || (event.button === 0 && event.ctrlKey);
    hadSelectionBeforeContextMenuRef.current = isContextClick
      ? !!selection && !selection.isCollapsed && selection.containsNode(event.currentTarget, true)
      : null;
    pointerDownRef.current = { x: event.clientX, y: event.clientY };
  }, []);

  const shouldSkipClickOpen = useCallback((event: MouseEvent<HTMLElement>) => {
    const start = pointerDownRef.current;
    pointerDownRef.current = null;
    if (start) {
      const dx = Math.abs(event.clientX - start.x);
      const dy = Math.abs(event.clientY - start.y);
      if (dx > 3 || dy > 3) return true;
    }
    const selection = window.getSelection();
    return !!selection && (!selection.isCollapsed || selection.toString().length > 0);
  }, []);

  const handleClick = useCallback((event: MouseEvent<HTMLElement>) => {
    if (event.button !== 0 || event.ctrlKey || !resolved || shouldSkipClickOpen(event)) return;
    openRef();
  }, [openRef, resolved, shouldSkipClickOpen]);

  const handleKeyDown = useCallback((event: KeyboardEvent<HTMLElement>) => {
    if (!resolved) return;
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    openRef();
  }, [openRef, resolved]);

  useEffect(() => {
    if (!fileContextMenu) return undefined;
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      setFileContextMenu(null);
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof Element && target.closest('[data-violet-file-context-menu="true"]')) return;
      setFileContextMenu(null);
    };
    document.addEventListener('keydown', onKeyDown, true);
    document.addEventListener('pointerdown', onPointerDown, true);
    return () => {
      document.removeEventListener('keydown', onKeyDown, true);
      document.removeEventListener('pointerdown', onPointerDown, true);
    };
  }, [fileContextMenu]);

  const handleFileContextMenu = useCallback((event: MouseEvent<HTMLElement>) => {
    if (!enableLocalFileRefs || !resolved) return;
    const hadSelection = hadSelectionBeforeContextMenuRef.current;
    hadSelectionBeforeContextMenuRef.current = null;
    if (hadSelection) return;
    event.preventDefault();
    event.stopPropagation();
    // Do not let WebKit's automatic selection become a "prior selection" on
    // the next right click. Leave genuine or unrelated selections alone.
    if (hadSelection === false) {
      const selection = window.getSelection();
      if (selection && !selection.isCollapsed && selection.containsNode(event.currentTarget, true)) {
        selection.removeAllRanges();
      }
    }
    pointerDownRef.current = null;
    setFileContextMenu({ x: event.clientX, y: event.clientY, path: resolved.path });
  }, [enableLocalFileRefs, resolved]);

  const runFileContextAction = useCallback(async (action: 'open' | 'reveal' | 'copy') => {
    const path = fileContextMenu?.path;
    if (!path) return;
    try {
      if (action === 'open') {
        await violetOpenFileRef({ projectRoot: null, path });
      } else if (action === 'reveal') {
        await violetRevealFileRef({ projectRoot: null, path });
      } else {
        await violetCopyFilePath(path);
      }
    } catch (err) {
      console.warn(`[violet-room] file ${action} failed`, err);
      if (typeof window !== 'undefined' && typeof window.alert === 'function') {
        window.alert(`${action} failed: ${err}`);
      }
    } finally {
      setFileContextMenu(null);
    }
  }, [fileContextMenu?.path]);

  const fileContextMenuPortal = enableLocalFileRefs && resolved && fileContextMenu && typeof document !== 'undefined'
    ? createPortal(
      <div
        data-violet-file-context-menu="true"
        className="tree-context-menu"
        style={contextMenuPosition(fileContextMenu.x, fileContextMenu.y)}
        role="menu"
        onPointerDown={(event) => event.stopPropagation()}
        onMouseDown={(event) => event.stopPropagation()}
        onClick={(event) => event.stopPropagation()}
      >
        <button type="button" role="menuitem" onClick={() => void runFileContextAction('open')}>
          Open Default App
        </button>
        <button type="button" role="menuitem" onClick={() => void runFileContextAction('reveal')}>
          Reveal in Finder
        </button>
        <button type="button" role="menuitem" onClick={() => void runFileContextAction('copy')}>
          Copy Full Path
        </button>
      </div>,
      document.body,
    )
    : null;

  if (!resolved && rawText) return <span>{rawText}</span>;

  const className = [
    inlineCode ? 'violet-md-inline-code' : 'violet-file-ref',
    kind === 'image' ? 'image' : '',
    resolved ? 'clickable' : '',
  ].filter(Boolean).join(' ');

  const chip = kind === 'image' ? (
    <span
      className={className}
      role={resolved ? 'link' : undefined}
      tabIndex={resolved ? 0 : undefined}
      title={resolved ? `Open ${resolved.path}` : undefined}
      onMouseDown={handleMouseDown}
      onClick={handleClick}
      onKeyDown={handleKeyDown}
      onContextMenu={enableLocalFileRefs && resolved ? handleFileContextMenu : undefined}
    >
      {displayText}
    </span>
  ) : (
    <code
      className={className}
      role={resolved ? 'link' : undefined}
      tabIndex={resolved ? 0 : undefined}
      title={resolved ? `Open ${resolved.path}` : undefined}
      onMouseDown={handleMouseDown}
      onClick={handleClick}
      onKeyDown={handleKeyDown}
      onContextMenu={enableLocalFileRefs && resolved ? handleFileContextMenu : undefined}
    >
      {displayText}
    </code>
  );

  if (kind !== 'image' || !previewImage || !resolved || resolved.isDir || !isPreviewableImageRef(value)) {
    return <>
      {showFileIcon ? (
        <span className="violet-file-with-icon">
          <span
            className="violet-file-icon"
            aria-hidden="true"
            onMouseDown={handleMouseDown}
            onClick={handleClick}
            onContextMenu={enableLocalFileRefs && resolved ? handleFileContextMenu : undefined}
          >
            <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round">
              <path d="M4 2 H10 L13 5 V13 Q13 14 12 14 H4 Q3 14 3 13 V3 Q3 2 4 2 Z" />
              <path d="M10 2 V5 H13" />
            </svg>
          </span>
          {chip}
        </span>
      ) : chip}
      {fileContextMenuPortal}
    </>;
  }

  return (
    <span className="violet-image-ref" onMouseDown={handleMouseDown}>
      <InlineLocalImagePreview
        key={resolved.path}
        path={resolved.path}
        version={resolved.version ?? null}
        alt={label || basename(value)}
        onOpen={openRef}
        onContextMenu={handleFileContextMenu}
      />
      {fileContextMenuPortal}
    </span>
  );
});

const InlineLocalImagePreview = memo(function InlineLocalImagePreview({
  path,
  version,
  alt,
  onOpen,
  onContextMenu,
}: {
  path: string;
  version: string | null;
  alt: string;
  onOpen: () => void;
  onContextMenu?: (event: MouseEvent<HTMLImageElement>) => void;
}) {
  const loadDataUrl = useCallback(() => fileImageDataUrl(path), [path]);
  // References are resolved for each new message. Reuse bytes only when both
  // the canonical path and the sampled file revision match; unknown revisions
  // stay uncached rather than falling back to the old path-only cache.
  const cacheKey = version ? JSON.stringify(['local-file', path, version]) : null;
  return (
    <InlineImagePreview
      key={cacheKey ?? path}
      cacheKey={cacheKey}
      alt={alt}
      loadDataUrl={loadDataUrl}
      onOpen={onOpen}
      onContextMenu={onContextMenu}
      title={`Open ${path}`}
    />
  );
});

const InlineImagePreview = memo(function InlineImagePreview({
  cacheKey,
  alt,
  loadDataUrl,
  onOpen,
  onContextMenu,
  title,
}: {
  cacheKey: string | null;
  alt: string;
  loadDataUrl: () => Promise<string>;
  onOpen?: () => void;
  onContextMenu?: (event: MouseEvent<HTMLImageElement>) => void;
  title?: string;
}) {
  const cachedSrc = cacheKey ? violetInlineImageDataUrlCache.get(cacheKey) ?? null : null;
  const [src, setSrc] = useState<string | null>(() => cachedSrc);
  const [loadRequested, setLoadRequested] = useState(() => (
    cachedSrc !== null || typeof IntersectionObserver === 'undefined'
  ));
  const [loadFailed, setLoadFailed] = useState(false);
  const loadTriggerRef = useRef<HTMLSpanElement | null>(null);
  const handleKeyDown = useCallback((event: KeyboardEvent<HTMLImageElement>) => {
    if (!onOpen || (event.key !== 'Enter' && event.key !== ' ')) return;
    event.preventDefault();
    onOpen();
  }, [onOpen]);

  useEffect(() => {
    if (loadRequested) return undefined;
    const target = loadTriggerRef.current;
    if (!target || typeof IntersectionObserver === 'undefined') {
      setLoadRequested(true);
      return undefined;
    }
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      setLoadRequested(true);
      observer.disconnect();
    }, { rootMargin: VIOLET_INLINE_IMAGE_PRELOAD_MARGIN });
    observer.observe(target);
    return () => observer.disconnect();
  }, [loadRequested]);

  useEffect(() => {
    const cached = cacheKey ? violetInlineImageDataUrlCache.get(cacheKey) : undefined;
    if (cached) {
      setSrc(cached);
      setLoadFailed(false);
      return undefined;
    }
    if (!loadRequested) return undefined;
    let cancelled = false;
    setLoadFailed(false);
    void loadDataUrl()
      .then((dataUrl) => {
        // An older, unmounted preview must not repopulate the shared cache.
        if (cancelled) return;
        if (cacheKey) rememberInlineImageDataUrl(cacheKey, dataUrl);
        setSrc(dataUrl);
      })
      .catch(() => {
        if (!cancelled) setLoadFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, [cacheKey, loadDataUrl, loadRequested]);

  if (!src) {
    if (loadFailed) return null;
    return (
      <span
        ref={loadTriggerRef}
        className="violet-inline-image-preview-placeholder"
        aria-hidden="true"
      />
    );
  }
  return (
    <img
      className="violet-inline-image-preview"
      src={src}
      alt={alt}
      draggable={false}
      loading="lazy"
      decoding="async"
      role={onOpen ? 'button' : undefined}
      tabIndex={onOpen ? 0 : undefined}
      title={title}
      onClick={onOpen ? (event) => {
        if (event.button === 0 && !event.ctrlKey) onOpen();
      } : undefined}
      onContextMenu={onContextMenu}
      onKeyDown={onOpen ? handleKeyDown : undefined}
    />
  );
});

function contextMenuPosition(x: number, y: number): { left: number; top: number } {
  if (typeof window === 'undefined') return { left: x, top: y };
  const margin = 10;
  const menuWidth = 190;
  const menuHeight = 102;
  return {
    left: Math.min(Math.max(margin, x), Math.max(margin, window.innerWidth - menuWidth - margin)),
    top: Math.min(Math.max(margin, y), Math.max(margin, window.innerHeight - menuHeight - margin)),
  };
}

const CanvasReferenceBlock = memo(function CanvasReferenceBlock({
  snapshot,
  editable,
  note,
}: {
  snapshot?: string;
  editable?: string;
  note?: string;
}) {
  return (
    <div className="violet-canvas-ref">
      <div className="violet-canvas-ref-head">
        <span className="violet-canvas-ref-icon">DRAW</span>
        <strong>Drawing</strong>
        {snapshot && <span className="violet-canvas-ref-file">{basename(snapshot)}</span>}
      </div>
      {editable && (
        <div className="violet-canvas-ref-path">
          <span>editable</span>
          <code>{editable}</code>
        </div>
      )}
      {note && <p>{renderInlineMarkdown(note)}</p>}
    </div>
  );
});


export function mergeRoomMessages(
  nativeMessages: readonly VioletChatMessage[],
  localMessages: readonly VioletRoomMessage[],
): VioletRoomMessage[] {
  const preparedLocalMessages = prepareLocalComposerMessages(localMessages);
  const nativeMatchByLocalId = new Map<string, MatchedNativeComposerMessage>();
  const filteredNative = nativeMessages.filter((message) => {
    // Composer cross-day sends have their own persisted clean user message.
    // Keep native evidence in state for existing delivery confirmation, but
    // never turn this transport copy into another visible bubble.
    if (isNativeTemporalGapEcho(message)) return false;
    const local = matchingLocalComposerMessage(message, preparedLocalMessages);
    if (!local) return true;
    if (!nativeMatchByLocalId.has(local.id) || (message.agentId === 'user' && message.temporalGap)) {
      nativeMatchByLocalId.set(local.id, {
        quoteRefId: message.id,
        violetSeq: message.violetSeq,
        temporalGap: message.temporalGap,
      });
    }
    return false;
  });
  const materializedLocalMessages = localMessages.map((message) => {
    const nativeMatch = nativeMatchByLocalId.get(message.id);
    if (!nativeMatch) return message;
    const quoteRefId = message.temporalGap ? message.id : nativeMatch.quoteRefId;
    const violetSeq = nativeMatch.violetSeq ?? message.violetSeq;
    const temporalGap = nativeMatch.temporalGap ?? message.temporalGap;
    return message.quoteRefId === quoteRefId && message.violetSeq === violetSeq &&
      JSON.stringify(message.temporalGap) === JSON.stringify(temporalGap)
      ? message
      : { ...message, quoteRefId, violetSeq, temporalGap };
  });
  const markedNative = markGhostSasayakiMessages(
    collapseNativeBroadcastUserMessages(filteredNative),
    materializedLocalMessages,
  );
  return withoutDanceNativeEchoes(sortRoomMessagesForDisplay(
    dedupeRoomMessages([...markedNative, ...materializedLocalMessages]),
  ));
}

const SOLO_HELD_INTENT = 'delivery-solo';
const SOLO_RELEASED_INTENT = 'delivery-solo-released';
const NONE_HELD: ReadonlySet<string> = new Set();

export function isSoloMarker(message: VioletChatMessage): boolean {
  return message.actorIntent === SOLO_HELD_INTENT || message.actorIntent === SOLO_RELEASED_INTENT;
}

/** Takes Solo mode's marker rows out of the room. `held` lists the messages they leave undelivered. */
export function foldSoloMarkers(messages: VioletRoomMessage[]): {
  messages: VioletRoomMessage[];
  held: ReadonlySet<string>;
} {
  const markers = messages.filter(isSoloMarker);
  if (markers.length === 0) return { messages, held: NONE_HELD };
  const eventIds = (intent: string) => markers
    .filter((marker) => marker.actorIntent === intent)
    .map((marker) => (marker.nativeEventId ?? '').replace(/:solo(-delivered)?$/, ''));
  const held = new Set(eventIds(SOLO_HELD_INTENT));
  for (const eventId of eventIds(SOLO_RELEASED_INTENT)) held.delete(eventId);
  return { messages: messages.filter((message) => !isSoloMarker(message)), held };
}

export function violetMessageMatchesAgentFilter(message: VioletRoomMessage, agentIds: ReadonlySet<AgentId>): boolean {
  if (agentIds.size === 0) return false;
  if (message.role === 'user') {
    if (message.targetAgentIds) return message.targetAgentIds.some((agentId) => agentIds.has(agentId));
    return agentIds.has(message.agentId);
  }
  if (agentIds.has(message.agentId)) return true;
  return message.targetAgentIds?.some((agentId) => agentIds.has(agentId)) ?? false;
}

function normalizeAgentIds(ids: readonly AgentId[]): AgentId[] {
  return Array.from(new Set(ids.filter((id): id is AgentId => Boolean(id)))).sort();
}

export function collapseNativeBroadcastUserMessages(messages: readonly VioletChatMessage[]): VioletRoomMessage[] {
  const sorted = sortVioletMessages(messages);
  const groups: Array<{
    textKey: string;
    time: number;
    message: VioletRoomMessage;
  }> = [];
  const out: VioletRoomMessage[] = [];

  for (const message of sorted) {
    if (!isNativeUserPrompt(message)) {
      out.push(message);
      continue;
    }
    const textKey = normalizedRoomMessageText(message);
    const time = Date.parse(message.timestamp);
    if (!textKey || !Number.isFinite(time)) {
      out.push(message);
      continue;
    }
    const existing = groups.find((group) => (
      group.textKey === textKey &&
      Math.abs(group.time - time) <= BROADCAST_USER_GROUP_WINDOW_MS
    ));
    if (existing) {
      const targets = existing.message.targetAgentIds ?? [];
      if (!targets.includes(message.agentId)) {
        existing.message = {
          ...existing.message,
          targetAgentIds: [...targets, message.agentId],
        };
        const index = out.findIndex((item) => item.id === existing.message.id);
        if (index >= 0) out[index] = existing.message;
      }
      continue;
    }
    const next: VioletRoomMessage = {
      ...message,
      targetAgentIds: [message.agentId],
    };
    groups.push({ textKey, time, message: next });
    out.push(next);
  }

  return out;
}

function markGhostSasayakiMessages(
  nativeMessages: readonly VioletRoomMessage[],
  localMessages: readonly VioletRoomMessage[],
): VioletRoomMessage[] {
  const claimedLocalTargets = new Set<string>();
  const localCandidates = localMessages
    .map((message) => ({ message, time: Date.parse(message.timestamp) }))
    .filter((item) => (
      item.message.role === 'user' &&
      item.message.targetAgentIds &&
      item.message.targetAgentIds.length > 0 &&
      Number.isFinite(item.time)
    ))
    .sort((a, b) => a.time - b.time || a.message.id.localeCompare(b.message.id));

  const markedInternalEchoes = nativeMessages.map((message) => (
    message.messageOrigin === 'shell_handoff' || message.messageOrigin === 'solo_note' || isNativeInternalAgentBusEnvelopeEcho(message)
      ? { ...message, ghostSasayaki: true }
      : message
  ));

  if (localCandidates.length === 0) return markedInternalEchoes;

  return markedInternalEchoes.map((message) => {
    if (message.ghostSasayaki) return message;
    if (!isNativeUserPrompt(message)) return message;
    const nativeTime = Date.parse(message.timestamp);
    if (!Number.isFinite(nativeTime)) return message;
    const claims = ghostSasayakiClaimsForMessage(message, nativeTime, localCandidates, claimedLocalTargets);
    if (claims.length === 0) return message;
    for (const claim of claims) claimedLocalTargets.add(claim.claimKey);
    const latestLocalTime = Math.max(...claims.map((claim) => claim.localTime));
    return {
      ...message,
      ghostSasayaki: true,
      ghostSasayakiSortTime: latestLocalTime + 1,
    };
  });
}

type GhostSasayakiClaim = {
  claimKey: string;
  localTime: number;
};

function ghostSasayakiClaimsForMessage(
  message: VioletRoomMessage,
  nativeTime: number,
  localCandidates: readonly { message: VioletRoomMessage; time: number }[],
  claimedLocalTargets: ReadonlySet<string>,
): GhostSasayakiClaim[] {
  const claims: GhostSasayakiClaim[] = [];
  for (const agentId of ghostSasayakiTargetAgentIds(message)) {
    const candidates = localCandidates
      .map((item) => {
        if (!item.message.targetAgentIds?.includes(agentId)) return null;
        const claimKey = ghostSasayakiClaimKey(item.message, agentId);
        if (
          claimedLocalTargets.has(claimKey) ||
          claims.some((claim) => claim.claimKey === claimKey)
        ) {
          return null;
        }
        const delta = Math.abs(nativeTime - item.time);
        if (delta > GHOST_SASAYAKI_WINDOW_MS) return null;
        return { item, claimKey, delta };
      })
      .filter((item): item is {
        item: { message: VioletRoomMessage; time: number };
        claimKey: string;
        delta: number;
      } => !!item)
      .sort((a, b) => (
        a.delta - b.delta ||
        a.item.time - b.item.time ||
        a.item.message.id.localeCompare(b.item.message.id)
      ));
    const candidate = candidates[0];
    if (candidate) {
      claims.push({ claimKey: candidate.claimKey, localTime: candidate.item.time });
    }
  }
  return claims;
}

function ghostSasayakiTargetAgentIds(message: VioletRoomMessage): string[] {
  const ids = message.targetAgentIds && message.targetAgentIds.length > 0
    ? message.targetAgentIds
    : [message.agentId];
  return Array.from(new Set(ids.filter((id) => id && id !== 'user')));
}

function ghostSasayakiClaimKey(message: VioletRoomMessage, agentId: string): string {
  return `${message.id}\u001f${agentId}`;
}

function isNativeInternalAgentBusEnvelopeEcho(message: VioletRoomMessage): boolean {
  return isNativeUserPrompt(message) && isInternalAgentBusEnvelopeText(message.text);
}

function isNativeTemporalGapEcho(message: VioletRoomMessage): boolean {
  return isNativeUserPrompt(message) && hasLeadingTemporalGap(message.text);
}

function isInternalAgentBusEnvelopeText(text: string): boolean {
  const trimmed = trimTerminalEnvelopePadding(stripLeadingProviderAttachmentMarkers(text));
  return (
    (trimmed.startsWith('<KOTA_MESSAGE ') || trimmed.startsWith('<KOTA_MESSAGE>')) &&
    trimmed.endsWith('</KOTA_MESSAGE>')
  );
}

function stripLeadingProviderAttachmentMarkers(text: string): string {
  let rest = trimTerminalEnvelopePadding(text);
  for (let index = 0; index < 8; index += 1) {
    const match = rest.match(/^\[([^\]\n]{1,40})\]\s*/);
    if (!match || !isProviderAttachmentMarker(match[1] ?? '')) break;
    rest = trimTerminalEnvelopePadding(rest.slice(match[0].length));
  }
  return rest;
}

function trimTerminalEnvelopePadding(text: string): string {
  return text.replace(/^[\s\u0000-\u001f\u007f-\u009f]+|[\s\u0000-\u001f\u007f-\u009f]+$/gu, '');
}

function isProviderAttachmentMarker(marker: string): boolean {
  const hashIndex = marker.lastIndexOf('#');
  if (hashIndex <= 0) return false;
  const label = marker.slice(0, hashIndex).trim();
  const ordinal = marker.slice(hashIndex + 1).trim();
  return label.length > 0 && /^[0-9]+$/.test(ordinal);
}

function sortRoomMessagesForDisplay(messages: readonly VioletRoomMessage[]): VioletRoomMessage[] {
  const prepared = prepareVioletMessageSort(messages, roomMessageDisplaySortTime);
  const coarseSeconds = coarseTimestampSeconds(prepared);
  return prepared.sort((left, right) => compareVioletMessageOrderWithTimes(
    left.message,
    right.message,
    coarseSeconds,
    left.time,
    right.time,
  )).map(({ message }) => message);
}

export function sortVioletMessages<T extends VioletChatMessage>(messages: readonly T[]): T[] {
  const prepared = prepareVioletMessageSort(messages, (message) => Date.parse(message.timestamp));
  const coarseSeconds = coarseTimestampSeconds(prepared);
  return prepared.sort((left, right) => compareVioletMessageOrderWithTimes(
    left.message,
    right.message,
    coarseSeconds,
    left.time,
    right.time,
  )).map(({ message }) => message);
}

export function compareVioletMessageOrder(
  left: VioletChatMessage,
  right: VioletChatMessage,
  coarseSeconds: ReadonlySet<number> = new Set<number>(),
): number {
  return compareVioletMessageOrderWithTimes(
    left,
    right,
    coarseSeconds,
    Date.parse(left.timestamp),
    Date.parse(right.timestamp),
  );
}

function compareVioletMessageOrderWithTimes(
  left: VioletChatMessage,
  right: VioletChatMessage,
  coarseSeconds: ReadonlySet<number>,
  leftTime: number,
  rightTime: number,
): number {
  if (Number.isFinite(leftTime) && Number.isFinite(rightTime)) {
    const leftSecond = Math.floor(leftTime / 1_000);
    const rightSecond = Math.floor(rightTime / 1_000);
    if (leftSecond !== rightSecond) return leftSecond - rightSecond;
    if (coarseSeconds.has(leftSecond)) {
      return (
        (left.violetSeq ?? 0) - (right.violetSeq ?? 0) ||
        leftTime - rightTime ||
        left.timestamp.localeCompare(right.timestamp) ||
        left.id.localeCompare(right.id)
      );
    }
    return (
      leftTime - rightTime ||
      left.timestamp.localeCompare(right.timestamp) ||
      (left.violetSeq ?? 0) - (right.violetSeq ?? 0) ||
      left.id.localeCompare(right.id)
    );
  }
  if (Number.isFinite(leftTime)) return -1;
  if (Number.isFinite(rightTime)) return 1;
  return left.timestamp.localeCompare(right.timestamp) ||
    (left.violetSeq ?? 0) - (right.violetSeq ?? 0) ||
    left.id.localeCompare(right.id);
}

function prepareVioletMessageSort<T extends VioletChatMessage>(
  messages: readonly T[],
  sortTime: (message: T) => number,
): PreparedVioletMessageSort<T>[] {
  return messages.map((message) => ({
    message,
    time: sortTime(message),
    resolutionMs: timestampResolutionMs(message.timestamp),
  }));
}

function coarseTimestampSeconds<T extends VioletChatMessage>(
  prepared: readonly PreparedVioletMessageSort<T>[],
): ReadonlySet<number> {
  // A pairwise precision-overlap comparator is not transitive. Once a coarse
  // timestamp appears, use sequence order for that whole displayed second.
  const seconds = new Set<number>();
  for (const { resolutionMs, time } of prepared) {
    if (resolutionMs === null || resolutionMs <= 1) continue;
    if (Number.isFinite(time)) seconds.add(Math.floor(time / 1_000));
  }
  return seconds;
}

function timestampResolutionMs(timestamp: string): number | null {
  const precision = timestamp.match(
    /T\d{2}:\d{2}:\d{2}(?:\.(\d+))?(?:Z|[+-]\d{2}:\d{2})$/i,
  );
  if (!precision) return null;
  const fractionalDigits = precision[1]?.length ?? 0;
  const resolutionMs = fractionalDigits === 0
    ? 1_000
    : fractionalDigits === 1
      ? 100
      : fractionalDigits === 2
        ? 10
        : 1;
  return resolutionMs;
}

function roomMessageDisplaySortTime(message: VioletRoomMessage): number {
  if (Number.isFinite(message.ghostSasayakiSortTime)) return message.ghostSasayakiSortTime!;
  const parsed = Date.parse(message.timestamp);
  return Number.isFinite(parsed) ? parsed : 0;
}

function groupConsecutiveSameAgentProgressMessages(messages: readonly VioletRoomMessage[]): VioletRoomMessage[] {
  const out: VioletRoomMessage[] = [];
  for (const message of messages) {
    const previous = out[out.length - 1];
    if (
      previous &&
      isProgressMessage(previous) &&
      isProgressMessage(message) &&
      previous.agentId === message.agentId
    ) {
      out[out.length - 1] = appendProgressMessage(previous, message);
      continue;
    }
    out.push(message);
  }
  return out;
}

function groupAdjacentProgressRunMessages(messages: readonly VioletRoomMessage[]): VioletRoomMessage[] {
  const out: VioletRoomMessage[] = [];
  for (const message of messages) {
    const previous = out[out.length - 1];
    if (previous && isProgressMessage(previous) && isProgressMessage(message)) {
      out[out.length - 1] = appendProgressMessage(previous, message);
      continue;
    }
    out.push(message);
  }
  return out;
}

// `commentary` must never contain a user-visible final/reply. All progress folding
// depends on final assistant messages staying `kind: "message"` so run boundaries hold.
function isProgressMessage(message: VioletRoomMessage): boolean {
  return message.role === 'assistant' && message.kind === 'commentary';
}

function appendProgressMessage(previous: VioletRoomMessage, next: VioletRoomMessage): VioletRoomMessage {
  const progressEntries = [
    ...progressEntriesForMessage(previous),
    ...progressEntriesForMessage(next),
  ];
  const progressItems = progressEntries.map((entry) => entry.text);
  return {
    ...previous,
    timestamp: next.timestamp,
    text: progressItems.join('\n\n'),
    progressItems,
    progressEntries,
    sourcePath: next.sourcePath ?? previous.sourcePath,
    nativeEventId: next.nativeEventId ?? previous.nativeEventId,
    agentDisplayName: next.agentDisplayName ?? previous.agentDisplayName,
    agentAvatarId: next.agentAvatarId ?? previous.agentAvatarId,
    agentProvider: next.agentProvider ?? previous.agentProvider,
    agentStatus: next.agentStatus ?? previous.agentStatus,
  };
}

function shouldTrackComposerDelivery(message: VioletRoomMessage): boolean {
  return (
    !!message.local &&
    message.role === 'user' &&
    message.kind === 'message' &&
    message.agentId === 'user' &&
    !message.deliveryTrackingComplete &&
    !!message.targetAgentIds?.length
  );
}

function shouldTrackAgentBusDelivery(message: VioletRoomMessage): boolean {
  return (
    !message.local &&
    message.role === 'assistant' &&
    message.kind === 'message' &&
    message.shell === 'system' &&
    message.agentId !== 'user' &&
    !!message.nativeEventId?.startsWith('agentbus-') &&
    !message.nativeEventId.includes(':skipped') &&
    !isSoloMarker(message) &&
    !!message.targetAgentIds?.length &&
    message.text.trim().length > 0
  );
}

export function reconcileAgentBusDeliveries(
  previous: Record<string, AgentBusDeliveryState>,
  nativeMessages: readonly VioletChatMessage[],
  receipts: readonly AgentBusReceipt[],
  now: number,
  localPendingKeys: ReadonlySet<string> = EMPTY_LOCAL_PENDING_DELIVERY_KEYS,
  confirmationLocalKeys: ReadonlySet<string> = localPendingKeys,
): Record<string, AgentBusDeliveryState> {
  const candidates = nativeMessages.filter(shouldTrackAgentBusDelivery);
  const candidateIds = new Set(candidates.map((message) => message.id));
  let changed = false;
  const next = { ...previous };
  for (const messageId of Object.keys(next)) {
    if (candidateIds.has(messageId)) continue;
    delete next[messageId];
    changed = true;
  }
  for (const message of candidates) {
    const current = next[message.id];
    const sentAt = Date.parse(message.timestamp);
    const lastAttemptAt = current?.lastAttemptAt ?? (Number.isFinite(sentAt) ? sentAt : 0);
    // These cases cannot change delivery state. Skip them before looking
    // through receipts and provider messages, regardless of room history size.
    if (!current && (
      !Number.isFinite(sentAt) ||
      now - sentAt > DELIVERY_CONFIRM_TIMEOUT_MS + DELIVERY_CONFIRM_OBSERVE_GRACE_MS ||
      now - lastAttemptAt < DELIVERY_CONFIRM_TIMEOUT_MS
    )) continue;
    const attemptEventIds = uniqueStrings([
      message.nativeEventId ?? '',
      ...(current?.attemptEventIds ?? []),
    ]);
    const retryTargetAgentIds = unconfirmedAgentBusTargetAgentIds(
      message, nativeMessages, receipts, attemptEventIds,
      current ? localPendingKeys : confirmationLocalKeys,
    );
    if (retryTargetAgentIds.length === 0) {
      if (current) {
        delete next[message.id];
        changed = true;
      }
      continue;
    }
    if (current?.status === 'retrying' && now - lastAttemptAt < DELIVERY_CONFIRM_TIMEOUT_MS) {
      const updated = { ...current, retryTargetAgentIds, attemptEventIds };
      if (!sameAgentBusDeliveryState(current, updated)) {
        next[message.id] = updated;
        changed = true;
      }
      continue;
    }
    const updated: AgentBusDeliveryState = {
      status: current?.status === 'failed' ? 'failed' : 'unconfirmed',
      reason: current?.status === 'failed'
        ? current.reason
        : 'A2A message was not confirmed in the provider log.',
      retryTargetAgentIds,
      attemptEventIds,
      lastAttemptAt,
    };
    if (!current || !sameAgentBusDeliveryState(current, updated)) {
      next[message.id] = updated;
      changed = true;
    }
  }
  return changed ? next : previous;
}

export function nextAgentBusDeliveryDeadline(
  messages: readonly VioletChatMessage[],
  deliveries: Readonly<Record<string, AgentBusDeliveryState>>,
  now: number,
): number {
  let earliest = Number.POSITIVE_INFINITY;
  for (const message of messages) {
    if (!shouldTrackAgentBusDelivery(message)) continue;
    const current = deliveries[message.id];
    if (current && current.status !== 'retrying') continue;
    const deadline = (current?.lastAttemptAt ?? Date.parse(message.timestamp)) + DELIVERY_CONFIRM_TIMEOUT_MS;
    if (Number.isFinite(deadline) && deadline > now) earliest = Math.min(earliest, deadline);
  }
  return earliest;
}

function applyAgentBusDeliveryStates(
  messages: readonly VioletRoomMessage[],
  deliveries: Readonly<Record<string, AgentBusDeliveryState>>,
): VioletRoomMessage[] {
  if (Object.keys(deliveries).length === 0) return messages as VioletRoomMessage[];
  let changed = false;
  const next = messages.map((message) => {
    const delivery = deliveries[message.id];
    if (!delivery || !shouldTrackAgentBusDelivery(message)) return message;
    const updated = setMessageDelivery(message, {
      status: delivery.status,
      reason: delivery.reason,
      retryTargetAgentIds: delivery.retryTargetAgentIds,
    });
    if (updated !== message) changed = true;
    return updated;
  });
  return changed ? next : messages as VioletRoomMessage[];
}

function buildComposerDeliveryEvidence(
  nativeMessages: readonly VioletChatMessage[],
): ComposerDeliveryEvidence {
  const nativeUsersByAgent = new Map<string, PreparedNativeUserMessage[]>();
  const latestAssistantAtByAgent = new Map<string, number>();
  for (const message of nativeMessages) {
    const timestampMs = Date.parse(message.timestamp);
    if (message.role === 'user') {
      const items = nativeUsersByAgent.get(message.agentId) ?? [];
      items.push({
        timestampMs,
        text: preparedComposerDeliveryText(message),
      });
      nativeUsersByAgent.set(message.agentId, items);
      continue;
    }
    if (message.role !== 'assistant' || !Number.isFinite(timestampMs)) continue;
    const previous = latestAssistantAtByAgent.get(message.agentId) ?? Number.NEGATIVE_INFINITY;
    if (timestampMs > previous) latestAssistantAtByAgent.set(message.agentId, timestampMs);
  }
  return { nativeUsersByAgent, latestAssistantAtByAgent };
}

function composerDeliveryTargetAgentIds(message: VioletRoomMessage): AgentId[] {
  return uniqueAgentIds(
    message.deliveryRetryTargetAgentIds?.length
      ? message.deliveryRetryTargetAgentIds
      : message.targetAgentIds ?? [],
  );
}

function unconfirmedTargetAgentIds(
  message: VioletRoomMessage,
  evidence: ComposerDeliveryEvidence,
  localPendingKeys: ReadonlySet<string> = EMPTY_LOCAL_PENDING_DELIVERY_KEYS,
): string[] {
  const targetAgentIds = composerDeliveryTargetAgentIds(message);
  const localText = preparedRoomMessageText(message);
  const localTime = Date.parse(message.timestamp);
  return targetAgentIds.filter((agentId) => !(
    evidence.nativeUsersByAgent.get(agentId)?.some((nativeMessage) => (
      preparedDedupeTextsMatch(nativeMessage.text, localText) &&
      timestampsWithinComposerConfirmationWindow(nativeMessage.timestampMs, localTime)
    )) ?? false
  )).filter((agentId) => !localPendingKeys.has(localPendingDeliveryKey(message.id, agentId)));
}

function activeComposerTargetAgentIds(
  message: VioletRoomMessage,
  evidence: ComposerDeliveryEvidence,
): string[] {
  const sentAt = Date.parse(message.timestamp);
  if (!Number.isFinite(sentAt)) return [];
  const targetAgentIds = composerDeliveryTargetAgentIds(message);
  // Busy CLIs can queue composer input before emitting a native user event.
  return targetAgentIds.filter((agentId) => (
    (evidence.latestAssistantAtByAgent.get(agentId) ?? Number.NEGATIVE_INFINITY) >= sentAt
  ));
}

function unconfirmedAgentBusTargetAgentIds(
  message: VioletRoomMessage,
  nativeMessages: readonly VioletChatMessage[],
  receipts: readonly AgentBusReceipt[],
  attemptEventIds: readonly string[],
  localPendingKeys: ReadonlySet<string> = EMPTY_LOCAL_PENDING_DELIVERY_KEYS,
): string[] {
  const targetAgentIds = uniqueAgentIds(message.targetAgentIds ?? []);
  if (targetAgentIds.length === 0) return [];
  const confirmed = confirmedAgentBusTargetAgentIds(message, nativeMessages, receipts, attemptEventIds);
  return targetAgentIds.filter((agentId) => !confirmed.has(agentId))
    .filter((agentId) => !localPendingKeys.has(localPendingDeliveryKey(message.nativeEventId ?? '', agentId)));
}

function confirmedAgentBusTargetAgentIds(
  message: VioletRoomMessage,
  nativeMessages: readonly VioletChatMessage[],
  receipts: readonly AgentBusReceipt[],
  attemptEventIds: readonly string[],
): ReadonlySet<string> {
  const eventIds = new Set(uniqueStrings([message.nativeEventId ?? '', ...attemptEventIds]));
  const targetAgentIds = new Set(uniqueAgentIds(message.targetAgentIds ?? []));
  const confirmed = new Set<string>();
  if (eventIds.size === 0 || targetAgentIds.size === 0) return confirmed;
  for (const receipt of receipts) {
    if (!targetAgentIds.has(receipt.agentId)) continue;
    if (!eventIds.has(receipt.eventId)) continue;
    confirmed.add(receipt.agentId);
  }
  for (const nativeMessage of nativeMessages) {
    if (!isNativeUserPrompt(nativeMessage)) continue;
    if (!targetAgentIds.has(nativeMessage.agentId)) continue;
    const eventId = internalAgentBusEnvelopeEventId(nativeMessage.text);
    if (!eventId || !eventIds.has(eventId)) continue;
    confirmed.add(nativeMessage.agentId);
  }
  return confirmed;
}

function internalAgentBusEnvelopeEventId(text: string): string | null {
  const trimmed = trimTerminalEnvelopePadding(stripLeadingProviderAttachmentMarkers(text));
  if (!trimmed.startsWith('<KOTA_MESSAGE') || !trimmed.endsWith('</KOTA_MESSAGE>')) return null;
  const tag = trimmed.match(/^<KOTA_MESSAGE(?:\s+[^>]*)?>/i)?.[0] ?? '';
  if (!tag) return null;
  const match = tag.match(/\bid=(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i);
  return (match?.[1] ?? match?.[2] ?? match?.[3] ?? '').trim() || null;
}

function agentBusIntentForRetry(message: VioletRoomMessage): string {
  return message.nativeEventId?.startsWith('agentbus-') ? 'handoff' : 'message';
}

function sameAgentBusDeliveryState(left: AgentBusDeliveryState, right: AgentBusDeliveryState): boolean {
  return (
    left.status === right.status &&
    left.reason === right.reason &&
    left.lastAttemptAt === right.lastAttemptAt &&
    targetAgentIdsKey(left.retryTargetAgentIds) === targetAgentIdsKey(right.retryTargetAgentIds) &&
    uniqueStrings(left.attemptEventIds).join(',') === uniqueStrings(right.attemptEventIds).join(',')
  );
}

function completeMessageDelivery(message: VioletRoomMessage): VioletRoomMessage {
  if (
    message.deliveryTrackingComplete &&
    !message.deliveryStatus &&
    !message.deliveryReason &&
    !message.deliveryRetryTargetAgentIds?.length
  ) {
    return message;
  }
  const {
    deliveryStatus: _deliveryStatus,
    deliveryReason: _deliveryReason,
    deliveryRetryTargetAgentIds: _deliveryRetryTargetAgentIds,
    ...rest
  } = message;
  return {
    ...rest,
    deliveryTrackingComplete: true,
  };
}

function setMessageDelivery(
  message: VioletRoomMessage,
  delivery: {
    status: VioletDeliveryStatus;
    reason?: string;
    retryTargetAgentIds?: readonly string[];
  },
): VioletRoomMessage {
  const retryTargetAgentIds = uniqueAgentIds(delivery.retryTargetAgentIds ?? message.targetAgentIds ?? []);
  const reason = delivery.reason || undefined;
  if (
    !message.deliveryTrackingComplete &&
    message.deliveryStatus === delivery.status &&
    message.deliveryReason === reason &&
    targetAgentIdsKey(message.deliveryRetryTargetAgentIds) === targetAgentIdsKey(retryTargetAgentIds)
  ) {
    return message;
  }
  const {
    deliveryTrackingComplete: _deliveryTrackingComplete,
    ...rest
  } = message;
  return {
    ...rest,
    deliveryStatus: delivery.status,
    deliveryReason: reason,
    deliveryRetryTargetAgentIds: retryTargetAgentIds,
  };
}

function uniqueAgentIds(agentIds: readonly string[]): AgentId[] {
  return Array.from(new Set(agentIds.filter((id): id is AgentId => Boolean(id))));
}

function uniqueStrings(values: readonly string[]): string[] {
  return Array.from(new Set(values.map((value) => value.trim()).filter(Boolean)));
}

function uniqueComposerMentions(
  mentions?: readonly { agentId: string; aka: string }[],
): { agentId: AgentId; aka: string }[] | undefined {
  if (!mentions || mentions.length === 0) return undefined;
  const seen = new Set<string>();
  const out: { agentId: AgentId; aka: string }[] = [];
  for (const mention of mentions) {
    if (!mention.agentId || seen.has(mention.agentId)) continue;
    seen.add(mention.agentId);
    out.push({ agentId: mention.agentId, aka: mention.aka });
  }
  return out.length > 0 ? out : undefined;
}

function dedupeRoomMessages(messages: VioletRoomMessage[]): VioletRoomMessage[] {
  const sorted = sortVioletMessages(messages);
  const seen = new Set<string>();
  const out: VioletRoomMessage[] = [];
  for (const message of sorted) {
    const bucket = Math.floor(Date.parse(message.timestamp) / 120000) || 0;
    const key = message.temporalGap && message.agentId === 'user' ? `composer:${message.id}`
      // Each saved mark change is its own row: an edit and a delete of one mark carry the same text.
      : NOTE_PROGRESS_LABELS.has(message.messageOrigin ?? '') ? `note:${message.id}`
      // Solo's markers and notes repeat one text, each about its own message.
      : isSoloMarker(message) || message.messageOrigin === 'solo_note' ? `solo:${message.id}`
      : [
        message.agentId,
        message.role,
        message.kind,
        targetAgentIdsKey(message.targetAgentIds),
        bucket,
        normalizedRoomMessageText(message),
      ].join('\u001f');
    if (!seen.has(key)) {
      seen.add(key);
      out.push(message);
    }
  }
  return out;
}

function captureScrollAnchor(container: HTMLDivElement | null): ScrollAnchor | null {
  if (!container) return null;
  const containerTop = container.getBoundingClientRect().top;
  const nodes = Array.from(
    container.querySelectorAll<HTMLElement>('[data-violet-message-id]'),
  );
  const anchored = nodes.find((node) => node.getBoundingClientRect().bottom > containerTop + 8)
    ?? nodes[0];
  const id = anchored?.dataset.violetMessageId;
  if (!anchored || !id) return null;
  return {
    id,
    top: anchored.getBoundingClientRect().top - containerTop,
  };
}

function restoreScrollAnchor(container: HTMLDivElement | null, anchor: ScrollAnchor | null): void {
  if (!container || !anchor) return;
  let attempts = 0;
  const restore = () => {
    const node = container.querySelector<HTMLElement>(
      `[data-violet-message-id="${cssEscape(anchor.id)}"]`,
    );
    if (!node) return;
    const containerTop = container.getBoundingClientRect().top;
    const nextTop = node.getBoundingClientRect().top - containerTop;
    container.scrollTop += nextTop - anchor.top;
    attempts += 1;
    if (attempts < 3) window.requestAnimationFrame(restore);
  };
  window.requestAnimationFrame(restore);
}

function isNearRoomBottom(container: HTMLDivElement): boolean {
  return container.scrollHeight - container.scrollTop - container.clientHeight < 48;
}

function cssEscape(value: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
    return CSS.escape(value);
  }
  return value.replace(/["\\]/g, '\\$&');
}

export function mergeSyncedNativeMessages(
  left: readonly VioletChatMessage[],
  right: readonly VioletChatMessage[],
  options: { preserveLoadedHistory?: boolean } = {},
): VioletChatMessage[] {
  const merged = sortVioletMessages(
    dedupeRoomMessages([...(left as VioletRoomMessage[]), ...(right as VioletRoomMessage[])]),
  );
  const bounded = options.preserveLoadedHistory
    ? merged
    : merged.slice(-VIOLET_ROOM_LIVE_LIMIT);
  return reuseStableRoomMessages(left as readonly VioletRoomMessage[], bounded);
}

export function mergeOlderRoomMessages(
  left: readonly VioletChatMessage[],
  right: readonly VioletChatMessage[],
): VioletChatMessage[] {
  const merged = sortVioletMessages(
    dedupeRoomMessages([...(left as VioletRoomMessage[]), ...(right as VioletRoomMessage[])]),
  );
  return reuseStableRoomMessages(left as readonly VioletRoomMessage[], merged);
}

function mergeAgentBusReceipts(
  left?: readonly AgentBusReceipt[],
  right?: readonly AgentBusReceipt[],
): AgentBusReceipt[] | undefined {
  const merged = [...(left ?? []), ...(right ?? [])];
  if (merged.length === 0) return undefined;
  const byKey = new Map<string, AgentBusReceipt>();
  for (const receipt of merged) {
    if (!receipt.eventId || !receipt.agentId) continue;
    const key = `${receipt.eventId}\u001f${receipt.agentId}`;
    const existing = byKey.get(key);
    if (!existing || receipt.timestamp < existing.timestamp) {
      byKey.set(key, receipt);
    }
  }
  const next = Array.from(byKey.values()).sort((a, b) => (
    a.timestamp.localeCompare(b.timestamp) ||
    a.agentId.localeCompare(b.agentId) ||
    a.eventId.localeCompare(b.eventId)
  ));
  return next.length > 0 ? next : undefined;
}

const EMPTY_LOCAL_PENDING_TARGETS: ReadonlyMap<string, readonly AgentId[]> = new Map();

// D3: per rendered message, the Local targets whose delivery is still pending.
// Same identities as the delivery filters below: composer = room message id,
// actor messages (Agent Bus and the other actor sources) = original nativeEventId.
function localPendingTargetsByMessage(
  messages: readonly VioletRoomMessage[],
  localPendingKeys: ReadonlySet<string>,
): ReadonlyMap<string, readonly AgentId[]> {
  if (localPendingKeys.size === 0) return EMPTY_LOCAL_PENDING_TARGETS;
  const byMessage = new Map<string, AgentId[]>();
  for (const message of messages) {
    const identity = message.local ? message.id : message.nativeEventId;
    if (!identity || !message.targetAgentIds?.length) continue;
    const pending = uniqueAgentIds(message.targetAgentIds)
      .filter((agentId) => localPendingKeys.has(localPendingDeliveryKey(identity, agentId)));
    if (pending.length > 0) byMessage.set(message.id, pending);
  }
  return byMessage;
}

// Kota Local deliveries its runtime still owns hold back the legacy 180 s
// "unconfirmed" verdict. Matching identity: composer = room message id,
// Agent Bus = original nativeEventId. A missing list equals an empty one.
const EMPTY_LOCAL_PENDING_DELIVERY_KEYS: ReadonlySet<string> = new Set();

// Delay only the icon and its gutter. Delivery tracking uses the raw pending set.
function useVisibleLocalPendingDeliveryKeys(projectRoot: string | null, pending: ReadonlySet<string>) {
  const timers = useRef(new Map<string, number>());
  const verification = useRef<Promise<ReadonlySet<string>> | null>(null);
  const [visible, setVisible] = useState<{ projectRoot: string | null; keys: ReadonlySet<string> }>(
    () => ({ projectRoot, keys: EMPTY_LOCAL_PENDING_DELIVERY_KEYS }),
  );

  useEffect(() => {
    const activeTimers = timers.current;
    verification.current = null;
    setVisible((current) => current.projectRoot === projectRoot && current.keys.size === 0
      ? current : { projectRoot, keys: EMPTY_LOCAL_PENDING_DELIVERY_KEYS });
    return () => {
      for (const timer of activeTimers.values()) window.clearTimeout(timer);
      activeTimers.clear();
      verification.current = null;
    };
  }, [projectRoot]);

  useEffect(() => {
    for (const [key, timer] of timers.current) {
      if (!pending.has(key)) {
        window.clearTimeout(timer);
        timers.current.delete(key);
      }
    }
    setVisible((current) => {
      const keys = new Set([...current.keys].filter((key) => pending.has(key)));
      return current.projectRoot === projectRoot && keys.size === current.keys.size
        ? current : { projectRoot, keys };
    });
    for (const key of pending) {
      // Keep completed timers until the delivery leaves pending, so refreshes
      // neither restart the delay nor schedule another reveal.
      if (timers.current.has(key)) continue;
      const timer = window.setTimeout(() => {
        // A fast consumption can precede the throttled room/synced event.
        // Recheck only the icon at its deadline; never alter delivery tracking.
        // Simultaneous deadlines share this lightweight cache read.
        const check = verification.current ?? readVioletRoomCache({ projectRoot, limit: 1 })
          .then((state) => localPendingDeliveryKeySet(state.localPendingDeliveries));
        verification.current = check;
        const done = () => { if (verification.current === check) verification.current = null; };
        void check.then(done, done);
        void check.then((fresh) => {
          if (timers.current.get(key) !== timer || !fresh.has(key)) return;
          setVisible((current) => current.projectRoot === projectRoot
            ? { projectRoot, keys: new Set([...current.keys, key]) } : current);
        }, () => { /* No fresh proof: don't reveal a possibly stale queue icon. */ });
      }, 500);
      timers.current.set(key, timer);
    }
  }, [pending, projectRoot]);

  return useMemo(() => visible.projectRoot === projectRoot
    ? new Set([...visible.keys].filter((key) => pending.has(key)))
    : EMPTY_LOCAL_PENDING_DELIVERY_KEYS, [visible, pending, projectRoot]);
}

function localPendingDeliveryKey(messageId: string, agentId: string): string {
  return `${messageId}\u001f${agentId}`;
}

function localPendingDeliveryKeySet(
  pending?: VioletRoomState['localPendingDeliveries'],
): ReadonlySet<string> {
  if (!pending?.length) return EMPTY_LOCAL_PENDING_DELIVERY_KEYS;
  return new Set(pending.map((item) => localPendingDeliveryKey(item.messageId, item.targetAgentId)));
}

function hasLocalPendingDeliveryTarget(
  message: VioletRoomMessage,
  localPendingKeys: ReadonlySet<string>,
): boolean {
  if (localPendingKeys.size === 0) return false;
  return composerDeliveryTargetAgentIds(message)
    .some((agentId) => localPendingKeys.has(localPendingDeliveryKey(message.id, agentId)));
}

function sameLocalPendingDeliveries(
  left?: VioletRoomState['localPendingDeliveries'],
  right?: VioletRoomState['localPendingDeliveries'],
): boolean {
  const leftItems = left ?? [];
  const rightItems = right ?? [];
  if (leftItems.length !== rightItems.length) return false;
  return leftItems.every((item, index) => (
    item.messageId === rightItems[index]!.messageId &&
    item.targetAgentId === rightItems[index]!.targetAgentId
  ));
}

// Pure delivery helpers, exported for unit tests: the Agent Bus retry UI is
// disabled, so the bus-side filter has no DOM surface to test through.
export { localPendingDeliveryKeySet, unconfirmedAgentBusTargetAgentIds };

function sameAgentBusReceipts(
  left?: readonly AgentBusReceipt[],
  right?: readonly AgentBusReceipt[],
): boolean {
  const leftItems = left ?? [];
  const rightItems = right ?? [];
  if (leftItems.length !== rightItems.length) return false;
  for (let index = 0; index < leftItems.length; index += 1) {
    const l = leftItems[index]!;
    const r = rightItems[index]!;
    if (
      l.eventId !== r.eventId ||
      l.agentId !== r.agentId ||
      l.timestamp !== r.timestamp
    ) {
      return false;
    }
  }
  return true;
}

function sameRoomMessages(left: readonly VioletChatMessage[], right: readonly VioletChatMessage[]): boolean {
  if (left.length !== right.length) return false;
  for (let index = 0; index < left.length; index += 1) {
    if (!sameRoomMessage(left[index]!, right[index]!)) return false;
  }
  return true;
}

function reuseStableRoomMessages<T extends VioletChatMessage>(
  previous: readonly T[],
  next: readonly T[],
): T[] {
  if (next.length === 0) return previous.length === 0 ? (previous as T[]) : [];
  if (previous.length === 0) return [...next];

  const previousById = new Map<string, T>();
  for (const message of previous) {
    if (!previousById.has(message.id)) previousById.set(message.id, message);
  }

  let sameOrderAndRefs = previous.length === next.length;
  const stable = next.map((message, index) => {
    const existing = previousById.get(message.id);
    if (existing && sameRoomMessage(existing, message)) {
      if (previous[index] !== existing) sameOrderAndRefs = false;
      return existing;
    }
    sameOrderAndRefs = false;
    return message;
  });

  return sameOrderAndRefs ? (previous as T[]) : stable;
}

function sameRoomMessage(left: VioletChatMessage, right: VioletChatMessage): boolean {
  if (left === right) return true;
  const leftRoom = left as VioletRoomMessage;
  const rightRoom = right as VioletRoomMessage;
  return (
    left.id === right.id &&
    left.sessionId === right.sessionId &&
    left.agentId === right.agentId &&
    left.shell === right.shell &&
    left.role === right.role &&
    left.kind === right.kind &&
    left.timestamp === right.timestamp &&
    left.text === right.text &&
    nullishString(left.overflowPath) === nullishString(right.overflowPath) &&
    left.violetSeq === right.violetSeq &&
    nullishString(left.sourcePath) === nullishString(right.sourcePath) &&
    nullishString(left.nativeEventId) === nullishString(right.nativeEventId) &&
    nullishString(left.actorIntent) === nullishString(right.actorIntent) &&
    JSON.stringify(left.temporalGap ?? null) === JSON.stringify(right.temporalGap ?? null) &&
    nullishString(left.messageOrigin) === nullishString(right.messageOrigin) &&
    nullishString(left.agentDisplayName) === nullishString(right.agentDisplayName) &&
    nullishString(left.agentAvatarId) === nullishString(right.agentAvatarId) &&
    nullishString(left.agentProvider) === nullishString(right.agentProvider) &&
    nullishString(left.model) === nullishString(right.model) &&
    nullishString(left.effort) === nullishString(right.effort) &&
    nullishString(left.agentStatus) === nullishString(right.agentStatus) &&
    targetAgentIdsKey(left.targetAgentIds) === targetAgentIdsKey(right.targetAgentIds) &&
    Boolean(leftRoom.local) === Boolean(rightRoom.local) &&
    Boolean(leftRoom.privacy) === Boolean(rightRoom.privacy) &&
    composerMentionsKey(leftRoom.composerMentions) === composerMentionsKey(rightRoom.composerMentions) &&
    nullishString(leftRoom.deliveryStatus) === nullishString(rightRoom.deliveryStatus) &&
    nullishString(leftRoom.deliveryReason) === nullishString(rightRoom.deliveryReason) &&
    targetAgentIdsKey(leftRoom.deliveryRetryTargetAgentIds) === targetAgentIdsKey(rightRoom.deliveryRetryTargetAgentIds) &&
    Boolean(leftRoom.deliveryTrackingComplete) === Boolean(rightRoom.deliveryTrackingComplete) &&
    Boolean(leftRoom.ghostSasayaki) === Boolean(rightRoom.ghostSasayaki) &&
    leftRoom.ghostSasayakiSortTime === rightRoom.ghostSasayakiSortTime &&
    nullishString(leftRoom.quoteRefId) === nullishString(rightRoom.quoteRefId) &&
    normalizeVioletProjectRoot(leftRoom.projectRoot) === normalizeVioletProjectRoot(rightRoom.projectRoot) &&
    progressItemsKey(leftRoom.progressItems) === progressItemsKey(rightRoom.progressItems) &&
    progressEntriesKey(leftRoom.progressEntries) === progressEntriesKey(rightRoom.progressEntries) &&
    progressItemsKey(leftRoom.toolImagePaths) === progressItemsKey(rightRoom.toolImagePaths)
  );
}

function sameAgentSet(left: readonly string[], right: readonly string[]): boolean {
  if (left.length !== right.length) return false;
  const seen = new Set(left);
  return right.every((item) => seen.has(item));
}

function targetAgentIdsKey(agentIds?: readonly string[]): string {
  return agentIds && agentIds.length > 0 ? [...agentIds].sort().join(',') : '';
}

function composerMentionsKey(mentions?: readonly { agentId: string; aka: string }[]): string {
  return mentions && mentions.length > 0
    ? mentions.map((mention) => `${mention.agentId}:${mention.aka}`).sort().join(',')
    : '';
}

function progressItemsKey(items?: readonly string[]): string {
  return items && items.length > 0 ? items.join('\u001f') : '';
}

function progressEntriesKey(entries?: readonly VioletProgressEntry[]): string {
  if (!entries || entries.length === 0) return '';
  return entries.map((entry) => [
    entry.agentId,
    entry.shell,
    entry.timestamp,
    entry.text,
    nullishString(entry.messageOrigin),
    nullishString(entry.agentDisplayName),
    nullishString(entry.agentAvatarId),
    nullishString(entry.agentProvider),
    nullishString(entry.agentStatus),
  ].join('\u001e')).join('\u001f');
}

function nullishString(value: string | null | undefined): string {
  return value ?? '';
}

function violetSyncMatchesProject(panelRoot: string | null, requestRoot: string | null): boolean {
  if (!panelRoot || !requestRoot) return true;
  return panelRoot === requestRoot;
}

function violetProjectRootsEqual(left: string | null, right: string | null): boolean {
  return normalizeVioletProjectRoot(left) === normalizeVioletProjectRoot(right);
}

function normalizeVioletProjectRoot(projectRoot?: string | null): string | null {
  const trimmed = projectRoot?.trim();
  return trimmed ? trimmed : null;
}

function isNativeUserPrompt(message: VioletChatMessage): boolean {
  return message.role === 'user' && message.kind === 'message' && message.agentId !== 'user';
}

function matchingLocalComposerMessage(
  nativeMessage: VioletChatMessage,
  localMessages: readonly PreparedLocalComposerMessage[],
): PreparedLocalComposerMessage | undefined {
  if (nativeMessage.role !== 'user') return undefined;
  if (nativeMessage.agentId === 'user' && (nativeMessage.temporalGap || nativeMessage.messageOrigin === 'puppeteer')) {
    return localMessages.find((local) => local.id === nativeMessage.id);
  }
  // Same preparation as delivery evidence: a leading host marks envelope is peeled.
  const nativeText = preparedComposerDeliveryText(nativeMessage);
  if (!nativeText.normalized) return undefined;
  const nativeTime = Date.parse(nativeMessage.timestamp);
  return localMessages.find((local) => {
    if (!local.targetAgentIds.has(nativeMessage.agentId)) return false;
    if (!preparedDedupeTextsMatch(nativeText, local.text)) return false;
    return timestampsWithinComposerConfirmationWindow(nativeTime, local.timestampMs);
  });
}

function prepareLocalComposerMessages(
  localMessages: readonly VioletRoomMessage[],
): PreparedLocalComposerMessage[] {
  return localMessages.flatMap((message) => (
    message.role === 'user'
      ? [{
          id: message.id,
          timestampMs: Date.parse(message.timestamp),
          text: preparedRoomMessageText(message),
          targetAgentIds: new Set(message.targetAgentIds ?? []),
        }]
      : []
  ));
}

function shortAgentLabel(agentId: string, agentMeta?: Readonly<Record<AgentId, Agent>>): string {
  const name = agentMeta?.[agentId]?.name ?? agentId;
  const parts = splitProjectAgentName(name);
  return [
    parts.title?.abbr,
    parts.base,
    parts.bunshin,
  ].filter(Boolean).join(' ');
}

function targetBadgeLabel(
  agentId: string,
  agentMeta: Readonly<Record<AgentId, Agent>> | undefined,
  humanTargetName: string,
): string {
  return isHumanTelegramTarget(agentId) ? humanTargetName : shortAgentLabel(agentId, agentMeta);
}

function formatAgentList(names: readonly string[]): string {
  if (names.length === 0) return '';
  if (names.length === 1) return `@${names[0]}`;
  if (names.length === 2) return `@${names[0]} and @${names[1]}`;
  return `${names.slice(0, -1).map((name) => `@${name}`).join(', ')}, and @${names[names.length - 1]}`;
}

function agentSnapshotFromMessage(message: VioletRoomMessage): Agent | undefined {
  if (!message.agentDisplayName && !message.agentAvatarId && !message.agentProvider && !message.agentStatus) {
    return undefined;
  }
  const provider = message.agentProvider ?? message.shell;
  return {
    name: message.agentDisplayName ?? message.agentId,
    emoji: '◇',
    role: 'Project agent',
    hue: 'var(--brass-bright)',
    avatarId: message.agentAvatarId ?? null,
    avatarClass: avatarClassForId(message.agentAvatarId, provider),
    lifecycleStatus: projectAgentLifecycleStatus(message.agentStatus) ?? undefined,
  };
}

function agentSnapshotFromProgressEntry(entry: VioletProgressEntry): Agent | undefined {
  if (!entry.agentDisplayName && !entry.agentAvatarId && !entry.agentProvider && !entry.agentStatus) {
    return undefined;
  }
  const provider = entry.agentProvider ?? entry.shell;
  return {
    name: entry.agentDisplayName ?? entry.agentId,
    emoji: '◇',
    role: 'Project agent',
    hue: 'var(--brass-bright)',
    avatarId: entry.agentAvatarId ?? null,
    avatarClass: avatarClassForId(entry.agentAvatarId, provider),
    lifecycleStatus: projectAgentLifecycleStatus(entry.agentStatus) ?? undefined,
  };
}

function projectAgentLifecycleStatus(status: string | null | undefined): 'archived' | 'left' | null {
  const normalized = (status ?? '').trim().toLowerCase();
  if (normalized === 'archived') return 'archived';
  if (normalized === 'dismissed' || normalized === 'removed' || normalized === 'deleted' || normalized === 'left') return 'left';
  return null;
}

function providerAvatarClass(id: string, shell?: string | null): string {
  if (id === 'bartender') return 'system-bartender';
  if (id === 'bbs') return 'system-bbs';
  if (id === 'ember') return 'system-ember';
  if (id === 'laughing-man') return 'system-laughing-man';
  if (id === 'puppeteer') return 'system-puppeteer';
  if (id === 'violet') return 'system-violet';
  if (shell === 'kota-local') return 'provider-kota-local';
  const baseId = id.replace(/-bunshin.*$/i, '').replace(/-\d+$/, '');
  if (baseId === 'hero-cc') return 'provider-claude';
  if (baseId === 'hero-dex') return 'provider-codex';
  if (baseId === 'hero-gem') return 'provider-antigravity';
  if (baseId === 'hero-op') return 'provider-opencode';
  if (baseId === 'hero-kimi') return 'provider-kimi';
  if (baseId === 'hero-kota-local' || baseId === 'kota-local') return 'provider-kota-local';
  if (baseId === 'claude') return 'provider-claude';
  if (baseId === 'codex') return 'provider-codex';
  if (baseId === 'alice') return 'provider-claude';
  if (baseId === 'bob') return 'provider-codex';
  if (baseId === 'david') return 'provider-antigravity';
  if (baseId === 'charlie') return 'provider-opencode';
  return 'provider-codex';
}

function systemActorName(id: string): string | null {
  if (id === 'bartender') return 'Bartender';
  if (id === 'bbs') return 'BBS';
  if (id === 'ember') return 'Ember';
  if (id === 'laughing-man') return 'Laughing Man';
  if (id === 'puppeteer') return 'Puppeteer';
  if (id === 'violet') return 'Violet';
  return null;
}

function systemActorDescription(id: string): string | null {
  if (id === 'bartender') {
    return "I am Bartender for this project. I keep everyone's worktree synced.";
  }
  if (id === 'bbs') return 'I am BBS. I carry threads between projects and Macs.';
  if (id === 'ember') return 'I am Ember. I send scheduled prompts and run Dream.';
  if (id === 'laughing-man') return 'I am Laughing Man. I bridge this room to Telegram.';
  if (id === 'puppeteer') return 'I am Puppeteer. I pick the model and the agent for each message.';
  if (id === 'violet') return 'I am Violet. I keep the room history organized.';
  return null;
}

function formatTime(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  const time = VIOLET_TIME_FORMATTER.format(date);
  if (isSameLocalDay(date, new Date())) return time;
  return `${time} [${formatLocalDateLabel(date)}]`;
}

function isSameLocalDay(left: Date, right: Date): boolean {
  return left.getFullYear() === right.getFullYear()
    && left.getMonth() === right.getMonth()
    && left.getDate() === right.getDate();
}

function formatLocalDateLabel(date: Date): string {
  const month = VIOLET_DATE_MONTHS[date.getMonth()] ?? String(date.getMonth() + 1);
  return `${month}-${date.getDate()}-${date.getFullYear()}`;
}

function basename(value: string): string {
  return value.split('/').pop() || value;
}

/** Retry protection is a view of existing records, never a delivery fact. */
export function applyLocalQueueRetryGuards(messages: readonly VioletRoomMessage[], projectRoot: string | null, guards: ReadonlySet<string>): readonly VioletRoomMessage[] {
  if (!projectRoot || !guards.size) return messages;
  let changed = false;
  const next = messages.map(message => {
    if (!message.deliveryStatus) return message;
    const targets = message.deliveryRetryTargetAgentIds?.length ? message.deliveryRetryTargetAgentIds : message.targetAgentIds ?? [];
    const messageId = shouldTrackAgentBusDelivery(message) ? message.nativeEventId ?? message.id : message.id;
    const remaining = targets.filter(target => !guards.has(localQueueGuardKey(projectRoot, messageId, target)));
    if (remaining.length === targets.length) return message;
    changed = true;
    return remaining.length ? { ...message, deliveryRetryTargetAgentIds: remaining } : completeMessageDelivery(message);
  });
  return changed ? next : messages;
}
