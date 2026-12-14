import { useEffect, useRef, useState } from 'react';
import { applyAgentString } from '../lib/puppeteer-projects';
import { useJevSettings } from '../lib/jev';
import { useStringAgentTargets, type StringSource } from '../lib/string-agent-targets';
import { AUTO_STRING_NO_JEV_COPY, type AutoRouteGroup } from '../lib/string-routing';
import type { ProjectAgentDetail } from '../pty-client';
import { LocalModelDialog } from './LocalModelDialog';
import { HeroAvatarArt } from './HeroAvatarPicker';
import '../styles/composer-model.css';
import '../styles/string-templates.css';

export function StringApplyDialog({ group, sourceName, exclude, ready, onClose, onApplied }: {
  group: AutoRouteGroup; sourceName: string; exclude?: StringSource; ready: boolean; onClose: () => void;
  onApplied?: (root: string, detail: ProjectAgentDetail) => void;
}) {
  const { targets, loading, failed, reload } = useStringAgentTargets(exclude);
  const jev = useJevSettings(true);
  const canEnable = !!jev.settings?.ready && !jev.loading && !jev.failed;
  const [enableAuto, setEnableAuto] = useState(true);
  const auto = canEnable && enableAuto;
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const chosen = targets.filter(target => selected.has(target.key));
  const [results, setResults] = useState<Record<string, 'auto' | 'copied' | 'failed'>>({});
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false), mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const apply = async () => {
    if (busyRef.current || !ready || loading || !chosen.length) return;
    busyRef.current = true; setBusy(true);
    try {
      await applyAgentString(chosen.map(({ project, agent }) => ({ projectRoot: project.localRoot, agentId: agent.agentId })), group, (target, detail) => {
        if (!mounted.current) return;
        const key = `${target.projectRoot}\0${target.agentId}`;
        const result = !detail ? 'failed' : auto ? 'auto' : 'copied';
        setResults(previous => ({ ...previous, [key]: result }));
        if (detail) {
          onApplied?.(target.projectRoot, detail);
          setSelected(previous => { const next = new Set(previous); next.delete(key); return next; });
        }
      }, auto);
    } finally { busyRef.current = false; if (mounted.current) setBusy(false); }
  };
  const projects = [...new Map(targets.map(target => [target.project.localRoot, target.project])).values()];
  const outcomes = Object.values(results);
  const failures = outcomes.filter(value => value === 'failed').length;
  const note = jev.loading ? 'Checking Jev…' : jev.failed ? 'Jev settings unavailable.' : `${AUTO_STRING_NO_JEV_COPY}.`;
  let status = canEnable ? 'Copies models, intents, default and threshold.' : `${note} You can still copy settings.`;
  if (outcomes.length) {
    status = `${outcomes.length - failures} applied.`;
    if (failures) status += ` ${failures} failed. Select them to try again.`;
    else if (outcomes.every(value => value === 'auto')) status += ' Auto String is on.';
  }
  return <LocalModelDialog title="Apply Auto String settings" subtitle={`From ${sourceName}`} onClose={() => { if (!busyRef.current) onClose(); }} closeLabel="Close Apply settings"
    footer={<><p role="status">{status}</p>
      <div className="string-apply-actions">
        <button type="button" role="switch" aria-checked={auto} aria-label="Enable Auto String on apply"
          className="composer-model-small string-apply-mode" disabled={busy || !canEnable}
          title={!canEnable ? note : auto ? 'Apply will turn on Auto String and clear manual model choices.' : 'Apply will keep manual choices that still match the new settings.'}
          onClick={() => setEnableAuto(value => !value)}>
          <span>Auto String</span><span className={auto ? 'composer-auto-on' : undefined}>{auto ? 'on' : 'off'}</span>
        </button>
        <button type="button" className="string-ok" disabled={busy || loading || !chosen.length || !ready} onClick={() => void apply()}>{busy ? 'Applying…' : 'Apply'}</button>
      </div></>}>
    {targets.length > 0 && <div className="string-apply-selection">
      <label><input type="checkbox" disabled={busy || loading} checked={chosen.length === targets.length}
        ref={box => { if (box) box.indeterminate = chosen.length > 0 && chosen.length < targets.length; }}
        onChange={event => setSelected(new Set(event.target.checked ? targets.map(target => target.key) : []))} />Select all</label>
      <span aria-live="polite">{chosen.length} of {targets.length} selected</span>
    </div>}
    <div className="string-apply-list">
      {loading && <p role="status">Loading projects…</p>}
      {failed && <p role="status">Agent roster unavailable. <button className="local-model-text" disabled={busy || loading} onClick={reload}>Retry</button></p>}
      {!loading && !failed && !targets.length && <p>No other Local agents are using Auto String.</p>}
      {projects.map(project => <fieldset key={project.localRoot} disabled={busy || loading}><legend>{project.displayName || project.repoFullName || project.projectId}</legend>
        {targets.filter(target => target.project.localRoot === project.localRoot).map(target => <label key={target.key}>
          <input type="checkbox" checked={selected.has(target.key)} onChange={event => setSelected(previous => { const next = new Set(previous); if (event.target.checked) next.add(target.key); else next.delete(target.key); return next; })} />
          <HeroAvatarArt avatarId={target.agent.avatarId} className="string-apply-avatar" /><span>{target.agent.displayName}</span>
          {target.key in results && <small>{results[target.key] === 'failed' ? 'Not applied' : 'Applied'}
            {results[target.key] === 'auto' && <> · Auto String <span className="composer-auto-on">on</span></>}</small>}
        </label>)}
      </fieldset>)}
    </div>
  </LocalModelDialog>;
}
