/** Tone of a control: `primary` is the brand accent; status tones name an outcome. */
export type TControlColor = 'primary' | 'neutral' | 'success' | 'info' | 'warning' | 'error';

/** How strongly a button or badge paints its tone. */
export type TControlVariant = 'solid' | 'outline' | 'soft' | 'subtle' | 'ghost' | 'link';

export type TControlSize = 'xs' | 'sm' | 'md' | 'lg' | 'xl';

/** The props a toast action or a declarative button list passes to `AppButton`. */
export interface IAppButtonProps {
    label?: string | undefined;
    icon?: string | undefined;
    trailingIcon?: string | undefined;
    color?: TControlColor | undefined;
    variant?: TControlVariant | undefined;
    size?: TControlSize | undefined;
    square?: boolean | undefined;
    block?: boolean | undefined;
    loading?: boolean | undefined;
    loadingIcon?: string | undefined;
    disabled?: boolean | undefined;
    type?: 'button' | 'submit' | 'reset' | undefined;
}

/** One option of a select or radio group. */
export interface IAppChoiceItem<TValue extends string | number = string | number> {
    label?: string | undefined;
    value: TValue;
    description?: string | undefined;
    icon?: string | undefined;
    disabled?: boolean | undefined;
    class?: string | undefined;
}

/** One entry of a dropdown menu; a nested array starts a separated group. */
export interface IAppMenuItem {
    label?: string | undefined;
    icon?: string | undefined;
    trailingIcon?: string | undefined;
    kbds?: readonly string[] | undefined;
    type?: 'label' | 'separator' | 'checkbox' | 'link' | undefined;
    color?: TControlColor | undefined;
    checked?: boolean | undefined;
    disabled?: boolean | undefined;
    loading?: boolean | undefined;
    /** Names the `#<slot>`, `#<slot>-leading`, `#<slot>-label` and `#<slot>-trailing` templates that render this item. */
    slot?: string | undefined;
    class?: string | undefined;
    /** Extra attributes for the item element, such as `data-*` automation hooks. */
    attributes?: Readonly<Record<string, string>> | undefined;
    children?: readonly IAppMenuItem[] | readonly (readonly IAppMenuItem[])[] | undefined;
    onSelect?: ((event: Event) => void) | undefined;
    onUpdateChecked?: ((checked: boolean) => void) | undefined;
}

/** Anything Vue's `class` binding accepts. */
export type TClassValue = string | false | null | undefined | Readonly<Record<string, boolean | undefined>> | readonly TClassValue[];
