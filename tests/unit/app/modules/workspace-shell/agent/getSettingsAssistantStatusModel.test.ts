import { describe, expect, it } from 'vitest';
import { getSettingsAssistantStatusModel } from '@app/modules/workspace-shell/agent/getSettingsAssistantStatusModel';
import { createAssistantInstance } from '@tests/helpers/createAgentAssistantStatus';

describe('settings instance status', () => {
    it('preserves the provider message verbatim for display beside its own state', () => {
        const model = getSettingsAssistantStatusModel(
            createAssistantInstance({
                state: 'error',
                message: 'EXACT initialization\nfailure',
            }),
        );
        expect(model.label.key).toBe('assistant.statusUnavailable');
        expect(model.tone).toBe('error');
        expect(model.message).toBe('EXACT initialization\nfailure');
    });
});
