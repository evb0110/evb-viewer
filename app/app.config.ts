const DENSE_FIELD_BASE =
    'min-h-(--app-control-height-sm) rounded-(--app-control-radius) px-2.5 py-1 text-[length:var(--app-text-size-body-sm)]/5 gap-1.5';
const DENSE_FIELD_TEXT_MD = 'md:text-[length:var(--app-text-size-body-sm)]/5';
const DENSE_SELECT_MD_VARIANT = {
    base: DENSE_FIELD_BASE,
    leadingIcon: 'size-4',
    trailingIcon: 'size-4',
    item: 'px-2 py-1.5 text-[length:var(--app-text-size-body-sm)]/5 gap-1.5',
    itemLeadingIcon: 'size-4',
    itemTrailingIcon: 'size-4',
    empty: 'p-2 text-[length:var(--app-text-size-body-sm)]',
} as const;
const DENSE_SELECT_COMPOUND_VARIANTS = [
    {
        leading: true,
        size: 'md',
        class: 'ps-8',
    },
    {
        trailing: true,
        size: 'md',
        class: 'pe-8',
    },
    {
        fixed: false,
        size: 'md',
        class: DENSE_FIELD_TEXT_MD,
    },
] as const;

export default defineAppConfig({
    ui: {
        colors: {
            primary: 'brand',
            neutral: 'zinc',
        },
        dropdownMenu: { slots: { viewport: 'app-scrollbar app-scroll-region--balanced' } },
        icons: {
            arrowDown: 'i-ph-arrow-down',
            arrowLeft: 'i-ph-arrow-left',
            arrowRight: 'i-ph-arrow-right',
            arrowUp: 'i-ph-arrow-up',
            caution: 'i-ph-warning-circle',
            check: 'i-ph-check',
            chevronDoubleLeft: 'i-ph-caret-double-left',
            chevronDoubleRight: 'i-ph-caret-double-right',
            chevronDown: 'i-ph-caret-down',
            chevronLeft: 'i-ph-caret-left',
            chevronRight: 'i-ph-caret-right',
            chevronUp: 'i-ph-caret-up',
            close: 'i-ph-x',
            copy: 'i-ph-copy',
            copyCheck: 'i-ph-check',
            ellipsis: 'i-ph-dots-three',
            error: 'i-ph-x-circle',
            external: 'i-ph-arrow-square-out',
            eye: 'i-ph-eye',
            eyeOff: 'i-ph-eye-slash',
            file: 'i-ph-file',
            folder: 'i-ph-folder',
            folderOpen: 'i-ph-folder-open',
            hash: 'i-ph-hash',
            info: 'i-ph-info',
            loading: 'i-ph-circle-notch',
            menu: 'i-ph-list',
            minus: 'i-ph-minus',
            monitor: 'i-ph-monitor',
            moon: 'i-ph-moon',
            panelClose: 'i-ph-sidebar-simple',
            panelOpen: 'i-ph-sidebar-simple',
            plus: 'i-ph-plus',
            reload: 'i-ph-arrows-clockwise',
            search: 'i-ph-magnifying-glass',
            stop: 'i-ph-stop-circle',
            success: 'i-ph-check-circle',
            sun: 'i-ph-sun',
            tip: 'i-ph-lightbulb',
            upload: 'i-ph-upload',
            warning: 'i-ph-warning',
        },
        inputNumber: {
            slots: {
                base: 'tabular-nums',
                increment: '[&>button]:text-toned [&>button:hover:not(:disabled)]:text-highlighted',
                decrement: '[&>button]:text-toned [&>button:hover:not(:disabled)]:text-highlighted',
            },
            variants: { size: { md: DENSE_FIELD_BASE } },
            compoundVariants: [
                {
                    fixed: false,
                    size: 'md',
                    class: DENSE_FIELD_TEXT_MD,
                },
            ],
        },
        modal: {
            slots: {
                body: 'app-scrollbar',
                footer: 'shrink-0 flex-wrap justify-end gap-2',
            },
            variants: {
                fullscreen: { true: { content: 'app-task-page' } },
                scrollable: {
                    false: {
                        // Keep fixed chrome aligned with a classically scrolling body.
                        // Tighten vertical spacing in short windows so wrapped actions leave room to scroll.
                        body: 'app-scroll-region--balanced [@media(max-height:320px)]:py-2',
                        footer: 'overflow-hidden app-scroll-region--balanced [@media(max-height:320px)]:gap-y-1 [@media(max-height:320px)]:py-2',
                        header: 'overflow-hidden app-scroll-region--balanced [@media(max-height:320px)]:py-2',
                    },
                    // In this mode Nuxt UI moves scroll ownership to the overlay.
                    true: { overlay: 'app-scrollbar app-scroll-region--balanced' },
                },
            },
        },
        // With no radio dot, the selected surface itself conveys the state.
        radioGroup: {
            variants: {
                indicator: {
                    start: { base: 'app-radio' },
                    end: { base: 'app-radio' },
                    hidden: { item: 'app-choice--segment' },
                },
                variant: {
                    card: { item: 'app-choice' },
                    table: {
                        fieldset: 'gap-0',
                        item: 'app-choice app-choice--table border-(--app-field-border)',
                    },
                },
            },
            compoundVariants: [
                {
                    orientation: 'horizontal',
                    variant: 'table',
                    class: {
                        item: 'first-of-type:rounded-s-(--app-control-radius) last-of-type:rounded-e-(--app-control-radius)',
                    },
                },
                {
                    orientation: 'vertical',
                    variant: 'table',
                    class: {
                        item: 'first-of-type:rounded-t-(--app-control-radius) last-of-type:rounded-b-(--app-control-radius)',
                    },
                },
                {
                    size: 'md',
                    variant: 'table',
                    class: {
                        item: 'min-h-(--app-control-height-sm) p-0 px-2.5 py-1 text-[length:var(--app-text-size-body-sm)]/5 items-center',
                    },
                },
                {
                    variant: 'table',
                    indicator: 'hidden',
                    class: { item: 'justify-center' },
                },
            ],
        },
        select: {
            slots: { viewport: 'app-scrollbar app-scroll-region--balanced' },
            variants: { size: { md: DENSE_SELECT_MD_VARIANT } },
            compoundVariants: [...DENSE_SELECT_COMPOUND_VARIANTS],
        },
        selectMenu: {
            slots: { viewport: 'app-scrollbar app-scroll-region--balanced' },
            variants: { size: { md: DENSE_SELECT_MD_VARIANT } },
            compoundVariants: [...DENSE_SELECT_COMPOUND_VARIANTS],
        },
    },
});
