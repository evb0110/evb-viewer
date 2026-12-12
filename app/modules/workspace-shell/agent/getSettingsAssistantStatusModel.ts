import type { IAssistantInstanceStatus } from '@contracts/assistant';

export type TSettingsAssistantStatusTone = 'disabled' | 'checking' | 'ready' | 'warning' | 'error';

/** Adapted from T3 Code apps/web/src/components/settings/providerStatus.ts (1feecb3713), MIT. */
export function formatSettingsAssistantVersion(version: string | null | undefined) {
    if (!version) {
        return null;
    }
    return /^\d/u.test(version) ? `v${version}` : version;
}

/** Adapted from T3 Code apps/web/src/components/settings/providerStatus.ts (1feecb3713), MIT. */
export function getSettingsAssistantStatusModel(status: IAssistantInstanceStatus | null) {
    if (!status || status.state === 'checking') {
        return {
            tone: 'checking' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.statusChecking' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status?.message ?? '',
            icon: 'i-ph-circle-notch' as const,
            versionLabel: formatSettingsAssistantVersion(status?.version),
        };
    }
    if (!status.enabled || status.state === 'disabled') {
        return {
            tone: 'disabled' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.stateDisabled' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status.message ?? '',
            icon: 'i-ph-warning-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    if (status.state === 'missing') {
        return {
            tone: 'error' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.statusNotFound' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status.message ?? '',
            icon: 'i-ph-warning-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    if (status.auth === 'unauthenticated') {
        return {
            tone: 'warning' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.statusNotAuthenticated' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status.message ?? '',
            icon: 'i-ph-warning-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    if (status.state === 'warning') {
        return {
            tone: 'warning' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.statusNeedsAttention' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status.message ?? '',
            icon: 'i-ph-warning-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    if (status.state === 'error') {
        return {
            tone: 'error' as TSettingsAssistantStatusTone,
            label: { key: 'assistant.statusUnavailable' as const },
            authMethodKey: null as 'assistant.authCustomEndpoint' | null,
            authMethod: null as string | null,
            message: status.message ?? '',
            icon: 'i-ph-warning-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    if (status.auth === 'authenticated') {
        const authMethodKey = status.customEndpoint ? ('assistant.authCustomEndpoint' as const) : null;
        const authMethod = authMethodKey ? null : (status.authLabel ?? null);
        return {
            tone: 'ready' as TSettingsAssistantStatusTone,
            label: {
                key:
                    authMethodKey || authMethod
                        ? ('assistant.statusAuthenticatedWith' as const)
                        : ('assistant.statusAuthenticated' as const),
            },
            authMethodKey,
            authMethod,
            message: status.message ?? '',
            icon: 'i-ph-check-circle' as const,
            versionLabel: formatSettingsAssistantVersion(status.version),
        };
    }
    return {
        tone: 'ready' as TSettingsAssistantStatusTone,
        label: { key: 'assistant.statusAvailable' as const },
        authMethodKey: null as 'assistant.authCustomEndpoint' | null,
        authMethod: null as string | null,
        message: status.message ?? '',
        icon: 'i-ph-check-circle' as const,
        versionLabel: formatSettingsAssistantVersion(status.version),
    };
}

export type TSettingsAssistantCopy = ReturnType<typeof getSettingsAssistantStatusModel>['label'];
