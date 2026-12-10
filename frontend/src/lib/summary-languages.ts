export interface LanguageOption {
  code: string;
  label: string;
}

/**
 * Language options offered in the summary language pickers.
 * Codes must stay in sync with `language_name_from_code` in
 * `frontend/src-tauri/src/summary/processor.rs`.
 */
export const LANGUAGE_OPTIONS: LanguageOption[] = [
  { code: 'en', label: 'Anglès' },
  { code: 'zh', label: 'Xinès' },
  { code: 'zh-tw', label: 'Xinès tradicional' },
  { code: 'de', label: 'Alemany' },
  { code: 'es', label: 'Castellà' },
  { code: 'ca', label: 'Català' },
  { code: 'ru', label: 'Rus' },
  { code: 'ko', label: 'Coreà' },
  { code: 'fr', label: 'Francès' },
  { code: 'ja', label: 'Japonès' },
  { code: 'pt', label: 'Portuguès' },
  { code: 'it', label: 'Italià' },
  { code: 'nl', label: 'Neerlandès' },
  { code: 'pl', label: 'Polonès' },
  { code: 'ar', label: 'Àrab' },
  { code: 'hi', label: 'Hindi' },
  { code: 'ta', label: 'Tàmil' },
  { code: 'tr', label: 'Turc' },
  { code: 'vi', label: 'Vietnamita' },
  { code: 'th', label: 'Tailandès' },
  { code: 'id', label: 'Indonesi' },
  { code: 'sv', label: 'Suec' },
  { code: 'cs', label: 'Txec' },
  { code: 'da', label: 'Danès' },
  { code: 'fi', label: 'Finès' },
  { code: 'el', label: 'Grec' },
  { code: 'he', label: 'Hebreu' },
  { code: 'hu', label: 'Hongarès' },
  { code: 'no', label: 'Noruec' },
  { code: 'ro', label: 'Romanès' },
  { code: 'uk', label: 'Ucraïnès' },
];

export const AUTO_VALUE = '__auto__' as const;

const SUPPORTED_CODES: ReadonlySet<string> = new Set(LANGUAGE_OPTIONS.map((o) => o.code));

/**
 * Normalises a raw locale string (from transcription or storage) into a code we
 * can translate into. Handles BCP-47 regional tags: `pt-BR` -> `pt`, `en_GB` -> `en`.
 * Returns null for unsupported languages so callers can fall back to English
 * rather than sending a code Rust will silently drop.
 */
export function normaliseLanguageCode(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const lower = raw.toLowerCase().replace(/_/g, '-');
  if (SUPPORTED_CODES.has(lower)) return lower;
  const base = lower.split('-')[0];
  if (SUPPORTED_CODES.has(base)) return base;
  return null;
}

export function labelForCode(code: string): string {
  return LANGUAGE_OPTIONS.find((l) => l.code === code)?.label ?? code;
}
