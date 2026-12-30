'use client';

import React from 'react';
import { X, Info, Shield } from 'lucide-react';

interface AnalyticsDataModalProps {
  isOpen: boolean;
  onClose: () => void;
  onConfirmDisable: () => void;
}

export default function AnalyticsDataModal({ isOpen, onClose, onConfirmDisable }: AnalyticsDataModalProps) {
  if (!isOpen) return null;

  return (
    <div className="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50">
      <div className="bg-white rounded-lg shadow-xl max-w-2xl w-full mx-4 max-h-[90vh] overflow-y-auto">
        {/* Header */}
        <div className="flex items-center justify-between p-6 border-b border-gray-200">
          <div className="flex items-center gap-3">
            <Shield className="w-6 h-6 text-blue-600" />
            <h2 className="text-xl font-semibold text-gray-900">Què recull l'analítica</h2>
          </div>
          <button
            onClick={onClose}
            className="text-gray-400 hover:text-gray-600 transition-colors"
          >
            <X className="w-5 h-5" />
          </button>
        </div>

        {/* Content */}
        <div className="p-6 space-y-6">
          {/* Privacy Notice */}
          <div className="bg-green-50 border border-green-200 rounded-lg p-4">
            <div className="flex items-start gap-3">
              <Info className="w-5 h-5 text-green-600 mt-0.5 flex-shrink-0" />
              <div className="text-sm text-green-800">
                <p className="font-semibold mb-1">La teva privadesa està protegida</p>
                <p>L'analítica està desactivada per defecte. Si l'actives, recollim <strong>només dades d'ús anònimes</strong>. No es recull mai el contingut de les reunions, els noms, els camins de fitxer ni informació personal.</p>
              </div>
            </div>
          </div>

          {/* Data Categories */}
          <div className="space-y-4">
            <h3 className="text-lg font-semibold text-gray-900">Dades que recollim si l'actives:</h3>

            {/* Model Preferences */}
            <div className="border border-gray-200 rounded-lg p-4">
              <h4 className="font-semibold text-gray-900 mb-2">1. Preferències de model</h4>
              <ul className="text-sm text-gray-700 space-y-1 ml-4">
                <li>• Model de transcripció (per exemple, «Whisper large-v3», «Parakeet»)</li>
                <li>• Model de resum (per exemple, «Llama 3.2», «Claude Sonnet»)</li>
                <li>• Proveïdor del model (per exemple, «Local», «Ollama», «OpenRouter»)</li>
              </ul>
              <p className="text-xs text-gray-500 mt-2 italic">Ens ajuda a saber quins models es fan servir més</p>
            </div>

            {/* Meeting Metrics */}
            <div className="border border-gray-200 rounded-lg p-4">
              <h4 className="font-semibold text-gray-900 mb-2">2. Mètriques anònimes de les reunions</h4>
              <ul className="text-sm text-gray-700 space-y-1 ml-4">
                <li>• Durada de la gravació (per exemple, «125 segons»)</li>
                <li>• Durada de les pauses (per exemple, «5 segons»)</li>
                <li>• Nombre de segments de la transcripció</li>
                <li>• Nombre de fragments d'àudio processats</li>
              </ul>
              <p className="text-xs text-gray-500 mt-2 italic">Ens ajuda a optimitzar el rendiment i a entendre l'ús</p>
            </div>

            {/* Device Types */}
            <div className="border border-gray-200 rounded-lg p-4">
              <h4 className="font-semibold text-gray-900 mb-2">3. Tipus de dispositiu (no els noms)</h4>
              <ul className="text-sm text-gray-700 space-y-1 ml-4">
                <li>• Tipus de micròfon: «Bluetooth», «amb cable» o «desconegut»</li>
                <li>• Tipus d'àudio del sistema: «Bluetooth», «amb cable» o «desconegut»</li>
              </ul>
              <p className="text-xs text-gray-500 mt-2 italic">Ens ajuda a millorar la compatibilitat, no a conèixer el nom dels dispositius</p>
            </div>

            {/* Usage Patterns */}
            <div className="border border-gray-200 rounded-lg p-4">
              <h4 className="font-semibold text-gray-900 mb-2">4. Patrons d'ús de l'aplicació</h4>
              <ul className="text-sm text-gray-700 space-y-1 ml-4">
                <li>• Inici i tancament de l'aplicació</li>
                <li>• Durada de la sessió</li>
                <li>• Ús de funcions (per exemple, «s'ha canviat la configuració»)</li>
                <li>• Errors (ens ajuda a corregir-los)</li>
              </ul>
              <p className="text-xs text-gray-500 mt-2 italic">Ens ajuda a millorar l'experiència</p>
            </div>

            {/* Platform Info */}
            <div className="border border-gray-200 rounded-lg p-4">
              <h4 className="font-semibold text-gray-900 mb-2">5. Informació de la plataforma</h4>
              <ul className="text-sm text-gray-700 space-y-1 ml-4">
                <li>• Sistema operatiu (per exemple, «macOS», «Windows»)</li>
                <li>• Versió de l'aplicació (inclosa automàticament)</li>
                <li>• Arquitectura (per exemple, «x86_64», «aarch64»)</li>
              </ul>
              <p className="text-xs text-gray-500 mt-2 italic">Ens ajuda a prioritzar les plataformes</p>
            </div>
          </div>

          {/* What We DON'T Collect */}
          <div className="bg-red-50 border border-red-200 rounded-lg p-4">
            <h4 className="font-semibold text-red-900 mb-2">Què no recollim:</h4>
            <ul className="text-sm text-red-800 space-y-1 ml-4">
              <li>• ❌ Noms o títols de les reunions</li>
              <li>• ❌ Noms de fitxer, camins o carpetes de reunions</li>
              <li>• ❌ Transcripcions o contingut de les reunions</li>
              <li>• ❌ Gravacions d'àudio</li>
              <li>• ❌ Noms de dispositiu (només el tipus: Bluetooth o amb cable)</li>
              <li>• ❌ Informació personal</li>
              <li>• ❌ Cap dada identificable</li>
            </ul>
          </div>

          {/* Example Event */}
          <div className="bg-gray-50 border border-gray-200 rounded-lg p-4">
            <h4 className="font-semibold text-gray-900 mb-2">Exemple d'esdeveniment:</h4>
            <pre className="text-xs text-gray-700 overflow-x-auto">
              {`{
  "event": "meeting_ended",
  "app_version": "0.4.1",
  "transcription_provider": "parakeet",
  "transcription_model": "parakeet-tdt-0.6b-v3-int8",
  "summary_provider": "ollama",
  "summary_model": "llama3.2:latest",
  "total_duration_seconds": "125.5",
  "microphone_device_type": "Wired",
  "system_audio_device_type": "Bluetooth",
  "chunks_processed": "150",
  "had_fatal_error": "false"
}`}
            </pre>
          </div>
        </div>

        {/* Footer */}
        <div className="flex items-center justify-between gap-4 p-6 border-t border-gray-200 bg-gray-50">
          <button
            onClick={onClose}
            className="px-4 py-2 text-gray-700 bg-white border border-gray-300 rounded-md hover:bg-gray-50 transition-colors"
          >
            Mantén les analítiques activades
          </button>
          <button
            onClick={onConfirmDisable}
            className="px-4 py-2 text-white bg-red-600 rounded-md hover:bg-red-700 transition-colors"
          >
            Confirma: desactiva les analítiques
          </button>
        </div>
      </div>
    </div>
  );
}
