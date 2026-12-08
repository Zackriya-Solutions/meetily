/**
 * Tailwind class strings for speaker chips.
 *
 * Lives under `src/components/` on purpose: Tailwind only generates classes found in the files its
 * `content` globs cover (`src/components`, `src/app`, `src/pages`), not `src/lib`. Class names that
 * existed only in `src/lib/speakers.ts` (such as `bg-slate-800`) were never generated, which left the
 * user's chip as white text on a light background. Keep every chip class written out in full here.
 */

export interface SpeakerChipColors {
  /** Tailwind classes for the chip background, text and border. */
  chip: string;
}

// Stable, visually distinct palette. Every chip sets background, text and border explicitly so it
// stays readable in any row state (live/streaming, playing, hover).
export const SPEAKER_PALETTE: readonly SpeakerChipColors[] = [
  { chip: 'bg-blue-100 text-blue-800 border-blue-300 hover:bg-blue-200' },
  { chip: 'bg-emerald-100 text-emerald-800 border-emerald-300 hover:bg-emerald-200' },
  { chip: 'bg-amber-100 text-amber-900 border-amber-300 hover:bg-amber-200' },
  { chip: 'bg-purple-100 text-purple-800 border-purple-300 hover:bg-purple-200' },
  { chip: 'bg-rose-100 text-rose-800 border-rose-300 hover:bg-rose-200' },
  { chip: 'bg-cyan-100 text-cyan-900 border-cyan-300 hover:bg-cyan-200' },
  { chip: 'bg-orange-100 text-orange-900 border-orange-300 hover:bg-orange-200' },
  { chip: 'bg-lime-100 text-lime-900 border-lime-300 hover:bg-lime-200' },
  { chip: 'bg-fuchsia-100 text-fuchsia-800 border-fuchsia-300 hover:bg-fuchsia-200' },
  { chip: 'bg-teal-100 text-teal-900 border-teal-300 hover:bg-teal-200' },
];

/** The user's own label (microphone lines): solid and dark so it never matches a remote speaker. */
export const USER_SPEAKER_COLORS: SpeakerChipColors = {
  chip: 'bg-slate-800 text-white border-slate-800 hover:bg-slate-700',
};

/** "Others" (call-side voices not matched to a saved name): neutral grey, not a numbered speaker colour. */
export const OTHERS_SPEAKER_COLORS: SpeakerChipColors = {
  chip: 'bg-gray-200 text-gray-800 border-gray-400 hover:bg-gray-300',
};
