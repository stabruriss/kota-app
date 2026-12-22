import { useState } from 'react';
import type { ReportedModel, ShellModel } from '../hooks/useLatestReply';
import { providerIconForId } from '../lib/provider-icons';
import { LocalModelDialog } from './LocalModelDialog';
import '../styles/composer-model.css';
import '../styles/composer-shell.css';

/** Each shell's own command for changing the model, as its installed package defines it. */
const MODEL_COMMANDS: Record<string, string> = { claude: '/model', codex: '/model', opencode: '/models', pi: '/model', kimi: '/model', antigravity: '/model' };

/** A terminal shell's model, read only: what its current session last reported by hook or answered with, else what it is configured to. Nothing when none is known. */
export function ComposerModelNote({ name, shell, reply, saved, onOpenTerminal }: {
  name: string; shell: string; reply: ReportedModel | null; saved?: ShellModel; onOpenTerminal: (command?: string) => void;
}) {
  const [asking, setAsking] = useState(false), command = MODEL_COMMANDS[shell];
  // A configuration that was read always names a model, `default` included.
  if (!reply && !saved?.model) return null;
  const value = reply ? [reply.model, reply.effort].filter(Boolean).join(' · ') : `${saved?.model} · ${saved?.effort || 'default'}`;
  // Antigravity's label already ends in CLI.
  const harness = (providerIconForId(shell)?.label ?? shell).replace(/ CLI$/, '');
  return <>
    {/* WebKit gives a clicked button no focus; the dialog returns it to whatever had it. */}
    <button type="button" className="composer-model-small composer-model-note" aria-haspopup="dialog" onClick={event => { event.currentTarget.focus(); setAsking(true); }}><span>{!reply?.hook && <><span className="composer-model-note-kind">{reply ? 'latest reply' : 'set to'}</span> </>}{value}</span></button>
    {asking && <LocalModelDialog title={`${name} is running in ${harness} CLI`} subtitle={command ? `Change model with ${command}.` : 'Change it in the terminal.'}
      closeLabel="Close" onClose={() => setAsking(false)} footer={<div className="composer-model-hint">
        <button type="button" onClick={() => setAsking(false)}>Back</button>
        <button type="button" className="primary" data-initial-focus onClick={() => { setAsking(false); onOpenTerminal(command); }}>Open terminal</button>
      </div>}>{null}</LocalModelDialog>}
  </>;
}
