import { describe, expect, it } from 'vitest';
import { getAssistantPreferredModelId } from '@contracts/agentModels';

describe('assistant model defaults', () => {
    it('resolves preferred families from model metadata before using the first model', () => {
        expect(
            getAssistantPreferredModelId(
                [
                    {
                        id: 'first-runtime-model',
                        label: 'First runtime model',
                    },
                    {
                        id: 'runtime-opus',
                        label: 'Runtime Opus 4.9',
                    },
                ],
                'opus',
            ),
        ).toBe('runtime-opus');
    });
});
