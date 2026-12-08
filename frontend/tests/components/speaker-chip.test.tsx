import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originals = await Promise.all(['../../src/components/ui/popover'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const Passthrough = ({ children }: any) => <>{children}</>;
mock.module('../../src/components/ui/popover', () => ({
  Popover: Passthrough, PopoverTrigger: Passthrough, PopoverContent: () => null,
}));
const { SpeakerChip, RENAME_LOCKED_TOOLTIP } = await import('../../src/components/SpeakerChip');

const render = async (props: Record<string, unknown>) => {
  let renderer!: ReturnType<typeof create>;
  await act(async () => { renderer = create(<SpeakerChip speaker="Speaker 2" {...props} />); });
  return renderer;
};

test('a chip with a rename handler is a button', async () => {
  const r = await render({ onRename: () => {} });
  expect(r.root.findAllByType('button')).toHaveLength(1);
});

test('while speakers are being identified the chip is not interactive and says why', async () => {
  const r = await render({ onRename: () => {}, renameLocked: true });
  expect(r.root.findAllByType('button')).toHaveLength(0);
  const chip = r.root.findByType('span');
  expect(chip.props.title).toBe('Labelling speakers…');
  expect(RENAME_LOCKED_TOOLTIP).toBe('Labelling speakers…');
  expect(chip.props['aria-disabled']).toBe('true');
});

test('a chip without a rename handler stays a plain label', async () => {
  const r = await render({});
  expect(r.root.findAllByType('button')).toHaveLength(0);
  expect(r.root.findByType('span').props.title).toBeUndefined();
});
