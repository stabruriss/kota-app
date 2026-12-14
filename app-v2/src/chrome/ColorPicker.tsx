import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ROOMS, type RoomTheme } from '../lib/room-layout';
import { RoomAdjustments } from './RoomView';
import { CENTERPIECES, Hearth, type Centerpiece } from './Hearth';

interface ColorPickerProps {
  roomTheme: RoomTheme;
  centerpiece: Centerpiece;
  onChangeRoomTheme: (theme: RoomTheme) => void;
  onChangeCenter: (c: Centerpiece) => void;
}

function SelectedMark() {
  return (
    <span className="picker-check" aria-hidden>
      <svg viewBox="0 0 16 16"><path d="M3.5 8.5 6.5 11.5 12.5 4.5" /></svg>
    </span>
  );
}

export function ColorPicker({
  roomTheme,
  centerpiece,
  onChangeRoomTheme,
  onChangeCenter,
}: ColorPickerProps) {
  const [open, setOpen] = useState(false);
  const [roomsOpen, setRoomsOpen] = useState(true);
  const [spriteOpen, setSpriteOpen] = useState(true);
  const wrapRef = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const strip = useRef<HTMLDivElement>(null);
  const [canGoBack, setCanGoBack] = useState(false);
  const [canGoForward, setCanGoForward] = useState(false);

  function closePicker() {
    setOpen(false);
    trigger.current?.focus();
  }

  useLayoutEffect(() => {
    const list = strip.current;
    if (!roomsOpen || !list) return;
    const updateArrows = () => {
      setCanGoBack(list.scrollLeft > 0.5);
      setCanGoForward(list.scrollLeft + list.clientWidth < list.scrollWidth - 0.5);
    };
    const revealSelection = () => {
      const active = list.querySelector<HTMLElement>('[aria-pressed="true"]');
      if (active) {
        const right = active.offsetLeft + active.offsetWidth;
        if (active.offsetLeft < list.scrollLeft) list.scrollLeft = active.offsetLeft;
        else if (right > list.scrollLeft + list.clientWidth) list.scrollLeft = right - list.clientWidth;
      }
      updateArrows();
    };
    // Trackpads already send horizontal deltas. A vertical mouse wheel pages the strip.
    const onWheel = (event: WheelEvent) => {
      if (event.ctrlKey || Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return;
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? list.clientWidth : 1;
      list.scrollLeft += event.deltaY * unit;
    };
    revealSelection();
    const observer = new ResizeObserver(revealSelection);
    observer.observe(list);
    list.addEventListener('scroll', updateArrows);
    list.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      observer.disconnect();
      list.removeEventListener('scroll', updateArrows);
      list.removeEventListener('wheel', onWheel);
    };
  }, [open, roomTheme, roomsOpen]);

  function page(direction: 1 | -1) {
    const list = strip.current;
    if (!list) return;
    const [first, second] = list.querySelectorAll('button');
    const step = second.offsetLeft - first.offsetLeft;
    // The last fully visible thumbnail doesn't need a trailing gap.
    const count = 1 + Math.floor((list.clientWidth - first.offsetWidth) / step);
    list.scrollBy({
      left: direction * step * Math.max(1, count),
      behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth',
    });
  }

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        closePicker();
      }
    };
    const onMouseDown = (e: MouseEvent) => {
      if (!wrapRef.current?.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('mousedown', onMouseDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('mousedown', onMouseDown);
    };
  }, [open]);

  return (
    <div ref={wrapRef} data-testid="theme-picker">
      <button
        type="button"
        ref={trigger}
        className={`picker-trigger ${open ? 'open' : ''}`}
        aria-label="Room decoration"
        title="Room decoration"
        aria-expanded={open}
        data-testid="picker-trigger"
        onClick={() => {
          setRoomsOpen(true);
          setSpriteOpen(true);
          setOpen(!open);
        }}
      >
        <svg viewBox="0 0 557.064 557.064" fill="currentColor" aria-hidden>
          <path d="M379.333,407.754l15.807-10.768l3.949-2.695l-56.543-82.975l146.191-99.631c6.589-4.494,10.365-9.945,11.227-16.218c1.291-9.486-4.906-16.983-4.935-16.983l-47.583-69.663c-0.229-0.545-5.795-13.167-18.848-13.167c-4.857,0-9.993,1.817-15.262,5.412l-17.098,11.657c1.052,1.205,2.104,2.362,3.155,3.625c3.969,4.743,7.908,9.84,11.59,15.243l0,0c0.899,1.329,1.77,2.668,2.63,4.006l11.925-8.128l43.079,63.208l-146.183,99.632c-6.254,4.255-9.926,9.523-10.882,15.645c-1.511,9.609,4.504,17.488,4.59,17.574l59.23,86.924L379.333,407.754z" />
          <path d="M125.362,332.039c-0.937-1.271-1.884-2.543-2.792-3.883l0,0c-3.749-5.508-6.942-11.092-9.677-16.553c-0.746-1.492-1.348-2.936-2.027-4.398L85.4,324.561l16.151,23.705L125.362,332.039z" />
          <path d="M387.584,436.844l78.824,115.668c0,0,10.786,10.537,26.153-0.449c15.481-11.074,6.148-21.287,6.148-21.287l-82.84-116.672l15.807-10.768l-8.568-13.902l-22.586,15.461l-15.807,10.768l-23.706,16.152l10.768,15.807L387.584,436.844z" />
          <path d="M395.187,142.367L395.187,142.367c-3.682-5.403-7.688-10.471-11.705-15.176c-9.132-10.691-18.341-19.316-23.915-24.203L117.808,267.741c1.434,6.914,4.695,19.431,11.102,32.943c2.61,5.508,5.689,11.16,9.457,16.695l0,0c13.024,19.115,30.361,31.854,38.671,37.285l241.759-164.753C415.192,179.861,407.207,160.009,395.187,142.367z" />
          <path d="M321.365,63.62L283.564,4.752c-3.481-5.422-11.705-6.34-18.37-2.056s-9.247,12.145-5.766,17.557l0.966,1.501c-2.85,0.038-5.843,0.708-8.606,2.486c-6.665,4.284-9.247,12.144-5.766,17.557l8.396,13.082c-3.481-5.422-11.705-6.34-18.37-2.056c-6.665,4.284-9.247,12.145-5.766,17.557l-8.396-13.082c-3.481-5.422-11.705-6.34-18.37-2.056s-9.247,12.145-5.766,17.557l4.198,6.541c-3.48-5.422-11.705-6.34-18.37-2.056c-6.665,4.284-9.247,12.145-5.766,17.566l4.198,6.541c-3.48-5.422-11.704-6.34-18.369-2.056c-6.665,4.284-9.247,12.145-5.767,17.557l-8.405-13.082c-3.481-5.422-11.705-6.34-18.37-2.056c-6.665,4.284-9.247,12.145-5.766,17.557l8.396,13.082c-3.481-5.422-11.705-6.34-18.37-2.056c-2.955,1.894-5.049,4.504-6.225,7.287l-7.947-12.364c-3.48-5.422-11.704-6.34-18.369-2.056c-6.665,4.284-9.247,12.144-5.767,17.557l4.198,6.541c-3.481-5.422-11.705-6.34-18.37-2.056c-6.665,4.284-9.247,12.145-5.766,17.566l37.8,58.867c3.481,5.422,11.705,6.34,18.37,2.056s9.247-12.145,5.766-17.566l-4.198-6.541c3.481,5.422,11.705,6.34,18.37,2.056c2.955-1.893,5.049-4.504,6.225-7.287l7.946,12.364c3.481,5.422,11.705,6.34,18.37,2.056s9.247-12.145,5.766-17.557l-8.396-13.082c3.48,5.422,11.704,6.34,18.37,2.056c6.665-4.284,9.247-12.144,5.766-17.557l8.396,13.082c3.481,5.422,11.705,6.34,18.37,2.056c6.665-4.284,9.247-12.145,5.766-17.557l-4.198-6.541c3.481,5.422,11.705,6.34,18.37,2.056c6.665-4.284,9.247-12.144,5.766-17.566l-4.198-6.541c3.48,5.422,11.705,6.34,18.37,2.056s9.247-12.145,5.766-17.557l8.405,13.081c2.515,3.921,7.526,5.403,12.623,4.342c1.95-0.402,3.901-1.1,5.747-2.286c2.151-1.377,3.815-3.156,5.059-5.078c2.591-4.045,3.069-8.816,0.717-12.489l-8.396-13.082c3.48,5.422,11.704,6.34,18.369,2.056c6.665-4.284,9.247-12.145,5.767-17.557l-0.976-1.511c2.85-0.028,5.853-0.698,8.616-2.467c3.193-2.056,5.422-4.935,6.521-7.975C323.315,69.912,323.181,66.44,321.365,63.62z" />
        </svg>
      </button>

      {open && (
        <div
          className="picker-popover"
          data-compact={!roomsOpen && !spriteOpen || undefined}
          data-rooms-closed={!roomsOpen || undefined}
          role="group"
          aria-label="Room and Sprite picker"
          data-testid="picker-popover"
        >
          <div className="picker-header">
            <RoomAdjustments onAdjust={() => {
              setRoomsOpen(false);
              setSpriteOpen(false);
            }} />
            <div className="picker-sections">
              <button type="button" aria-expanded={roomsOpen} aria-controls="picker-rooms" onClick={() => setRoomsOpen(!roomsOpen)}>
                Room
                <svg viewBox="0 0 16 16" aria-hidden><path d="m3 6 5 5 5-5" /></svg>
              </button>
              <button type="button" aria-expanded={spriteOpen} aria-controls="picker-effects" onClick={() => setSpriteOpen(!spriteOpen)}>
                Sprite
                <svg viewBox="0 0 16 16" aria-hidden><path d="m3 6 5 5 5-5" /></svg>
              </button>
            </div>
            <button type="button" className="picker-page" aria-label="Previous rooms" onClick={() => page(-1)} disabled={!canGoBack}>
              <svg viewBox="0 0 16 16" aria-hidden><path d="M10 3 5 8l5 5" /></svg>
            </button>
            <button type="button" className="picker-page" aria-label="Next rooms" onClick={() => page(1)} disabled={!canGoForward}>
              <svg viewBox="0 0 16 16" aria-hidden><path d="m6 3 5 5-5 5" /></svg>
            </button>
            <button type="button" aria-label="Close" onClick={closePicker}>
              <svg viewBox="0 0 16 16" aria-hidden><path d="m4 4 8 8M12 4l-8 8" /></svg>
            </button>
          </div>
          <div ref={strip} id="picker-rooms" className="picker-rooms" role="group" aria-label="Room" hidden={!roomsOpen}>
            {ROOMS.map(({ id, label, thumbnail }) => (
              <button
                key={id}
                type="button"
                className="picker-choice"
                aria-pressed={roomTheme === id}
                data-testid={`room-theme-${id}`}
                onClick={() => onChangeRoomTheme(id)}
              >
                <img src={thumbnail} alt="" draggable={false} />
                {label}
                {roomTheme === id && <SelectedMark />}
              </button>
            ))}
          </div>
          <div className="picker-center-row" hidden={!spriteOpen}>
            <div id="picker-effects" className="picker-effects" role="group" aria-label="Sprite">
              {(Object.keys(CENTERPIECES) as Centerpiece[]).map((id) => (
                <button
                  key={id}
                  type="button"
                  className="picker-choice"
                  aria-pressed={centerpiece === id}
                  data-testid={`center-${id}`}
                  onClick={() => onChangeCenter(id)}
                >
                  <span className="picker-sprite"><Hearth centerpiece={id} preview /></span>
                  {CENTERPIECES[id].label}
                  {centerpiece === id && <SelectedMark />}
                </button>
              ))}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
