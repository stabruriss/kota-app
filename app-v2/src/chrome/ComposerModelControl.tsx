import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import { createPortal } from 'react-dom';
import { useLocalModelConfiguration } from '../lib/local-model-configuration';
import { controlLocalWorkbench, localSnapshot, setOfflineLocalModel } from '../lib/local-rpc';
import { useTavernLocal } from '../lib/tavern-local';
import { useJevSettings } from '../lib/jev';
import { catalogModel, requestKotaLocalLink } from '../lib/local-auth';
import { AUTO_ROUTE_MODEL, stringErrorText, type AutoRouteGroup, type AutoRouteModel } from '../lib/string-routing';
import { StringLocalModelPicker } from './StringLocalModelPicker';
import { localModelName, LocalProviderIcon } from './LocalModelPicker';
import { LocalModelCredit } from './LocalModelCredit';
import { useFanMenu, useFanTrigger } from './composer-fan';
import '../styles/composer-model.css';

const compact = (id: string) => [...id].length > 48 ? `…${[...id].slice(-48).join('')}` : id;
const caption = (model: AutoRouteModel) => `${model.modelId.split('/').at(-1)} • ${model.thinkingLevel}`;

/** The String model choice is saved in this agent's SHELL.yaml and applies to every input, not only composer sends. */
export function ComposerModelControl({ projectRoot, agentId, name }: {
  projectRoot: string; agentId: string; name: string;
}) {
  const key = JSON.stringify([projectRoot, agentId]);
  const configuration = useLocalModelConfiguration(projectRoot, agentId);
  const local = useTavernLocal(true), jev = useJevSettings(true);
  // `undefined`: nothing pending; `null`: Auto pending. Shown at once, dimmed until the save lands.
  const [pending, setPending] = useState<string | null | undefined>(undefined);
  const [saving, setSaving] = useState(false), [error, setError] = useState<string | null>(null);
  const alive = useRef(true), operating = useRef(false);
  const current = useRef(configuration); current.current = configuration;
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const model = configuration.value ? `${configuration.value.provider}/${configuration.value.id}` : '';
  const group = configuration.value?.autoRoute;
  const automatic = model === AUTO_ROUTE_MODEL;
  const configured = configuration.value;
  const entry = configured && catalogModel(local.catalog.data, configured.provider, configured.id);
  const ordinaryLabel = !automatic && configured?.thinking
    ? `${entry ? localModelName(configured.provider, entry.name, entry.modelId) : model} • ${configured.thinking}`
    : undefined;
  // Without a ready Jev key Auto cannot be on: the agent uses its saved choice, else the group's default model.
  const noJev = !!jev.settings && !jev.settings.ready && !jev.loading && !jev.failed
    && jev.settings.keys.find(item => item.providerId === jev.settings!.provider)?.status !== 'rejected';
  const manual = pending !== undefined ? pending ?? undefined : configured?.manual;
  const selected = automatic ? group?.models.find(item => item.id === manual) ?? (noJev ? group?.models.find(item => item.id === group.defaultModel) : undefined) : undefined;

  const save = useCallback(async (provider: string, modelId: string, autoRoute?: AutoRouteGroup, manualChoice?: string | null) => {
    if (operating.current) throw { code: 'local_busy' };
    operating.current = true; setSaving(true); setError(null);
    try {
      // Read only on a user action. Online writes carry the session fence;
      // offline writes use the existing saved-model command and never launch Pi.
      const live = await localSnapshot(agentId).catch(() => null);
      if (live && ['ready', 'busy'].includes(live.state)) {
        if (live.scope.projectRoot !== projectRoot) throw { code: 'local_session_changed' };
        await controlLocalWorkbench(live.scope, { type: 'set_model', provider, modelId, ...(autoRoute ? { autoRoute } : {}),
          ...(manualChoice !== undefined ? { manual: manualChoice } : {}) });
      } else await setOfflineLocalModel(projectRoot, agentId, provider, modelId, autoRoute, manualChoice);
      const saved = await current.current.read(true);
      return saved?.autoRoute;
    } catch (failure) {
      if (alive.current) setError(stringErrorText(failure));
      throw failure;
    } finally { operating.current = false; if (alive.current) setSaving(false); }
  }, [projectRoot, agentId]);
  return <div className="composer-model-controls" aria-label="Composer model" data-testid="composer-model-controls">
    <div className="composer-model-big">
      <StringLocalModelPicker ownerKey={key} owner={name} surface="workbench" model={model} group={group}
        triggerLabel={selected ? 'Auto Off' : ordinaryLabel} catalog={local.catalog.data} jev={jev}
        disabled={!configuration.loaded || !!configuration.error || saving}
        applySource={{ projectRoot, agentId }} ruleFile={{ projectRoot, agentId, kind: 'string' }}
        onSelect={next => { void save(next.providerId, next.modelId).catch(() => {}); }}
        onAutoRouteChange={next => save('kota', 'auto', next)}
        onOpen={() => void local.openModels()} onJevSettings={() => requestKotaLocalLink('puppeteer-jev')} />
    </div>
    {automatic && group && <ComposerRouteChoice key={key} models={group.models} selected={selected?.id} noJev={noJev} chosen={!!manual}
      disabled={saving || !configuration.loaded || !!configuration.error || jev.loading}
      onJevSettings={() => requestKotaLocalLink('puppeteer-jev')}
      onChoose={next => {
        setPending(next?.id ?? null);
        void save('kota', 'auto', undefined, next?.id ?? null).catch(() => {}).finally(() => { if (alive.current) setPending(undefined); });
      }} />}
    {(error || !!configuration.error) && <span className="composer-model-error" role="status">{error || stringErrorText(configuration.error)}
      {configuration.error ? <button type="button" className="local-model-text" onClick={() => void configuration.read(true).catch(() => {})}>Retry</button> : null}
    </span>}
  </div>;
}

function ComposerRouteChoice({ models, selected, noJev, chosen, disabled, onChoose, onJevSettings }: {
  models: AutoRouteModel[]; selected?: string; noJev: boolean; chosen: boolean; disabled: boolean;
  onChoose: (model?: AutoRouteModel) => void; onJevSettings: () => void;
}) {
  const { trigger, anchor, open, close } = useFanTrigger(disabled);
  const model = models.find(item => item.id === selected);
  return <>
    <button ref={trigger} type="button" className="composer-model-small" disabled={disabled}
      aria-haspopup="menu" aria-expanded={!!anchor} aria-label={model ? `${chosen ? 'Manual' : 'Default'} model: ${caption(model)}` : 'Auto String routing: Auto'} title={model ? caption(model) : 'Auto'}
      onClick={() => anchor ? close(true) : open()}
      onKeyDown={event => { if (event.key === 'ArrowUp' || event.key === 'ArrowDown') { event.preventDefault(); open(); } }}>
      {model ? <span>{compact(model.modelId.split('/').at(-1)!)} • {model.thinkingLevel}</span> : <span className="composer-auto-on">on</span>}
    </button>
    {anchor && <ComposerRouteFan anchor={anchor} models={models} selected={selected} noJev={noJev} trigger={trigger}
      onChoose={next => { onChoose(next); close(true); }} onJevSettings={() => { close(); onJevSettings(); }} onClose={() => close(true)} />}
  </>;
}

function ComposerRouteFan({ anchor, models, selected, noJev, trigger, onChoose, onJevSettings, onClose }: {
  anchor: DOMRect; models: AutoRouteModel[]; selected?: string; noJev: boolean; trigger: RefObject<HTMLButtonElement>;
  onChoose: (model?: AutoRouteModel) => void; onJevSettings: () => void; onClose: () => void;
}) {
  const [hover, setHover] = useState<string | null>(null), [focused, setFocused] = useState<string | null>(null);
  const items = [...models, undefined];
  // 360 plus the 90px the shell control takes on its left, so the fan keeps the side it always opened to.
  const { menu, className, style, width, place, onKeyDown } = useFanMenu({ anchor, count: items.length, trigger, onClose, rightBefore: 450 });
  return createPortal(<div ref={menu} className={className} role="menu" aria-label="Auto String models" style={style} onKeyDown={onKeyDown}>
    {items.map((model, index) => {
      const id = model?.id ?? 'auto';
      const showFull = (hover ?? focused) === id && !!model;
      return <div key={id} className={`composer-fan-position${showFull ? ' hovered' : ''}`}
        style={place(index)}>
        <button type="button" role="menuitemradio" aria-checked={selected === model?.id} aria-disabled={!model && noJev ? true : undefined}
          className={`composer-fan-item${!model && noJev ? ' needs-jev' : ''}`}
          aria-label={model ? `${model.providerId} / ${model.modelId} • ${model.thinkingLevel}` : noJev ? 'Auto needs Jev. Open Jev settings' : 'Auto'}
          onPointerEnter={() => setHover(id)} onPointerLeave={() => setHover(active => active === id ? null : active)} onFocus={() => setFocused(id)} onBlur={() => setFocused(active => active === id ? null : active)}
          onClick={() => !model && noJev ? onJevSettings() : onChoose(model)}>
          <span className="composer-fan-short">{model ? `${compact(model.modelId)} • ${model.thinkingLevel}` : noJev ? 'Auto needs Jev' : 'Auto'}</span>
          <span className="composer-fan-provider">{model ? <LocalProviderIcon providerId={model.providerId} /> : <span className="composer-auto-on">on</span>}</span>
          {showFull && model && <span className="composer-fan-full" aria-hidden="true" style={{ maxWidth: Math.max(120, width - 70) }}>{model.modelId} • {model.thinkingLevel} <LocalModelCredit providerId={model.providerId} /></span>}
        </button>
      </div>;
    })}
  </div>, document.body);
}
