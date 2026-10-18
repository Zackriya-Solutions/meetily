import React, { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Loader2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { OnboardingContainer } from '../OnboardingContainer';
import {
  DEFAULT_STANDALONE_ENDPOINT,
  DEFAULT_TRANSCRIPTION_PATH,
} from '@/components/CustomServerTranscriptionSettings';

interface StandaloneSetupStepProps {
  onBack: () => void;
  totalSteps: number;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** The database is initialised in the background on first launch; retry until it is ready. */
async function invokeWhenDbReady<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  let lastError: unknown;
  for (let i = 0; i < 20; i++) {
    try {
      return await invoke<T>(cmd, args);
    } catch (err) {
      lastError = err;
      if (!String(err).toLowerCase().includes('state not managed')) throw err;
      await sleep(1000);
    }
  }
  throw lastError;
}

/**
 * Standalone (closed) network setup: points transcription and summary at the
 * organisation's OpenAI-compatible model server and completes onboarding
 * WITHOUT downloading any local models.
 */
export function StandaloneSetupStep({ onBack, totalSteps }: StandaloneSetupStepProps) {
  const [endpoint, setEndpoint] = useState(DEFAULT_STANDALONE_ENDPOINT);
  const [sttModel, setSttModel] = useState('');
  const [sttKey, setSttKey] = useState('');
  const [sttPath, setSttPath] = useState(DEFAULT_TRANSCRIPTION_PATH);
  const [llmModel, setLlmModel] = useState('');
  const [llmKey, setLlmKey] = useState('');
  const [busy, setBusy] = useState<'stt' | 'llm' | 'finish' | null>(null);

  const ep = endpoint.trim();
  const canFinish = !!ep && !!sttModel.trim() && !!llmModel.trim();

  const testStt = async () => {
    setBusy('stt');
    try {
      const res = await invoke<{ message: string }>('api_test_transcript_custom_openai_connection', {
        endpoint: ep,
        apiKey: sttKey.trim() || null,
        model: sttModel.trim(),
        path: sttPath.trim() || null,
      });
      toast.success(res.message || 'Transcription server OK');
    } catch (err) {
      toast.error(`Transcription: ${String(err)}`);
    } finally {
      setBusy(null);
    }
  };

  const testLlm = async () => {
    setBusy('llm');
    try {
      const res = await invoke<{ message: string }>('api_test_custom_openai_connection', {
        endpoint: ep,
        apiKey: llmKey.trim() || null,
        model: llmModel.trim(),
      });
      toast.success(res.message || 'Summary model OK');
    } catch (err) {
      toast.error(`Summary: ${String(err)}`);
    } finally {
      setBusy(null);
    }
  };

  const finish = async () => {
    setBusy('finish');
    try {
      // 1. Transcription → remote STT model (also selects it as the active provider)
      await invokeWhenDbReady('api_save_transcript_custom_openai_config', {
        endpoint: ep,
        apiKey: sttKey.trim() || null,
        model: sttModel.trim(),
        path: sttPath.trim() || null,
      });

      // 2. Summary → existing "Custom Server (OpenAI)" provider
      await invokeWhenDbReady('api_save_custom_openai_config', {
        endpoint: ep,
        apiKey: llmKey.trim() || null,
        model: llmModel.trim(),
        maxTokens: null,
        temperature: null,
        topP: null,
      });
      await invokeWhenDbReady('api_save_model_config', {
        provider: 'custom-openai',
        model: llmModel.trim(),
        whisperModel: 'large-v3',
        apiKey: null,
        ollamaEndpoint: null,
      });

      // 3. Mark onboarding complete without any downloads
      await invokeWhenDbReady('complete_onboarding_standalone');
      toast.success('Setup complete');
      await sleep(300);
      window.location.reload();
    } catch (err) {
      console.error('[StandaloneSetupStep] Failed:', err);
      toast.error(`Setup failed: ${String(err)}`);
      setBusy(null);
    }
  };

  return (
    <OnboardingContainer
      title="Standalone Network Setup"
      description="Use the speech-to-text and LLM models on your own network. Nothing is downloaded."
      step={2}
      totalSteps={totalSteps}
    >
      <div className="mx-auto w-full max-w-md space-y-5">
        <div>
          <Label className="mb-1 block text-sm font-medium text-gray-700">Models endpoint (base URL, ends with /v1)</Label>
          <Input value={endpoint} onChange={(e) => setEndpoint(e.target.value)} placeholder="https://models.your-network/v1" />
        </div>

        <div className="space-y-2 rounded-lg border border-gray-200 bg-white p-4">
          <h3 className="text-sm font-semibold text-gray-900">Transcription (speech-to-text)</h3>
          <Input value={sttModel} onChange={(e) => setSttModel(e.target.value)} placeholder="Model name, e.g. openai/whisper-large-v3" />
          <Input type="password" value={sttKey} onChange={(e) => setSttKey(e.target.value)} placeholder="API key for this model" />
          <Input value={sttPath} onChange={(e) => setSttPath(e.target.value)} placeholder={DEFAULT_TRANSCRIPTION_PATH} title="API path (advanced)" />
          <Button variant="outline" size="sm" onClick={testStt} disabled={busy !== null || !ep || !sttModel.trim()}>
            {busy === 'stt' && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Test
          </Button>
        </div>

        <div className="space-y-2 rounded-lg border border-gray-200 bg-white p-4">
          <h3 className="text-sm font-semibold text-gray-900">Summary (LLM)</h3>
          <Input value={llmModel} onChange={(e) => setLlmModel(e.target.value)} placeholder="Model name, e.g. Qwen/Qwen3.6-27B-FP8" />
          <Input type="password" value={llmKey} onChange={(e) => setLlmKey(e.target.value)} placeholder="API key for this model" />
          <Button variant="outline" size="sm" onClick={testLlm} disabled={busy !== null || !ep || !llmModel.trim()}>
            {busy === 'llm' && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Test
          </Button>
        </div>

        <div className="flex gap-2">
          <Button variant="outline" className="h-11 flex-1" onClick={onBack} disabled={busy !== null}>
            Back
          </Button>
          <Button className="h-11 flex-1 bg-gray-900 text-white hover:bg-gray-800" onClick={finish} disabled={busy !== null || !canFinish}>
            {busy === 'finish' && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}Finish setup
          </Button>
        </div>
      </div>
    </OnboardingContainer>
  );
}
