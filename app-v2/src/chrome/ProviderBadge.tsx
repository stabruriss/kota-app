import { useId } from 'react';
import humanAcorn from '../assets/tavern/icons/human-acorn.svg';
import { providerIconForId } from '../lib/provider-icons';

type BadgeSize = 10 | 12 | 14 | 16;

export function ProviderBadge({ provider, size = 14 }: {
  provider?: string | null;
  size?: BadgeSize;
}) {
  const icon = providerIconForId(provider);
  return icon && <IconBadge id={icon.id} label={icon.label} svg={icon.svg} size={size} />;
}

export function HumanBadge({ size }: { size: BadgeSize }) {
  return <IconBadge id="human" label="Human" svg={humanAcorn} size={size} />;
}

function IconBadge({ id, label, svg, size }: {
  id: string;
  label: string;
  svg: string;
  size: BadgeSize;
}) {
  const tooltipId = useId();
  return (
    <span className="provider-badge" data-provider={id} tabIndex={0}
      aria-label={label} aria-describedby={tooltipId}>
      <img src={svg} alt="" width={size} height={size} aria-hidden="true" />
      <span className="provider-badge-tooltip" id={tooltipId} role="tooltip">{label}</span>
    </span>
  );
}
