import { useCallback, useEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type RefObject } from 'react';

/** Open and close rules shared by the composer's fans. Losing focus never closes one: WebKit gives a pressed button no focus. */
export function useFanTrigger(disabled: boolean) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const close = useCallback((restore = false) => { setAnchor(null); if (restore) trigger.current?.focus(); }, []);
  const open = () => { if (disabled || !trigger.current) return; setAnchor(trigger.current.getBoundingClientRect()); };
  useEffect(() => { if (disabled) close(); }, [disabled, close]);
  useEffect(() => {
    if (!anchor) return;
    const dismiss = () => close();
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') { event.preventDefault(); event.stopImmediatePropagation(); close(true); }
    };
    window.addEventListener('keydown', escape, true);
    window.addEventListener('resize', dismiss);
    return () => { window.removeEventListener('keydown', escape, true); window.removeEventListener('resize', dismiss); };
  }, [anchor, close]);
  return { trigger, anchor, open, close };
}

/** Geometry, first focus, outside press and arrow keys of one open fan. `first` selects the item focused on open.
 *  A trigger left of `rightBefore` (or of mid-window) opens its fan to the right. */
export function useFanMenu({ anchor, count, trigger, onClose, first = 'button', rightBefore = 360 }: {
  anchor: DOMRect; count: number; trigger: RefObject<HTMLButtonElement>; onClose: () => void; first?: string; rightBefore?: number;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const right = anchor.left < Math.min(rightBefore, innerWidth / 2);
  const left = right ? Math.max(12, anchor.left - 8) : Math.max(12, anchor.right - Math.min(440, anchor.right - 12) + 42);
  const width = Math.min(440, innerWidth - left - 12), bottom = Math.max(10, innerHeight - anchor.top - 4);
  const step = Math.min(56, Math.max(28, (anchor.top - 24) / count));
  useEffect(() => { menu.current?.querySelector<HTMLButtonElement>(first)?.focus(); }, []);
  useEffect(() => {
    const outside = (event: PointerEvent) => { if (!menu.current?.contains(event.target as Node) && !trigger.current?.contains(event.target as Node)) onClose(); };
    document.addEventListener('pointerdown', outside);
    return () => document.removeEventListener('pointerdown', outside);
  }, [onClose, trigger]);
  return {
    menu, width,
    className: `composer-route-fan${right ? ' opens-right' : ''}`,
    style: { left, bottom, width, height: count * step + 20, '--fan-text-width': `${width - 70}px` } as CSSProperties,
    place: (index: number) => {
      const t = (count - 1 - index) / Math.max(1, count - 1);
      return { bottom: 12 + (count - 1 - index) * step, [right ? 'left' : 'right']: 8 + Math.round((1 - t) * 16), '--fan-angle': `${(right ? -1 : 1) * t * 8}deg` } as CSSProperties;
    },
    onKeyDown: (event: ReactKeyboardEvent) => {
      if (event.key === 'Tab') { onClose(); return; }
      if (!['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) return;
      event.preventDefault();
      const buttons = [...menu.current!.querySelectorAll<HTMLButtonElement>('button')], at = buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1 : (at + (event.key === 'ArrowDown' ? 1 : -1) + buttons.length) % buttons.length;
      buttons[next]?.focus();
    },
  };
}
