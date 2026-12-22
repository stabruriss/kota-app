import { useCallback, useEffect, useRef, useState } from 'react';
import { onVioletRoomSynced, type VioletHookModel } from '../pty-client';
import type { AgentId } from '../types/scene';
import type { AgentStatusEvent } from '../types/agent-pty';
import type { AgentRuntime } from './useAgentRuntime';
import { started } from './useShellSwitch';

export interface ShellModel { model?: string | null; effort?: string | null }
/** `hook`: the harness reported it itself, rather than a reply carrying it. */
export interface ReportedModel extends ShellModel { hook?: boolean }
/** `current`: a sync begun since the agent's last process start named this session. */
interface Known extends ShellModel { shell: string; sessionId: string; current: boolean; timestamp: string }
/** Only what both name is compared: Codex's hook has no effort. */
const agree = (hook: VioletHookModel, reply: ShellModel) => hook.model === reply.model && (!hook.effort || !reply.effort || hook.effort === reply.effort);
const newer = (reply: { timestamp: string }, hook: VioletHookModel) => Date.parse(reply.timestamp) > Date.parse(hook.at);

/** The model and effort an agent's current session last reported by hook or answered with. Read from the room syncs the App already makes; asks for nothing. */
export function useLatestReply(projectRoot: string | null | undefined, status: ReadonlyMap<AgentId, AgentStatusEvent>) {
  const [known, setKnown] = useState<ReadonlyMap<AgentId, Known>>(new Map());
  const [hooks, setHooks] = useState<ReadonlyMap<AgentId, VioletHookModel>>(new Map());
  const seen = useRef(status), starts = useRef(new Map<AgentId, number>());
  useEffect(() => {
    const before = seen.current; seen.current = status;
    // A start drops the previous status, then reports `spawned`. Either one counts: React may skip one of them.
    const begun = [...new Set([...before.keys(), ...status.keys()])].filter(id => {
      const now = status.get(id);
      return now !== before.get(id) && (!now || now.phase === 'spawned');
    });
    begun.forEach(id => starts.current.set(id, performance.now()));
    setKnown(previous => begun.some(id => previous.get(id)?.current)
      ? new Map([...previous].map(([id, entry]) => [id, begun.includes(id) ? { ...entry, current: false } : entry])) : previous);
    setHooks(previous => begun.some(id => previous.has(id)) ? new Map([...previous].filter(([id]) => !begun.includes(id))) : previous);
  }, [status]);
  useEffect(() => {
    let off: (() => void) | undefined, gone = false;
    void onVioletRoomSynced(({ request, state, startedAt }) => {
      if (request.projectRoot && request.projectRoot !== projectRoot) return;
      const asked = state.sources.filter(source => startedAt >= (starts.current.get(source.agentId) ?? 0));
      const hookOf = (id: AgentId) => state.hookModels?.find(row => row.agentId === id);
      setHooks(previous => {
        const next = new Map(previous);
        for (const { agentId } of asked) {
          const hook = hookOf(agentId);
          if (!hook) next.delete(agentId); else if (previous.get(agentId)?.at !== hook.at) next.set(agentId, hook);
        }
        return asked.some(({ agentId }) => next.get(agentId) !== previous.get(agentId)) ? next : previous;
      });
      // Any other source status carries the session id agent.yaml held, not one whose log was read.
      const sources = asked.filter(source => source.sessionId && (source.status === 'synced' || source.status === 'empty'));
      setKnown(previous => {
        const next = new Map(previous);
        for (const { agentId, shell, sessionId } of sources) {
          const old = previous.get(agentId), same = old?.sessionId === sessionId && old?.shell === shell ? old : undefined;
          const reply = state.messages.filter(row => row.agentId === agentId && row.role === 'assistant' && row.model && row.shell === shell && row.sessionId === sessionId)
            .reduce<ShellModel & { timestamp: string } | null>((last, row) => last && Date.parse(last.timestamp) > Date.parse(row.timestamp) ? last : row, null) ?? same;
          // A reply's time alone is kept only when it turns the choice against a hook. This state is the App's: else every reply would render it.
          const hook = hookOf(agentId), turns = same && reply && hook && !agree(hook, reply) && newer(same, hook) !== newer(reply, hook);
          if (!same?.current || same.model !== reply?.model || same.effort !== reply?.effort || turns) next.set(agentId, { shell, sessionId: sessionId!, current: true, model: reply?.model, effort: reply?.effort, timestamp: reply?.timestamp ?? '' });
        }
        return sources.some(({ agentId }) => next.get(agentId) !== previous.get(agentId)) ? next : previous;
      });
    }).then(stop => { if (gone) void stop(); else off = stop; });
    return () => { gone = true; off?.(); };
  }, [projectRoot]);
  return useCallback((id: AgentId, shell: string): ReportedModel | null => {
    const entry = known.get(id), hook = hooks.get(id);
    const reply = entry?.current && entry.shell === shell && entry.model ? entry : null;
    if (!hook || hook.shell !== shell) return reply;
    // Every reply is newer than the hook line that opened its turn. It only takes over when it says something else.
    if (reply && !agree(hook, reply) && newer(reply, hook)) return reply;
    return { model: hook.model, effort: hook.effort ?? (reply?.model === hook.model ? reply.effort : null), hook: true };
  }, [known, hooks]);
}

/** Whether typed text would land in this agent's idle prompt: running, past its first output, no turn in progress. */
export const promptIsIdle = ({ liveAgents, status, workState }: Pick<AgentRuntime, 'liveAgents' | 'status' | 'workState'>, id: AgentId, shell: string) =>
  liveAgents.has(id) && started(status.get(id), shell) && !workState.has(id);
