export type CloudTranscriptionProviderId = 'openai' | 'groq';

interface CloudTranscriptionProvider {
  name: string;
  models: string[];
  apiKeyUrl: string;
}

/** Keep in sync with CLOUD_SERVICES in src-tauri/src/audio/transcription/cloud_provider.rs */
export const CLOUD_TRANSCRIPTION_PROVIDERS: Record<CloudTranscriptionProviderId, CloudTranscriptionProvider> = {
  openai: {
    name: 'OpenAI',
    models: ['gpt-transcribe'],
    apiKeyUrl: 'https://platform.openai.com/api-keys',
  },
  groq: {
    name: 'Groq',
    models: ['whisper-large-v3-turbo', 'whisper-large-v3'],
    apiKeyUrl: 'https://console.groq.com/keys',
  },
};

export const CLOUD_TRANSCRIPTION_PROVIDER_IDS = Object.keys(
  CLOUD_TRANSCRIPTION_PROVIDERS
) as CloudTranscriptionProviderId[];

export function isCloudTranscriptionProvider(
  provider: string | null | undefined
): provider is CloudTranscriptionProviderId {
  return CLOUD_TRANSCRIPTION_PROVIDER_IDS.some((id) => id === provider);
}

/** The requested model when the provider offers it, otherwise the provider's default. */
export function resolveCloudTranscriptionModel(
  provider: CloudTranscriptionProviderId,
  model: string | null | undefined
): string {
  const { models } = CLOUD_TRANSCRIPTION_PROVIDERS[provider];
  return model && models.includes(model) ? model : models[0];
}
