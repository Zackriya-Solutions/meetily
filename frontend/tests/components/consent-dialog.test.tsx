import React from 'react';
import { afterAll, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const specs = ['../../src/components/ui/dialog', '../../src/components/ui/button'];
const originals = await Promise.all(specs.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

// The dialog primitive is replaced by one that exposes its close request (Escape, overlay
// click, the X button all end in onOpenChange(false)) as a button the test can press.
const Pass = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, onOpenChange, children }: any) => (open ? (
    <div>
      <button data-testid="dismiss" onClick={() => onOpenChange?.(false)}>dismiss</button>
      {children}
    </div>
  ) : null),
  DialogContent: Pass, DialogDescription: Pass, DialogFooter: Pass, DialogHeader: Pass, DialogTitle: Pass,
}));
mock.module('../../src/components/ui/button', () => ({
  Button: ({ children, onClick, disabled }: any) => <button onClick={onClick} disabled={disabled}>{children}</button>,
}));

const { ConsentDialog } = await import('../../src/components/ConsentDialog');

function render(props: { busy?: boolean } = {}) {
  const onAccept = mock(() => {});
  const onCancel = mock(() => {});
  let renderer: ReactTestRenderer | undefined;
  act(() => {
    renderer = create(
      <ConsentDialog open title="Send audio to Deepgram?" description="Audio leaves this device." busy={props.busy}
        onAccept={onAccept} onCancel={onCancel} />,
    );
  });
  const button = (label: string) =>
    renderer!.root.findAll(n => n.type === 'button' && n.children.join('') === label)[0];
  return { onAccept, onCancel, button };
}

describe('cloud consent dialog', () => {
  test('dismissing the dialog any other way counts as cancel, never as consent', () => {
    const { onAccept, onCancel, button } = render();
    act(() => { button('dismiss').props.onClick(); });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onAccept).not.toHaveBeenCalled();
  });

  test('only the accept button grants consent', () => {
    const { onAccept, onCancel, button } = render();
    act(() => { button('Allow').props.onClick(); });
    expect(onAccept).toHaveBeenCalledTimes(1);
    expect(onCancel).not.toHaveBeenCalled();
  });

  test('both buttons are disabled while the consent is being saved', () => {
    const { button } = render({ busy: true });
    expect(button('Allow').props.disabled).toBe(true);
    expect(button('Cancel').props.disabled).toBe(true);
  });
});
