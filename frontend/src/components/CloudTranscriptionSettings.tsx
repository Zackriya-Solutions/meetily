import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Eye, EyeOff, Loader2 } from 'lucide-react';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './ui/select';
import { Input } from './ui/input';
import { Button } from './ui/button';
import { Label } from './ui/label';
import {
  CLOUD_TRANSCRIPTION_PROVIDERS,
  resolveCloudTranscriptionModel,
  type CloudTranscriptionProviderId,
} from '@/lib/cloud-transcription';

interface CloudTranscriptionSettingsProps {
  provider: CloudTranscriptionProviderId;
  /** Model currently saved for this provider, if any */
  savedModel?: string;
  saveLabel?: string;
  onSaved: (provider: CloudTranscriptionProviderId, model: string) => void | Promise<void>;
}

export function CloudTranscriptionSettings({
  provider,
  savedModel,
  saveLabel = 'Save and use',
  onSaved,
}: CloudTranscriptionSettingsProps) {
  const { name, models, apiKeyUrl } = CLOUD_TRANSCRIPTION_PROVIDERS[provider];
  const [model, setModel] = useState(resolveCloudTranscriptionModel(provider, savedModel));
  const [apiKey, setApiKey] = useState('');
  const [showApiKey, setShowApiKey] = useState(false);
  const [hasSavedKey, setHasSavedKey] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setModel(resolveCloudTranscriptionModel(provider, savedModel));
    setApiKey('');
    setError(null);
    setHasSavedKey(false);
    invoke<boolean>('cloud_transcription_is_configured', { provider })
      .then((configured) => active && setHasSavedKey(configured))
      .catch((err) => console.error('Failed to check the transcription API key:', err));
    return () => {
      active = false;
    };
  }, [provider, savedModel]);

  const handleSave = async () => {
    setSaving(true);
    setError(null);
    try {
      const { verified } = await invoke<{ verified: boolean }>('cloud_transcription_save', {
        provider,
        model,
        apiKey: apiKey.trim() || null,
      });
      setApiKey('');
      setHasSavedKey(true);
      if (verified) {
        toast.success(`${name} transcription is ready`);
      } else {
        toast.warning(`${name} settings saved`, {
          description: 'The key could not be checked. Make a short test recording before your meeting.',
        });
      }
      await onSaved(provider, model);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="space-y-4 mx-1">
      <div>
        <Label className="block text-sm font-medium text-gray-700 mb-1">Model</Label>
        <Select value={model} onValueChange={setModel}>
          <SelectTrigger className="focus:ring-1 focus:ring-blue-500 focus:border-blue-500">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {models.map((option) => (
              <SelectItem key={option} value={option}>{option}</SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>

      <div>
        <Label htmlFor="cloud-transcription-api-key" className="block text-sm font-medium text-gray-700 mb-1">
          {name} API key
        </Label>
        <div className="relative">
          <Input
            id="cloud-transcription-api-key"
            type={showApiKey ? 'text' : 'password'}
            className="pr-12 focus:ring-1 focus:ring-blue-500 focus:border-blue-500"
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            placeholder={hasSavedKey ? 'Key saved. Leave empty to keep it' : 'Paste your API key'}
            autoComplete="off"
          />
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="absolute inset-y-0 right-0"
            onClick={() => setShowApiKey(!showApiKey)}
            title={showApiKey ? 'Hide key' : 'Show key'}
          >
            {showApiKey ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
          </Button>
        </div>
        <button
          type="button"
          className="mt-1 text-xs text-blue-600 hover:underline"
          onClick={() => invoke('open_external_url', { url: apiKeyUrl })}
        >
          Get an API key from {name}
        </button>
      </div>

      <p className="text-xs text-gray-600">
        Speech from your meetings is sent to {name} for transcription and billed to your {name} account.
      </p>

      {error && <p role="alert" className="text-sm text-red-600">{error}</p>}

      <Button type="button" onClick={handleSave} disabled={saving || (!apiKey.trim() && !hasSavedKey)}>
        {saving && <Loader2 className="h-4 w-4 mr-2 animate-spin" />}
        {saving ? 'Checking key...' : saveLabel}
      </Button>
    </div>
  );
}
