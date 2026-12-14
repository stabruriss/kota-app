'use strict';

// Placeholder seat card dimensions in 1120x660 scene units.
// Update these two constants when the final card size is decided.
const CARD_WIDTH = 144;
const CARD_HEIGHT = 208;

// Vertical lift from a seat drop point to the bottom edge of its card (scene units),
// and the square size of the room animation slot (scene units).
const CARD_LIFT = 18;
const CENTER_SLOT_SIZE = 128;

// Product Stage / RtSceneFit constants (app-v2/src/chrome/Stage.tsx & canvas.css).
const SCENE_WIDTH = 1120;
const SCENE_HEIGHT = 660;
const SCENE_SHIFT_Y = -72;
const SCALE_MIN = 0.48;
const SCALE_MAX = 0.95;
const DRAG_DROP_RADIUS = 95;
const BLEED_PX = 1;
const SEAT_COUNT = 8;

// Safe drop-point bounds in 1120x660 scene units so 144x208 cards (lifted 18)
// stay completely visible down to 420px stage height.
const SAFE_ZONE = {
  minX: 72,
  maxX: 1048,
  minY: 383,
  maxY: 702,
};

const PRESET_VIEWPORTS = [
  { label: '600×1000', width: 600, height: 1000, note: '高窗' },
  { label: '660×852', width: 660, height: 852, note: '高窗' },
  { label: '700×800', width: 700, height: 800, note: '窄高窗' },
  { label: '700×1000', width: 700, height: 1000, note: '高窗' },
  { label: '700×1200', width: 700, height: 1200, note: '高窗' },
  { label: '740×1162', width: 740, height: 1162, note: '高窗' },
  { label: '900×1400', width: 900, height: 1400, note: '高窗' },
  { label: '1000×420', width: 1000, height: 420, note: '最矮窗' },
  { label: '1000×560', width: 1000, height: 560, note: '矮窗' },
  { label: '1076×862', width: 1076, height: 862, note: '常用窗' },
  { label: '1700×1000', width: 1700, height: 1000, note: '宽屏' },
  { label: '2500×1300', width: 2500, height: 1300, note: '大屏' },
  { label: '3840×1600', width: 3840, height: 1600, note: '超宽屏' },
];

// Reference classic seat layout (in 1120x660 scene units, card bottom-center + lift)
// used only as an optional proportion guide while sizing a new room image.
const GUIDE_SEAT_POINTS = [
  [108, 519],
  [288, 406],
  [573, 406],
  [858, 406],
  [1012, 519],
  [918, 634],
  [573, 669],
  [228, 634],
];

const EDGE_LABELS = {
  left: '左',
  right: '右',
  top: '上',
  bottom: '下',
};

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function clampScale(value) {
  return clamp(value, SCALE_MIN, SCALE_MAX);
}

function clampUV(value) {
  return clamp(value, 0.001, 0.999);
}

function roundTo(value, digits) {
  const factor = Math.pow(10, digits);
  return Math.round(value * factor) / factor;
}

// Product RtSceneFit scale formula (Stage.tsx:243-269).
function computeSceneScale(stageWidth, stageHeight) {
  const raw = Math.min(
    (stageWidth - 40) / SCENE_WIDTH,
    (stageHeight / SCENE_HEIGHT) * 1.25,
  );
  return +clampScale(raw).toFixed(3);
}

// Derive top-left image origin in 1120x660 scene units from (centerInScene, center, unitsPerPixel).
function imageOriginFromCenterInScene(room) {
  const u = room.center ? room.center[0] : 0.5;
  const v = room.center ? room.center[1] : 0.5;
  const sceneImgW = room.width * room.unitsPerPixel;
  const sceneImgH = room.height * room.unitsPerPixel;
  return [
    room.centerInScene[0] - u * sceneImgW,
    room.centerInScene[1] - v * sceneImgH,
  ];
}

// Derive centerInScene in 1120x660 scene units from image top-left origin and center UV.
function centerInSceneFromImageOrigin(imageX, imageY, width, height, unitsPerPixel, center) {
  const u = center ? center[0] : 0.5;
  const v = center ? center[1] : 0.5;
  return [
    imageX + u * width * unitsPerPixel,
    imageY + v * height * unitsPerPixel,
  ];
}

// Check which placed seat drop points fall outside SAFE_ZONE in calibrated 1120x660 scene units.
function computeSafeZoneOutOfBounds(room) {
  const [originX, originY] = imageOriginFromCenterInScene(room);
  const sceneImgW = room.width * room.unitsPerPixel;
  const sceneImgH = room.height * room.unitsPerPixel;
  const eps = 1e-4;
  const out = [];

  for (let i = 0; i < SEAT_COUNT; i++) {
    const pt = Array.isArray(room.seats) ? room.seats[i] : null;
    if (!pt || !Number.isFinite(pt[0]) || !Number.isFinite(pt[1])) continue;
    const sx = originX + pt[0] * sceneImgW;
    const sy = originY + pt[1] * sceneImgH;
    const sides = [];
    if (sx < SAFE_ZONE.minX - eps) sides.push('左 ' + (SAFE_ZONE.minX - sx).toFixed(1));
    if (sx > SAFE_ZONE.maxX + eps) sides.push('右 ' + (sx - SAFE_ZONE.maxX).toFixed(1));
    if (sy < SAFE_ZONE.minY - eps) sides.push('上 ' + (SAFE_ZONE.minY - sy).toFixed(1));
    if (sy > SAFE_ZONE.maxY + eps) sides.push('下 ' + (sy - SAFE_ZONE.maxY).toFixed(1));
    if (sides.length > 0) {
      out.push({ index: i, sceneX: sx, sceneY: sy, sides });
    }
  }
  return out;
}

// Plan A ("摆法甲"): cards keep product scene scale s; room image and all 9 points
// share the scene layer, boosting image scale around (center -> centerInScene) whenever needed
// so the image always covers the stage with 1px bleed on all four sides.
function computePlanALayout(room, stageWidth, stageHeight) {
  const w = Math.max(1, Number(stageWidth) || 1076);
  const h = Math.max(1, Number(stageHeight) || 862);
  const s = computeSceneScale(w, h);

  const centerUV = room.center || [0.5, 0.5];
  const u = clampUV(centerUV[0]);
  const v = clampUV(centerUV[1]);

  const ax = w / 2 + (room.centerInScene[0] - SCENE_WIDTH / 2) * s;
  const ay = h / 2 + SCENE_SHIFT_Y + (room.centerInScene[1] - SCENE_HEIGHT / 2) * s;

  const baseK = room.unitsPerPixel * s;
  const k = Math.max(
    baseK,
    (ax + BLEED_PX) / (room.width * u),
    (w - ax + BLEED_PX) / (room.width * (1 - u)),
    (ay + BLEED_PX) / (room.height * v),
    (h - ay + BLEED_PX) / (room.height * (1 - v)),
  );

  const width = room.width * k;
  const height = room.height * k;
  const x = ax - u * width;
  const y = ay - v * height;

  const cardScale = s;
  const artScale = k / room.unitsPerPixel;
  const cardWidth = CARD_WIDTH * cardScale;
  const cardHeight = CARD_HEIGHT * cardScale;
  const lift = CARD_LIFT * cardScale;
  const centerSize = CENTER_SLOT_SIZE * artScale;

  const toStage = (uv) => [x + uv[0] * width, y + uv[1] * height];
  const center = toStage([u, v]);

  const seats = [];
  const cardBoxes = [];
  const cardMargins = [];

  for (let i = 0; i < SEAT_COUNT; i++) {
    const pt = Array.isArray(room.seats) ? room.seats[i] : null;
    if (!pt || !Number.isFinite(pt[0]) || !Number.isFinite(pt[1])) {
      seats.push(null);
      cardBoxes.push(null);
      cardMargins.push(null);
      continue;
    }
    const [sx, sy] = toStage(pt);
    seats.push([sx, sy]);
    const left = sx - cardWidth / 2;
    const right = sx + cardWidth / 2;
    const bottom = sy - lift;
    const top = bottom - cardHeight;
    cardBoxes.push({
      index: i,
      left,
      right,
      top,
      bottom,
      cx: sx,
      cy: (top + bottom) / 2,
      sx,
      sy,
    });
    cardMargins.push(Math.min(left, w - right, top, h - bottom));
  }

  const overlaps = [];
  for (let i = 0; i < cardBoxes.length; i++) {
    const a = cardBoxes[i];
    if (!a) continue;
    for (let j = i + 1; j < cardBoxes.length; j++) {
      const b = cardBoxes[j];
      if (!b) continue;
      const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
      const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
      if (ox > 0 && oy > 0) {
        overlaps.push({ a: i, b: j, ox, oy });
      }
    }
  }

  // Check whether any seat card overlaps the 128x128 animation slot (bottom-center at center).
  const centerSlotBox = {
    left: center[0] - centerSize / 2,
    right: center[0] + centerSize / 2,
    top: center[1] - centerSize,
    bottom: center[1],
  };
  const centerOverlaps = [];
  for (let i = 0; i < cardBoxes.length; i++) {
    const a = cardBoxes[i];
    if (!a) continue;
    const ox = Math.min(a.right, centerSlotBox.right) - Math.max(a.left, centerSlotBox.left);
    const oy = Math.min(a.bottom, centerSlotBox.bottom) - Math.max(a.top, centerSlotBox.top);
    if (ox > 0 && oy > 0) {
      centerOverlaps.push({ index: i, ox, oy });
    }
  }

  const safeZoneOut = computeSafeZoneOutOfBounds(room);

  let minSeatDistance = null;
  let minSeatPair = null;
  for (let i = 0; i < cardBoxes.length; i++) {
    const a = cardBoxes[i];
    if (!a) continue;
    for (let j = i + 1; j < cardBoxes.length; j++) {
      const b = cardBoxes[j];
      if (!b) continue;
      const dist = Math.hypot(a.cx - b.cx, a.cy - b.cy);
      if (minSeatDistance === null || dist < minSeatDistance) {
        minSeatDistance = dist;
        minSeatPair = [i, j];
      }
    }
  }

  const edges = {
    left: -x,
    right: x + width - w,
    top: -y,
    bottom: y + height - h,
  };
  const minEdgeMargin = Math.min(edges.left, edges.right, edges.top, edges.bottom);
  const tightestEdges = Object.keys(edges).filter(
    (side) => Math.abs(edges[side] - minEdgeMargin) <= 0.05,
  );

  const validMargins = cardMargins.filter((m) => m !== null);
  const intactCardCount = validMargins.filter((m) => m >= 0).length;
  const minCardMargin = validMargins.length ? Math.min(...validMargins) : null;

  const mapWidth = width / s;
  const mapHeight = height / s;
  const map = {
    left: room.centerInScene[0] - u * mapWidth,
    top: room.centerInScene[1] - v * mapHeight,
    width: mapWidth,
    height: mapHeight,
  };

  return {
    stageWidth: w,
    stageHeight: h,
    scale: s,
    k,
    boosted: k > baseK + 1e-9,
    artScale,
    cardScale,
    cardWidth,
    cardHeight,
    lift,
    centerSize,
    x,
    y,
    width,
    height,
    map,
    center,
    centerFallback: !room.center,
    seats,
    cardBoxes,
    cardMargins,
    placedCardCount: validMargins.length,
    intactCardCount,
    minCardMargin,
    overlaps,
    centerSlotBox,
    centerOverlaps,
    safeZoneOut,
    minSeatDistance,
    minSeatPair,
    edges,
    minEdgeMargin,
    tightestEdges,
  };
}

function buildExportObject(room) {
  if (!room.width || !room.height) {
    throw new Error('请先载入房间图。');
  }
  if (!room.center) {
    throw new Error('尚未标定动画落点。');
  }
  const missingSeats = [];
  for (let i = 0; i < SEAT_COUNT; i++) {
    if (!room.seats[i]) missingSeats.push(i + 1);
  }
  if (missingSeats.length > 0) {
    throw new Error('仍有未标定的座位：#' + missingSeats.join(', #'));
  }

  return {
    width: Math.round(room.width),
    height: Math.round(room.height),
    unitsPerPixel: roundTo(room.unitsPerPixel, 4),
    centerInScene: [roundTo(room.centerInScene[0], 2), roundTo(room.centerInScene[1], 2)],
    center: [roundTo(room.center[0], 6), roundTo(room.center[1], 6)],
    seats: room.seats.map(([u, v]) => [roundTo(u, 6), roundTo(v, 6)]),
    cardBlackPercent: Math.round(clamp(room.cardBlackPercent, 0, 100)),
  };
}

function parseRoomJson(rawText) {
  let data;
  try {
    data = JSON.parse(rawText);
  } catch (err) {
    throw new Error('JSON 解析失败：' + (err && err.message ? err.message : String(err)));
  }
  if (!data || typeof data !== 'object' || Array.isArray(data)) {
    throw new Error('数据根必须是 JSON 对象。');
  }

  const width = Number(data.width);
  const height = Number(data.height);
  const unitsPerPixel = Number(data.unitsPerPixel);
  if (!Number.isFinite(width) || width <= 0 || !Number.isFinite(height) || height <= 0) {
    throw new Error('width 和 height 必须是大于 0 的数字。');
  }
  if (!Number.isFinite(unitsPerPixel) || unitsPerPixel <= 0) {
    throw new Error('unitsPerPixel 必须是大于 0 的数字。');
  }
  if (
    !Array.isArray(data.centerInScene) ||
    data.centerInScene.length !== 2 ||
    !Number.isFinite(Number(data.centerInScene[0])) ||
    !Number.isFinite(Number(data.centerInScene[1]))
  ) {
    throw new Error('centerInScene 必须是包含两个数字的数组 [x, y]。');
  }
  if (
    !Array.isArray(data.center) ||
    data.center.length !== 2 ||
    !Number.isFinite(Number(data.center[0])) ||
    !Number.isFinite(Number(data.center[1]))
  ) {
    throw new Error('center 必须是包含两个归一化坐标的数组 [u, v]。');
  }
  const cu = Number(data.center[0]);
  const cv = Number(data.center[1]);
  if (cu <= 0 || cu >= 1 || cv <= 0 || cv >= 1) {
    throw new Error('center 坐标必须在 (0, 1) 范围内。');
  }
  if (!Array.isArray(data.seats) || data.seats.length !== SEAT_COUNT) {
    throw new Error('seats 必须是长度为 8 的数组。');
  }
  const seats = data.seats.map((pt, idx) => {
    if (
      !Array.isArray(pt) ||
      pt.length !== 2 ||
      !Number.isFinite(Number(pt[0])) ||
      !Number.isFinite(Number(pt[1]))
    ) {
      throw new Error('seats[' + idx + '] 必须是 [u, v] 数字数组。');
    }
    const u = Number(pt[0]);
    const v = Number(pt[1]);
    if (u < 0 || u > 1 || v < 0 || v > 1) {
      throw new Error('seats[' + idx + '] 坐标必须在 [0, 1] 范围内。');
    }
    return [u, v];
  });

  const blackRaw = data.cardBlackPercent === undefined ? 40 : Number(data.cardBlackPercent);
  if (!Number.isFinite(blackRaw) || blackRaw < 0 || blackRaw > 100) {
    throw new Error('cardBlackPercent 必须在 0 到 100 之间。');
  }

  return {
    width: Math.round(width),
    height: Math.round(height),
    unitsPerPixel,
    centerInScene: [Number(data.centerInScene[0]), Number(data.centerInScene[1])],
    center: [cu, cv],
    seats,
    cardBlackPercent: Math.round(blackRaw),
  };
}

function formatEdgeList(tightestEdges) {
  return tightestEdges.map((s) => EDGE_LABELS[s] || s).join(' / ');
}

const RoomCalibratorLayout = {
  CARD_WIDTH,
  CARD_HEIGHT,
  CARD_LIFT,
  CENTER_SLOT_SIZE,
  SCENE_WIDTH,
  SCENE_HEIGHT,
  SCENE_SHIFT_Y,
  SCALE_MIN,
  SCALE_MAX,
  DRAG_DROP_RADIUS,
  BLEED_PX,
  SEAT_COUNT,
  SAFE_ZONE,
  PRESET_VIEWPORTS,
  GUIDE_SEAT_POINTS,
  EDGE_LABELS,
  clamp,
  clampScale,
  clampUV,
  roundTo,
  computeSceneScale,
  imageOriginFromCenterInScene,
  centerInSceneFromImageOrigin,
  computeSafeZoneOutOfBounds,
  computePlanALayout,
  buildExportObject,
  parseRoomJson,
  formatEdgeList,
};

if (typeof window !== 'undefined') {
  window.RoomCalibratorLayout = RoomCalibratorLayout;
}
if (typeof module !== 'undefined' && module.exports) {
  module.exports = RoomCalibratorLayout;
}
