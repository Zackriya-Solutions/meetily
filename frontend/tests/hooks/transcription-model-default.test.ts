import { expect, test } from 'bun:test';
import { DEFAULT_PARAKEET_MODEL } from '../../src/constants/modelDefaults';
import { PARAKEET_MLX_MODEL, preferredParakeetModel } from '../../src/lib/parakeet';

const lightning = { name: DEFAULT_PARAKEET_MODEL };
const mlx = { name: PARAKEET_MLX_MODEL };

test('new setups prefer MLX when the packaged backend offers it', () => {
  expect(preferredParakeetModel([lightning, mlx])).toBe(mlx.name);
  expect(preferredParakeetModel([lightning])).toBe(lightning.name);
  expect(preferredParakeetModel([lightning, mlx], lightning.name)).toBe(lightning.name);
  expect(preferredParakeetModel([lightning], mlx.name)).toBe(lightning.name);
});
