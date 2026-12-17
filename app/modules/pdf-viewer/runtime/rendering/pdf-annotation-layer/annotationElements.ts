import { inspectAllowedExternalUrl } from '@contracts/externalUrl';
import {
    appendQuadClipPath,
    applyAnnotationBorderStyle,
    extractQuadClipShapes,
    formatCssNumber,
    isFiniteNumber,
    parseAnnotationColor,
    type IPdfRect,
} from './annotationGeometry';
import { resolveAnnotationIconSrc } from './annotationIcons';
import {
    SAFE_PDF_NAMED_ACTIONS,
    resolveAnnotationContents,
    resolveAnnotationId,
    resolveLinkCaption,
    type IAnnotationRenderContext,
    type IRenderablePdfAnnotation,
    type TAnnotationCanvasMap,
    type TAnnotationElementKind,
} from './annotationTypes';

const FIELD_FLAG_READONLY = 1 << 0;
const FIELD_FLAG_REQUIRED = 1 << 1;
const FIELD_FLAG_MULTILINE = 1 << 12;
const FIELD_FLAG_PASSWORD = 1 << 13;
const FIELD_FLAG_RADIO = 1 << 15;
const FIELD_FLAG_PUSHBUTTON = 1 << 16;
const FIELD_FLAG_COMBO = 1 << 17;
const FIELD_FLAG_MULTISELECT = 1 << 21;
const FIELD_FLAG_COMB = 1 << 24;

const STATIC_KIND_CLASS_NAMES: ReadonlyMap<TAnnotationElementKind, string> = new Map([
    ['freetext', 'freeTextAnnotation'],
    ['line', 'lineAnnotation'],
    ['square', 'squareAnnotation'],
    ['circle', 'circleAnnotation'],
    ['polygon', 'polygonAnnotation'],
    ['polyline', 'polylineAnnotation'],
    ['highlight', 'highlightAnnotation'],
    ['underline', 'underlineAnnotation'],
    ['squiggly', 'squigglyAnnotation'],
    ['strikeout', 'strikeoutAnnotation'],
    ['stamp', 'stampAnnotation'],
    ['caret', 'caretAnnotation'],
    ['ink', 'inkAnnotation'],
]);

const MARKUP_KINDS: ReadonlySet<TAnnotationElementKind> = new Set(['highlight', 'underline', 'squiggly', 'strikeout']);

function isPdfDestination(value: unknown): value is string | unknown[] {
    return (typeof value === 'string' && value.trim().length > 0) || (Array.isArray(value) && value.length > 0);
}

function normalizeText(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
}

function sanitizeSafeAnchorHref(rawHref: unknown): string {
    if (typeof rawHref !== 'string') {
        return '#';
    }
    const trimmed = rawHref.trim();
    if (trimmed.length === 0 || trimmed.startsWith('#')) {
        return trimmed || '#';
    }
    const decision = inspectAllowedExternalUrl(trimmed);
    return decision.ok ? decision.normalizedUrl : '#';
}

function assignElementIdentity(element: HTMLElement, annotationId: string | undefined, context: IAnnotationRenderContext): void {
    if (!annotationId) {
        return;
    }
    const domId = context.allocateElementDomId(annotationId);
    if (domId) {
        element.id = domId;
    }
    element.setAttribute('data-element-id', annotationId);
}

export function mountOwnCanvases(
    section: HTMLElement,
    annotationId: string | undefined,
    annotationCanvasMap: TAnnotationCanvasMap | null,
): number {
    if (!annotationId || !annotationCanvasMap) {
        return 0;
    }
    const entry = annotationCanvasMap.get(annotationId);
    if (!entry) {
        return 0;
    }
    const canvases = Array.isArray(entry) ? entry : [entry];
    let mounted = 0;
    for (const canvas of canvases) {
        if (!canvas) {
            continue;
        }
        canvas.classList.add('annotationContent');
        if (!canvas.hasAttribute('aria-label')) {
            canvas.setAttribute('aria-hidden', 'true');
        }
        section.append(canvas);
        mounted += 1;
    }
    if (mounted > 0) {
        section.classList.add('hasOwnCanvas');
    }
    return mounted;
}

function hasNavigableLinkTarget(annotation: IRenderablePdfAnnotation): boolean {
    if (typeof annotation.url === 'string' && inspectAllowedExternalUrl(annotation.url).ok) {
        return true;
    }
    if (isPdfDestination(annotation.dest)) {
        return true;
    }
    if (typeof annotation.action === 'string' && SAFE_PDF_NAMED_ACTIONS.has(annotation.action)) {
        return true;
    }
    return Boolean(annotation.setOCGState && Array.isArray(annotation.setOCGState.state) && annotation.setOCGState.state.length > 0);
}

function bindLinkAnchor(
    section: HTMLElement,
    anchor: HTMLAnchorElement,
    annotation: IRenderablePdfAnnotation,
    context: IAnnotationRenderContext,
): void {
    const annotationId = resolveAnnotationId(annotation);
    assignElementIdentity(anchor, annotationId, context);
    anchor.draggable = false;

    const overlaidText = resolveLinkCaption(annotation);
    const rawUrl = typeof annotation.url === 'string' ? annotation.url.trim() : '';

    if (rawUrl.length > 0) {
        const decision = inspectAllowedExternalUrl(rawUrl);
        if (decision.ok && context.linkService.externalLinkEnabled !== false) {
            context.linkService.addLinkAttributes(anchor, rawUrl, Boolean(annotation.newWindow));
            // Defensive guard if a caller's linkService set a disallowed href scheme.
            const assignedHref = anchor.getAttribute('href');
            if (assignedHref !== null && !assignedHref.startsWith('#') && !inspectAllowedExternalUrl(assignedHref).ok) {
                anchor.removeAttribute('href');
            }
            if (overlaidText && !anchor.hasAttribute('title')) {
                anchor.title = overlaidText;
            }
        }
        return;
    }

    if (isPdfDestination(annotation.dest)) {
        const dest = annotation.dest;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getDestinationHash(dest));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                void Promise.resolve(context.linkService.goToDestination(dest)).catch(() => {});
            },
            { signal: context.signal },
        );
        return;
    }

    if (typeof annotation.action === 'string' && SAFE_PDF_NAMED_ACTIONS.has(annotation.action)) {
        const action = annotation.action;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getAnchorUrl(''));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                context.linkService.executeNamedAction(action);
            },
            { signal: context.signal },
        );
        return;
    }

    if (annotation.setOCGState && Array.isArray(annotation.setOCGState.state) && annotation.setOCGState.state.length > 0) {
        const ocgState = annotation.setOCGState;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getAnchorUrl(''));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                context.linkService.executeSetOCGState(ocgState);
            },
            { signal: context.signal },
        );
    }
}

export function renderLinkAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    rect: IPdfRect,
    context: IAnnotationRenderContext,
): void {
    const annotationId = resolveAnnotationId(annotation);
    section.classList.add('linkAnnotation');
    applyAnnotationBorderStyle(section, annotation);
    mountOwnCanvases(section, annotationId, context.annotationCanvasMap);

    const quadShapes = extractQuadClipShapes(annotation.quadPoints, rect, context.dontFlip, context.pageBounds);
    if (quadShapes.length > 0) {
        appendQuadClipPath(section, context.doc, quadShapes, context.allocateClipPathId());
    }

    const anchor = context.doc.createElement('a');
    bindLinkAnchor(section, anchor, annotation, context);
    section.append(anchor);
}

function resolveFieldFlags(annotation: IRenderablePdfAnnotation): number {
    return typeof annotation.fieldFlags === 'number' && Number.isFinite(annotation.fieldFlags) ? annotation.fieldFlags : 0;
}

function resolveWidgetLabel(annotation: IRenderablePdfAnnotation): string | null {
    return normalizeText(annotation.alternativeText) ?? resolveAnnotationContents(annotation) ?? normalizeText(annotation.fieldName);
}

function applyDefaultAppearanceStyles(control: HTMLElement, annotation: IRenderablePdfAnnotation): void {
    const da = annotation.defaultAppearanceData;
    if (!da) {
        return;
    }
    if (isFiniteNumber(da.fontSize) && da.fontSize > 0) {
        control.style.fontSize = `calc(${formatCssNumber(da.fontSize, 2)}px * var(--total-scale-factor, 1))`;
    }
    const fontColor = parseAnnotationColor(da.fontColor);
    if (fontColor) {
        control.style.color = fontColor;
    }
}

function applyTextAlignmentStyle(control: HTMLElement, alignment: number | null | undefined): void {
    if (alignment === 1) {
        control.style.textAlign = 'center';
    } else if (alignment === 2) {
        control.style.textAlign = 'right';
    } else if (alignment === 0) {
        control.style.textAlign = 'left';
    }
}

function isCheckedValue(annotation: IRenderablePdfAnnotation): boolean {
    const value = annotation.fieldValue;
    if (typeof value === 'boolean') {
        return value;
    }
    if (typeof value !== 'string') {
        return false;
    }
    const normalized = value.trim();
    if (normalized.length === 0 || normalized.toLowerCase() === 'off') {
        return false;
    }
    if (typeof annotation.exportValue === 'string' && annotation.exportValue.length > 0) {
        return normalized === annotation.exportValue;
    }
    return true;
}

function isRadioChecked(annotation: IRenderablePdfAnnotation): boolean {
    const value = typeof annotation.fieldValue === 'string' ? annotation.fieldValue.trim() : '';
    const buttonVal = typeof annotation.buttonValue === 'string' ? annotation.buttonValue.trim() : '';
    return value.length > 0 && value.toLowerCase() !== 'off' && buttonVal.length > 0 && value === buttonVal;
}

function resolveSelectedOptionValues(fieldValue: IRenderablePdfAnnotation['fieldValue']): ReadonlySet<string> {
    if (typeof fieldValue === 'string') {
        return new Set([fieldValue]);
    }
    if (Array.isArray(fieldValue)) {
        return new Set(fieldValue.filter((entry) => typeof entry === 'string'));
    }
    return new Set();
}

export function renderWidgetAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    rect: IPdfRect,
    context: IAnnotationRenderContext,
): boolean {
    const annotationId = resolveAnnotationId(annotation);
    const fieldType = typeof annotation.fieldType === 'string' ? annotation.fieldType.trim() : '';
    const flags = resolveFieldFlags(annotation);
    const isReadOnly = Boolean(annotation.readOnly) || (flags & FIELD_FLAG_READONLY) !== 0;
    const isRequired = Boolean(annotation.required) || (flags & FIELD_FLAG_REQUIRED) !== 0;
    const label = resolveWidgetLabel(annotation);

    const isPushButton = fieldType === 'Btn' && (Boolean(annotation.pushButton) || (flags & FIELD_FLAG_PUSHBUTTON) !== 0);
    const isRadio = fieldType === 'Btn' && !isPushButton && (Boolean(annotation.radioButton) || (flags & FIELD_FLAG_RADIO) !== 0);
    const isCheckBox = fieldType === 'Btn' && !isPushButton && !isRadio;

    if (fieldType === 'Tx') {
        section.classList.add('textWidgetAnnotation');
    } else if (fieldType === 'Ch') {
        section.classList.add('choiceWidgetAnnotation');
    } else if (fieldType === 'Btn') {
        section.classList.add('buttonWidgetAnnotation');
        if (isPushButton) {
            section.classList.add('pushButton');
        } else if (isRadio) {
            section.classList.add('radioButton');
        } else {
            section.classList.add('checkBox');
        }
    } else if (fieldType === 'Sig') {
        section.classList.add('buttonWidgetAnnotation', 'signatureWidgetAnnotation');
    } else {
        section.classList.add('widgetAnnotation');
    }

    // Mount any own appearance canvases before interactive controls so CSS
    // `:has(~ input:checked)` selectors continue to toggle checkbox/radio states.
    const mountedCanvases = mountOwnCanvases(section, annotationId, context.annotationCanvasMap);

    // Push buttons with safe destinations/URLs remain navigable even when form editing is off.
    if (isPushButton && hasNavigableLinkTarget(annotation)) {
        const anchor = context.doc.createElement('a');
        bindLinkAnchor(section, anchor, annotation, context);
        if (label && !anchor.hasAttribute('aria-label')) {
            anchor.setAttribute('aria-label', label);
        }
        section.append(anchor);
        return true;
    }

    // When forms are disabled (EVB Viewer default), omit non-navigable widgets
    // whose appearance is already painted on the page raster, while still
    // mounting any separate own canvases supplied in `annotationCanvasMap`.
    if (!context.renderForms || fieldType === 'Sig') {
        if (mountedCanvases === 0) {
            return false;
        }
        section.style.pointerEvents = 'none';
        if (label) {
            section.setAttribute('aria-label', label);
        }
        return true;
    }

    if (fieldType === 'Tx') {
        const isMultiLine = Boolean(annotation.multiLine) || (flags & FIELD_FLAG_MULTILINE) !== 0;
        const isPassword = Boolean(annotation.password) || (flags & FIELD_FLAG_PASSWORD) !== 0;
        const isComb = !isMultiLine && (Boolean(annotation.comb) || (flags & FIELD_FLAG_COMB) !== 0);
        const maxLen = isFiniteNumber(annotation.maxLen) && annotation.maxLen > 0 ? Math.floor(annotation.maxLen) : 0;
        const value = typeof annotation.fieldValue === 'string' ? annotation.fieldValue : '';

        const control = isMultiLine ? context.doc.createElement('textarea') : context.doc.createElement('input');
        assignElementIdentity(control, annotationId, context);
        if (control instanceof HTMLInputElement) {
            control.type = isPassword ? 'password' : 'text';
            if (isComb && maxLen > 0) {
                control.classList.add('comb');
                control.style.setProperty(
                    '--comb-width',
                    `calc(${formatCssNumber(rect.width / maxLen, 4)}px * var(--total-scale-factor, 1))`,
                );
            }
        }
        control.name = typeof annotation.fieldName === 'string' ? annotation.fieldName : '';
        control.value = value;
        if (maxLen > 0) {
            control.maxLength = maxLen;
        }
        if (isReadOnly) {
            control.disabled = true;
            control.readOnly = true;
        }
        if (isRequired) {
            control.required = true;
        }
        if (label) {
            control.setAttribute('aria-label', label);
            control.title = label;
        }
        applyTextAlignmentStyle(control, annotation.textAlignment);
        applyDefaultAppearanceStyles(control, annotation);
        section.append(control);
        return true;
    }

    if (isCheckBox || isRadio) {
        const input = context.doc.createElement('input');
        assignElementIdentity(input, annotationId, context);
        input.type = isRadio ? 'radio' : 'checkbox';
        input.name = typeof annotation.fieldName === 'string' ? annotation.fieldName : '';
        if (isRadio) {
            input.value = typeof annotation.buttonValue === 'string' ? annotation.buttonValue : '';
            input.checked = isRadioChecked(annotation);
        } else {
            input.checked = isCheckedValue(annotation);
        }
        if (isReadOnly) {
            input.disabled = true;
        }
        if (isRequired) {
            input.required = true;
        }
        if (label) {
            input.setAttribute('aria-label', label);
            input.title = label;
        }
        section.append(input);
        return true;
    }

    if (isPushButton) {
        const button = context.doc.createElement('button');
        assignElementIdentity(button, annotationId, context);
        button.type = 'button';
        button.disabled = isReadOnly;
        if (label) {
            button.setAttribute('aria-label', label);
            button.title = label;
        }
        section.append(button);
        return true;
    }

    if (fieldType === 'Ch') {
        const isCombo = Boolean(annotation.combo) || (flags & FIELD_FLAG_COMBO) !== 0;
        const isMultiSelect = Boolean(annotation.multiSelect) || (flags & FIELD_FLAG_MULTISELECT) !== 0;
        const select = context.doc.createElement('select');
        assignElementIdentity(select, annotationId, context);
        select.name = typeof annotation.fieldName === 'string' ? annotation.fieldName : '';
        if (!isCombo) {
            const optionCount = annotation.options?.length ?? 0;
            if (optionCount > 1) {
                select.size = optionCount;
            }
            if (isMultiSelect) {
                select.multiple = true;
            }
        }
        if (isReadOnly) {
            select.disabled = true;
        }
        if (isRequired) {
            select.required = true;
        }
        if (label) {
            select.setAttribute('aria-label', label);
            select.title = label;
        }
        const selectedValues = resolveSelectedOptionValues(annotation.fieldValue);
        for (const optionData of annotation.options ?? []) {
            const option = context.doc.createElement('option');
            const exportValue = typeof optionData.exportValue === 'string' ? optionData.exportValue : '';
            const displayValue = typeof optionData.displayValue === 'string' ? optionData.displayValue : exportValue;
            option.value = exportValue;
            option.textContent = displayValue;
            if (selectedValues.has(exportValue) || (exportValue.length === 0 && selectedValues.has(displayValue))) {
                option.selected = true;
            }
            select.append(option);
        }
        applyDefaultAppearanceStyles(select, annotation);
        section.append(select);
        return true;
    }

    return mountedCanvases > 0;
}

export function renderIconAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    kind: 'text' | 'fileattachment',
    context: IAnnotationRenderContext,
): void {
    const annotationId = resolveAnnotationId(annotation);
    section.classList.add(kind === 'text' ? 'textAnnotation' : 'fileAttachmentAnnotation');

    const mountedCanvases = mountOwnCanvases(section, annotationId, context.annotationCanvasMap);
    const contents = resolveAnnotationContents(annotation);
    const filename = normalizeText(annotation.file?.filename);

    if (kind === 'text') {
        if (annotation.hasAppearance !== true && mountedCanvases === 0) {
            const img = context.doc.createElement('img');
            img.src = resolveAnnotationIconSrc('text', annotation.name, context.imageResourcesPath);
            img.alt = contents ?? normalizeText(annotation.name) ?? 'Text annotation';
            img.draggable = false;
            section.append(img);
        }
        return;
    }

    const trigger = context.doc.createElement('div');
    trigger.className = 'popupTriggerArea';
    const label = filename ?? contents ?? 'File attachment';
    trigger.setAttribute('role', 'img');
    trigger.setAttribute('aria-label', label);
    trigger.title = label;

    if (annotation.hasAppearance !== true && mountedCanvases === 0) {
        const img = context.doc.createElement('img');
        img.src = resolveAnnotationIconSrc('fileattachment', annotation.name, context.imageResourcesPath);
        img.alt = '';
        img.setAttribute('aria-hidden', 'true');
        img.draggable = false;
        trigger.append(img);
    }
    section.append(trigger);
}

export function renderStaticAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    kind: TAnnotationElementKind,
    rect: IPdfRect,
    context: IAnnotationRenderContext,
): void {
    const annotationId = resolveAnnotationId(annotation);
    const className = STATIC_KIND_CLASS_NAMES.get(kind);
    if (className) {
        section.classList.add(className);
    }

    applyAnnotationBorderStyle(section, annotation);
    mountOwnCanvases(section, annotationId, context.annotationCanvasMap);

    if (MARKUP_KINDS.has(kind)) {
        const quadShapes = extractQuadClipShapes(annotation.quadPoints, rect, context.dontFlip, context.pageBounds);
        if (quadShapes.length > 0) {
            appendQuadClipPath(section, context.doc, quadShapes, context.allocateClipPathId());
        }
    }
}
