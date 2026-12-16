import { totalmem } from 'node:os';

const MIB = 1024 * 1024;
const MIN_TEST_HOST_RAM_MB = 512;
const MAX_TEST_HOST_RAM_MB = 1024 * 1024;

/**
 * Returns OS physical RAM in bytes, honoring the automation-gated
 * `EVB_TEST_HOST_RAM_MB` override only when `EVB_AUTOMATION_USER_DATA_DIR` is
 * also set so production sessions always read live host memory.
 */
export function resolveEffectiveHostTotalRamBytes(env: NodeJS.ProcessEnv = process.env, readTotalmem: () => number = totalmem): number {
    if (env.EVB_AUTOMATION_USER_DATA_DIR?.trim()) {
        const raw = env.EVB_TEST_HOST_RAM_MB?.trim();
        if (raw && /^\d+$/u.test(raw)) {
            const mb = Number.parseInt(raw, 10);
            if (Number.isSafeInteger(mb) && mb >= MIN_TEST_HOST_RAM_MB && mb <= MAX_TEST_HOST_RAM_MB) {
                return mb * MIB;
            }
        }
    }
    return readTotalmem();
}
