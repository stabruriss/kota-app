import { expect, it } from 'vitest';
import { humanEffort } from '../src/lib/human-effort';

const image = '/Users/fable/Kota/Workspaces/demo/project-memory/attachments/composer/att_1/original.png';

it.each([
  ['', false, 'low'],
  ['字'.repeat(12), false, 'low'],
  ['字'.repeat(13), false, 'medium'],
  ['字'.repeat(30), false, 'medium'],
  ['字'.repeat(31), false, 'high'],
  ['字'.repeat(60), false, 'high'],
  ['字'.repeat(61), false, 'xhigh'],
  ['字'.repeat(120), false, 'xhigh'],
  ['字'.repeat(121), false, 'max'],
  ['字'.repeat(270), false, 'max'],
  ['字'.repeat(271), false, 'ultra'],
  // Words count once however long they are; punctuation does not count.
  ['Please double-check internationalization, thoroughly!', false, 'low'],
  ['改'.repeat(11) + 'sidebar', false, 'low'],
  // A quote, image, attachment or canvas page lifts the effort to high …
  ['好', true, 'high'],
  ['[Image #1] 好', false, 'high'],
  [image, false, 'high'],
  ['[canvas]\nsnapshot: project-memory/canvas/snapshots/a.png\n[/canvas] 好', false, 'high'],
  // … and adds nothing to the count, even when the typed text touches the path.
  [`${image}${'字'.repeat(60)}`, false, 'high'],
  [`${image}${'字'.repeat(61)}`, false, 'xhigh'],
  ['字'.repeat(271), true, 'ultra'],
])('rates %j (quoted=%s) as %s', (body, quoted, effort) => {
  expect(humanEffort(body, quoted)).toBe(effort);
});
