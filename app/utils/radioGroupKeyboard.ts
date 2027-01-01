import { nextTick } from 'vue';

export interface IRadioGroupKeydownOptions {
    readonly count: number;
    readonly disabled?: boolean;
    readonly event: KeyboardEvent;
    readonly group: HTMLElement | null;
    readonly index: number;
    readonly onSelect: (index: number) => void;
}

export function isElementDisabled(target: EventTarget | null | undefined): boolean {
    return target instanceof Element && target.matches(':disabled');
}

function isRtlElement(element: Element | null): boolean {
    if (!element) {
        return false;
    }
    const dir = element.closest<HTMLElement>('[dir]')?.getAttribute('dir')?.toLowerCase();
    if (dir === 'rtl' || dir === 'ltr') {
        return dir === 'rtl';
    }
    return typeof getComputedStyle === 'function' && getComputedStyle(element).direction === 'rtl';
}

function getRadioStep(key: string, rtl: boolean): { start: number; step: 1 | -1; wrap: boolean } | null {
    if (key === (rtl ? 'ArrowRight' : 'ArrowLeft') || key === 'ArrowUp') {
        return { start: -1, step: -1, wrap: true };
    }
    if (key === (rtl ? 'ArrowLeft' : 'ArrowRight') || key === 'ArrowDown') {
        return { start: 1, step: 1, wrap: true };
    }
    if (key === 'Home') {
        return { start: 0, step: 1, wrap: false };
    }
    if (key === 'End') {
        return { start: -1, step: -1, wrap: false };
    }
    return null;
}

function findNextEnabledRadioIndex(
    radios: NodeListOf<HTMLButtonElement> | undefined,
    count: number,
    index: number,
    nav: { start: number; step: 1 | -1; wrap: boolean },
): number | null {
    const startIndex = nav.wrap ? (index + nav.start + count) % count : nav.start === 0 ? 0 : count - 1;
    for (let offset = 0; offset < count; offset += 1) {
        const candidate = nav.wrap ? (startIndex + offset * nav.step + count) % count : startIndex + offset * nav.step;
        if (candidate < 0 || candidate >= count) {
            break;
        }
        if (!radios || !isElementDisabled(radios[candidate])) {
            return candidate;
        }
    }
    return null;
}

export function handleRadioGroupKeydown({ count, disabled = false, event, group, index, onSelect }: IRadioGroupKeydownOptions): boolean {
    if (count <= 0 || disabled || isElementDisabled(event.currentTarget) || event.altKey || event.ctrlKey || event.metaKey) {
        return false;
    }
    const nav = getRadioStep(event.key, isRtlElement(group));
    if (!nav) {
        return false;
    }
    const radios = group?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
    const nextIndex = findNextEnabledRadioIndex(radios, count, index, nav);
    if (nextIndex === null) {
        return false;
    }
    event.preventDefault();
    onSelect(nextIndex);
    void nextTick(() => {
        const target = group?.querySelectorAll<HTMLButtonElement>('[role="radio"]')[nextIndex];
        if (target?.isConnected && !isElementDisabled(target)) {
            target.focus();
        }
    });
    return true;
}
