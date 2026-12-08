'use client';

import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Check, Download, Loader2, Pencil, Trash2, X } from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Progress } from '@/components/ui/progress';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { speakerService, type VoiceProfile } from '@/services/speakerService';
import { useDiarizationModels } from '@/hooks/useDiarizationModels';
import { validateSpeakerName } from '@/lib/speakers';
import { formatSpeechDuration, formatUpdatedLabel } from '@/lib/voice-profiles';

const CARD = 'bg-white rounded-lg border border-gray-200 p-6 shadow-sm';

function errorText(err: unknown, fallback: string): string {
  const text = typeof err === 'string' ? err : err instanceof Error ? err.message : '';
  return text || fallback;
}

/** Settings > Speakers: the user's display name, saved voices, and the speaker models. */
export function SpeakerSettings() {
  return (
    <div className="space-y-6">
      <YourNameCard />
      <SavedVoicesCard />
      <SpeakerModelsCard />
    </div>
  );
}

function YourNameCard() {
  const [savedName, setSavedName] = useState('');
  const [draft, setDraft] = useState('');
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);

  useEffect(() => {
    let cancelled = false;
    speakerService
      .getUserDisplayName()
      .then((name) => {
        if (cancelled) return;
        setSavedName(name ?? '');
        setDraft(name ?? '');
      })
      .catch((err) => {
        if (!cancelled) {
          console.error('Failed to load display name:', err);
          setError('Could not load your name');
        }
      })
      .finally(() => { if (!cancelled) setLoaded(true); });
    return () => { cancelled = true; };
  }, []);

  const commit = useCallback(async () => {
    if (savingRef.current) return;
    const name = validateSpeakerName(draft);
    if (!name) {
      setError('Name cannot be empty');
      return;
    }
    if (name === savedName) {
      setDraft(name);
      setError(null);
      return;
    }
    savingRef.current = true;
    setSaving(true);
    try {
      await speakerService.setUserDisplayName(name);
      setSavedName(name);
      setDraft(name);
      setError(null);
      toast.success('Name saved');
    } catch (err) {
      console.error('Failed to save display name:', err);
      setError(errorText(err, 'Could not save your name'));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }, [draft, savedName]);

  return (
    <div className={CARD}>
      <h3 className="text-lg font-semibold text-gray-900 mb-2">Your name</h3>
      <div className="space-y-2 max-w-sm">
        <Input
          id="speaker-display-name"
          aria-label="Your name"
          value={draft}
          maxLength={80}
          disabled={!loaded || saving}
          placeholder="Me"
          onChange={(e) => {
            setDraft(e.target.value);
            setError(null);
          }}
          onBlur={() => { void commit(); }}
          onKeyDown={(e) => {
            if (e.key === 'Enter') e.currentTarget.blur();
            if (e.key === 'Escape') {
              setDraft(savedName);
              setError(null);
            }
          }}
        />
        {error ? (
          <p className="text-xs text-red-600" role="alert">{error}</p>
        ) : (
          <p className="text-xs text-gray-500">Used for your microphone in calls</p>
        )}
      </div>
    </div>
  );
}

function SavedVoicesCard() {
  const [profiles, setProfiles] = useState<VoiceProfile[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [editingId, setEditingId] = useState<VoiceProfile['id'] | null>(null);
  const [draft, setDraft] = useState('');
  const [editError, setEditError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<VoiceProfile['id'] | null>(null);
  const [pendingDelete, setPendingDelete] = useState<VoiceProfile | null>(null);

  const load = useCallback(async () => {
    try {
      setProfiles(await speakerService.listVoiceProfiles());
      setLoadError(null);
    } catch (err) {
      console.error('Failed to load saved voices:', err);
      setLoadError(errorText(err, 'Could not load saved voices'));
      setProfiles((prev) => prev ?? []);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const startEdit = (profile: VoiceProfile) => {
    setEditingId(profile.id);
    setDraft(profile.name);
    setEditError(null);
  };

  const saveEdit = async (profile: VoiceProfile) => {
    const name = validateSpeakerName(draft);
    if (!name) {
      setEditError('Name cannot be empty');
      return;
    }
    if (name === profile.name) {
      setEditingId(null);
      return;
    }
    setBusyId(profile.id);
    try {
      await speakerService.renameVoiceProfile(profile.id, name);
      setEditingId(null);
      await load();
    } catch (err) {
      setEditError(errorText(err, 'Could not rename this voice'));
    } finally {
      setBusyId(null);
    }
  };

  const confirmDelete = async () => {
    const profile = pendingDelete;
    if (!profile) return;
    setBusyId(profile.id);
    try {
      await speakerService.deleteVoiceProfile(profile.id);
      setPendingDelete(null);
      toast.success(`Deleted ${profile.name}`);
      await load();
    } catch (err) {
      toast.error('Could not delete voice', { description: errorText(err, 'Unknown error') });
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className={CARD}>
      <h3 className="text-lg font-semibold text-gray-900 mb-2">Saved voices</h3>
      <p className="text-sm text-gray-600 mb-4">
        Voices Meetily has learned, so the same person is recognised in later meetings.
      </p>

      {profiles === null ? (
        <div className="flex items-center gap-2 text-sm text-gray-500">
          <Loader2 className="h-4 w-4 animate-spin" />
          Loading saved voices...
        </div>
      ) : profiles.length === 0 ? (
        <div className="rounded-lg border border-dashed border-gray-300 bg-gray-50 p-4 text-sm text-gray-600">
          {loadError ? (
            <span className="text-red-600">{loadError}</span>
          ) : (
            <>
              No saved voices yet. When you rename a speaker in a meeting, Meetily saves their voice here and
              labels them by name in future meetings.
            </>
          )}
        </div>
      ) : (
        <ul className="divide-y divide-gray-100 rounded-lg border border-gray-200">
          {profiles.map((profile) => {
            const editing = editingId === profile.id;
            const busy = busyId === profile.id;
            return (
              <li key={String(profile.id)} className="flex items-center gap-3 px-4 py-3">
                <div className="min-w-0 flex-1">
                  {editing ? (
                    <div className="space-y-1">
                      <Input
                        autoFocus
                        aria-label={`Rename ${profile.name}`}
                        value={draft}
                        maxLength={80}
                        disabled={busy}
                        onChange={(e) => {
                          setDraft(e.target.value);
                          setEditError(null);
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') void saveEdit(profile);
                          if (e.key === 'Escape') setEditingId(null);
                        }}
                      />
                      {editError && <p className="text-xs text-red-600" role="alert">{editError}</p>}
                    </div>
                  ) : (
                    <>
                      <p className="truncate text-sm font-medium text-gray-900">{profile.name}</p>
                      <p className="text-xs text-gray-500">
                        {formatSpeechDuration(profile.total_seconds)} of speech
                        {' · '}
                        {formatUpdatedLabel(profile.updated_at)}
                      </p>
                      {profile.needs_relearning && (
                        <p className="text-xs text-amber-700">
                          Needs re-learning: name this person in a new meeting to teach the app their voice again.
                        </p>
                      )}
                    </>
                  )}
                </div>
                {editing ? (
                  <div className="flex gap-1">
                    <Button
                      size="icon"
                      variant="ghost"
                      title="Save"
                      aria-label="Save name"
                      disabled={busy}
                      onClick={() => { void saveEdit(profile); }}
                    >
                      {busy ? <Loader2 className="h-4 w-4 animate-spin" /> : <Check className="h-4 w-4" />}
                    </Button>
                    <Button
                      size="icon"
                      variant="ghost"
                      title="Cancel"
                      aria-label="Cancel rename"
                      disabled={busy}
                      onClick={() => setEditingId(null)}
                    >
                      <X className="h-4 w-4" />
                    </Button>
                  </div>
                ) : (
                  <div className="flex gap-1">
                    <Button
                      size="icon"
                      variant="ghost"
                      title="Rename"
                      aria-label={`Rename ${profile.name}`}
                      disabled={busy}
                      onClick={() => startEdit(profile)}
                    >
                      <Pencil className="h-4 w-4" />
                    </Button>
                    <Button
                      size="icon"
                      variant="ghost"
                      title="Delete"
                      aria-label={`Delete ${profile.name}`}
                      disabled={busy}
                      onClick={() => setPendingDelete(profile)}
                    >
                      <Trash2 className="h-4 w-4 text-red-600" />
                    </Button>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <Dialog open={pendingDelete !== null} onOpenChange={(open) => { if (!open && busyId === null) setPendingDelete(null); }}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>Delete saved voice?</DialogTitle>
            <DialogDescription>
              Meetily will forget {pendingDelete?.name ?? 'this voice'} and will no longer label them by name in new
              meetings. Labels already in saved meetings stay as they are.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" disabled={busyId !== null} onClick={() => setPendingDelete(null)}>
              Cancel
            </Button>
            <Button variant="destructive" disabled={busyId !== null} onClick={() => { void confirmDelete(); }}>
              {busyId !== null && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
              Delete
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function SpeakerModelsCard() {
  const models = useDiarizationModels(true);

  // Nothing to show once the models are in place (or while the first check runs).
  if (models.state === 'ready' || models.state === 'checking') return null;

  return (
    <div className={CARD}>
      <h3 className="text-lg font-semibold text-gray-900 mb-2">Speaker models</h3>
      <p className="text-sm text-gray-600 mb-4">
        Identifying speakers needs a small set of models (about 17 MB). They run on this device; no audio leaves
        your computer.
      </p>
      {models.state === 'downloading' && (
        <div className="space-y-1 mb-3">
          <Progress value={models.percent} />
          <p className="text-xs text-gray-500">Downloading... {Math.round(models.percent)}%</p>
        </div>
      )}
      {models.error && <p className="mb-3 text-sm text-red-600">{models.error}</p>}
      <Button onClick={() => { void models.download(); }} disabled={models.state === 'downloading'}>
        {models.state === 'downloading' ? (
          <Loader2 className="mr-2 h-4 w-4 animate-spin" />
        ) : (
          <Download className="mr-2 h-4 w-4" />
        )}
        {models.error ? 'Retry download' : 'Download speaker models'}
      </Button>
    </div>
  );
}
