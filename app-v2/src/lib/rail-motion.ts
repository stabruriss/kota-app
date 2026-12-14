/** Motion of the rail cards: measure, change, then play every card from where it was. Nothing runs between changes. */

const SHIFT_MS = 252;
const EASE_OUT = 'cubic-bezier(.22,1,.36,1)';
const EASE_SETTLE = 'cubic-bezier(.2,1.2,.36,1)';

/** A card under the top one is drawn narrower: 6 px in on each side of the 275 px column per step. */
export const railPose = (shown: number) => 1 - shown * 0.0436;

const liftOf = (slot: HTMLElement) => slot.firstElementChild as HTMLElement;
const shownOf = (slot: HTMLElement) => Number(slot.dataset.shown);
const buried = (slot: HTMLElement) => slot.classList.contains('is-under');
/** Cards of one pile share their tens in `order` (position * 10 + rank, see RailCards.tsx). */
const pileOf = (slot: HTMLElement) => Math.floor(Number(slot.style.order) / 10);
/** The cut rail-cards.css puts on a buried card, and no cut at all. */
const EDGE_ONLY = 'inset(calc(100% - 36px) -16px -16px -16px)';
const WHOLE = 'inset(-16px -16px -16px -16px)';

/** Where each card was, whether it lay under another one, and how far it reached above its pile's top line. */
export type RailSnapshot = ReadonlyMap<string, { rect: DOMRect; buried: boolean; rise: number }>;

export interface RailPlayOptions {
  /** Cards kept above their neighbours while they travel. */
  front?: readonly string[];
  /** The card that slides out in front and tucks back in under its pile. */
  sink?: string;
  /** Cards that let the pointer through to what is below while they travel. */
  through?: string;
  /** Cards something else is moving. */
  skip?: readonly string[];
  duration?: number;
}

export class RailMotion {
  private live: Animation[] = [];
  private marked: HTMLElement[] = [];

  constructor(private readonly slots: () => HTMLElement[]) {}

  snapshot(): RailSnapshot {
    const rise = this.rise();
    return new Map(this.slots().map((slot) => {
      const rect = liftOf(slot).getBoundingClientRect();
      return [slot.dataset.card!, { rect, buried: buried(slot), rise: rise(slot, rect) }];
    }));
  }

  /** How far a card's top is above the top line of its pile, where the pile's top card starts. */
  private rise(): (slot: HTMLElement, rect: DOMRect) => number {
    const lines = new Map<number, number>();
    for (const slot of this.slots()) if (!buried(slot)) lines.set(pileOf(slot), slot.getBoundingClientRect().top);
    return (slot, rect) => Math.max(0, (lines.get(pileOf(slot)) ?? rect.top) - rect.top);
  }

  stop(): void {
    for (const animation of this.live) animation.cancel();
    this.live = [];
    for (const slot of this.marked) {
      slot.removeAttribute('data-moving');
      slot.removeAttribute('data-through');
      slot.removeAttribute('data-opening');
    }
    this.marked = [];
  }

  play(before: RailSnapshot, { front = [], sink, through, skip = [], duration = SHIFT_MS }: RailPlayOptions = {}): void {
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const rise = this.rise();
    for (const slot of this.slots()) {
      const id = slot.dataset.card!;
      const was = before.get(id);
      if (!was || skip.includes(id)) continue;
      const from = was.rect;
      const lift = liftOf(slot);
      // A card that goes under or comes out from under is cut, while it moves, only where it reaches above its pile's top line;
      // the rest of it is behind the card on top or in plain sight. Once it lands the stylesheet takes over.
      const goesUnder = buried(slot) && !was.buried;
      const comesUp = !buried(slot) && was.buried;
      const to = lift.getBoundingClientRect();
      const still = (['left', 'top', 'width', 'height'] as const).every((side) => Math.abs(to[side] - from[side]) < 0.5);
      if (still && id !== sink) continue;

      const shown = shownOf(slot);
      const pose = railPose(shown);
      // The card's own box before any transform. Every frame keeps the top edge where the eye expects it.
      const box = { width: to.width / pose, height: to.height / pose, centre: to.left + to.width / 2, bottom: to.bottom };
      const at = (rect: { left: number; top: number; width: number }) => {
        const scale = rect.width / box.width;
        return `translate(${rect.left + rect.width / 2 - box.centre}px,${rect.top + scale * box.height - box.bottom}px) scale(${scale})`;
      };
      const rest = `translate(0px,0px) scale(${pose})`;
      const seen = slot.classList.contains('is-deep') ? { visibility: 'visible' } : {};

      if (id === sink) {
        const startBottom = from.top + (from.width / box.width) * box.height;
        const scale = (from.width / box.width) * 0.955;
        const floor = slot.parentElement!.getBoundingClientRect().bottom - 2;
        const reach = Math.max(startBottom + Math.min(box.height * 0.5, 58), to.bottom + 22);
        const bottom = Math.max(to.bottom + 8, Math.min(reach, floor));
        const out = { width: box.width * scale, left: box.centre - (box.width * scale) / 2, top: bottom - scale * box.height };
        this.run(lift, [
          { transform: at(from), easing: 'cubic-bezier(.45,0,.75,.85)', ...seen },
          { transform: at(out), offset: 0.44, easing: 'cubic-bezier(.2,.7,.3,1)', ...seen },
          { transform: rest, ...seen },
        ], { duration });
        const under = 6 - shown;
        this.run(slot, [{ zIndex: 45, offset: 0 }, { zIndex: 45, offset: 0.44 }, { zIndex: under, offset: 0.44 }, { zIndex: under, offset: 1 }], { duration });
        this.run(lift, [{ clipPath: WHOLE, offset: 0 }, { clipPath: WHOLE, offset: 0.44 }, { clipPath: EDGE_ONLY, offset: 0.44 }, { clipPath: EDGE_ONLY, offset: 1 }], { duration });
        continue;
      }

      const inFront = front.includes(id);
      this.run(lift, [{ transform: at(from), ...seen }, { transform: rest, ...seen }], { duration, easing: inFront ? EASE_SETTLE : EASE_OUT });
      const reach = { from: was.rise, to: rise(slot, to) };
      if ((goesUnder || comesUp) && Math.max(reach.from, reach.to) > 0.5) {
        // Same easing as the move, so the cut follows the card: its visible top stays on the line. The cut is in the card's own
        // pixels, so it is divided by the scale of that moment.
        const scaleFrom = from.width / box.width;
        this.run(lift, [0, 0.25, 0.5, 0.75, 1].map((offset) => {
          const above = reach.from * (1 - offset) + reach.to * offset;
          return { clipPath: `inset(${(above / (scaleFrom + (pose - scaleFrom) * offset)).toFixed(2)}px -16px -16px -16px)`, offset };
        }), { duration, easing: inFront ? EASE_SETTLE : EASE_OUT });
        // Its knobs sit across the line it is cut at: they wait, still clickable, until it lands.
        if (comesUp) {
          slot.setAttribute('data-opening', '');
          this.marked.push(slot);
        }
      } else if (goesUnder) {
        this.run(lift, [{ clipPath: WHOLE }, { clipPath: WHOLE }], { duration });
      }
      if (inFront) {
        this.run(slot, [{ zIndex: 44 - shown }, { zIndex: 44 - shown }], { duration });
        slot.setAttribute('data-moving', '');
        if (id === through) slot.setAttribute('data-through', '');
        this.marked.push(slot);
      }
      // A card that just grew unrolls downward instead of popping.
      const grown = box.height - from.height / (from.width / box.width);
      if (shown === 0 && grown > 2) {
        this.run(lift.firstElementChild as HTMLElement,
          [{ clipPath: `inset(-14px -14px ${grown}px -14px)` }, { clipPath: 'inset(-14px -14px -14px -14px)' }], { duration, easing: EASE_OUT });
      }
    }
    const mine = this.live;
    void Promise.allSettled(mine.map((animation) => animation.finished)).then(() => {
      if (this.live === mine) this.stop();
    });
  }

  /** The card that received a pile acknowledges it once. */
  pulse(slot: HTMLElement): void {
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    liftOf(slot).animate([{ opacity: 0.95, transform: 'scale(1)' }, { opacity: 0, transform: 'scale(1.035,1.07)' }],
      { duration: 560, easing: 'ease-out', pseudoElement: '::after' });
  }

  private run(element: HTMLElement, frames: Keyframe[], options: KeyframeAnimationOptions): void {
    this.live.push(element.animate(frames, options));
  }
}
