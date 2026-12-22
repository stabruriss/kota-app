import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent, type RefObject } from 'react';
import { createPortal } from 'react-dom';
import { supportedShellsStatus } from '../pty-client';
import { catalogModel, localThinkingForModel, requestKotaLocalLink } from '../lib/local-auth';
import { KOTA_LOCAL_ENABLED } from '../lib/local-rpc';
import { providerIconForId } from '../lib/provider-icons';
import { useTavernLocal } from '../lib/tavern-local';
import type { LocalShellSelection, ShellSwitchResult } from '../hooks/useShellSwitch';
import { useFanMenu, useFanTrigger } from './composer-fan';
import { LocalModelDialog } from './LocalModelDialog';
import { LocalModelList, localCatalogChoices, localModelKey } from './LocalModelPicker';
import '../styles/composer-model.css';
import '../styles/composer-shell.css';

const HOLD_MS = 1800;
/** A pressed pointer may drift this far off its row before the hold is dropped. */
const HOLD_SLOP = 12;
const shellLabel = (id: string) => providerIconForId(id)?.label ?? id;

/** The target agent's shell. Holding a row to the end switches to it with a fresh session; holding the current one only restarts. */
export function ComposerShellControl({ shell, name, starting, disabled = false, onSwitch, onFocusComposer }: {
  shell: string; name: string; starting: string | null; disabled?: boolean;
  onSwitch: (shell: string, local?: LocalShellSelection) => Promise<ShellSwitchResult>;
  /** Called while the fan or the dialog is closing; must take effect after that. */
  onFocusComposer: () => void;
}) {
  const { trigger, anchor, open, close } = useFanTrigger(disabled || !!starting);
  const byKeys = useRef(false);
  const [installed, setInstalled] = useState<string[]>([]), [choosing, setChoosing] = useState(false);
  const opened = !!anchor;
  useEffect(() => {
    let current = true;
    void supportedShellsStatus().then(shells => { if (current) setInstalled(shells.filter(item => item.installed).map(item => item.id)); }).catch(() => {});
    return () => { current = false; };
  }, [opened]);
  const shells = [...new Set([...installed, ...(shell === 'kota-local' ? [] : [shell]), ...(KOTA_LOCAL_ENABLED || shell === 'kota-local' ? ['kota-local'] : [])])];
  const shown = starting ?? shell;
  // An alert takes the focus with it; a success never takes it back from wherever it went meanwhile.
  const run = (next: string, local?: LocalShellSelection) => {
    onFocusComposer();
    void onSwitch(next, local).then(result => {
      if (result === 'model_required') { trigger.current?.focus(); setChoosing(true); } else if (result === 'failed') onFocusComposer();
    });
  };
  return <>
    <button ref={trigger} type="button" className={`composer-shell-trigger${starting ? ' starting' : ''}`} disabled={disabled || !!starting}
      aria-haspopup="menu" aria-expanded={opened} aria-label={starting ? `Starting ${shellLabel(shown)}…` : `Shell: ${shellLabel(shown)}`}
      onClick={event => { byKeys.current = event.detail === 0; if (opened) close(true); else open(); }}
      onKeyDown={event => { if (event.key === 'ArrowUp' || event.key === 'ArrowDown') { event.preventDefault(); byKeys.current = true; open(); } }}>
      <img src={providerIconForId(shown)?.svg} alt="" /><span>{starting ? `Starting ${shellLabel(shown)}…` : shellLabel(shown)}</span>
    </button>
    {anchor && <ShellFan anchor={anchor} shells={shells} current={shell} trigger={trigger} byKeys={byKeys.current} onClose={() => close(true)}
      onHeld={next => { close(); run(next); }} />}
    {choosing && <FirstLocalModel name={name} shell={shell} onClose={() => setChoosing(false)}
      onChoose={selection => { setChoosing(false); run('kota-local', selection); }} />}
  </>;
}

interface Hold { id: string; button: HTMLButtonElement; fill: HTMLElement; frame: number; pointer?: number; x: number; y: number; key?: string }

function ShellFan({ anchor, shells, current, trigger, byKeys, onHeld, onClose }: {
  anchor: DOMRect; shells: string[]; current: string; trigger: RefObject<HTMLButtonElement>; byKeys: boolean;
  onHeld: (shell: string) => void; onClose: () => void;
}) {
  const { menu, className, style, place, onKeyDown } = useFanMenu({ anchor, count: shells.length, trigger, onClose, first: '[aria-checked=true]' });
  const [hover, setHover] = useState<string | null>(null), [focused, setFocused] = useState<string | null>(null);
  const [keys, setKeys] = useState(byKeys), [holding, setHolding] = useState<string | null>(null);
  const hold = useRef<Hold | null>(null), pointerAt = useRef<string | null>(null);
  // The lit row is always the one a key or a press acts on: the last input leads.
  const lit = holding ?? (keys ? focused ?? hover : hover ?? focused);

  const release = useCallback(() => {
    if (!hold.current) return;
    cancelAnimationFrame(hold.current.frame); hold.current.fill.style.transform = '';
    hold.current = null; setHolding(null);
  }, []);
  function press(id: string, button: HTMLButtonElement, from: Pick<Hold, 'pointer' | 'x' | 'y' | 'key'>) {
    if (hold.current) return;
    const held: Hold = { id, button, fill: button.querySelector<HTMLElement>('.composer-shell-fill')!, frame: 0, ...from };
    const started = performance.now();
    // Frames, not a timer: a release already queued is handled before the frame that would finish the hold.
    const tick = (now: number) => {
      const progress = Math.min(1, Math.max(0, (now - started) / HOLD_MS));
      held.fill.style.transform = `translateX(${(progress - 1) * 100}%)`;
      if (progress < 1) held.frame = requestAnimationFrame(tick); else { release(); onHeld(id); }
    };
    hold.current = held; setHolding(id); held.frame = requestAnimationFrame(tick);
  }
  useEffect(() => {
    const move = (event: PointerEvent) => {
      const held = hold.current;
      if (!held || held.pointer !== event.pointerId) return;
      if (!(event.buttons & 1) || (Math.hypot(event.clientX - held.x, event.clientY - held.y) > HOLD_SLOP
        && !held.button.contains(document.elementFromPoint(event.clientX, event.clientY)))) release();
    };
    const up = (event: PointerEvent) => { if (hold.current?.pointer === event.pointerId) release(); };
    const keyUp = (event: KeyboardEvent) => { if (hold.current?.key === event.key) release(); };
    window.addEventListener('pointermove', move); window.addEventListener('pointerup', up); window.addEventListener('pointercancel', up);
    window.addEventListener('keyup', keyUp); window.addEventListener('blur', release); document.addEventListener('visibilitychange', release);
    return () => {
      window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up); window.removeEventListener('pointercancel', up);
      window.removeEventListener('keyup', keyUp); window.removeEventListener('blur', release); document.removeEventListener('visibilitychange', release);
      if (hold.current) cancelAnimationFrame(hold.current.frame);
      hold.current = null;
    };
  }, [release]);

  return createPortal(<div ref={menu} className={`${className} composer-shell-fan${keys ? ' keys' : ''}`} role="menu" aria-label="Shells" style={style}
    onKeyDown={event => { setKeys(true); onKeyDown(event); }}
    onPointerMove={event => {
      // WebKit also reports a move when rows appear under a resting pointer.
      const at = `${event.clientX},${event.clientY}`;
      if (pointerAt.current !== null && pointerAt.current !== at) setKeys(false);
      pointerAt.current = at;
    }}>
    {shells.map((id, index) => <div key={id} className={`composer-fan-position${lit === id ? ' hovered' : ''}`} style={place(index)}>
      <button type="button" role="menuitemradio" aria-checked={id === current} className={`composer-fan-item${holding === id ? ' holding' : ''}`}
        aria-label={`${shellLabel(id)}. Hold to ${id === current ? 'restart' : 'switch'}. This will restart session.`}
        onPointerEnter={() => setHover(id)} onPointerLeave={() => setHover(active => active === id ? null : active)}
        onFocus={() => setFocused(id)} onBlur={() => { setFocused(active => active === id ? null : active); if (hold.current?.key && hold.current.id === id) release(); }}
        onMouseDown={event => event.preventDefault()} onContextMenu={event => event.preventDefault()}
        onPointerDown={(event: ReactPointerEvent<HTMLButtonElement>) => {
          if (!event.isPrimary || event.button !== 0 || event.ctrlKey) return;
          setKeys(false); event.currentTarget.focus(); event.currentTarget.setPointerCapture?.(event.pointerId);
          press(id, event.currentTarget, { pointer: event.pointerId, x: event.clientX, y: event.clientY });
        }}
        onKeyDown={(event: ReactKeyboardEvent<HTMLButtonElement>) => {
          if (event.key !== 'Enter' && event.key !== ' ') return;
          event.preventDefault();
          if (!event.repeat) press(id, event.currentTarget, { key: event.key, x: 0, y: 0 });
        }}>
        <span className="composer-fan-short">
          <span className="composer-shell-fill" /><span className="composer-shell-name">{shellLabel(id)}</span>
          <span className="composer-shell-warning"><span>This will restart session.</span></span>
        </span>
        <span className="composer-fan-provider"><img src={providerIconForId(id)?.svg} alt="" draggable={false} /></span>
      </button>
    </div>)}
  </div>, document.body);
}

/** Kota Local has no default model: an agent going there for the first time picks one. Closing this changes nothing. */
function FirstLocalModel({ name, shell, onChoose, onClose }: {
  name: string; shell: string; onChoose: (selection: LocalShellSelection) => void; onClose: () => void;
}) {
  const { catalog, openModels } = useTavernLocal(true);
  const [checked, setChecked] = useState(false);
  const choices = useMemo(() => localCatalogChoices(catalog.data), [catalog.data]);
  const check = useCallback(() => { setChecked(false); void openModels().finally(() => setChecked(true)); }, [openModels]);
  useEffect(check, [check]);
  const empty = checked && !choices.length;
  return <LocalModelDialog title="Choose a Local model" onClose={onClose}
    subtitle={empty ? `${name} is still on ${shellLabel(shell)}.` : `${name} switches to Kota Local once you choose. Close to stay on ${shellLabel(shell)}.`}
    footer={empty ? undefined : <p>Auto String can be set up after the switch.</p>}>
    {choices.length ? <LocalModelList choices={choices} onSelect={choice => onChoose({ model: localModelKey(choice),
      effort: localThinkingForModel(catalogModel(catalog.data, choice.providerId, choice.modelId)?.thinkingLevels ?? []) })} />
      : !empty ? <p className="composer-shell-empty" role="status">Loading models…</p>
      : <div className="composer-shell-empty">
        <strong>{catalog.failed ? 'Models could not be loaded.' : 'No provider is signed in.'}</strong>
        {!catalog.failed && <p>Sign in to a provider, then switch again.</p>}
        {catalog.failed ? <button type="button" onClick={check}>Retry</button>
          : <button type="button" onClick={() => { onClose(); requestKotaLocalLink(); }}>Sign in</button>}
      </div>}
  </LocalModelDialog>;
}
