import React, { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Globe } from 'lucide-react';
import Analytics from '@/lib/analytics';
import { toast } from 'sonner';
import { useConfig } from '@/contexts/ConfigContext';
import { LANGUAGES } from '@/constants/languages';

export interface Language {
  code: string;
  name: string;
}

// Language setting format (shared with the Rust side): "auto" | "auto-translate" | "ru" | "ru,en" (allow-list)
const AUTO_MODES = ['auto', 'auto-translate'];
const SPECIFIC_LANGUAGES = LANGUAGES.filter(l => !AUTO_MODES.includes(l.code));

export const parseLanguages = (value: string): string[] =>
  AUTO_MODES.includes(value) ? [] : value.split(',').map(s => s.trim()).filter(Boolean);

export const languageLabel = (value: string): string => {
  if (AUTO_MODES.includes(value)) return LANGUAGES.find(l => l.code === value)?.name ?? value;
  return parseLanguages(value)
    .map(code => LANGUAGES.find(l => l.code === code)?.name ?? code)
    .join(', ');
};

interface LanguageSelectionProps {
  selectedLanguage: string;
  onLanguageChange: (language: string) => void;
  disabled?: boolean;
  provider?: 'localWhisper' | 'parakeet' | 'deepgram' | 'elevenLabs' | 'groq' | 'openai';
}

type Scope = 'default' | 'recording';

export function LanguageSelection({
  selectedLanguage,
  onLanguageChange,
  disabled = false,
  provider = 'localWhisper'
}: LanguageSelectionProps) {
  const [saving, setSaving] = useState(false);
  const [scope, setScope] = useState<Scope>('default');
  const [override, setOverride] = useState<string | null>(null);
  const { setSelectedLanguage } = useConfig();

  // Parakeet only supports auto-detection (doesn't support manual language selection)
  const isParakeet = provider === 'parakeet';

  // A per-recording override may already be set (it lives in the Rust core until the recording stops)
  useEffect(() => {
    invoke<string | null>('get_recording_language_override')
      .then(value => {
        if (value) {
          setOverride(value);
          setScope('recording');
        }
      })
      .catch(err => console.error('Failed to read recording language override:', err));
  }, []);

  const value = scope === 'recording' ? (override ?? selectedLanguage) : selectedLanguage;
  const isAuto = AUTO_MODES.includes(value);
  const chosen = parseLanguages(value);

  const save = async (next: string, nextScope: Scope = scope) => {
    setSaving(true);
    try {
      if (nextScope === 'recording') {
        await invoke('set_recording_language_override', { language: next });
        setOverride(next);
      } else {
        setSelectedLanguage(next); // persists + syncs the default to Rust
        onLanguageChange(next);
      }
      await Analytics.track('language_selected', {
        language_code: next,
        scope: nextScope,
        is_auto_detect: (next === 'auto').toString(),
        is_auto_translate: (next === 'auto-translate').toString()
      });
      toast.success(nextScope === 'recording' ? 'Language set for this recording' : 'Language preference saved', {
        description: `Transcription language: ${languageLabel(next)}`
      });
    } catch (error) {
      console.error('Failed to save language preference:', error);
      toast.error('Failed to save language preference', {
        description: error instanceof Error ? error.message : String(error)
      });
    } finally {
      setSaving(false);
    }
  };

  const changeScope = async (next: Scope) => {
    setScope(next);
    if (next === 'default') {
      // Dropping the override falls back to the default
      try {
        await invoke('set_recording_language_override', { language: null });
        setOverride(null);
      } catch (error) {
        console.error('Failed to clear recording language override:', error);
      }
    } else {
      await save(selectedLanguage, 'recording'); // start from the current default
    }
  };

  const toggleLanguage = (code: string) => {
    const next = chosen.includes(code) ? chosen.filter(c => c !== code) : [...chosen, code];
    void save(next.length ? next.join(',') : 'auto');
  };

  const busy = disabled || saving;

  return (
    <div className="space-y-4">
      <div className="flex items-center gap-2">
        <Globe className="h-4 w-4 text-gray-600" />
        <h4 className="text-sm font-medium text-gray-900">Transcription Languages</h4>
      </div>

      <div className="flex gap-4 text-sm text-gray-700">
        <label className="flex items-center gap-1.5">
          <input type="radio" checked={scope === 'default'} disabled={busy} onChange={() => changeScope('default')} />
          Default for all recordings
        </label>
        <label className="flex items-center gap-1.5">
          <input type="radio" checked={scope === 'recording'} disabled={busy} onChange={() => changeScope('recording')} />
          Next recording only
        </label>
      </div>

      <div className="space-y-2 text-sm text-gray-800">
        {AUTO_MODES.map(code => (
          <label key={code} className="flex items-center gap-2">
            <input type="radio" checked={value === code} disabled={busy} onChange={() => save(code)} />
            {LANGUAGES.find(l => l.code === code)?.name}
          </label>
        ))}
        {!isParakeet && (
          <>
            <label className="flex items-center gap-2">
              <input type="radio" checked={!isAuto} disabled={busy} onChange={() => save('en')} />
              Only these languages (pick one or more)
            </label>
            {!isAuto && (
              <div className="max-h-48 overflow-y-auto border border-gray-200 rounded-md p-2 grid grid-cols-2 gap-1">
                {SPECIFIC_LANGUAGES.map(language => (
                  <label key={language.code} className="flex items-center gap-1.5 text-xs">
                    <input
                      type="checkbox"
                      checked={chosen.includes(language.code)}
                      disabled={busy}
                      onChange={() => toggleLanguage(language.code)}
                    />
                    {language.name} ({language.code})
                  </label>
                ))}
              </div>
            )}
          </>
        )}
      </div>

      {isParakeet && (
        <div className="p-2 bg-amber-50 border border-amber-200 rounded text-amber-800">
          <p className="font-medium">ℹ️ Parakeet Language Support</p>
          <p className="mt-1 text-xs">Parakeet currently only supports automatic language detection. Use Whisper to limit transcription to specific languages.</p>
        </div>
      )}

      <div className="text-xs space-y-2">
        <p className="text-gray-600"><strong>Current:</strong> {languageLabel(value)}</p>
        {value === 'auto' && (
          <div className="p-2 bg-yellow-50 border border-yellow-200 rounded text-yellow-800">
            <p className="font-medium">⚠️ Auto Detect may produce incorrect results</p>
            <p className="mt-1">Pick the languages you actually speak; text in other languages is then never produced.</p>
          </div>
        )}
        {value === 'auto-translate' && (
          <div className="p-2 bg-blue-50 border border-blue-200 rounded text-blue-800">
            <p className="font-medium">🌐 Translation Mode Active</p>
            <p className="mt-1">All audio will be automatically translated to English.</p>
          </div>
        )}
        {chosen.length > 1 && (
          <p className="text-gray-600">Each speech segment is transcribed in whichever selected language it sounds most like.</p>
        )}
      </div>
    </div>
  );
}
