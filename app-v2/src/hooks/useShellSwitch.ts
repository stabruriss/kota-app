import { useCallback, useEffect, useRef, useState } from 'react';
import { loadProjectAgentDetail, saveProjectAgentDetail, type ProjectAgentDetail } from '../pty-client';
import { providerIconForId } from '../lib/provider-icons';
import type { AgentId } from '../types/scene';
import type { AgentStatusEvent } from '../types/agent-pty';

export interface LocalShellSelection { model: string; effort: string }
/** `model_required`: Kota Local has no selection to go back to, or the one it had cannot start any more. Nothing was saved and the session is untouched. `failed` was already reported. */
export type ShellSwitchResult = 'done' | 'model_required' | 'failed';

/** First terminal output ends a start. Kota Local has no terminal; it reports running itself. */
export const started = (status: AgentStatusEvent | undefined, shell: string) => status?.cli === shell
  && (status.cli === 'kota-local' ? status.running : status.phase !== undefined && status.phase !== 'spawned');

/** Quick switch from the composer: save the shell as this agent last had it (its defaults the first time), then a fresh session. Nothing is brought to the front. */
export function useShellSwitch({ projectRoot, status, live, onSaved, startFresh }: {
  projectRoot?: string | null; status: ReadonlyMap<AgentId, AgentStatusEvent>; live: ReadonlySet<AgentId>;
  onSaved: (detail: ProjectAgentDetail) => void;
  /** Reports its own failure. */
  startFresh: (id: AgentId) => Promise<boolean>;
}) {
  const [starts, setStarts] = useState<ReadonlyMap<AgentId, { shell: string; launched: boolean }>>(new Map());
  const busy = useRef(new Set<AgentId>());
  const mark = useCallback((id: AgentId, start?: { shell: string; launched: boolean }) => setStarts(previous => {
    const next = new Map(previous);
    if (start) next.set(id, start); else next.delete(id);
    return next;
  }), []);
  // Only a launched start may end: until then both still describe the session being replaced. One that exits or is closed has ended too.
  useEffect(() => { for (const [id, start] of starts) if (start.launched && (!live.has(id) || started(status.get(id), start.shell))) mark(id); }, [live, mark, starts, status]);

  const switchShell = useCallback(async (id: AgentId, current: string, shell: string, local?: LocalShellSelection): Promise<ShellSwitchResult> => {
    if (busy.current.has(id)) return 'done';
    busy.current.add(id);
    try {
      if (shell !== current) {
        const request = { agentId: id, projectRoot };
        mark(id, { shell, launched: false });
        try {
          const detail = await loadProjectAgentDetail(request, { readOnly: true });
          onSaved(await saveProjectAgentDetail({
            ...request, provider: shell, model: local?.model ?? 'default', effort: local?.effort ?? null, ...(local ? {} : { restoreShell: true }), shellRevision: detail.shellRevision,
            displayName: detail.displayName, nameFields: detail.nameFields, avatarId: detail.avatarId, skills: detail.skills, ghost: detail.ghost,
          }));
        } catch (error) {
          mark(id);
          if (shell === 'kota-local' && !local && String(error) === 'model_required') return 'model_required';
          // A save can fail after SHELL.yaml was written; show what the file says now.
          await loadProjectAgentDetail(request, { readOnly: true }).then(onSaved).catch(() => {});
          window.alert(`Switch to ${providerIconForId(shell)?.label ?? shell} failed: ${String(error)}`);
          return 'failed';
        }
      }
      mark(id, { shell, launched: false });
      if (await startFresh(id)) { mark(id, { shell, launched: true }); return 'done'; }
      mark(id);
      return 'failed';
    } finally { busy.current.delete(id); }
  }, [mark, onSaved, projectRoot, startFresh]);

  return { startingShell: (id: AgentId) => starts.get(id)?.shell ?? null, switchShell };
}
