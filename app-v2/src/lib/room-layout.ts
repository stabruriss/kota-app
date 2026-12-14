// Keep the projection in sync with tools/room-calibrator/layout.js.
// Calibration coordinates are fractions of the original image, including its bleed.
export interface RoomCalibration {
  width: number;
  height: number;
  unitsPerPixel: number;
  centerInScene: number[];
  center: number[];
  seats: number[][];
  cardBlackPercent: number;
}

const ROOM_NAMES = {
  classic: 'Classic Tavern',
  garden: 'Orangery',
  alchemy: 'Alchemy Study',
  izakaya: 'Rainy Izakaya',
  maple: 'Maple Garden',
  siheyuan: 'Siheyuan',
  cyberpunk: 'Neon Alley',
  'otaku-room': 'Otaku Room',
  'minimal-mono': 'Monochrome',
  'rainy-city-nest': 'Rainy Nook',
  'undersea-future': 'Atlantis',
  'snow-cabin': 'Snow Cabin',
};

export type RoomTheme = keyof typeof ROOM_NAMES;

// Import URL strings only. A full-size image is requested when it becomes the stage backdrop.
const calibrations = import.meta.glob<RoomCalibration>('../assets/tavern/rooms/*/room.json', {
  eager: true, import: 'default',
});
const images = import.meta.glob<string>('../assets/tavern/rooms/*/*.webp', {
  eager: true, import: 'default', query: '?url',
});

export const ROOMS = (Object.keys(ROOM_NAMES) as RoomTheme[]).map((id) => {
  const path = `../assets/tavern/rooms/${id}`;
  return {
    id,
    label: ROOM_NAMES[id],
    image: images[`${path}/room.webp`],
    thumbnail: images[`${path}/thumbnail.webp`],
    data: calibrations[`${path}/room.json`],
  };
});

export function getRoom(id: string | null) {
  return ROOMS.find(room => room.id === id) ?? ROOMS[0];
}

export const DEFAULT_ROOM_VIEW = { camera: -100, card: 20, panX: 0, panY: 0 };
export type RoomView = typeof DEFAULT_ROOM_VIEW;

const SCENE_WIDTH = 1120;
const SCENE_HEIGHT = 660;
const MIN_SCALE = 0.48;
const CARD_WIDTH = 144;
const CARD_HEIGHT = 208;
const CARD_LIFT = 18;
const SLOT_SIZE = 128;

export function computeRoomLayout(room: RoomCalibration, w: number, h: number) {
  const fit = Math.min((w - 40) / SCENE_WIDTH, h / SCENE_HEIGHT * 1.25);
  const scale = +Math.max(MIN_SCALE, Math.min(0.95, fit)).toFixed(3);
  const [u, v] = room.center;
  const x = w / 2 + (room.centerInScene[0] - SCENE_WIDTH / 2) * scale;
  const y = h / 2 - 72 + (room.centerInScene[1] - SCENE_HEIGHT / 2) * scale;

  // Grow the artwork around the animation anchor until all four edges have 1px of bleed.
  // Card size follows the clamped scene scale even when the art has to grow further.
  const cover = Math.max(
    (x + 1) / (room.width * u),
    (w - x + 1) / (room.width * (1 - u)),
    (y + 1) / (room.height * v),
    (h - y + 1) / (room.height * (1 - v)),
  );
  const k = Math.max(room.unitsPerPixel * scale, cover);
  const width = room.width * k;
  const height = room.height * k;
  const left = x - width * u;
  const top = y - height * v;
  const artScale = k / room.unitsPerPixel;
  // Depth changes painting order only. Slot indices continue to drive drag, ribbon and shortcuts.
  const depths = [v, ...room.seats.map(point => point[1])].sort((a, b) => a - b);
  const foot = CARD_HEIGHT + CARD_LIFT;
  const seats = room.seats.map(([sx, sy]) => ({
    left: left + sx * width - CARD_WIDTH / 2 * scale,
    top: top + sy * height - foot * scale,
    '--seat-point-y': `${foot}px`,
    zIndex: depths.indexOf(sy),
  }));
  // Fit the entire picture at the far end. Only zooming in is limited by
  // cards. Before the first measurement there is no viewport to fit.
  const far = w && h ? Math.min(w / width, h / height) : 1;
  const defaultZoom = Math.max(far, MIN_SCALE / scale);
  const mark = defaultZoom === far ? -100 : (defaultZoom - 1) * 100 / (1 - far);
  let near = Infinity;
  function limit(clearance: number, slope: number) {
    if (slope < 0) near = Math.min(near, 1 - Math.max(0, clearance) / slope);
  }
  for (const seat of seats) {
    const right = seat.left + CARD_WIDTH * scale;
    const bottom = seat.top + CARD_HEIGHT * scale;
    limit(seat.left, seat.left - x);
    limit(w - right, x - right);
    limit(seat.top, seat.top - y);
    limit(h - bottom, y - bottom);
  }

  const image = { left, top, width, height };
  return {
    scale,
    camera: { x, y, far, near, mark, scale, w, h, image },
    image,
    seats,
    slot: {
      left: x - SLOT_SIZE / 2 * artScale,
      top: y - SLOT_SIZE * artScale,
      transform: `scale(${artScale})`,
      zIndex: depths.indexOf(v),
    },
  };
}

export type RoomCamera = ReturnType<typeof computeRoomLayout>['camera'];

// Saved positions use -200 for the panorama, -100 for the default and 0 for 1×.
// The track is linear in zoom on each side of 1×, so coincident stops take no space.
function cameraToTrack(position: number, mark: number) {
  if (position >= 0) return position;
  if (position >= -100) return -position / 100 * mark;
  return -100 + (position + 200) / 100 * (mark + 100);
}

export function cameraFromTrack(value: number, mark: number) {
  if (value === -100) return -200;
  if (value >= 0) return Math.round(value);
  return Math.round(value < mark
    ? -200 + (value + 100) / (mark + 100) * 100
    : -100 * value / mark);
}

// Center the axis with spare space. On the cropped axis keep the original
// anchor as long as possible, then allow panning up to the 1px bleed.
function projectAxis(view: number, extent: number, origin: number) {
  const extra = extent - view;
  const gap = Math.max(0, -extra / 2);
  const travel = Math.max(0, extra / 2 - 1);
  const center = -extra / 2;
  const start = Math.max(center - travel, Math.min(center + travel, origin));
  return {
    gap,
    shift: start - origin,
    before: start - (center - travel),
    after: center + travel - start,
  };
}

export function cameraSetting({ far, near, x, y, w, h, image, scale, mark }: RoomCamera, position: number) {
  const min = far < 1 ? -100 : 0;
  const max = near > 1 ? 100 : 0;
  const value = Math.max(min, Math.min(max, cameraToTrack(position, mark)));
  const zoom = 1 + value / 100 * (value < 0 ? 1 - far : near - 1);
  const horizontal = projectAxis(w, image.width * zoom, x + (image.left - x) * zoom);
  const vertical = projectAxis(h, image.height * zoom, y + (image.top - y) * zoom);

  // Below the card floor compensate around the foot, including the empty
  // button and light. The image, seat anchors and Sprite still zoom together.
  const localScale = Math.max(scale, MIN_SCALE / zoom);
  const delta = scale - localScale;
  const shift = delta ? `translate(${delta * CARD_WIDTH / 2}px, ${delta * (CARD_HEIGHT + CARD_LIFT)}px) ` : '';
  return {
    min, max, value, zoom, mark,
    cardScale: localScale * zoom,
    seatTransform: `${shift}scale(${localScale})`,
    shiftX: horizontal.shift, shiftY: vertical.shift,
    gapX: horizontal.gap, gapY: vertical.gap,
    bounds: { left: horizontal.before, right: horizontal.after, up: vertical.before, down: vertical.after },
  };
}

type PanBounds = ReturnType<typeof cameraSetting>['bounds'];
export type PanDirection = keyof PanBounds;

// Each half-axis has its own range. Persist the fraction so resizing or
// switching rooms never overwrites a temporarily unavailable direction.
export function panOffset({ panX, panY }: RoomView, bounds: PanBounds) {
  return {
    x: panX / 100 * (panX < 0 ? bounds.left : bounds.right),
    y: panY / 100 * (panY < 0 ? bounds.up : bounds.down),
  };
}

export function moveRoom(view: RoomView, bounds: PanBounds, direction: PanDirection) {
  const { x, y } = panOffset(view, bounds);
  function percent(px: number, before: number, after: number) {
    const next = Math.max(-before, Math.min(after, px));
    return Math.abs(next) < 1e-6 ? 0 : next / (next < 0 ? before : after) * 100;
  }
  const step = 8;
  if (direction === 'left' || direction === 'right') {
    return { ...view, panX: percent(x + (direction === 'left' ? -step : step), bounds.left, bounds.right) };
  }
  return { ...view, panY: percent(y + (direction === 'up' ? -step : step), bounds.up, bounds.down) };
}
