import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RailMotion } from '../src/lib/rail-motion';

const WHOLE = 'inset(-16px -16px -16px -16px)';
const EDGE_ONLY = 'inset(calc(100% - 36px) -16px -16px -16px)';
const UNDER = 0.9564;
const rects = new Map<Element, DOMRect>();
const calls: [Element, Keyframe[], KeyframeAnimationOptions][] = [];
const rect = (top: number, height: number, width = 275) => ({ left: 1012, top, width, height, right: 1012 + width, bottom: top + height, x: 1012, y: top, toJSON: () => ({}) }) as DOMRect;

/** A card in the column: `order` is position * 10 + rank, as RailCards renders it. */
function card(id: string, order: number) {
  const slot = document.createElement('div');
  slot.dataset.card = id;
  slot.style.order = String(order);
  const lift = slot.appendChild(document.createElement('div'));
  lift.appendChild(document.createElement('div')).appendChild(document.createElement('section'));
  document.body.append(slot);
  return { slot, lift };
}
/** Lay a card out: on top of its pile at `top`, or under it with its lift where a buried card's lift would be. */
function place({ slot, lift }: ReturnType<typeof card>, under: boolean, top: number, height: number) {
  slot.className = `rail-slot ${under ? 'is-under' : 'is-top'}`;
  slot.dataset.shown = under ? '1' : '0';
  rects.set(lift, under ? rect(top, height * UNDER, 275 * UNDER) : rect(top, height));
  rects.set(slot, under ? rect(top + height * UNDER, 0) : rect(top, height));
}
const clipFrames = (el: Element) => calls.filter(([target, frames]) => target === el && frames.some((frame) => 'clipPath' in frame));
const insetTop = (frame: Keyframe) => Number(/^inset\(([\d.]+)px -16px -16px -16px\)$/.exec(String(frame.clipPath))![1]);

beforeEach(() => {
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) { return rects.get(this) ?? rect(0, 0); });
  Element.prototype.animate = vi.fn(function (this: Element, frames: Keyframe[], options: KeyframeAnimationOptions) {
    calls.push([this, frames, options]);
    return { cancel() {}, finished: Promise.resolve() } as unknown as Animation;
  });
});
afterEach(() => {
  document.body.replaceChildren();
  rects.clear();
  calls.length = 0;
  vi.restoreAllMocks();
  Reflect.deleteProperty(Element.prototype, 'animate');
});

describe('rail motion and the cut of buried cards', () => {
  it('keeps a flipped card whole until it passes behind its pile, then cuts it to its edge', () => {
    const violet = card('violet', 0), ember = card('ember', 1);
    const motion = new RailMotion(() => [violet.slot, ember.slot]);
    place(violet, false, 60, 150); place(ember, true, 70 + 150 - 95 * UNDER, 95);
    const before = motion.snapshot();
    violet.slot.style.order = '1'; ember.slot.style.order = '0';
    place(violet, true, 70 + 95 - 150 * UNDER, 150); place(ember, false, 60, 95);
    motion.play(before, { sink: 'violet', duration: 360 });
    expect(clipFrames(violet.lift).map(([, frames]) => frames)).toEqual([[
      { clipPath: WHOLE, offset: 0 }, { clipPath: WHOLE, offset: 0.44 }, { clipPath: EDGE_ONLY, offset: 0.44 }, { clipPath: EDGE_ONLY, offset: 1 },
    ]]);
    // Ember was entirely below the pile's top line: nothing of it is cut on the way up.
    expect(clipFrames(ember.lift)).toEqual([]);
  });

  it('opens a card taller than the one that covered it only above the pile line, with the easing of its move', () => {
    const ember = card('ember', 0), violet = card('violet', 1);
    const motion = new RailMotion(() => [ember.slot, violet.slot]);
    // Violet (150) under Ember (95): its top is 60 + 105 - 143.5 = 21.5, 38.5 px above the line.
    place(ember, false, 60, 95); place(violet, true, 60 + 95 + 10 - 150 * UNDER, 150);
    const before = motion.snapshot();
    expect(before.get('violet')!.rise).toBeCloseTo(38.46, 1);
    ember.slot.style.order = '10'; violet.slot.style.order = '0';
    place(violet, false, 60, 150); place(ember, false, 218, 95);
    motion.play(before, { front: ['ember'], through: 'ember', duration: 360 });
    const [[, frames, options]] = clipFrames(violet.lift);
    expect(frames.map((frame) => frame.offset)).toEqual([0, 0.25, 0.5, 0.75, 1]);
    // In the card's own pixels: 38.46 px seen at a scale of 0.9564 is 40.2 px of the card; at the end nothing is cut.
    expect(insetTop(frames[0])).toBeCloseTo(38.46 / UNDER, 1);
    expect(insetTop(frames[2])).toBeCloseTo(38.46 * 0.5 / ((UNDER + 1) / 2), 1);
    expect(insetTop(frames[4])).toBe(0);
    const move = calls.find(([target, all]) => target === violet.lift && 'transform' in all[0])!;
    expect(options).toMatchObject({ duration: 360, easing: move[2].easing });
    expect(clipFrames(ember.lift)).toEqual([]);
    // Its knobs would be cut by the line: they wait for the landing.
    expect(violet.slot.hasAttribute('data-opening')).toBe(true);
    expect(ember.slot.hasAttribute('data-opening')).toBe(false);
    motion.stop();
    expect(violet.slot.hasAttribute('data-opening')).toBe(false);
  });

  it('closes a card left taller than the one landing on it down to the pile line as it goes under', () => {
    const ember = card('ember', 10), violet = card('violet', 20);
    const motion = new RailMotion(() => [ember.slot, violet.slot]);
    place(violet, false, 200, 150); place(ember, false, 380, 95);
    const before = motion.snapshot();
    ember.slot.style.order = '10'; violet.slot.style.order = '11';
    // Ember lands at the pile line 200; Violet goes under, its top 200 + 105 - 143.5 = 161.5, 38.5 px above the line.
    place(ember, false, 200, 95); place(violet, true, 200 + 95 + 10 - 150 * UNDER, 150);
    motion.play(before, { front: ['ember'], duration: 288 });
    const [[, frames, options]] = clipFrames(violet.lift);
    expect(insetTop(frames[0])).toBe(0);
    expect(insetTop(frames[4])).toBeCloseTo(38.46 / UNDER, 1);
    expect(options.duration).toBe(288);
    expect(clipFrames(ember.lift)).toEqual([]);
  });

  it('keeps a card whole while it travels to its place under one at least as tall', () => {
    const bbs = card('bbs', 10), ember = card('ember', 20);
    const motion = new RailMotion(() => [bbs.slot, ember.slot]);
    place(ember, false, 200, 95); place(bbs, false, 300, 95);
    const before = motion.snapshot();
    bbs.slot.style.order = '10'; ember.slot.style.order = '11';
    place(bbs, false, 200, 95); place(ember, true, 200 + 95 + 10 - 95 * UNDER, 95);
    motion.play(before, { front: ['bbs'], duration: 288 });
    expect(clipFrames(ember.lift).map(([, frames]) => frames)).toEqual([[{ clipPath: WHOLE }, { clipPath: WHOLE }]]);
    expect(clipFrames(bbs.lift)).toEqual([]);
  });

  it('adds no cut to a card that comes up from under one at least as tall', () => {
    const bbs = card('bbs', 0), ember = card('ember', 1);
    const motion = new RailMotion(() => [bbs.slot, ember.slot]);
    place(bbs, false, 60, 97); place(ember, true, 60 + 97 + 10 - 97 * UNDER, 97);
    const before = motion.snapshot();
    expect(before.get('ember')!.rise).toBe(0);
    bbs.slot.style.order = '10'; ember.slot.style.order = '0';
    place(ember, false, 60, 97); place(bbs, false, 165, 97);
    motion.play(before, { front: ['bbs'], through: 'bbs', duration: 360 });
    expect(clipFrames(ember.lift)).toEqual([]);
    expect(clipFrames(bbs.lift)).toEqual([]);
    expect(ember.slot.hasAttribute('data-opening')).toBe(false);
  });

  it('leaves a card that was already buried to the stylesheet', () => {
    const violet = card('violet', 0), bbs = card('bbs', 1);
    const motion = new RailMotion(() => [violet.slot, bbs.slot]);
    place(violet, false, 60, 150); place(bbs, true, 120, 95);
    const before = motion.snapshot();
    place(violet, false, 160, 150); place(bbs, true, 220, 95);
    motion.play(before, {});
    expect(clipFrames(bbs.lift)).toEqual([]);
    expect(calls.some(([el]) => el === bbs.lift)).toBe(true);
  });
});
