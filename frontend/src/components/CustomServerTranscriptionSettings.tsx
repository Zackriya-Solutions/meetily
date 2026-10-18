import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Eye, EyeOff, Loader2, RefreshCw } from 'lucide-react';
import { Input } from './ui/input';
import { Button } from './ui/button';
import { Label } from './ui/label';

/** Shape stored by the Rust side (transcript_settings.customOpenAIConfig). */
export interface TranscriptCustomOpenAIConfig {
  endpoint: string;
  apiKey?: string | null;
  model: string;
  path?: string | null;
}

export const DEFAULT_STANDALONE_ENDPOINT = process.env.NEXT_PUBLIC_STANDALONE_ENDPOINT || '';
export const DEFAULT_TRANSCRIPTION_PATH = '/audio/transcriptions';

interface Props {
  /** Called after a successful save with the saved model name. */
  onSaved?: (model: string) => void;
}

/**
 * Settings → Transcription → "Custom Server (OpenAI-compatible)".
 * Sends every speech chunk to `{endpoint}{path}` on the closed network instead of a local model.
 */
export function CustomServerTranscriptionSettings({ onSaved }: Props) {
  const [endpoint, setEndpoint] = useState(DEFAULT_STANDALONE_ENDPOINT);
  const [apiKey, setApiKey] = useState('');
  const [model, setModel] = useState('');
  const [path, setPath] = useState(DEFAULT_TRANSCRIPTION_PATH);
  const [showKey, setShowKey] = useState(false);
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  const [busy, setBusy] = useState<'test' | 'save' | 'models' | null>(null);

  useEffect(() => {
    invoke<TranscriptCustomOpenAIConfig | null>('api_get_transcript_custom_openai_config')
      .then((cfg) => {
        if (!cfg) return;
        setEndpoint(cfg.endpoint || DEFAULT_STANDALONE_ENDPOINT);
        setApiKey(cfg.apiKey || '');
        setModel(cfg.model || '');
        setPath(cfg.path || DEFAULT_TRANSCRIPTION_PATH);
      })
      .catch((err) => console.error('Failed to load remote transcription config:', err));
  }, []);

  const args = () => ({
    endpoint: endpoint.trim(),
    apiKey: apiKey.trim() || null,
    model: model.trim(),
    path: path.trim() || null,
  });

  const fetchModels = async () => {
    if (!endpoint.trim()) return toast.error('Enter the endpoint URL first');
    setBusy('models');
    try {
      const ids = await invoke<string[]>('api_list_custom_openai_models', {
        endpoint: endpoint.trim(),
        apiKey: apiKey.trim() || null,
      });
      setAvailableModels(ids);
      toast.success(ids.length ? `Found ${ids.length} models` : 'Server returned no models');
    } catch (err) {
      toast.error(String(err));
    } finally {
      setBusy(null);
    }
  };

  const test = async () => {
    if (!endpoint.trim() || !model.trim()) return toast.error('Enter endpoint and model first');
    setBusy('test');
    try {
      const res = await invoke<{ message: string }>('api_test_transcript_custom_openai_connection', args());
      toast.success(res.message || 'Connection successful');
    } catch (err) {
      toast.error(String(err));
    } finally {
      setBusy(null);
    }
  };

  const save = async () => {
    setBusy('save');
    try {
      await invoke('api_save_transcript_custom_openai_config', args());
      toast.success('Remote transcription saved and selected');
      onSaved?.(model.trim());
    } catch (err) {
      toast.error(String(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="mt-6 space-y-4 rounded-lg border border-gray-200 p-4">
      <p className="text-sm text-gray-600">
        Uses a speech-to-text model on your own network (OpenAI-compatible API, e.g. Whisper served by vLLM).
        Audio never leaves your network.
      </p>

      <div>
        <Label className="mb-1 block text-sm font-medium text-gray-700">Endpoint URL (base, ends with /v1)</Label>
        <Input value={endpoint} onChange={(e) => setEndpoint(e.target.value)} placeholder="https://models.your-network/v1" />
      </div>

      <div>
        <Label className="mb-1 block text-sm font-medium text-gray-700">API Key (from the portal, for this model)</Label>
        <div className="relative">
          <Input
            type={showKey ? 'text' : 'password'}
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            placeholder="Bearer token"
            className="pr-10"
          />
          <Button type="button" variant="ghost" size="icon" className="absolute inset-y-0 right-0" onClick={() => setShowKey(!showKey)}>
            {showKey ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
          </Button>
        </div>
      </div>

      <div>
        <Label className="mb-1 block text-sm font-medium text-gray-700">Model name</Label>
        <div className="flex gap-2">
          <Input
            value={model}
            onChange={(e) => setModel(e.target.value)}
            placeholder="e.g. openai/whisper-large-v3"
            list="custom-stt-models"
          />
          <datalist id="custom-stt-models">
            {availableModels.map((m) => (
              <option key={m} value={m} />
            ))}
          </datalist>
          <Button type="button" variant="outline" onClick={fetchModels} disabled={busy !== null} title="List models from the server">
            {busy === 'models' ? <Loader2 className="h-4 w-4 animate-spin" /> : <RefreshCw className="h-4 w-4" />}
          </Button>
        </div>
      </div>

      <div>
        <Label className="mb-1 block text-sm font-medium text-gray-700">API path (advanced)</Label>
        <Input value={path} onChange={(e) => setPath(e.target.value)} placeholder={DEFAULT_TRANSCRIPTION_PATH} />
      </div>

      <div className="flex gap-2">
        <Button type="button" variant="outline" onClick={test} disabled={busy !== null}>
          {busy === 'test' && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Test connection
        </Button>
        <Button type="button" onClick={save} disabled={busy !== null || !endpoint.trim() || !model.trim()}>
          {busy === 'save' && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Save &amp; use
        </Button>
      </div>
    </div>
  );
}
