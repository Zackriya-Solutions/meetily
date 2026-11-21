import { SPOKEN_LINE_LABEL, type ClipRef } from '@/lib/speak';
import { ClipButton } from './ClipButton';

/** Marks a saved line you spoke with "Speak translated" (▶ plays what the meeting heard). */
export function SpokenLineBadge({ clip }: { clip?: ClipRef }) {
  return (
    <span className="mb-0.5 inline-flex items-center gap-1.5">
      <span data-testid="spoken-badge" className="inline-block rounded bg-blue-50 px-1.5 py-0.5 text-xs font-medium text-blue-700">
        {SPOKEN_LINE_LABEL}
      </span>
      {clip && <ClipButton clip={clip} />}
    </span>
  );
}
