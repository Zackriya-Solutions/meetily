import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Check, Download, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import type { RawModelInfo } from '@/hooks/useTranscriptionModels';
import { Button } from './ui/button';

type TinyAsrModelInfo = RawModelInfo & { languages: string };

interface TinyAsrModelManagerProps {
  selectedModel?: string;
  onModelSelect: (modelName: string) => void;
}

function downloadProgress(status: RawModelInfo['status']): number | null {
  return typeof status === 'object' && 'Downloading' in status ? status.Downloading.progress : null;
}

export function TinyAsrModelManager({ selectedModel, onModelSelect }: TinyAsrModelManagerProps) {
  const [models, setModels] = useState<TinyAsrModelInfo[]>([]);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setModels(await invoke<TinyAsrModelInfo[]>('tinyasr_get_available_models'));
      setError(null);
    } catch (err) {
      setError(String(err));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const unlistenProgress = listen<{ modelName: string; progress: number }>(
      'tinyasr-model-download-progress',
      ({ payload }) => {
        setModels((current) => current.map((model) => (
          model.name === payload.modelName
            ? { ...model, status: { Downloading: { progress: payload.progress } } }
            : model
        )));
      }
    );
    const unlistenFinished = listen('tinyasr-model-download-finished', () => void refresh());
    return () => {
      void unlistenProgress.then((stop) => stop());
      void unlistenFinished.then((stop) => stop());
    };
  }, [refresh]);

  const select = async (model: TinyAsrModelInfo) => {
    try {
      await invoke('api_save_transcript_config', { provider: 'tinyasr', model: model.name, apiKey: null });
      onModelSelect(model.name);
      toast.success(`Using TinyASR: ${model.languages}`);
    } catch (err) {
      toast.error('Failed to select TinyASR pack', { description: String(err) });
    }
  };

  const download = async (model: TinyAsrModelInfo) => {
    setModels((current) => current.map((m) => (
      m.name === model.name ? { ...m, status: { Downloading: { progress: 0 } } } : m
    )));
    try {
      await invoke('tinyasr_download_model', { modelName: model.name });
      await select(model);
    } catch (err) {
      toast.error(`Failed to download ${model.languages}`, { description: String(err) });
    }
    await refresh();
  };

  const remove = async (model: TinyAsrModelInfo) => {
    try {
      await invoke('tinyasr_delete_model', { modelName: model.name });
    } catch (err) {
      toast.error(`Failed to delete ${model.languages}`, { description: String(err) });
    }
    await refresh();
  };

  if (error) {
    return <p className="text-sm text-red-600">Could not load TinyASR packs: {error}</p>;
  }

  return (
    <div className="space-y-2">
      <p className="text-xs text-gray-600">
        Each pack covers the languages listed and runs entirely on this computer.
      </p>
      {models.map((model) => {
        const progress = downloadProgress(model.status);
        const installed = model.status === 'Available';
        const selected = installed && model.name === selectedModel;
        return (
          <div
            key={model.name}
            className={`flex items-center justify-between gap-3 rounded-lg border p-3 ${selected ? 'border-blue-500 bg-blue-50' : 'border-gray-200'}`}
          >
            <div>
              <p className="text-sm font-medium text-gray-900">{model.languages}</p>
              <p className="text-xs text-gray-500">{model.size_mb} MB</p>
            </div>
            <div className="flex shrink-0 items-center gap-2">
              {progress !== null && <span className="text-sm text-gray-600">Downloading {progress}%</span>}
              {progress === null && !installed && (
                <Button size="sm" variant="outline" onClick={() => download(model)}>
                  <Download className="h-4 w-4" /> Download
                </Button>
              )}
              {selected && (
                <span className="flex items-center gap-1 text-sm text-blue-700">
                  <Check className="h-4 w-4" /> In use
                </span>
              )}
              {installed && !selected && (
                <>
                  <Button size="sm" onClick={() => select(model)}>Use</Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    aria-label={`Delete ${model.languages}`}
                    onClick={() => remove(model)}
                  >
                    <Trash2 className="h-4 w-4" />
                  </Button>
                </>
              )}
            </div>
          </div>
        );
      })}
    </div>
  );
}
