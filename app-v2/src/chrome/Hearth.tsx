import campfireUrl from '../assets/campfire-24f-alpha.png';
import magicUrl from '../assets/magic-fire-alpha.png';
import floraUrl from '../assets/flora-alpha.png';
import auroraUrl from '../assets/aurora-flame-16f-alpha.webp';
import jellyUrl from '../assets/moon-jelly.webp';
import blackHoleUrl from '../assets/black-hole.webp';
import stormUrl from '../assets/storm.webp';

export const CENTERPIECES = {
  fire: { label: 'Fire', image: campfireUrl },
  magic: { label: 'Magic', image: magicUrl },
  flora: { label: 'Flora', image: floraUrl },
  aurora: { label: 'Aurora', image: auroraUrl },
  jelly: { label: 'Moon Jelly', image: jellyUrl },
  'black-hole': { label: 'Black Hole', image: blackHoleUrl },
  storm: { label: 'Storm', image: stormUrl },
};

export type Centerpiece = keyof typeof CENTERPIECES;

export function isCenterpiece(value: string | null): value is Centerpiece {
  return value !== null && Object.hasOwn(CENTERPIECES, value);
}

export function Hearth({ centerpiece, preview }: { centerpiece: Centerpiece; preview?: boolean }) {
  return (
    <span
      className="rt-fire-flames"
      data-centerpiece={centerpiece}
      data-testid={preview ? undefined : 'hearth'}
      style={{ backgroundImage: `url(${CENTERPIECES[centerpiece].image})` }}
      aria-hidden
    />
  );
}
