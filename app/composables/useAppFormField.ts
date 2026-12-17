import { computed, inject, provide, watch, type ComputedRef, type InjectionKey, type Ref } from 'vue';

export interface IAppFormFieldContext {
    /**
     * The id the field's `<label for>` names. A control with its own `id`
     * writes it here, so the label still names that control.
     */
    id: Ref<string>;
    /** Ids of the hint, help or error text that describe the control. */
    describedBy: ComputedRef<string | undefined>;
    invalid: ComputedRef<boolean>;
}

const APP_FORM_FIELD_KEY: InjectionKey<IAppFormFieldContext> = Symbol('app-form-field');

export function provideAppFormField(context: IAppFormFieldContext) {
    provide(APP_FORM_FIELD_KEY, context);
}

/**
 * A control inside `AppFormField` takes the field's id and description so the
 * visible label, help and error reach assistive technology. An explicit `id`
 * on the control wins and becomes the id the label names.
 */
export function useAppFormField(explicitId: () => string | undefined) {
    const field = inject(APP_FORM_FIELD_KEY, null);
    const fallbackId = useId();
    if (field) {
        watch(
            explicitId,
            (id) => {
                if (id !== undefined) {
                    field.id.value = id;
                }
            },
            { immediate: true },
        );
    }
    return {
        id: computed(() => explicitId() ?? field?.id.value ?? fallbackId),
        describedBy: computed(() => field?.describedBy.value),
        invalid: computed(() => field?.invalid.value ?? false),
    };
}
