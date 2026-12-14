import {
  createContext, useContext, useEffect, useId, useRef, useState,
  type CSSProperties, type ReactNode, type Ref,
} from 'react';
import {
  cameraFromTrack, cameraSetting, DEFAULT_ROOM_VIEW, moveRoom, panOffset,
  type PanDirection, type RoomCamera, type RoomView,
} from '../lib/room-layout';

interface Controls {
  setting: ReturnType<typeof cameraSetting>;
  offset: ReturnType<typeof panOffset>;
  view: RoomView;
  adjusting: boolean;
  preview: (view: RoomView | null) => void;
  commit: (view: RoomView) => void;
}

const RoomControls = createContext<Controls | null>(null);

export function glassFinish(card: number) {
  return card === 100 ? undefined : card === 0 ? 'clear' : 'tinted';
}

// Only the area and its controls need to render during a gesture. The seats,
// tools and open panels keep the same children until the project value commits.
export function RoomArea({ areaRef, camera, view, onChange, children }: {
  areaRef: Ref<HTMLDivElement>;
  camera: RoomCamera;
  view: RoomView;
  onChange?: (view: RoomView) => void;
  children: ReactNode;
}) {
  const [draft, setDraft] = useState<RoomView | null>(null);
  const current = draft ?? view;
  const setting = cameraSetting(camera, current.camera);
  const { zoom, bounds, shiftX, shiftY, gapX, gapY } = setting;
  const offset = panOffset(current, bounds);
  const x = shiftX + offset.x;
  const y = shiftY + offset.y;
  function commit(next: RoomView) {
    setDraft(null);
    if (next.camera !== view.camera || next.card !== view.card ||
        next.panX !== view.panX || next.panY !== view.panY) onChange?.(next);
  }
  return (
    <div
      ref={areaRef}
      className="stage-room-area"
      data-glass={glassFinish(current.card)}
      data-frame={gapX > 0.01 ? 'sides' : gapY > 0.01 ? 'ends' : undefined}
      style={{
        '--room-gap': `${Math.max(gapX, gapY)}px`,
        '--seat-glass': current.card / 100,
        '--seat-transform': setting.seatTransform,
        '--seat-control-size': `${Math.max(32, 18 / setting.cardScale)}px`,
        '--room-camera': x || y ? `translate(${x}px, ${y}px) scale(${zoom})` : zoom === 1 ? undefined : `scale(${zoom})`,
      } as CSSProperties}
    >
      <RoomControls.Provider value={{ setting, offset, view: current, adjusting: !!draft, preview: setDraft, commit }}>
        {children}
      </RoomControls.Provider>
    </div>
  );
}

interface Gesture {
  input: HTMLInputElement | HTMLButtonElement;
  next: RoomView;
  commit: Controls['commit'];
  timer?: number;
  key?: string;
}

export function RoomAdjustments({ onAdjust }: { onAdjust: () => void }) {
  const { setting, offset, view, adjusting, preview, commit } = useContext(RoomControls)!;
  const active = useRef<Gesture | null>(null);
  const { min, max, value, zoom, mark, bounds } = setting;
  const id = useId();

  function start(input: Gesture['input']) {
    if (active.current?.input === input) return active.current;
    clearTimeout(active.current?.timer);
    onAdjust();
    const gesture: Gesture = { input, next: view, commit };
    active.current = gesture;
    preview(view);
    return gesture;
  }
  function apply(next: RoomView) {
    onAdjust();
    commit(next);
  }
  function finish() {
    const gesture = active.current;
    if (!gesture) return;
    clearTimeout(gesture.timer);
    active.current = null;
    gesture.commit(gesture.next);
  }

  // A pointer can leave the rail before release. Switching directly between
  // rails also blurs the previous input after the next pointerdown.
  useEffect(() => {
    if (!adjusting) return;
    // At an edge the pressed arrow loses focus and keyup targets the window.
    const release = (event: KeyboardEvent) => {
      if (active.current?.key === event.key) finish();
    };
    window.addEventListener('keyup', release);
    window.addEventListener('pointerup', finish);
    window.addEventListener('pointercancel', finish);
    window.addEventListener('blur', finish);
    return () => {
      window.removeEventListener('keyup', release);
      window.removeEventListener('pointerup', finish);
      window.removeEventListener('pointercancel', finish);
      window.removeEventListener('blur', finish);
    };
  }, [adjusting]);
  useEffect(() => () => {
    clearTimeout(active.current?.timer);
    preview(null);
  }, [preview]);

  function slider(key: 'camera' | 'card', label: string, low: number, high: number, position: number, text: string) {
    const disabled = low === high;
    const percent = disabled ? 0 : (position - low) * 100 / (high - low);
    return (
      <div className="picker-adjustment">
        <label htmlFor={id + key}>{label}</label>
        <span
          className="picker-track"
          style={{ '--value': `${percent}%` } as CSSProperties}
          data-midpoint={low < 0 && high > 0 ? '' : undefined}
        >
          <input
            id={id + key} type="range" min={low} max={high} step={key === 'camera' ? 'any' : 1}
            value={position} disabled={disabled}
            aria-label={label} aria-valuetext={text}
            onPointerDown={event => start(event.currentTarget)}
            onKeyDown={event => {
              if (/^(Arrow|Page|Home|End)/.test(event.key)) start(event.currentTarget);
            }}
            onKeyUp={event => { if (/^(Arrow|Page|Home|End)/.test(event.key)) finish(); }}
            onBlur={event => { if (active.current?.input === event.currentTarget) finish(); }}
            onChange={event => {
              const input = event.currentTarget.valueAsNumber;
              const next = { ...view, [key]: key === 'camera' ? cameraFromTrack(input, mark) : input };
              if (active.current) {
                active.current.next = next;
                preview(next);
              } else {
                apply(next);
              }
            }}
          />
          {key === 'camera' && low < 0 && (
            <button
              type="button" className="picker-card-stop"
              aria-label="Reset camera zoom" title="Reset camera zoom"
              style={{ left: `calc(6px + (100% - 12px) * ${(mark - low) / (high - low)})` }}
              onClick={() => apply({ ...view, camera: DEFAULT_ROOM_VIEW.camera })}
            />
          )}
        </span>
        <output>{text}</output>
      </div>
    );
  }

  function startMove(input: HTMLButtonElement, direction: PanDirection, key?: string) {
    const gesture = start(input);
    gesture.key = key;
    function nudge(delay: number) {
      if (input.disabled) return;
      gesture.next = moveRoom(gesture.next, bounds, direction);
      preview(gesture.next);
      gesture.timer = window.setTimeout(() => nudge(40), delay);
    }
    nudge(320);
  }

  function arrow(direction: PanDirection, disabled: boolean, path: string) {
    const label = `Move room ${direction}`;
    return (
      <button
        type="button" data-pan={direction} aria-label={label} title={label} disabled={disabled}
        onPointerDown={event => {
          if (event.button !== 0 || active.current) return;
          // The button can become disabled at the edge before pointerup.
          event.currentTarget.parentElement!.setPointerCapture?.(event.pointerId);
          startMove(event.currentTarget, direction);
        }}
        onKeyDown={event => {
          if (event.key !== 'Enter' && event.key !== ' ') return;
          event.preventDefault();
          if (!event.repeat && !active.current) startMove(event.currentTarget, direction, event.key);
        }}
        onBlur={event => {
          if (!event.currentTarget.disabled && active.current?.input === event.currentTarget) finish();
        }}
        onClick={event => {
          if (!event.detail && !active.current) apply(moveRoom(view, bounds, direction));
        }}
      >
        <svg viewBox="0 0 16 16" aria-hidden><path d={path} /></svg>
      </button>
    );
  }

  return (
    <div className="picker-adjustments">
      {slider('camera', 'Camera', min, max, value, `${zoom.toFixed(2)}×`)}
      <div className="room-pan" role="group" aria-label="Room position" onLostPointerCapture={finish}>
        {arrow('up', offset.y <= -bounds.up, 'M3 10.5 8 5.5l5 5')}
        {arrow('left', offset.x <= -bounds.left, 'M10.5 3 5.5 8l5 5')}
        <button
          type="button" data-pan="center" aria-label="Restore room position" title="Restore room position"
          disabled={view.panX === 0 && view.panY === 0}
          onClick={() => apply({ ...view, panX: 0, panY: 0 })}
        >
          <svg viewBox="0 0 16 16" aria-hidden>
            <path d="M8 1v2m0 10v2M1 8h2m10 0h2M13 8a5 5 0 1 0-10 0 5 5 0 0 0 10 0ZM7 8h2" />
          </svg>
        </button>
        {arrow('right', offset.x >= bounds.right, 'M5.5 3 10.5 8l-5 5')}
        {arrow('down', offset.y >= bounds.down, 'M3 5.5 8 10.5l5-5')}
      </div>
      {slider('card', 'Card', 0, 100, view.card, `${view.card}%`)}
      <button
        type="button"
        aria-label="Reset camera and card"
        title="Reset camera and card"
        disabled={view.camera === DEFAULT_ROOM_VIEW.camera && view.card === DEFAULT_ROOM_VIEW.card}
        onClick={() => apply({ ...view, camera: DEFAULT_ROOM_VIEW.camera, card: DEFAULT_ROOM_VIEW.card })}
      >
        <svg viewBox="0 0 18 18" aria-hidden><path d="M2.7 7a6.5 6.5 0 1 1 .6 5M2.6 2.8V7h4.2" /></svg>
      </button>
    </div>
  );
}
