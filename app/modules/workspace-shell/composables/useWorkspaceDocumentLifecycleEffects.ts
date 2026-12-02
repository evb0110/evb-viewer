import type {Ref} from 'vue';
import {tryOnScopeDispose} from '@vueuse/core';
import {useDocumentTransitions} from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type {IDocumentTransitionDeps} from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type {TDocumentRef} from '@contracts/documentRef';
import type {IPdfConformanceProfile} from '@contracts/pdfConformance';
import {isRecord} from '@contracts/runtimeGuards';
import type {IPdfDocument} from '@app/types/pdfDocument';
import type {useMetadataSession} from '@app/modules/workspace-shell/composables/useMetadataSession';
import type {IPdfSourceJob, TPdfDocumentAnnotations} from '@app/modules/pdf-viewer/public';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import {getDocumentFilesCapability} from '@app/utils/platformDocuments';
import {getOcrCapability} from '@app/utils/getOcrCapability';
import {getSearchCapability} from '@app/utils/getSearchCapability';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {IOcrSearchablePdfResult} from '@app/utils/ocr/ocrTypes';
import {BrowserLogger} from '@app/utils/browserLogger';
import {useOcrPopupPresenter} from '@app/modules/ocr-panel/public/runtime';
import {useFailureToast} from '@app/composables/useFailureToast';
import {getFailureReceipt} from '@contracts/diagnostics/failureReceipt';
import type {TDocumentOperationKind} from '@app/types/documentOperationKind';
import type {TDocumentViews} from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import {prepareDocumentViewsForRevisionSwap} from '@app/modules/workspace-shell/document-sessions/prepareDocumentViewsForRevisionSwap';

export type TXfaFormNoticeKind = 'pure' | 'hybrid';

export interface IXfaFormNoticeFacts {
    hasXfa: boolean;
    hasAcroForm?: boolean;
    hasAcroFormFields?: boolean | null;
    needsRendering?: boolean | null;
}

/**
 * Classifies whether an open PDF should show an XFA notice using the structural
 * `hasXfa` fact. Forms without AcroForm `/Fields` or with `/NeedsRendering true`
 * are treated as pure XFA; forms with AcroForm fields are hybrid so the notice
 * does not claim visible AcroForm fields are missing.
 */
export function resolveXfaFormNoticeKind(facts: IXfaFormNoticeFacts | null | undefined): TXfaFormNoticeKind | null {
    if (!facts?.hasXfa) {
        return null;
    }
    if (facts.needsRendering === true) {
        return 'pure';
    }
    if (facts.hasAcroFormFields === false || facts.hasAcroForm === false) {
        return 'pure';
    }
    return 'hybrid';
}

export interface IPdfDocumentXfaMetadata {
    hasAcroFormFields: boolean | null;
    needsRendering: boolean | null;
}

const PDF_CATALOG_PROBE_WINDOW_BYTES = 64 * 1024;
const PDF_CATALOG_FULL_FALLBACK_MAX_BYTES = 2 * 1024 * 1024;
const PDF_CATALOG_MAX_XREF_HOPS = 8;

function decodeLatin1(bytes: Uint8Array): string {
    let text = '';
    const chunkSize = 0x8000;
    for (let index = 0; index < bytes.length; index += chunkSize) {
        text += String.fromCharCode(...bytes.subarray(index, Math.min(index + chunkSize, bytes.length)));
    }
    return text;
}

function isPdfWhitespace(charCode: number): boolean {
    return charCode === 0x00 || charCode === 0x09 || charCode === 0x0a || charCode === 0x0c || charCode === 0x0d || charCode === 0x20;
}

function isPdfDelimiter(charCode: number): boolean {
    return (
        charCode === 0x28 || // (
        charCode === 0x29 || // )
        charCode === 0x3c || // <
        charCode === 0x3e || // >
        charCode === 0x5b || // [
        charCode === 0x5d || // ]
        charCode === 0x7b || // {
        charCode === 0x7d || // }
        charCode === 0x2f || // /
        charCode === 0x25 // %
    );
}

function skipPdfWhitespaceAndComments(source: string, start: number): number {
    let index = start;
    while (index < source.length) {
        const code = source.charCodeAt(index);
        if (isPdfWhitespace(code)) {
            index += 1;
            continue;
        }
        if (code === 0x25) {
            index += 1;
            while (index < source.length && source.charCodeAt(index) !== 0x0a && source.charCodeAt(index) !== 0x0d) {
                index += 1;
            }
            continue;
        }
        break;
    }
    return index;
}

function skipPdfLiteralString(source: string, start: number): number {
    let index = start + 1;
    let depth = 1;
    while (index < source.length && depth > 0) {
        const code = source.charCodeAt(index);
        if (code === 0x5c) {
            index += 2;
            continue;
        }
        if (code === 0x28) {
            depth += 1;
        } else if (code === 0x29) {
            depth -= 1;
        }
        index += 1;
    }
    return index;
}

function readPdfToken(source: string, start: number): {token: string; next: number} | null {
    const index = skipPdfWhitespaceAndComments(source, start);
    if (index >= source.length) {
        return null;
    }
    const ch = source[index];
    if (ch === '<' && source[index + 1] === '<') {
        return {token: '<<', next: index + 2};
    }
    if (ch === '>' && source[index + 1] === '>') {
        return {token: '>>', next: index + 2};
    }
    if (ch === '(') {
        const next = skipPdfLiteralString(source, index);
        return {token: source.slice(index, next), next};
    }
    if (ch === '<') {
        const end = source.indexOf('>', index + 1);
        const next = end === -1 ? source.length : end + 1;
        return {token: source.slice(index, next), next};
    }
    if (ch === '[' || ch === ']' || ch === '{' || ch === '}') {
        return {token: ch, next: index + 1};
    }
    let end = index + (ch === '/' ? 1 : 0);
    while (end < source.length) {
        const code = source.charCodeAt(end);
        if (isPdfWhitespace(code) || isPdfDelimiter(code)) {
            break;
        }
        end += 1;
    }
    return {token: source.slice(index, end), next: end};
}

function skipPdfValue(source: string, start: number): number {
    const first = readPdfToken(source, start);
    if (!first) {
        return source.length;
    }
    if (first.token === '<<' || first.token === '[') {
        let dictDepth = first.token === '<<' ? 1 : 0;
        let arrayDepth = first.token === '[' ? 1 : 0;
        let cursor = first.next;
        while (cursor < source.length && (dictDepth > 0 || arrayDepth > 0)) {
            const nextTok = readPdfToken(source, cursor);
            if (!nextTok) {
                return source.length;
            }
            if (nextTok.token === '<<') {
                dictDepth += 1;
            } else if (nextTok.token === '>>') {
                dictDepth = Math.max(0, dictDepth - 1);
            } else if (nextTok.token === '[') {
                arrayDepth += 1;
            } else if (nextTok.token === ']') {
                arrayDepth = Math.max(0, arrayDepth - 1);
            }
            cursor = nextTok.next;
        }
        return cursor;
    }
    if (/^\d+$/u.test(first.token)) {
        const second = readPdfToken(source, first.next);
        if (second && /^\d+$/u.test(second.token)) {
            const third = readPdfToken(source, second.next);
            if (third && third.token === 'R') {
                return third.next;
            }
        }
    }
    return first.next;
}

function parseTopLevelPdfDictEntry(dictSource: string, keyName: string): {value: string; ref?: {obj: number; gen: number}} | null {
    const startToken = readPdfToken(dictSource, 0);
    if (!startToken || startToken.token !== '<<') {
        return null;
    }
    let cursor = startToken.next;
    while (cursor < dictSource.length) {
        const keyToken = readPdfToken(dictSource, cursor);
        if (!keyToken || keyToken.token === '>>') {
            return null;
        }
        if (!keyToken.token.startsWith('/')) {
            return null;
        }
        if (keyToken.token === keyName) {
            const valueToken = readPdfToken(dictSource, keyToken.next);
            if (!valueToken) {
                return null;
            }
            if (/^\d+$/u.test(valueToken.token)) {
                const genToken = readPdfToken(dictSource, valueToken.next);
                const rToken = genToken ? readPdfToken(dictSource, genToken.next) : null;
                if (genToken && /^\d+$/u.test(genToken.token) && rToken?.token === 'R') {
                    return {
                        value: `${valueToken.token} ${genToken.token} R`,
                        ref: {obj: Number(valueToken.token), gen: Number(genToken.token)},
                    };
                }
            }
            return {value: valueToken.token};
        }
        cursor = skipPdfValue(dictSource, keyToken.next);
    }
    return null;
}

function parseTopLevelPdfDictValueText(dictSource: string, keyName: string): string | null {
    const startToken = readPdfToken(dictSource, 0);
    if (!startToken || startToken.token !== '<<') {
        return null;
    }
    let cursor = startToken.next;
    while (cursor < dictSource.length) {
        const keyToken = readPdfToken(dictSource, cursor);
        if (!keyToken || keyToken.token === '>>' || !keyToken.token.startsWith('/')) {
            return null;
        }
        const valueEnd = skipPdfValue(dictSource, keyToken.next);
        if (keyToken.token === keyName) {
            return dictSource.slice(keyToken.next, valueEnd).trim();
        }
        cursor = valueEnd;
    }
    return null;
}

function parsePdfNumberArray(valueText: string | null): number[] | null {
    if (!valueText) {
        return null;
    }
    const startToken = readPdfToken(valueText, 0);
    if (!startToken || startToken.token !== '[') {
        return null;
    }
    const values: number[] = [];
    let cursor = startToken.next;
    while (cursor < valueText.length) {
        const tok = readPdfToken(valueText, cursor);
        if (!tok) {
            return null;
        }
        if (tok.token === ']') {
            return values;
        }
        const num = Number(tok.token);
        if (!Number.isSafeInteger(num) || num < 0) {
            return null;
        }
        values.push(num);
        cursor = tok.next;
    }
    return null;
}

function parsePdfFilterName(dictSource: string): string | null {
    const valueText = parseTopLevelPdfDictValueText(dictSource, '/Filter');
    if (!valueText || valueText === 'null') {
        return null;
    }
    const first = readPdfToken(valueText, 0);
    if (!first) {
        return null;
    }
    if (first.token === '[') {
        const filterTok = readPdfToken(valueText, first.next);
        const closeTok = filterTok ? readPdfToken(valueText, filterTok.next) : null;
        if (filterTok && filterTok.token.startsWith('/') && closeTok?.token === ']') {
            return filterTok.token;
        }
        return 'unsupported';
    }
    return first.token;
}

function paethPredictor(left: number, up: number, upLeft: number): number {
    const p = left + up - upLeft;
    const pa = Math.abs(p - left);
    const pb = Math.abs(p - up);
    const pc = Math.abs(p - upLeft);
    if (pa <= pb && pa <= pc) {
        return left;
    }
    return pb <= pc ? up : upLeft;
}

function applyPdfStreamPredictor(decoded: Uint8Array, dictSource: string): Uint8Array | null {
    const rawParmsText = parseTopLevelPdfDictValueText(dictSource, '/DecodeParms');
    if (!rawParmsText || rawParmsText === 'null') {
        return decoded;
    }
    let parmsText = rawParmsText.trim();
    if (parmsText.startsWith('[')) {
        const dictStart = parmsText.indexOf('<<');
        if (dictStart === -1) {
            return decoded;
        }
        parmsText = parmsText.slice(dictStart);
    }
    const predictorEntry = parseTopLevelPdfDictEntry(parmsText, '/Predictor');
    const predictor = predictorEntry ? Number(predictorEntry.value) : 1;
    if (!Number.isSafeInteger(predictor) || predictor <= 1) {
        return decoded;
    }
    const columnsEntry = parseTopLevelPdfDictEntry(parmsText, '/Columns');
    const colorsEntry = parseTopLevelPdfDictEntry(parmsText, '/Colors');
    const bpcEntry = parseTopLevelPdfDictEntry(parmsText, '/BitsPerComponent');
    const columns = columnsEntry ? Number(columnsEntry.value) : 1;
    const colors = colorsEntry ? Number(colorsEntry.value) : 1;
    const bitsPerComponent = bpcEntry ? Number(bpcEntry.value) : 8;
    if (!Number.isSafeInteger(columns) || columns <= 0 || !Number.isSafeInteger(colors) || colors <= 0 || bitsPerComponent !== 8) {
        return null;
    }
    const rowBytes = columns * colors;
    if (predictor >= 10 && predictor <= 15) {
        const stride = rowBytes + 1;
        if (decoded.length % stride !== 0) {
            return null;
        }
        const rows = decoded.length / stride;
        const output = new Uint8Array(rows * rowBytes);
        for (let row = 0; row < rows; row += 1) {
            const srcRow = row * stride;
            const dstRow = row * rowBytes;
            const filter = decoded[srcRow]!;
            for (let col = 0; col < rowBytes; col += 1) {
                const raw = decoded[srcRow + 1 + col]!;
                const left = col >= colors ? output[dstRow + col - colors]! : 0;
                const up = row > 0 ? output[dstRow - rowBytes + col]! : 0;
                const upLeft = row > 0 && col >= colors ? output[dstRow - rowBytes + col - colors]! : 0;
                let value: number;
                switch (filter) {
                    case 0:
                        value = raw;
                        break;
                    case 1:
                        value = (raw + left) & 0xff;
                        break;
                    case 2:
                        value = (raw + up) & 0xff;
                        break;
                    case 3:
                        value = (raw + ((left + up) >> 1)) & 0xff;
                        break;
                    case 4:
                        value = (raw + paethPredictor(left, up, upLeft)) & 0xff;
                        break;
                    default:
                        return null;
                }
                output[dstRow + col] = value;
            }
        }
        return output;
    }
    if (predictor === 2) {
        if (decoded.length % rowBytes !== 0) {
            return null;
        }
        const output = new Uint8Array(decoded.length);
        for (let offset = 0; offset < decoded.length; offset += rowBytes) {
            for (let col = 0; col < rowBytes; col += 1) {
                const left = col >= colors ? output[offset + col - colors]! : 0;
                output[offset + col] = (decoded[offset + col]! + left) & 0xff;
            }
        }
        return output;
    }
    return null;
}

function readBigEndianUint(bytes: Uint8Array, offset: number, width: number): number {
    let value = 0;
    for (let i = 0; i < width; i += 1) {
        value = value * 256 + bytes[offset + i]!;
    }
    return value;
}

type TPdfXrefEntry = {type: 0} | {type: 1; offset: number; gen: number} | {type: 2; objStmNum: number; index: number};

interface IDecodedXrefStream {
    readonly bytes: Uint8Array;
    readonly widths: readonly [number, number, number];
    readonly rowWidth: number;
    readonly ranges: ReadonlyArray<{startObj: number; count: number; rowOffset: number}>;
}

function parseDecodedXrefStream(dictSource: string, decodedBytes: Uint8Array): IDecodedXrefStream | null {
    const w = parsePdfNumberArray(parseTopLevelPdfDictValueText(dictSource, '/W'));
    const sizeEntry = parseTopLevelPdfDictEntry(dictSource, '/Size');
    const size = sizeEntry ? Number(sizeEntry.value) : Number.NaN;
    if (!w || w.length !== 3 || !Number.isSafeInteger(size) || size <= 0) {
        return null;
    }
    const [w1, w2, w3] = w as [number, number, number];
    const rowWidth = w1 + w2 + w3;
    if (rowWidth <= 0 || w1 > 6 || w2 > 6 || w3 > 6) {
        return null;
    }
    const indexArray = parsePdfNumberArray(parseTopLevelPdfDictValueText(dictSource, '/Index')) ?? [0, size];
    if (indexArray.length === 0 || indexArray.length % 2 !== 0) {
        return null;
    }
    const ranges: Array<{startObj: number; count: number; rowOffset: number}> = [];
    let rowOffset = 0;
    for (let i = 0; i < indexArray.length; i += 2) {
        const startObj = indexArray[i]!;
        const count = indexArray[i + 1]!;
        ranges.push({startObj, count, rowOffset});
        rowOffset += count;
    }
    return {
        bytes: decodedBytes,
        widths: [w1, w2, w3],
        rowWidth,
        ranges,
    };
}

function lookupXrefStreamEntry(stream: IDecodedXrefStream, objNum: number): TPdfXrefEntry | null {
    const [w1, w2, w3] = stream.widths;
    for (const range of stream.ranges) {
        if (objNum >= range.startObj && objNum < range.startObj + range.count) {
            const byteOffset = (range.rowOffset + (objNum - range.startObj)) * stream.rowWidth;
            if (byteOffset + stream.rowWidth > stream.bytes.length) {
                return null;
            }
            const field1 = w1 === 0 ? 1 : readBigEndianUint(stream.bytes, byteOffset, w1);
            const field2 = w2 === 0 ? 0 : readBigEndianUint(stream.bytes, byteOffset + w1, w2);
            const field3 = w3 === 0 ? 0 : readBigEndianUint(stream.bytes, byteOffset + w1 + w2, w3);
            if (field1 === 0) {
                return {type: 0};
            }
            if (field1 === 1) {
                return {type: 1, offset: field2, gen: field3};
            }
            if (field1 === 2) {
                return {type: 2, objStmNum: field2, index: field3};
            }
            return null;
        }
    }
    return null;
}

function extractObjectFromDecodedObjStm(decodedBytes: Uint8Array, dictSource: string, targetObj: number): string | null {
    const countEntry = parseTopLevelPdfDictEntry(dictSource, '/N');
    const firstEntry = parseTopLevelPdfDictEntry(dictSource, '/First');
    const objCount = countEntry ? Number(countEntry.value) : Number.NaN;
    const firstOffset = firstEntry ? Number(firstEntry.value) : Number.NaN;
    if (!Number.isSafeInteger(objCount) || objCount <= 0 || !Number.isSafeInteger(firstOffset) || firstOffset < 0) {
        return null;
    }
    const decodedText = decodeLatin1(decodedBytes);
    const headerTokens = decodedText.slice(0, firstOffset).trim().split(/\s+/u);
    for (let pair = 0; pair + 1 < headerTokens.length && pair / 2 < objCount; pair += 2) {
        const candidateObj = Number(headerTokens[pair]);
        const relativeOffset = Number(headerTokens[pair + 1]);
        if (candidateObj === targetObj && Number.isSafeInteger(relativeOffset) && relativeOffset >= 0) {
            const objectStart = firstOffset + relativeOffset;
            const nextRelativeOffset =
                pair + 3 < headerTokens.length && (pair + 2) / 2 < objCount ? Number(headerTokens[pair + 3]) : Number.NaN;
            const objectEnd =
                Number.isSafeInteger(nextRelativeOffset) && nextRelativeOffset > relativeOffset
                    ? firstOffset + nextRelativeOffset
                    : decodedText.length;
            return decodedText.slice(objectStart, objectEnd);
        }
    }
    return null;
}

async function readBoundedPdfStreamObject(
    readSlice: (offset: number, length: number) => Promise<Uint8Array>,
    fileSize: number,
    objectOffset: number,
    maxStreamBytes: number,
): Promise<{dictSource: string; decodedBytes: Uint8Array} | null> {
    const probeBytes = await readSlice(objectOffset, PDF_CATALOG_PROBE_WINDOW_BYTES);
    const probeText = decodeLatin1(probeBytes);
    const dictStart = probeText.indexOf('<<');
    const streamKeyword = dictStart === -1 ? -1 : probeText.indexOf('stream', dictStart);
    if (dictStart === -1 || streamKeyword === -1) {
        return null;
    }
    const dictSource = probeText.slice(dictStart, streamKeyword);
    let dataStartInProbe = streamKeyword + 'stream'.length;
    if (probeBytes[dataStartInProbe] === 0x0d && probeBytes[dataStartInProbe + 1] === 0x0a) {
        dataStartInProbe += 2;
    } else if (probeBytes[dataStartInProbe] === 0x0a || probeBytes[dataStartInProbe] === 0x0d) {
        dataStartInProbe += 1;
    }
    const lengthEntry = parseTopLevelPdfDictEntry(dictSource, '/Length');
    const declaredLength = lengthEntry && !lengthEntry.ref ? Number(lengthEntry.value) : Number.NaN;
    let rawStream: Uint8Array;
    if (Number.isSafeInteger(declaredLength) && declaredLength >= 0) {
        if (declaredLength > maxStreamBytes || objectOffset + dataStartInProbe + declaredLength > fileSize) {
            return null;
        }
        rawStream =
            dataStartInProbe + declaredLength <= probeBytes.length
                ? probeBytes.subarray(dataStartInProbe, dataStartInProbe + declaredLength)
                : await readSlice(objectOffset + dataStartInProbe, declaredLength);
    } else {
        const endStreamIndex = probeText.indexOf('endstream', dataStartInProbe);
        if (endStreamIndex === -1) {
            return null;
        }
        let dataEnd = endStreamIndex;
        if (dataEnd > dataStartInProbe && probeBytes[dataEnd - 1] === 0x0a) {
            dataEnd -= 1;
            if (dataEnd > dataStartInProbe && probeBytes[dataEnd - 1] === 0x0d) {
                dataEnd -= 1;
            }
        }
        rawStream = probeBytes.subarray(dataStartInProbe, dataEnd);
    }
    const filterName = parsePdfFilterName(dictSource);
    let decodedBytes: Uint8Array | null = rawStream;
    if (filterName === '/FlateDecode') {
        decodedBytes = await inflateFlateBytes(rawStream);
    } else if (filterName !== null) {
        return null;
    }
    if (!decodedBytes) {
        return null;
    }
    const unpredicted = applyPdfStreamPredictor(decodedBytes, dictSource);
    return unpredicted ? {dictSource, decodedBytes: unpredicted} : null;
}

function findDirectPdfObjectBody(source: string, objNum: number, genNum: number): string | null {
    const pattern = new RegExp(`(?:^|[\\r\\n\\s])${objNum}\\s+${genNum}\\s+obj\\b`, 'gu');
    let match: RegExpExecArray | null = null;
    let lastMatch: RegExpExecArray | null = null;
    while ((match = pattern.exec(source)) !== null) {
        lastMatch = match;
    }
    if (!lastMatch) {
        return null;
    }
    const bodyStart = lastMatch.index + lastMatch[0].length;
    const endObjIndex = source.indexOf('endobj', bodyStart);
    return endObjIndex === -1 ? source.slice(bodyStart) : source.slice(bodyStart, endObjIndex);
}

function findXrefObjectOffset(xrefChunk: string, objNum: number, genNum: number): number | null {
    if (!xrefChunk.trimStart().startsWith('xref')) {
        return null;
    }
    const trailerIndex = xrefChunk.indexOf('trailer');
    const body = trailerIndex === -1 ? xrefChunk : xrefChunk.slice(0, trailerIndex);
    const lines = body.split(/\r\n|\n|\r/u);
    let lineIndex = 0;
    while (lineIndex < lines.length && lines[lineIndex]?.trim() !== 'xref') {
        lineIndex += 1;
    }
    lineIndex += 1;
    while (lineIndex < lines.length) {
        const header = lines[lineIndex]?.trim() ?? '';
        lineIndex += 1;
        if (!header) {
            continue;
        }
        const headerMatch = /^(\d+)\s+(\d+)$/u.exec(header);
        if (!headerMatch) {
            break;
        }
        const startObj = Number(headerMatch[1]);
        const count = Number(headerMatch[2]);
        if (objNum >= startObj && objNum < startObj + count) {
            const entryLine = lines[lineIndex + (objNum - startObj)]?.trim() ?? '';
            const entryMatch = /^(\d{10})\s+(\d{5})\s+([nf])$/u.exec(entryLine);
            if (entryMatch && entryMatch[3] === 'n' && Number(entryMatch[2]) === genNum) {
                return Number(entryMatch[1]);
            }
            return null;
        }
        lineIndex += count;
    }
    return null;
}

async function inflateFlateBytes(compressed: Uint8Array): Promise<Uint8Array | null> {
    if (typeof DecompressionStream !== 'function') {
        return null;
    }
    try {
        const stream = new Blob([compressed as BlobPart]).stream().pipeThrough(new DecompressionStream('deflate'));
        const buffer = await new Response(stream).arrayBuffer();
        return new Uint8Array(buffer);
    } catch {
        return null;
    }
}

async function findObjectBodyInObjectStreams(fileBytes: Uint8Array, fileText: string, targetObj: number): Promise<string | null> {
    const objStmPattern = /(\d+)\s+(\d+)\s+obj\b/gu;
    let match: RegExpExecArray | null = null;
    while ((match = objStmPattern.exec(fileText)) !== null) {
        const bodyStart = match.index + match[0].length;
        const streamKeyword = fileText.indexOf('stream', bodyStart);
        const endObjIndex = fileText.indexOf('endobj', bodyStart);
        if (streamKeyword === -1 || (endObjIndex !== -1 && streamKeyword > endObjIndex)) {
            continue;
        }
        const dictSource = fileText.slice(bodyStart, streamKeyword);
        const typeEntry = parseTopLevelPdfDictEntry(dictSource, '/Type');
        if (typeEntry?.value !== '/ObjStm') {
            continue;
        }
        const countEntry = parseTopLevelPdfDictEntry(dictSource, '/N');
        const firstEntry = parseTopLevelPdfDictEntry(dictSource, '/First');
        const filterEntry = parseTopLevelPdfDictEntry(dictSource, '/Filter');
        const objCount = countEntry ? Number(countEntry.value) : Number.NaN;
        const firstOffset = firstEntry ? Number(firstEntry.value) : Number.NaN;
        if (!Number.isSafeInteger(objCount) || objCount <= 0 || !Number.isSafeInteger(firstOffset) || firstOffset < 0) {
            continue;
        }
        let dataStart = streamKeyword + 'stream'.length;
        if (fileBytes[dataStart] === 0x0d && fileBytes[dataStart + 1] === 0x0a) {
            dataStart += 2;
        } else if (fileBytes[dataStart] === 0x0a || fileBytes[dataStart] === 0x0d) {
            dataStart += 1;
        }
        const endStreamIndex = fileText.indexOf('endstream', dataStart);
        if (endStreamIndex === -1) {
            continue;
        }
        let dataEnd = endStreamIndex;
        if (dataEnd > dataStart && fileBytes[dataEnd - 1] === 0x0a) {
            dataEnd -= 1;
            if (dataEnd > dataStart && fileBytes[dataEnd - 1] === 0x0d) {
                dataEnd -= 1;
            }
        }
        const rawStream = fileBytes.subarray(dataStart, dataEnd);
        let decodedBytes: Uint8Array | null = rawStream;
        if (filterEntry?.value === '/FlateDecode') {
            decodedBytes = await inflateFlateBytes(rawStream);
        } else if (filterEntry && filterEntry.value !== 'null') {
            continue;
        }
        if (!decodedBytes) {
            continue;
        }
        const decodedText = decodeLatin1(decodedBytes);
        const headerTokens = decodedText.slice(0, firstOffset).trim().split(/\s+/u);
        for (let pair = 0; pair + 1 < headerTokens.length && pair / 2 < objCount; pair += 2) {
            const candidateObj = Number(headerTokens[pair]);
            const relativeOffset = Number(headerTokens[pair + 1]);
            if (candidateObj === targetObj && Number.isSafeInteger(relativeOffset) && relativeOffset >= 0) {
                const objectStart = firstOffset + relativeOffset;
                const nextRelativeOffset =
                    pair + 3 < headerTokens.length && (pair + 2) / 2 < objCount ? Number(headerTokens[pair + 3]) : Number.NaN;
                const objectEnd =
                    Number.isSafeInteger(nextRelativeOffset) && nextRelativeOffset > relativeOffset
                        ? firstOffset + nextRelativeOffset
                        : decodedText.length;
                return decodedText.slice(objectStart, objectEnd);
            }
        }
    }
    return null;
}

export async function readPdfCatalogNeedsRendering(
    reader: {
        statFile?: (path: TDocumentRef) => Promise<{size: number}>;
        readFileRange?: (path: TDocumentRef, offset: number, length: number) => Promise<Uint8Array>;
    },
    path: TDocumentRef,
): Promise<boolean | null> {
    if (typeof reader.statFile !== 'function' || typeof reader.readFileRange !== 'function') {
        return null;
    }
    try {
        const {size} = await reader.statFile(path);
        if (!Number.isSafeInteger(size) || size <= 0) {
            return null;
        }
        const readSlice = async (offset: number, length: number) => {
            const clampedOffset = Math.max(0, Math.min(offset, size));
            const clampedLength = Math.max(0, Math.min(length, size - clampedOffset));
            if (clampedLength === 0) {
                return new Uint8Array(0);
            }
            return reader.readFileRange!(path, clampedOffset, clampedLength);
        };

        const tailOffset = Math.max(0, size - PDF_CATALOG_PROBE_WINDOW_BYTES);
        const tailText = decodeLatin1(await readSlice(tailOffset, size - tailOffset));
        let startxrefMatch: RegExpExecArray | null = null;
        const startxrefPattern = /startxref\s+(\d+)/gu;
        let currentMatch: RegExpExecArray | null = null;
        while ((currentMatch = startxrefPattern.exec(tailText)) !== null) {
            startxrefMatch = currentMatch;
        }

        let rootRef: {obj: number; gen: number} | null = null;
        const xrefOffset = startxrefMatch ? Number(startxrefMatch[1]) : Number.NaN;
        const visitedXrefOffsets = new Set<number>();
        interface IParsedXrefSection {
            readonly classicText?: string;
            readonly stream?: IDecodedXrefStream;
        }
        const xrefSections: IParsedXrefSection[] = [];
        const queueXrefOffsets: number[] = Number.isSafeInteger(xrefOffset) ? [xrefOffset] : [];

        for (let hop = 0; hop < PDF_CATALOG_MAX_XREF_HOPS && queueXrefOffsets.length > 0; hop += 1) {
            const currentOffset = queueXrefOffsets.shift()!;
            if (
                !Number.isSafeInteger(currentOffset) ||
                currentOffset < 0 ||
                currentOffset >= size ||
                visitedXrefOffsets.has(currentOffset)
            ) {
                continue;
            }
            visitedXrefOffsets.add(currentOffset);
            const xrefText = decodeLatin1(await readSlice(currentOffset, PDF_CATALOG_PROBE_WINDOW_BYTES));
            const isClassic = xrefText.trimStart().startsWith('xref');
            const trailerIdx = xrefText.indexOf('trailer');
            const dictText =
                trailerIdx !== -1 ? xrefText.slice(trailerIdx + 'trailer'.length) : xrefText.slice(Math.max(0, xrefText.indexOf('<<')));
            if (!rootRef) {
                const rootEntry = parseTopLevelPdfDictEntry(dictText, '/Root');
                if (rootEntry?.ref) {
                    rootRef = rootEntry.ref;
                }
            }
            if (isClassic) {
                xrefSections.push({classicText: xrefText});
                const xrefStmEntry = parseTopLevelPdfDictEntry(dictText, '/XRefStm');
                const xrefStmOffset = xrefStmEntry ? Number(xrefStmEntry.value) : Number.NaN;
                if (Number.isSafeInteger(xrefStmOffset)) {
                    queueXrefOffsets.unshift(xrefStmOffset);
                }
            } else if (parseTopLevelPdfDictEntry(dictText, '/Type')?.value === '/XRef') {
                const streamObj = await readBoundedPdfStreamObject(readSlice, size, currentOffset, PDF_CATALOG_FULL_FALLBACK_MAX_BYTES);
                const parsedStream = streamObj ? parseDecodedXrefStream(streamObj.dictSource, streamObj.decodedBytes) : null;
                if (parsedStream) {
                    xrefSections.push({stream: parsedStream});
                }
            }
            const prevEntry = parseTopLevelPdfDictEntry(dictText, '/Prev');
            const prevOffset = prevEntry ? Number(prevEntry.value) : Number.NaN;
            if (Number.isSafeInteger(prevOffset)) {
                queueXrefOffsets.push(prevOffset);
            }
        }

        if (!rootRef) {
            const trailerIdx = tailText.lastIndexOf('trailer');
            if (trailerIdx !== -1) {
                rootRef = parseTopLevelPdfDictEntry(tailText.slice(trailerIdx + 'trailer'.length), '/Root')?.ref ?? null;
            }
        }
        if (!rootRef) {
            return null;
        }

        const lookupXref = (objNum: number, genNum: number): TPdfXrefEntry | null => {
            for (const section of xrefSections) {
                if (section.classicText !== undefined) {
                    const offset = findXrefObjectOffset(section.classicText, objNum, genNum);
                    if (offset !== null) {
                        return {type: 1, offset, gen: genNum};
                    }
                } else if (section.stream !== undefined) {
                    const entry = lookupXrefStreamEntry(section.stream, objNum);
                    if (entry !== null) {
                        return entry;
                    }
                }
            }
            return null;
        };

        const decodedObjStmCache = new Map<number, {dictSource: string; decodedBytes: Uint8Array} | null>();
        const resolveObjectBodyByXref = async (objNum: number, genNum: number): Promise<string | null> => {
            const entry = lookupXref(objNum, genNum);
            if (!entry || entry.type === 0) {
                return null;
            }
            if (entry.type === 1) {
                if (entry.gen !== genNum || entry.offset < 0 || entry.offset >= size) {
                    return null;
                }
                const objectChunk = decodeLatin1(await readSlice(entry.offset, PDF_CATALOG_PROBE_WINDOW_BYTES));
                return findDirectPdfObjectBody(objectChunk, objNum, genNum);
            }
            if (genNum !== 0) {
                return null;
            }
            let cachedObjStm = decodedObjStmCache.get(entry.objStmNum);
            if (cachedObjStm === undefined) {
                const objStmEntry = lookupXref(entry.objStmNum, 0);
                if (objStmEntry?.type === 1 && objStmEntry.gen === 0 && objStmEntry.offset >= 0 && objStmEntry.offset < size) {
                    const read = await readBoundedPdfStreamObject(readSlice, size, objStmEntry.offset, PDF_CATALOG_FULL_FALLBACK_MAX_BYTES);
                    cachedObjStm = read && parseTopLevelPdfDictEntry(read.dictSource, '/Type')?.value === '/ObjStm' ? read : null;
                } else {
                    cachedObjStm = null;
                }
                decodedObjStmCache.set(entry.objStmNum, cachedObjStm);
            }
            return cachedObjStm ? extractObjectFromDecodedObjStm(cachedObjStm.decodedBytes, cachedObjStm.dictSource, objNum) : null;
        };

        let catalogBody: string | null = null;
        const rootXrefEntry = lookupXref(rootRef.obj, rootRef.gen);
        if (rootXrefEntry?.type === 1 && rootXrefEntry.gen === rootRef.gen && rootXrefEntry.offset >= 0 && rootXrefEntry.offset < size) {
            const objectChunk = decodeLatin1(await readSlice(rootXrefEntry.offset, PDF_CATALOG_PROBE_WINDOW_BYTES));
            catalogBody = findDirectPdfObjectBody(objectChunk, rootRef.obj, rootRef.gen);
        } else if (rootXrefEntry?.type === 2) {
            catalogBody = await resolveObjectBodyByXref(rootRef.obj, rootRef.gen);
        }
        if (catalogBody === null) {
            const headText = decodeLatin1(await readSlice(0, PDF_CATALOG_PROBE_WINDOW_BYTES));
            catalogBody =
                findDirectPdfObjectBody(headText, rootRef.obj, rootRef.gen) ?? findDirectPdfObjectBody(tailText, rootRef.obj, rootRef.gen);
        }
        let fullFileBytes: Uint8Array | null = null;
        let fullFileText: string | null = null;
        if (catalogBody === null && size <= PDF_CATALOG_FULL_FALLBACK_MAX_BYTES) {
            fullFileBytes = await readSlice(0, size);
            fullFileText = decodeLatin1(fullFileBytes);
            catalogBody =
                findDirectPdfObjectBody(fullFileText, rootRef.obj, rootRef.gen) ??
                (await findObjectBodyInObjectStreams(fullFileBytes, fullFileText, rootRef.obj));
        }
        if (catalogBody === null) {
            return null;
        }

        const needsRenderingEntry = parseTopLevelPdfDictEntry(catalogBody, '/NeedsRendering');
        if (!needsRenderingEntry) {
            return false;
        }
        if (needsRenderingEntry.value === 'true') {
            return true;
        }
        if (needsRenderingEntry.value === 'false') {
            return false;
        }
        if (needsRenderingEntry.ref) {
            let targetBody = await resolveObjectBodyByXref(needsRenderingEntry.ref.obj, needsRenderingEntry.ref.gen);
            if (targetBody === null && size <= PDF_CATALOG_FULL_FALLBACK_MAX_BYTES) {
                fullFileBytes ??= await readSlice(0, size);
                fullFileText ??= decodeLatin1(fullFileBytes);
                targetBody =
                    findDirectPdfObjectBody(fullFileText, needsRenderingEntry.ref.obj, needsRenderingEntry.ref.gen) ??
                    (await findObjectBodyInObjectStreams(fullFileBytes, fullFileText, needsRenderingEntry.ref.obj));
            }
            const targetToken = targetBody ? readPdfToken(targetBody, 0)?.token : null;
            if (targetToken === 'true') {
                return true;
            }
            if (targetToken === 'false') {
                return false;
            }
        }
        return null;
    } catch {
        return null;
    }
}

export async function readPdfDocumentXfaMetadata(pdfDocument: IPdfDocument | null | undefined): Promise<IPdfDocumentXfaMetadata> {
    if (!pdfDocument) {
        return {hasAcroFormFields: null, needsRendering: null};
    }
    const isPureXfa = 'isPureXfa' in pdfDocument && pdfDocument.isPureXfa === true;
    if (!('getMetadata' in pdfDocument) || typeof pdfDocument.getMetadata !== 'function') {
        return {hasAcroFormFields: null, needsRendering: isPureXfa ? true : null};
    }
    try {
        const metadata: unknown = await pdfDocument.getMetadata();
        if (!isRecord(metadata) || !isRecord(metadata.info)) {
            return {hasAcroFormFields: null, needsRendering: isPureXfa ? true : null};
        }
        const hasAcroFormFields = typeof metadata.info.IsAcroFormPresent === 'boolean' ? metadata.info.IsAcroFormPresent : null;
        const needsRendering = typeof metadata.info.NeedsRendering === 'boolean' ? metadata.info.NeedsRendering : isPureXfa ? true : null;
        return {hasAcroFormFields, needsRendering};
    } catch {
        return {hasAcroFormFields: null, needsRendering: isPureXfa ? true : null};
    }
}

export async function readPdfDocumentHasAcroFormFields(pdfDocument: IPdfDocument | null | undefined): Promise<boolean | null> {
    return (await readPdfDocumentXfaMetadata(pdfDocument)).hasAcroFormFields;
}

interface IOcrCompletePayload extends IOcrSearchablePdfResult {
    sourceWorkingCopyPath: TDocumentRef;
}

interface IWorkspaceDocumentLifecycleEffectsOptions extends Omit<
    IDocumentTransitionDeps,
    | 'bookmarkItems'
    | 'bookmarksDirty'
    | 'bookmarkEditMode'
    | 'pageLabels'
    | 'pageLabelRanges'
    | 'pageLabelsDirty'
    | 'consumePreservedSourceReloadMetadata'
> {
    documentAnnotations: TPdfDocumentAnnotations;
    metadata: ReturnType<typeof useMetadataSession>;
    documentRevisionInfo: Ref<IDocumentRevisionInfo | null>;
    documentRevisionToken: Ref<TDocumentRevisionToken | null>;
    pdfConformanceProfile?: Readonly<Ref<IPdfConformanceProfile | null>>;
    pdfDocument?: Readonly<Ref<IPdfDocument | null>>;
    /** OCR rewrites the document under every view of it; each keeps its page. */
    views: Pick<TDocumentViews, 'viewPorts' | 'prepareReload'>;
    totalPages: Readonly<Ref<number>>;
    /** The page OCR's current-page range means: the page of the view whose toolbar shows the run. */
    ocrCurrentPage: () => number;
    /** A save, history step, export or page operation holds the document. */
    isBusy: Ref<boolean>;
    clearOcrCache: (path: TDocumentRef) => void;
    ensureHistoryBaselineForMutation: () => Promise<boolean>;
    /** Resolves to the published revision's job, or null when nothing was published. */
    reloadWorkingCopyIntoHistory: () => Promise<IPdfSourceJob | null>;
    runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
}

export const useWorkspaceDocumentLifecycleEffects = (options: IWorkspaceDocumentLifecycleEffectsOptions) => {
    const {
        documentRevisionInfo,
        documentRevisionToken,
        views,
        pdfSrc,
        totalPages,
        workingCopyPath,
        pdfError,
        clearViews,
        annotationComments,
        annotationActiveCommentStableKey,
        annotationEditorState,
        metadata,
        resetAnnotationTracking,
        resetSearchCache,
        closeSearch,
        closeContextMenus,
        closeAllAnnotationNotes,
        clearOcrCache,
        ensureHistoryBaselineForMutation,
        reloadWorkingCopyIntoHistory,
        runWithDocumentOperationLease,
    } = options;

    const {
        bookmarkState: {bookmarkItems, bookmarksDirty, bookmarkEditMode},
        pageLabelState: {pageLabels, pageLabelRanges, pageLabelsDirty},
        consumePreservedSourceReloadMetadata,
    } = metadata;

    const documentFiles = getDocumentFilesCapability();
    const {t} = useTypedI18n();
    const toast = useToast();
    const {presentFailureToast, presentNoticeToast} = useFailureToast();
    let revisionRefreshRequestId = 0;
    let xfaNoticeRequestId = 0;
    let xfaNoticeSequence = 0;
    let noticedXfaWorkingCopyPath: TDocumentRef | null = null;
    let activeXfaNoticeToastId: string | null = null;

    function dismissActiveXfaNoticeToast() {
        if (activeXfaNoticeToastId !== null) {
            if (typeof toast.remove === 'function') {
                toast.remove(activeXfaNoticeToastId);
            }
            activeXfaNoticeToastId = null;
        }
    }

    function hasCurrentRevisionForPath(path: TDocumentRef) {
        return workingCopyPath.value === path && documentRevisionInfo.value?.documentRef === path && documentRevisionToken.value !== null;
    }

    async function refreshDocumentRevision(path: TDocumentRef): Promise<boolean> {
        const requestId = ++revisionRefreshRequestId;
        try {
            const revision = await documentFiles.getDocumentRevision(path);
            if (requestId === revisionRefreshRequestId && workingCopyPath.value === path) {
                documentRevisionInfo.value = revision;
                return true;
            }
            // A replace can publish the new revision through the event channel
            // while this read is in flight. That event is authoritative; do
            // not reject an otherwise valid OCR apply merely because this
            // superseded read lost the race.
            return hasCurrentRevisionForPath(path);
        } catch {
            if (requestId === revisionRefreshRequestId && workingCopyPath.value === path) {
                documentRevisionInfo.value = null;
            }
            return hasCurrentRevisionForPath(path);
        }
    }

    watch(
        workingCopyPath,
        (path) => {
            revisionRefreshRequestId += 1;
            const preparedRevision = documentRevisionInfo.value;
            const preservesPreparedRevision =
                path !== null && preparedRevision?.documentRef === path && documentRevisionToken.value === preparedRevision.token;
            if (preservesPreparedRevision) {
                return;
            }
            documentRevisionInfo.value = null;
            if (path) {
                void refreshDocumentRevision(path);
            }
        },
        {immediate: true},
    );

    watch(
        [workingCopyPath, () => options.pdfConformanceProfile?.value ?? null, () => options.pdfDocument?.value ?? null],
        ([path, profile, currentPdfDocument]) => {
            if (path !== noticedXfaWorkingCopyPath) {
                xfaNoticeRequestId += 1;
                noticedXfaWorkingCopyPath = null;
                dismissActiveXfaNoticeToast();
            }
            if (!path || !profile?.hasXfa || noticedXfaWorkingCopyPath === path) {
                return;
            }
            if (options.pdfDocument && !currentPdfDocument) {
                return;
            }
            const requestId = ++xfaNoticeRequestId;
            void (async () => {
                const {hasAcroFormFields, needsRendering} = await readPdfDocumentXfaMetadata(currentPdfDocument);
                const resolvedNeedsRendering =
                    needsRendering === null &&
                    profile.hasAcroForm &&
                    hasAcroFormFields !== false &&
                    typeof documentFiles.statFile === 'function' &&
                    typeof documentFiles.readFileRange === 'function'
                        ? await readPdfCatalogNeedsRendering(documentFiles, path)
                        : needsRendering;
                if (
                    requestId !== xfaNoticeRequestId ||
                    workingCopyPath.value !== path ||
                    options.pdfConformanceProfile?.value?.hasXfa !== true ||
                    noticedXfaWorkingCopyPath === path
                ) {
                    return;
                }
                const noticeKind = resolveXfaFormNoticeKind({
                    hasXfa: true,
                    hasAcroForm: profile.hasAcroForm,
                    hasAcroFormFields,
                    needsRendering: resolvedNeedsRendering,
                });
                if (!noticeKind) {
                    return;
                }
                noticedXfaWorkingCopyPath = path;
                const toastId = `xfa-form-unsupported:${++xfaNoticeSequence}:${path}`;
                activeXfaNoticeToastId = toastId;
                presentNoticeToast({
                    id: toastId,
                    tone: 'warning',
                    title: t('errors.file.xfaFormUnsupportedTitle'),
                    description: t(
                        noticeKind === 'pure'
                            ? 'errors.file.xfaFormUnsupportedDescription'
                            : 'errors.file.xfaHybridFormUnsupportedDescription',
                    ),
                    duration: Number.POSITIVE_INFINITY,
                    progress: false,
                    onDismiss: () => {
                        if (activeXfaNoticeToastId === toastId) {
                            activeXfaNoticeToastId = null;
                        }
                    },
                });
            })();
        },
        {immediate: true},
    );

    const unsubscribeDocumentRevision = documentFiles.onDocumentRevisionChanged((event) => {
        if (event.documentRef !== workingCopyPath.value) {
            return;
        }
        revisionRefreshRequestId += 1;
        documentRevisionInfo.value = event;
    });

    tryOnScopeDispose(() => {
        xfaNoticeRequestId += 1;
        dismissActiveXfaNoticeToast();
        unsubscribeDocumentRevision();
    });

    const {resetDocumentPresentation} = useDocumentTransitions({
        pdfSrc,
        workingCopyPath,
        pdfError,
        clearViews,
        annotationComments,
        annotationActiveCommentStableKey,
        annotationEditorState,
        bookmarkItems,
        bookmarksDirty,
        bookmarkEditMode,
        pageLabels,
        pageLabelRanges,
        pageLabelsDirty,
        resetAnnotationTracking,
        resetSearchCache,
        closeSearch,
        closeContextMenus,
        closeAllAnnotationNotes,
        consumePreservedSourceReloadMetadata,
    });

    async function acknowledgeOcrResultFile(payload: IOcrCompletePayload) {
        if (!payload.requiresCleanupAck) {
            return;
        }
        try {
            const result = await getOcrCapability().acknowledgeResultFile(
                payload.requestId,
                payload.pdfPath,
                payload.sourceWorkingCopyPath,
                payload.sourceDocumentRevisionToken,
            );
            if (!result.cleaned && result.error) {
                BrowserLogger.warn('ocr', 'OCR cleanup acknowledgement was rejected', {
                    requestId: payload.requestId,
                    path: payload.pdfPath,
                    error: result.error,
                });
            }
        } catch (error) {
            BrowserLogger.warn('ocr', 'Failed to acknowledge OCR temp result file', {
                requestId: payload.requestId,
                path: payload.pdfPath,
                error,
            });
        }
    }

    async function replaceOcrWorkingCopy(payload: IOcrCompletePayload, onCommitted?: (revision: TDocumentRevisionToken) => void) {
        try {
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            clearOcrCache(payload.sourceWorkingCopyPath);
            resetSearchCache();
            if (!(await ensureHistoryBaselineForMutation())) {
                throw new Error('Failed to prime OCR history before applying searchable PDF result');
            }
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            await documentFiles.replaceWorkingCopyFromPath(payload.sourceWorkingCopyPath, payload.pdfPath, {
                expectedDocumentRevisionToken: payload.sourceDocumentRevisionToken,
            });
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            if (!(await refreshDocumentRevision(payload.sourceWorkingCopyPath))) {
                throw new Error('Failed to refresh the working-copy revision after OCR apply');
            }
            if (documentRevisionToken.value !== null) {
                onCommitted?.(documentRevisionToken.value);
            }
            // The searchable PDF keeps every page's geometry: each view keeps
            // its picture and reading point while the text layers are rebuilt.
            if (documentRevisionToken.value !== null) {
                await prepareDocumentViewsForRevisionSwap(views, {
                    documentRevision: documentRevisionToken.value,
                    invalidatedPages: Array.from({length: totalPages.value}, (_, index) => index + 1),
                }).catch((error: unknown) => {
                    // The reload still opens the searchable PDF, only as a fresh open.
                    BrowserLogger.warn('ocr', 'Could not preserve the viewer surface for the OCR reload', {error});
                });
            }
            return await reloadWorkingCopyIntoHistory();
        } finally {
            await acknowledgeOcrResultFile(payload);
        }
    }

    async function applyOcrCompleteResult(
        payload: IOcrCompletePayload,
        onCommitted?: (revision: TDocumentRevisionToken) => void,
    ): Promise<boolean> {
        const warmupPageCountHint = totalPages.value > 0 ? totalPages.value : undefined;
        const applyReload = () =>
            metadata.runWithPreservedMetadataReload(
                async () => {
                    const job = await replaceOcrWorkingCopy(payload, onCommitted);
                    return job && {outcome: views.viewPorts.value.size ? await job.finished : null};
                },
                () => views.prepareReload(),
            );
        const result = runWithDocumentOperationLease ? await runWithDocumentOperationLease('ocr-apply', applyReload) : await applyReload();
        if (!result) {
            return false;
        }

        if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
            return false;
        }
        void getSearchCapability()
            .warmIndex(payload.sourceWorkingCopyPath, {...(warmupPageCountHint === undefined ? {} : {pageCount: warmupPageCountHint})})
            .catch((error: unknown) => {
                BrowserLogger.debug('pdf-search', 'Failed to prewarm search index after OCR', {
                    path: payload.sourceWorkingCopyPath,
                    pageCount: warmupPageCountHint,
                    error,
                });
            });
        // The searchable bytes are in history; a view that failed to show them shows its load failure.
        if (result.outcome?.status === 'failed') {
            BrowserLogger.warn('ocr', 'OCR result was applied but the view failed to load it', {error: result.outcome.error});
        } else {
            toast.add({
                color: 'success',
                title: t('ocr.complete'),
            });
        }
        return true;
    }

    async function handleOcrComplete(payload: IOcrCompletePayload, onCommitted?: (revision: TDocumentRevisionToken) => void) {
        try {
            return await applyOcrCompleteResult(payload, onCommitted);
        } catch (error) {
            if (isStaleRevisionError(error)) {
                await acknowledgeOcrResultFile(payload);
                const failure = BrowserLogger.error(
                    'ocr',
                    'OCR result could not be applied because the document changed',
                    error,
                    getFailureReceipt(error) ?? {code: 'RENDERER_OCR_RUN_FAILED'},
                );
                presentFailureToast({
                    failure,
                    title: t('errors.ocr.changedReload'),
                });
                return false;
            }
            const failure = BrowserLogger.error(
                'ocr',
                'Failed to apply OCR result',
                {
                    requestId: payload.requestId,
                    sourceWorkingCopyPath: payload.sourceWorkingCopyPath,
                    pdfPath: payload.pdfPath,
                    error,
                },
                {code: 'RENDERER_OCR_RUN_FAILED'},
            );
            presentFailureToast({
                failure,
                title: t('errors.ocr.createSearchablePdf'),
            });
            return false;
        }
    }

    // The document's OCR run: views show it, none of them owns it.
    const ocr = useOcrPopupPresenter({
        context: {
            currentPage: options.ocrCurrentPage,
            totalPages,
            workingCopyPath,
            busy: options.isBusy,
        },
        applyResult: handleOcrComplete,
    });

    return {
        ocr,
        resetDocumentPresentation,
    };
};
