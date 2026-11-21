import { SPOKEN_LINE_LABEL } from '@/lib/speak';

/** Marks a saved line you spoke with "Speak translated". */
export function SpokenLineBadge() {
  return (
    <span data-testid="spoken-badge" className="mb-0.5 inline-block rounded bg-blue-50 px-1.5 py-0.5 text-xs font-medium text-blue-700">
      {SPOKEN_LINE_LABEL}
    </span>
  );
}
