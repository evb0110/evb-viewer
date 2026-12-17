// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    clearPdfSelectionForLayerTeardown,
    hasActiveDomSelection,
} from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/clearPdfSelectionForLayerTeardown';
import { getActiveDomSelectionIfPresent } from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/domSelectionPresence';

function createElement(classNames: string[] = [], parentElement: HTMLElement | null = null) {
    const element = document.createElement('div');
    element.classList.add(...classNames);
    parentElement?.append(element);
    return element;
}

function createText(parentElement: HTMLElement) {
    const text = document.createTextNode('selected text');
    parentElement.append(text);
    return text;
}

function stubSelection(selection: Partial<Selection> | null, options: { notify?: boolean } = {}) {
    const spy = vi.spyOn(document, 'getSelection').mockReturnValue(selection as Selection | null);
    if (options.notify !== false) {
        document.dispatchEvent(new Event('selectionchange'));
    }
    return spy;
}

function createSelection(node: Node, overrides: Partial<Selection> = {}) {
    const range = {
        commonAncestorContainer: node,
        startContainer: node,
        endContainer: node,
    } as Range;
    return {
        anchorNode: node,
        focusNode: node,
        rangeCount: 1,
        isCollapsed: false,
        getRangeAt: vi.fn(() => range),
        removeAllRanges: vi.fn(),
        ...overrides,
    } as Selection;
}

describe('clearPdfSelectionForLayerTeardown', () => {
    beforeEach(() => {
        document.body.replaceChildren();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('clears a selection inside the torn-down page container', () => {
        const page = createElement(['page_container']);
        const textLayer = createElement(['text-layer'], page);
        const text = createText(textLayer);
        const selection = createSelection(text);
        stubSelection(selection);

        const cleared = clearPdfSelectionForLayerTeardown({ target: page });

        expect(cleared).toBe(true);
        expect(selection.removeAllRanges).toHaveBeenCalledTimes(1);
    });

    it('clears a detached selection endpoint after virtualization removes its page', () => {
        const page = createElement(['page_container']);
        const textLayer = createElement(['text-layer'], page);
        const text = createText(textLayer);
        page.remove();
        const selection = createSelection(text);
        stubSelection(selection);

        const cleared = clearPdfSelectionForLayerTeardown({ includeDetached: true });

        expect(cleared).toBe(true);
        expect(selection.removeAllRanges).toHaveBeenCalledTimes(1);
    });

    it('detects active selections via Range.collapsed without reading selection.isCollapsed', () => {
        const page = createElement(['page_container']);
        const textLayer = createElement(['text-layer'], page);
        const text = createText(textLayer);
        const collapsedRange = document.createRange();
        collapsedRange.setStart(text, 0);
        collapsedRange.setEnd(text, 0);
        const activeRange = document.createRange();
        activeRange.setStart(text, 0);
        activeRange.setEnd(text, 4);
        const isCollapsedGetter = vi.fn(() => {
            throw new Error('selection.isCollapsed must not be read on hot paths');
        });
        const makeSelection = (range: Range) => {
            const selection = {
                anchorNode: text,
                focusNode: text,
                rangeCount: 1,
                getRangeAt: vi.fn(() => range),
                removeAllRanges: vi.fn(),
            };
            Object.defineProperty(selection, 'isCollapsed', { get: isCollapsedGetter });
            return selection as unknown as Selection;
        };

        const collapsedSelection = makeSelection(collapsedRange);
        expect(hasActiveDomSelection(collapsedSelection)).toBe(false);
        stubSelection(collapsedSelection);
        expect(clearPdfSelectionForLayerTeardown({ target: page })).toBe(false);

        const activeSelection = makeSelection(activeRange);
        expect(hasActiveDomSelection(activeSelection)).toBe(true);
        stubSelection(activeSelection);
        expect(clearPdfSelectionForLayerTeardown({ target: page })).toBe(true);
        expect(activeSelection.removeAllRanges).toHaveBeenCalledTimes(1);
        expect(isCollapsedGetter).not.toHaveBeenCalled();
    });

    it('skips live Selection reads after a confirmed-empty check until selectstart or input re-arms the gate', () => {
        const page = createElement(['page_container'], document.body);
        const textLayer = createElement(['text-layer'], page);
        const text = createText(textLayer);
        const emptySelection = createSelection(text, { rangeCount: 0 });
        const getSelectionSpy = stubSelection(emptySelection);

        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        expect(getSelectionSpy).toHaveBeenCalledTimes(1);

        // Repeated render/teardown checks while no selection or input occurred must not touch Selection.
        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        expect(clearPdfSelectionForLayerTeardown({ target: page })).toBe(false);
        expect(getSelectionSpy).toHaveBeenCalledTimes(1);

        // Synchronous `selectstart` re-arms live inspection before `selectionchange` fires.
        const activeSelection = createSelection(text);
        getSelectionSpy.mockReturnValue(activeSelection);
        textLayer.dispatchEvent(new Event('selectstart', { bubbles: true }));

        expect(getActiveDomSelectionIfPresent(document)).toBe(activeSelection);
        expect(getSelectionSpy).toHaveBeenCalledTimes(2);
        expect(clearPdfSelectionForLayerTeardown({ target: page })).toBe(true);
        expect(activeSelection.removeAllRanges).toHaveBeenCalledTimes(1);

        // Confirmed empty again suppresses reads until pointerdown/keydown re-arms.
        getSelectionSpy.mockReturnValue(emptySelection);
        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        const countAfterEmpty = getSelectionSpy.mock.calls.length;
        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        expect(getSelectionSpy).toHaveBeenCalledTimes(countAfterEmpty);

        textLayer.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        expect(getSelectionSpy).toHaveBeenCalledTimes(countAfterEmpty + 1);

        textLayer.dispatchEvent(new Event('keydown', { bubbles: true }));
        expect(getActiveDomSelectionIfPresent(document)).toBeNull();
        expect(getSelectionSpy).toHaveBeenCalledTimes(countAfterEmpty + 2);
    });
});
