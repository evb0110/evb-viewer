import {describe, expect, it} from 'vitest';
import {getSettingsAssistantStatusModel} from '@app/modules/workspace-shell/agent/getSettingsAssistantStatusModel';
import {createAssistantInstance} from '@tests/helpers/createAgentAssistantStatus';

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
    it('shows a checking status before an instance snapshot arrives', () => {
        expect(getSettingsAssistantStatusModel(null).label.key).toBe('assistant.statusChecking');
    });
    it('formats authenticated method and version labels in T3 style', () => {
        const apiKeyModel = getSettingsAssistantStatusModel(
            createAssistantInstance({
                state: 'ready',
                auth: 'authenticated',
                authLabel: 'OpenAI API Key',
                version: '0.172.0',
            }),
        );
        expect(apiKeyModel).toMatchObject({
            tone: 'ready',
            label: {key: 'assistant.statusAuthenticatedWith'},
            authMethod: 'OpenAI API Key',
            versionLabel: 'v0.172.0',
        });

        const proxyModel = getSettingsAssistantStatusModel(
            createAssistantInstance({
                state: 'ready',
                auth: 'authenticated',
                customEndpoint: true,
                version: '2.1.332',
            }),
        );
        expect(proxyModel).toMatchObject({
            tone: 'ready',
            label: {key: 'assistant.statusAuthenticatedWith'},
            authMethodKey: 'assistant.authCustomEndpoint',
            versionLabel: 'v2.1.332',
        });
    });
});
