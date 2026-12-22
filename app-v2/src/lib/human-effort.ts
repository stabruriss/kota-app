/** The user's own bubbles wear a model footer too. Display only: never stored or sent. */
export const HUMAN_MODEL = 'human-brain-1-0';

const EFFORTS = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'] as const;
/** Upper bounds, in Han characters plus words, for every effort below ultra. */
const EFFORT_LIMITS = [12, 30, 60, 120, 270];
const REFERENCE_FLOOR = EFFORTS.indexOf('high');

const UNIT = /\p{Script=Han}|[^\s\p{Script=Han}\p{P}\p{S}]+/gu;
const CANVAS_BLOCK = /\[canvas\][\s\S]*?\[\/canvas\]/g;
const IMAGE_MARKER = /\[Image[ :][^\]\n]*\]/g;
const ATTACHMENT_DIR = 'project-memory/attachments/composer/';

/** `quoted`: the message carries quote cards, already split from `body`. */
export function humanEffort(body: string, quoted: boolean): typeof EFFORTS[number] {
  const typed = body
    .replace(CANVAS_BLOCK, ' ')
    .replace(IMAGE_MARKER, ' ')
    .replace(/\S+/g, withoutAttachmentPath);
  const units = typed.match(UNIT)?.length ?? 0;
  const limit = EFFORT_LIMITS.findIndex((max) => units <= max);
  const level = limit < 0 ? EFFORTS.length - 1 : limit;
  return EFFORTS[quoted || typed !== body ? Math.max(level, REFERENCE_FLOOR) : level];
}

/** Typed text often touches the path with no space, so drop only the path itself. */
function withoutAttachmentPath(token: string): string {
  const dir = token.indexOf(ATTACHMENT_DIR);
  if (dir < 0) return token;
  const file = token.slice(dir + ATTACHMENT_DIR.length);
  const end = file.match(/^.+?\.[a-z0-9]+/i)?.[0].length ?? file.length;
  return `${token.slice(0, Math.min(dir, token.indexOf('/')))} ${file.slice(end)}`;
}
