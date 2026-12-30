import React, { useState, useEffect } from 'react';
import { Globe } from 'lucide-react';
import Analytics from '@/lib/analytics';
import { toast } from 'sonner';
import { useConfig } from '@/contexts/ConfigContext';

export interface Language {
  code: string;
  name: string;
}

// ISO 639-1 language codes supported by Whisper
const LANGUAGES: Language[] = [
  { code: 'auto', name: 'Detecta automàticament (idioma original)' },
  { code: 'auto-translate', name: "Detecta automàticament (tradueix a l'anglès)" },
  { code: 'en', name: 'Anglès' },
  { code: 'zh', name: 'Xinès' },
  { code: 'de', name: 'Alemany' },
  { code: 'es', name: 'Castellà' },
  { code: 'ru', name: 'Rus' },
  { code: 'ko', name: 'Coreà' },
  { code: 'fr', name: 'Francès' },
  { code: 'ja', name: 'Japonès' },
  { code: 'pt', name: 'Portuguès' },
  { code: 'tr', name: 'Turc' },
  { code: 'pl', name: 'Polonès' },
  { code: 'ca', name: 'Català' },
  { code: 'nl', name: 'Neerlandès' },
  { code: 'ar', name: 'Àrab' },
  { code: 'sv', name: 'Suec' },
  { code: 'it', name: 'Italià' },
  { code: 'id', name: 'Indonesi' },
  { code: 'hi', name: 'Hindi' },
  { code: 'fi', name: 'Finès' },
  { code: 'vi', name: 'Vietnamita' },
  { code: 'he', name: 'Hebreu' },
  { code: 'uk', name: 'Ucraïnès' },
  { code: 'el', name: 'Grec' },
  { code: 'ms', name: 'Malai' },
  { code: 'cs', name: 'Txec' },
  { code: 'ro', name: 'Romanès' },
  { code: 'da', name: 'Danès' },
  { code: 'hu', name: 'Hongarès' },
  { code: 'ta', name: 'Tàmil' },
  { code: 'no', name: 'Noruec' },
  { code: 'th', name: 'Tailandès' },
  { code: 'ur', name: 'Urdú' },
  { code: 'hr', name: 'Croat' },
  { code: 'bg', name: 'Búlgar' },
  { code: 'lt', name: 'Lituà' },
  { code: 'la', name: 'Llatí' },
  { code: 'mi', name: 'Maori' },
  { code: 'ml', name: 'Malaiàlam' },
  { code: 'cy', name: 'Gal·lès' },
  { code: 'sk', name: 'Eslovac' },
  { code: 'te', name: 'Telugu' },
  { code: 'fa', name: 'Persa' },
  { code: 'lv', name: 'Letó' },
  { code: 'bn', name: 'Bengalí' },
  { code: 'sr', name: 'Serbi' },
  { code: 'az', name: 'Azerbaidjanès' },
  { code: 'sl', name: 'Eslovè' },
  { code: 'kn', name: 'Kannada' },
  { code: 'et', name: 'Estonià' },
  { code: 'mk', name: 'Macedoni' },
  { code: 'br', name: 'Bretó' },
  { code: 'eu', name: 'Basc' },
  { code: 'is', name: 'Islandès' },
  { code: 'hy', name: 'Armeni' },
  { code: 'ne', name: 'Nepalès' },
  { code: 'mn', name: 'Mongol' },
  { code: 'bs', name: 'Bosnià' },
  { code: 'kk', name: 'Kazakh' },
  { code: 'sq', name: 'Albanès' },
  { code: 'sw', name: 'Suahili' },
  { code: 'gl', name: 'Gallec' },
  { code: 'mr', name: 'Marathi' },
  { code: 'pa', name: 'Panjabi' },
  { code: 'si', name: 'Singalès' },
  { code: 'km', name: 'Khmer' },
  { code: 'sn', name: 'Shona' },
  { code: 'yo', name: 'Yoruba' },
  { code: 'so', name: 'Somali' },
  { code: 'af', name: 'Afrikaans' },
  { code: 'oc', name: 'Occitan' },
  { code: 'ka', name: 'Georgian' },
  { code: 'be', name: 'Belarusian' },
  { code: 'tg', name: 'Tajik' },
  { code: 'sd', name: 'Sindhi' },
  { code: 'gu', name: 'Gujarati' },
  { code: 'am', name: 'Amharic' },
  { code: 'yi', name: 'Yiddish' },
  { code: 'lo', name: 'Lao' },
  { code: 'uz', name: 'Uzbek' },
  { code: 'fo', name: 'Faroese' },
  { code: 'ht', name: 'Haitian Creole' },
  { code: 'ps', name: 'Pashto' },
  { code: 'tk', name: 'Turkmen' },
  { code: 'nn', name: 'Norwegian Nynorsk' },
  { code: 'mt', name: 'Maltese' },
  { code: 'sa', name: 'Sanskrit' },
  { code: 'lb', name: 'Luxembourgish' },
  { code: 'my', name: 'Myanmar' },
  { code: 'bo', name: 'Tibetan' },
  { code: 'tl', name: 'Tagalog' },
  { code: 'mg', name: 'Malagasy' },
  { code: 'as', name: 'Assamese' },
  { code: 'tt', name: 'Tatar' },
  { code: 'haw', name: 'Hawaiian' },
  { code: 'ln', name: 'Lingala' },
  { code: 'ha', name: 'Hausa' },
  { code: 'ba', name: 'Bashkir' },
  { code: 'jw', name: 'Javanese' },
  { code: 'su', name: 'Sundanese' },
];

interface LanguageSelectionProps {
  selectedLanguage: string;
  onLanguageChange: (language: string) => void;
  disabled?: boolean;
  provider?: 'localWhisper' | 'parakeet' | 'deepgram' | 'elevenLabs' | 'groq' | 'openai';
}

export function LanguageSelection({
  selectedLanguage,
  onLanguageChange,
  disabled = false,
  provider = 'localWhisper'
}: LanguageSelectionProps) {
  const [saving, setSaving] = useState(false);
  const { setSelectedLanguage } = useConfig();

  // Parakeet only supports auto-detection (doesn't support manual language selection)
  const isParakeet = provider === 'parakeet';
  const availableLanguages = isParakeet
    ? LANGUAGES.filter(lang => lang.code === 'auto' || lang.code === 'auto-translate')
    : LANGUAGES;

  const handleLanguageChange = async (languageCode: string) => {
    setSaving(true);
    try {
      // Save language preference to localStorage and sync to backend
      setSelectedLanguage(languageCode);
      onLanguageChange(languageCode);
      console.log('Language preference saved:', languageCode);

      // Track language selection analytics
      const selectedLang = LANGUAGES.find(lang => lang.code === languageCode);
      await Analytics.track('language_selected', {
        language_code: languageCode,
        language_name: selectedLang?.name || 'Unknown',
        is_auto_detect: (languageCode === 'auto').toString(),
        is_auto_translate: (languageCode === 'auto-translate').toString()
      });

      // Show success toast
      const languageName = selectedLang?.name || languageCode;
      toast.success("Preferència d'idioma desada", {
        description: `Transcription language set to ${languageName}`
      });
    } catch (error) {
      console.error('Failed to save language preference:', error);
      toast.error("No s'ha pogut desar la preferència d'idioma", {
        description: error instanceof Error ? error.message : String(error)
      });
    } finally {
      setSaving(false);
    }
  };

  // Find the selected language name for display
  const selectedLanguageName = LANGUAGES.find(
    lang => lang.code === selectedLanguage
  )?.name || 'Detecta automàticament (idioma original)';

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2">
          <Globe className="h-4 w-4 text-gray-600" />
          <h4 className="text-sm font-medium text-gray-900">Idioma de la transcripció</h4>
        </div>
      </div>

      <div className="space-y-2">
        <select
          value={selectedLanguage}
          onChange={(e) => handleLanguageChange(e.target.value)}
          disabled={disabled || saving}
          className="w-full px-3 py-2 text-sm bg-white border border-gray-300 rounded-md shadow-sm focus:outline-none focus:ring-1 focus:ring-blue-500 focus:border-blue-500 disabled:bg-gray-50 disabled:text-gray-500"
        >
          {availableLanguages.map((language) => (
            <option key={language.code} value={language.code}>
              {language.name}
              {language.code !== 'auto' && language.code !== 'auto-translate' && ` (${language.code})`}
            </option>
          ))}
        </select>

        {/* Parakeet language limitation warning */}
        {isParakeet && (
          <div className="p-2 bg-amber-50 border border-amber-200 rounded text-amber-800">
            <p className="font-medium">ℹ️ Idiomes de Parakeet</p>
            <p className="mt-1 text-xs">Parakeet només detecta l'idioma automàticament. No es pot triar a mà. Fes servir Whisper si vols indicar un idioma concret.</p>
          </div>
        )}

        {/* Info text */}
        <div className="text-xs space-y-2 pt-2">
          <p className="text-gray-600">
            <strong>Actual:</strong> {selectedLanguageName}
          </p>
          {selectedLanguage === 'auto' && (
            <div className="p-2 bg-yellow-50 border border-yellow-200 rounded text-yellow-800">
              <p className="font-medium">⚠️ La detecció automàtica pot fallar</p>
              <p className="mt-1">Per més precisió, tria l'idioma (per exemple, català, castellà, etc.)</p>
            </div>
          )}
          {selectedLanguage === 'auto-translate' && (
            <div className="p-2 bg-blue-50 border border-blue-200 rounded text-blue-800">
              <p className="font-medium">🌐 Mode de traducció actiu</p>
              <p className="mt-1">Tot l'àudio es traduirà automàticament a l'anglès. Va bé en reunions multilingües si vols el resultat en anglès.</p>
            </div>
          )}
          {selectedLanguage !== 'auto' && selectedLanguage !== 'auto-translate' && (
            <p className="text-gray-600">
              Transcription will be optimized for <strong>{selectedLanguageName}</strong>
            </p>
          )}
        </div>
      </div>
    </div>
  );
}
