import React, { useEffect, useState } from 'react';
import { Info } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { OnboardingContainer } from '../OnboardingContainer';
import { useOnboarding } from '@/contexts/OnboardingContext';
import { CloudTranscriptionSettings } from '@/components/CloudTranscriptionSettings';
import {
  CLOUD_TRANSCRIPTION_PROVIDERS,
  CLOUD_TRANSCRIPTION_PROVIDER_IDS,
  type CloudTranscriptionProviderId,
} from '@/lib/cloud-transcription';
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";

export function SetupOverviewStep() {
  const { goNext, goToStep, completeOnboarding } = useOnboarding();
  const [cloudProvider, setCloudProvider] = useState<CloudTranscriptionProviderId | null>(null);
  const [isMac, setIsMac] = useState(false);

  useEffect(() => {
    const checkPlatform = async () => {
      try {
        const { platform } = await import('@tauri-apps/plugin-os');
        setIsMac(platform() === 'macos');
      } catch (e) {
        setIsMac(navigator.userAgent.includes('Mac'));
      }
    };
    checkPlatform();
  }, []);

  const steps = [
    {
      number: 1,
      type: 'transcription',
      title: 'Download Transcription Engine',
    },
    {
      number: 2,
      type: 'summarization',
      title: 'Download Summarization Engine',
    },
  ];

  const handleContinue = () => {
    goNext();
  };

  // Cloud setup skips the model downloads: only the macOS permissions are left
  const handleCloudSaved = async () => {
    if (isMac) {
      goToStep(4);
      return;
    }
    await completeOnboarding();
    window.location.reload();
  };

  if (cloudProvider) {
    return (
      <OnboardingContainer
        title="Use a Cloud API"
        description="Transcription and summaries run on the provider's servers with your API key. Nothing to download."
        step={2}
        totalSteps={isMac ? 4 : 3}
      >
        <div className="mx-auto w-full max-w-md space-y-6">
          <div className="grid grid-cols-2 gap-2" role="radiogroup" aria-label="Cloud provider">
            {CLOUD_TRANSCRIPTION_PROVIDER_IDS.map((id) => (
              <Button
                key={id}
                type="button"
                role="radio"
                aria-checked={cloudProvider === id}
                variant={cloudProvider === id ? 'default' : 'outline'}
                onClick={() => setCloudProvider(id)}
              >
                {CLOUD_TRANSCRIPTION_PROVIDERS[id].name}
              </Button>
            ))}
          </div>
          <CloudTranscriptionSettings
            provider={cloudProvider}
            saveLabel="Continue"
            onSaved={handleCloudSaved}
          />
          <button
            type="button"
            onClick={() => setCloudProvider(null)}
            className="text-sm text-gray-600 hover:underline"
          >
            Back to local models
          </button>
        </div>
      </OnboardingContainer>
    );
  }

  return (
    <OnboardingContainer
      title="Setup Overview"
      description="Download the Transcription & Summarization AI models to run Meetily on this computer, or use a cloud API with your own key."
      step={2}
      totalSteps={isMac ? 4 : 3}
    >
      <div className="flex flex-col items-center space-y-10">
        {/* Steps Card */}
        <div className="w-full max-w-md bg-white rounded-lg border border-gray-200 p-4">
          <div className="space-y-4">
            {steps.map((step, idx) => {
              return (
                <div
                  key={step.number}
                  className={`flex items-start gap-4 p-1`}
                >
                  <div className="flex-1 ml-1">
                    <h3 className="font-medium text-gray-900 flex items-center gap-2">
                        Step {step.number} :  {step.title}

                        {step.type === "summarization" && (
                            <TooltipProvider>
                            <Tooltip>
                                <TooltipTrigger asChild>
                                <button className="text-gray-400 hover:text-gray-600">
                                    <Info className="w-4 h-4" />
                                </button>
                                </TooltipTrigger>
                                <TooltipContent className="max-w-xs text-sm">
                                You can also select external AI providers like OpenAI, Claude, or
                                Ollama for summary generation in settings.
                                </TooltipContent>
                            </Tooltip>
                            </TooltipProvider>
                        )}
                        </h3>
                  </div>
                </div>
              );
            })}
          </div>
        </div>


        {/* CTA Section */}
        <div className="w-full max-w-xs space-y-4">
          <Button
            onClick={handleContinue}
            className="w-full h-11 bg-gray-900 hover:bg-gray-800 text-white"
          >
            Let's Go
          </Button>
          <Button
            type="button"
            variant="outline"
            onClick={() => setCloudProvider('openai')}
            className="w-full h-11"
          >
            Use a cloud API instead
          </Button>
          <div className="text-center">
            <a
              href="https://github.com/Zackriya-Solutions/meeting-minutes"
              target="_blank"
              rel="noopener noreferrer"
              className="text-xs text-gray-600 hover:underline"
            >
              Report issues on GitHub
            </a>
          </div>
        </div>
      </div>
    </OnboardingContainer>
  );
}
