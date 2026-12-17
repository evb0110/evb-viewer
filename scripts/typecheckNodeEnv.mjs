import { resolveHostResourceBudget } from './lib/host-resource-budget.mjs';

const MAX_OLD_SPACE_OPTION_PATTERN = /(?:^|\s)--max-old-space-size(?:=|\s+)\d+(?=\s|$)/u;

/**
 * @param {NodeJS.ProcessEnv} [env]
 * @param {number} [heapMb]
 */
export function withNodeHeap(env = process.env, heapMb = resolveHostResourceBudget({ env }).typecheckNodeHeapMb) {
    const nodeOptions = env.NODE_OPTIONS?.trim() ?? '';
    if (MAX_OLD_SPACE_OPTION_PATTERN.test(nodeOptions)) {
        return { ...env };
    }

    return {
        ...env,
        NODE_OPTIONS: [nodeOptions, `--max-old-space-size=${heapMb}`].filter(Boolean).join(' '),
    };
}

export const withTypecheckNodeHeap = withNodeHeap;
