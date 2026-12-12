import * as v from 'valibot';
import { ASSISTANT_SELECTION_SCHEMA, type IAssistantInstanceStatus, type IAssistantSelection } from '@contracts/assistant';
import { STORAGE_KEYS } from '@app/constants/storageKeys';

export function readAssistantSelectionPreference(storage: Storage | undefined): IAssistantSelection | null {
    if (!storage) {
        return null;
    }
    try {
        const stored = storage.getItem(STORAGE_KEYS.ASSISTANT_SELECTION);
        if (stored) {
            const parsed = v.safeParse(ASSISTANT_SELECTION_SCHEMA, JSON.parse(stored));
            if (parsed.success) {
                return parsed.output;
            }
        }
        const old: unknown = JSON.parse(storage.getItem(STORAGE_KEYS.ASSISTANT_SELECTION_LEGACY) ?? 'null');
        if (typeof old !== 'object' || old === null || !('provider' in old)) {
            return null;
        }
        if (old.provider !== 'codex' && old.provider !== 'claude') {
            return null;
        }
        const model: unknown =
            'model' in old && typeof old.model === 'string'
                ? old.model
                : 'modelsByProvider' in old &&
                    typeof old.modelsByProvider === 'object' &&
                    old.modelsByProvider !== null &&
                    old.provider in old.modelsByProvider
                  ? Reflect.get(old.modelsByProvider, old.provider)
                  : '';
        return {
            instanceId: old.provider,
            model: typeof model === 'string' ? model : '',
            effort: 'medium',
            speedMode: 'standard',
        };
    } catch {
        return null;
    }
}

export function persistAssistantSelection(storage: Storage | undefined, selection: IAssistantSelection) {
    try {
        storage?.setItem(STORAGE_KEYS.ASSISTANT_SELECTION, JSON.stringify(selection));
    } catch (error) {
        return { error };
    }
    return undefined;
}

function visibleModelsForInstance(instance: IAssistantInstanceStatus) {
    if (!instance.hiddenModels?.length) {
        return instance.models;
    }
    const hidden = new Set(instance.hiddenModels);
    return instance.models.filter((item) => item.isCustom || !hidden.has(item.id));
}

export function resolveAssistantSelection(
    selection: IAssistantSelection | null,
    instances: IAssistantInstanceStatus[],
    fallback: IAssistantSelection | null,
): IAssistantSelection | null {
    const hasUsableModels = (item: IAssistantInstanceStatus) => item.models.length === 0 || visibleModelsForInstance(item).length > 0;
    const instance =
        instances.find((item) => item.id === selection?.instanceId) ??
        instances.find((item) => item.id === fallback?.instanceId && item.enabled && hasUsableModels(item)) ??
        instances.find((item) => item.enabled && hasUsableModels(item)) ??
        instances.find((item) => item.id === fallback?.instanceId && item.enabled) ??
        instances.find((item) => item.enabled);
    if (!instance) {
        return null;
    }
    const preferred = selection?.instanceId === instance.id ? selection : fallback;
    const visibleModels = visibleModelsForInstance(instance);
    if (instance.models.length > 0 && visibleModels.length === 0) {
        return {
            instanceId: instance.id,
            model: '',
            effort: preferred?.effort ?? 'medium',
            speedMode: 'standard',
        };
    }
    const model =
        visibleModels.find((item) => item.id === preferred?.model) ??
        visibleModels.find((item) => item.id === instance.defaultModel) ??
        visibleModels[0];
    const efforts = model?.reasoningEfforts ?? [];
    const effort =
        efforts.find((item) => item.id === preferred?.effort)?.id ??
        model?.defaultReasoningEffort ??
        efforts.find((item) => item.isDefault)?.id ??
        efforts[0]?.id ??
        preferred?.effort ??
        'medium';
    return {
        instanceId: instance.id,
        model: model?.id ?? (instance.models.length === 0 ? (instance.defaultModel ?? '') : ''),
        effort,
        speedMode:
            preferred?.speedMode === 'fast' && model?.serviceTiers?.some((tier) => tier.id === 'fast' || tier.id === 'priority')
                ? 'fast'
                : 'standard',
    };
}
