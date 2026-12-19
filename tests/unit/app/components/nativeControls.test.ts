// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { Comment, createApp, createCommentVNode, defineComponent, h, nextTick, ref } from 'vue';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppCheckbox from '@app/components/ui/AppCheckbox.vue';
import AppCollapsible from '@app/components/ui/AppCollapsible.vue';
import AppFormField from '@app/components/ui/AppFormField.vue';
import AppSelect from '@app/components/ui/AppSelect.vue';
import AppSwitch from '@app/components/ui/AppSwitch.vue';
import { provideBackStack } from '@app/composables/androidBackStack';

function mountComponent(setupRender: () => () => ReturnType<typeof h>) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(defineComponent({ setup: setupRender }));
    app.component(
        'AppIcon',
        defineComponent({
            props: { name: { type: String, required: true } },
            setup(props) {
                return () => h('svg', { class: ['iconify', props.name], 'aria-hidden': 'true' });
            },
        }),
    );
    app.mount(host);
    return {
        host,
        unmount() {
            app.unmount();
            host.remove();
        },
    };
}

describe('Native UI controls (Progress, Switch, Checkbox, Select, Collapsible)', () => {
    let cleanup: (() => void) | null = null;

    afterEach(() => {
        cleanup?.();
        cleanup = null;
    });

    describe('AppProgressBar', () => {
        it('exposes progressbar role, value bounds, clamped determinate state, and indeterminate state', async () => {
            const value = ref<number | null>(null);
            const variant = ref<'inline' | 'edge'>('inline');
            const mounted = mountComponent(() => () => h(AppProgressBar, { value: value.value, variant: variant.value }));
            cleanup = mounted.unmount;

            const bar = mounted.host.querySelector<HTMLElement>('[role="progressbar"]');
            const indicator = mounted.host.querySelector<HTMLElement>('.app-progress-bar__indicator');
            expect(bar).not.toBeNull();
            expect(bar?.getAttribute('aria-valuemin')).toBe('0');
            expect(bar?.getAttribute('aria-valuemax')).toBe('100');
            expect(bar?.hasAttribute('aria-valuenow')).toBe(false);
            expect(bar?.hasAttribute('aria-label')).toBe(false);
            expect(bar?.getAttribute('data-state')).toBe('indeterminate');
            expect(indicator?.getAttribute('data-state')).toBe('indeterminate');

            value.value = 42.6;
            await nextTick();
            expect(bar?.getAttribute('aria-valuenow')).toBe('43');
            expect(bar?.getAttribute('aria-label')).toBe('43%');
            expect(bar?.getAttribute('data-state')).toBe('loading');
            expect(indicator?.style.transform).toBe('translateX(-57%)');

            value.value = 150;
            variant.value = 'edge';
            await nextTick();
            expect(bar?.getAttribute('aria-valuenow')).toBe('100');
            expect(bar?.getAttribute('data-state')).toBe('complete');
            expect(mounted.host.querySelector('.app-progress-bar--edge')).not.toBeNull();

            value.value = Number.NaN;
            await nextTick();
            expect(bar?.getAttribute('data-state')).toBe('indeterminate');
            expect(bar?.hasAttribute('aria-valuenow')).toBe(false);
        });
    });

    it('dismisses an open select before its enclosing surface on system Back', async () => {
        const mounted = mountComponent(() => {
            const visible = ref(true);
            const stack = provideBackStack(() => true);
            stack.register(visible, () => {
                visible.value = false;
            });
            return () => (visible.value ? h(AppSelect, { items: [{ label: 'Auto', value: 'auto' }], modelValue: 'auto' }) : h('div'));
        });
        cleanup = mounted.unmount;
        const trigger = mounted.host.querySelector<HTMLButtonElement>('[role="combobox"]')!;
        trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
        await nextTick();
        expect(trigger.getAttribute('aria-expanded')).toBe('true');
        const back = () => window.dispatchEvent(new Event('evb:back', { cancelable: true }));
        expect(back()).toBe(false);
        await nextTick();
        expect(trigger.isConnected).toBe(true);
        expect(trigger.getAttribute('aria-expanded')).toBe('false');
        expect(back()).toBe(false);
        await nextTick();
        expect(trigger.isConnected).toBe(false);
        expect(back()).toBe(true);
    });

    describe('AppSwitch', () => {
        it('associates label and description, toggles on click and Enter, and respects disabled', async () => {
            const checked = ref(false);
            const disabled = ref(false);
            const mounted = mountComponent(
                () => () =>
                    h(
                        AppFormField,
                        { label: 'Diagnostics', help: 'Form help text' },
                        {
                            default: () =>
                                h(AppSwitch, {
                                    modelValue: checked.value,
                                    disabled: disabled.value,
                                    label: 'Enable diagnostics',
                                    description: 'Sends anonymous crash reports',
                                    'onUpdate:modelValue': (next: boolean) => {
                                        checked.value = next;
                                    },
                                }),
                        },
                    ),
            );
            cleanup = mounted.unmount;

            const button = mounted.host.querySelector<HTMLButtonElement>('button[role="switch"]');
            const fieldLabel = mounted.host.querySelector<HTMLLabelElement>('label.app-form-field__label');
            const label = mounted.host.querySelector<HTMLLabelElement>('label.app-switch__label');
            const description = mounted.host.querySelector<HTMLElement>('.app-switch__description');
            expect(button).not.toBeNull();
            expect(button?.type).toBe('button');
            expect(button?.getAttribute('aria-checked')).toBe('false');
            expect(button?.getAttribute('data-state')).toBe('unchecked');
            expect(button?.getAttribute('aria-labelledby')).toBe(fieldLabel?.id);
            expect(label?.getAttribute('for')).toBe(button?.id);
            expect(button?.getAttribute('aria-describedby')).toContain(description?.id ?? '');

            // Focus order: native button is directly focusable.
            button?.focus();
            expect(document.activeElement).toBe(button);

            // Click toggles.
            button?.click();
            await nextTick();
            expect(checked.value).toBe(true);
            expect(button?.getAttribute('aria-checked')).toBe('true');
            expect(button?.getAttribute('data-state')).toBe('checked');
            expect(button?.querySelector('.app-switch__thumb')?.getAttribute('data-state')).toBe('checked');

            // Clicking associated label toggles.
            label?.click();
            await nextTick();
            expect(checked.value).toBe(false);

            // Enter key prevents default and toggles.
            const enterEvent = new KeyboardEvent('keydown', { key: 'Enter', cancelable: true, bubbles: true });
            button?.dispatchEvent(enterEvent);
            await nextTick();
            expect(enterEvent.defaultPrevented).toBe(true);
            expect(checked.value).toBe(true);

            // Disabled prevents toggling.
            disabled.value = true;
            await nextTick();
            expect(button?.disabled).toBe(true);
            expect(button?.hasAttribute('data-disabled')).toBe(true);
            button?.click();
            await nextTick();
            expect(checked.value).toBe(true);
        });
    });

    describe('AppCheckbox', () => {
        it('supports unchecked, checked, indeterminate, Enter prevention, and card variant labeling', async () => {
            const value = ref<boolean | 'indeterminate'>('indeterminate');
            const variant = ref<'list' | 'card'>('list');
            const disabled = ref(false);
            const mounted = mountComponent(
                () => () =>
                    h(AppCheckbox, {
                        modelValue: value.value,
                        variant: variant.value,
                        disabled: disabled.value,
                        label: 'Skip blank pages',
                        description: 'Automatically drops empty scans',
                        'onUpdate:modelValue': (next: boolean | 'indeterminate') => {
                            value.value = next;
                        },
                    }),
            );
            cleanup = mounted.unmount;

            const button = mounted.host.querySelector<HTMLButtonElement>('button[role="checkbox"]');
            expect(button).not.toBeNull();
            expect(button?.getAttribute('aria-checked')).toBe('mixed');
            expect(button?.getAttribute('data-state')).toBe('indeterminate');
            expect(button?.querySelector('.i-ph-minus')).not.toBeNull();

            // Enter must NOT toggle a checkbox (WAI-ARIA checkbox pattern).
            const enterEvent = new KeyboardEvent('keydown', { key: 'Enter', cancelable: true, bubbles: true });
            button?.dispatchEvent(enterEvent);
            await nextTick();
            expect(enterEvent.defaultPrevented).toBe(true);
            expect(value.value).toBe('indeterminate');

            // Click transitions indeterminate -> true -> false.
            button?.click();
            await nextTick();
            expect(value.value).toBe(true);
            expect(button?.getAttribute('aria-checked')).toBe('true');
            expect(button?.querySelector('.i-ph-check')).not.toBeNull();

            button?.click();
            await nextTick();
            expect(value.value).toBe(false);
            expect(button?.getAttribute('aria-checked')).toBe('false');
            expect(button?.querySelector('.app-checkbox__indicator')).toBeNull();

            // Card variant wraps with <label> and sets aria-labelledby on the checkbox button.
            variant.value = 'card';
            await nextTick();
            const cardRoot = mounted.host.querySelector<HTMLLabelElement>('label.app-checkbox--card');
            const cardButton = mounted.host.querySelector<HTMLButtonElement>('button[role="checkbox"]');
            expect(cardRoot).not.toBeNull();
            expect(cardRoot?.getAttribute('for')).toBe(cardButton?.id);
            expect(cardButton?.getAttribute('aria-labelledby')).toBe(`${cardButton?.id}-label`);

            cardButton?.click();
            await nextTick();
            expect(value.value).toBe(true);
            expect(cardRoot?.getAttribute('data-state')).toBe('checked');

            disabled.value = true;
            await nextTick();
            cardButton?.click();
            await nextTick();
            expect(value.value).toBe(true);
        });
    });

    describe('AppCollapsible', () => {
        it('wires aria-expanded and aria-controls onto the trigger button across comments and respects unmountOnHide', async () => {
            const open = ref(false);
            const callerClick = vi.fn();
            const mounted = mountComponent(
                () => () =>
                    h(
                        AppCollapsible,
                        {
                            open: open.value,
                            unmountOnHide: true,
                            'onUpdate:open': (next: boolean) => {
                                open.value = next;
                            },
                        },
                        {
                            default: ({ open: isOpen }: { open: boolean }) => [
                                createCommentVNode('leading comment'),
                                h('button', { type: 'button', class: 'trigger', onClick: callerClick }, isOpen ? 'Hide' : 'Show'),
                            ],
                            content: () =>
                                h('div', { class: 'panel-body' }, [h('button', { type: 'button', class: 'inner-action' }, 'Apply')]),
                        },
                    ),
            );
            cleanup = mounted.unmount;

            const trigger = mounted.host.querySelector<HTMLButtonElement>('button.trigger');
            const content = mounted.host.querySelector<HTMLElement>('.app-collapsible__content');
            expect(trigger).not.toBeNull();
            expect(content).not.toBeNull();
            expect(trigger?.getAttribute('aria-expanded')).toBe('false');
            expect(trigger?.getAttribute('aria-controls')).toBe(content?.id);
            expect(content?.hasAttribute('hidden')).toBe(true);
            expect(mounted.host.querySelector('.panel-body')).toBeNull();

            trigger?.click();
            await nextTick();
            await nextTick();
            expect(callerClick).toHaveBeenCalledTimes(1);
            expect(open.value).toBe(true);
            expect(trigger?.getAttribute('aria-expanded')).toBe('true');
            expect(content?.hasAttribute('hidden')).toBe(false);
            expect(mounted.host.querySelector('.panel-body')).not.toBeNull();

            // Revealed content follows trigger in DOM focus order.
            const innerAction = mounted.host.querySelector<HTMLButtonElement>('button.inner-action');
            expect(trigger && innerAction && (trigger.compareDocumentPosition(innerAction) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0).toBe(
                true,
            );

            trigger?.click();
            await nextTick();
            await nextTick();
            expect(open.value).toBe(false);
            expect(trigger?.getAttribute('aria-expanded')).toBe('false');
            expect(content?.hasAttribute('hidden')).toBe(true);
            expect(mounted.host.querySelector('.panel-body')).toBeNull();
            expect(Comment).toBeDefined();
        });

        it('supports uncontrolled defaultOpen, unmountOnHide=false with hidden=until-found, and beforematch', async () => {
            const onUpdateOpen = vi.fn();
            const mounted = mountComponent(
                () => () =>
                    h(
                        AppCollapsible,
                        {
                            defaultOpen: false,
                            unmountOnHide: false,
                            'onUpdate:open': onUpdateOpen,
                        },
                        {
                            default: () => h('button', { type: 'button', class: 'trigger' }, 'Advanced'),
                            content: () => h('p', { class: 'kept-alive' }, 'Findable secret'),
                        },
                    ),
            );
            cleanup = mounted.unmount;

            const trigger = mounted.host.querySelector<HTMLButtonElement>('button.trigger');
            const content = mounted.host.querySelector<HTMLElement>('.app-collapsible__content');
            expect(content?.getAttribute('hidden')).toBe('until-found');
            expect(mounted.host.querySelector('.kept-alive')).not.toBeNull();

            content?.dispatchEvent(new Event('beforematch'));
            await nextTick();
            expect(onUpdateOpen).toHaveBeenCalledWith(true);
            expect(trigger?.getAttribute('aria-expanded')).toBe('true');
            expect(content?.hasAttribute('hidden')).toBe(false);
        });
    });
});
