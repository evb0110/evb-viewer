import { computed, inject, provide, type ComputedRef, type InjectionKey } from 'vue';

export interface IAppFormFieldContext {
    /** The id of the control the field's `<label for>` names. */
    id: ComputedRef<string>;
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
 * on the control wins.
 */
export function useAppFormField(explicitId: () => string | undefined) {
    const field = inject(APP_FORM_FIELD_KEY, null);
    const fallbackId = useId();
    return {
        id: computed(() => explicitId() ?? field?.id.value ?? fallbackId),
        describedBy: computed(() => field?.describedBy.value),
        invalid: computed(() => field?.invalid.value ?? false),
    };
}
