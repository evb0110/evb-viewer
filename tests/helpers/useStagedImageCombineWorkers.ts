import { join } from 'node:path';
import { inject, vi } from 'vitest';

vi.mock('@node-runtime/resolveImageCombineWorkerPath', () => ({
    resolveImageCombineWorkerPath: (fileName: string) => join(inject('imageCombineWorkerDir'), fileName),
}));
