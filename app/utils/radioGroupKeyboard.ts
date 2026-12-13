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

function getNextRadioIndex(key: string, index: number, count: number, rtl: boolean): number | null {
    if (key === (rtl ? 'ArrowRight' : 'ArrowLeft') || key === 'ArrowUp') {
        return (index - 1 + count) % count;
    }
    if (key === (rtl ? 'ArrowLeft' : 'ArrowRight') || key === 'ArrowDown') {
        return (index + 1) % count;
    }
    if (key === 'Home') {
        return 0;
    }
    if (key === 'End') {
        return count - 1;
    }
    return null;
}

export function handleRadioGroupKeydown({ count, disabled = false, event, group, index, onSelect }: IRadioGroupKeydownOptions): boolean {
    if (count <= 0 || disabled || isElementDisabled(event.currentTarget) || event.altKey || event.ctrlKey || event.metaKey) {
        return false;
    }
    const nextIndex = getNextRadioIndex(event.key, index, count, isRtlElement(group));
    if (nextIndex === null) {
        return false;
    }
    const radios = group?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
    if (radios && isElementDisabled(radios[nextIndex])) {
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
