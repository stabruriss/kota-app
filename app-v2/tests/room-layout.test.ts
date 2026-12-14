import { runInNewContext } from 'node:vm';
import { expect, it } from 'vitest';
import source from '../tools/room-calibrator/layout.js?raw';
import { MAX_AGENT_SLOTS } from '../src/lib/agent-slots';
import {
  cameraFromTrack, cameraSetting, computeRoomLayout, DEFAULT_ROOM_VIEW, getRoom, panOffset, ROOMS,
} from '../src/lib/room-layout';

// Run the actual standalone calibrator, without installing its globals on the app window.
const reference = runInNewContext(source + '\nRoomCalibratorLayout');
const viewports: [number, number][] = reference.PRESET_VIEWPORTS.map(
  ({ width, height }: { width: number; height: number }) => [width, height],
);
viewports.push([700, 420], [1000, 480], [1500, 420], [500, 380]);

it('keeps the catalog complete and resets retired themes to the classic room', () => {
  expect(ROOMS).toHaveLength(12);
  expect(getRoom('study').id).toBe('classic');
  expect(getRoom(null).id).toBe('classic');
  for (const room of ROOMS) {
    expect(room.image).toBeTruthy();
    expect(room.thumbnail).toBeTruthy();
    expect(room.thumbnail).not.toBe(room.image);
    expect(room.data.seats).toHaveLength(MAX_AGENT_SLOTS);
  }
});

it('matches calibrated artwork, seat order and animation bounds through cover and scale limits', () => {
  for (const { id, data } of ROOMS) {
    for (const [width, height] of viewports) {
      const label = `${id} at ${width}×${height}`;
      const plan = reference.computePlanALayout(data, width, height);
      const actual = computeRoomLayout(data, width, height);
      const view = cameraSetting(actual.camera, 0);
      expect(view.zoom, label).toBe(1);
      expect(view.seatTransform, label).toBe(`scale(${plan.cardScale})`);
      expect(view.shiftX, label).toBeCloseTo(0, 8);
      expect(view.shiftY, label).toBeCloseTo(0, 8);
      expect(actual.image, label).toEqual({
        left: plan.x, top: plan.y, width: plan.width, height: plan.height,
      });
      expect(actual.slot.left, label).toBeCloseTo(plan.centerSlotBox.left, 8);
      expect(actual.slot.top, label).toBeCloseTo(plan.centerSlotBox.top, 8);
      expect(actual.slot.transform, label).toBe(`scale(${plan.artScale})`);
      const depths = [...plan.seats, plan.center].map(([, y]) => y).sort((a, b) => a - b);
      expect(actual.slot.zIndex, label).toBe(depths.indexOf(plan.center[1]));
      actual.seats.forEach((seat, index) => {
        const box = plan.cardBoxes[index];
        expect(seat.left, label).toBeCloseTo(box.left, 8);
        expect(seat.top, label).toBeCloseTo(box.top, 8);
        expect(seat.zIndex, label).toBe(depths.indexOf(box.sy));
      });
    }
  }
});

it('fits the whole image at the far end, regardless of the minimum card size', () => {
  for (const { data } of ROOMS) {
    for (const [w, h] of viewports) {
      const { camera, scale, image } = computeRoomLayout(data, w, h);
      const { zoom, cardScale, bounds, gapX, gapY } = cameraSetting(camera, -200);
      expect(zoom).toBeCloseTo(Math.min(w / image.width, h / image.height), 8);
      expect(cardScale).toBeCloseTo(Math.max(0.48, scale * zoom), 8);
      expect(image.width * zoom + 2 * gapX).toBeCloseTo(w, 8);
      expect(image.height * zoom + 2 * gapY).toBeCloseTo(h, 8);
      expect(bounds).toEqual({ left: 0, right: 0, up: 0, down: 0 });
    }
  }
});

it('stops zooming in at the first card edge without worsening existing cuts', () => {
  for (const { data } of ROOMS) {
    for (const [w, h] of viewports) {
      const { camera } = computeRoomLayout(data, w, h);
      const { x, y } = camera;
      const { zoom } = cameraSetting(camera, 100);
      const plan = reference.computePlanALayout(data, w, h);
      const margins = plan.cardBoxes.flatMap((box: DOMRect) => [
        x + (box.left - x) * zoom - Math.min(0, box.left),
        Math.max(w, box.right) - x - (box.right - x) * zoom,
        y + (box.top - y) * zoom - Math.min(0, box.top),
        Math.max(h, box.bottom) - y - (box.bottom - y) * zoom,
      ]);
      expect(Math.min(...margins)).toBeCloseTo(0, 8);
    }
  }
});

it('round-trips camera positions through the track, merging coincident zoom stops', () => {
  const room = getRoom('classic').data;
  for (const [w, h] of [[500, 380], [1076, 862], [1564, 660], [2500, 1300]]) {
    const { camera, scale } = computeRoomLayout(room, w, h);
    const { value, mark, zoom } = cameraSetting(camera, DEFAULT_ROOM_VIEW.camera);
    expect(value).toBe(mark);
    expect(zoom).toBeCloseTo(Math.max(camera.far, 0.48 / scale), 8);
    for (const position of [-200, -173, -101, -100, -99, -35, 0, 35, 100]) {
      const track = cameraSetting(camera, position).value;
      const saved = cameraFromTrack(track, mark);
      expect(saved).toBe(track === -100 ? -200 : track === 0 ? 0 : position);
    }
  }
});

it('centers each exposed axis and lets the other pan only within the art', () => {
  for (const { data } of ROOMS) {
    for (const [w, h] of [[500, 380], [700, 660], [1076, 862], [1564, 660], [3440, 1440]]) {
      const { camera, image } = computeRoomLayout(data, w, h);
      for (const position of [-200, -199, -150, -100, -50, 0, 100]) {
        const { zoom, shiftX, shiftY, bounds } = cameraSetting(camera, position);
        const corner = (p: number) => panOffset({ camera: position, card: 20, panX: p, panY: p }, bounds);
        const left = camera.x + (image.left - camera.x) * zoom + shiftX;
        const top = camera.y + (image.top - camera.y) * zoom + shiftY;
        const edgeX = Math.max(-1, (w - image.width * zoom) / 2);
        const edgeY = Math.max(-1, (h - image.height * zoom) / 2);
        expect(left + corner(100).x).toBeCloseTo(edgeX, 8);
        expect(top + corner(100).y).toBeCloseTo(edgeY, 8);
        expect(left + image.width * zoom + corner(-100).x).toBeCloseTo(w - edgeX, 8);
        expect(top + image.height * zoom + corner(-100).y).toBeCloseTo(h - edgeY, 8);
      }
    }
  }
});
