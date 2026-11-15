'use client';

import React from 'react';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';

interface ConsentDialogProps {
  open: boolean;
  title: string;
  description: string;
  acceptLabel?: string;
  busy?: boolean;
  onAccept: () => void;
  onCancel: () => void;
}

/**
 * Reusable "allow sending data to a cloud service" prompt. Closing it any way other than the
 * accept button counts as cancel, so a consent is never granted by accident.
 */
export function ConsentDialog({
  open,
  title,
  description,
  acceptLabel = 'Allow',
  busy = false,
  onAccept,
  onCancel,
}: ConsentDialogProps) {
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) onCancel(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={onCancel} disabled={busy}>Cancel</Button>
          <Button onClick={onAccept} disabled={busy}>{acceptLabel}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
