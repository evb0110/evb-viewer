import { describe, expect, it } from 'vitest';
import { AGENT_OCR_RUN_INPUT_SCHEMA, parseAgentOcrRunOptions } from '@contracts/agentOcr';
import { OCR_MAX_LANGUAGES_PER_PAGE } from '@contracts/ocrLanguages';
import * as v from 'valibot';

describe('agent OCR contract', () => {
    it('does not advertise OSD-only Tesseract modes as output OCR modes', () => {
        for (const mode of [0, 2, 12]) {
            expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, { pageSegmentationMode: mode }).success).toBe(false);
        }
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, { pageSegmentationMode: 13 }).success).toBe(true);
    });

    it('normalizes accepted options and lets popup-only choices fall back to the popup', () => {
        expect(
            parseAgentOcrRunOptions({
                pageRange: 'custom',
                customRange: ' 1-3, 7 ',
                languages: ['rus'],
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 11,
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: true,
                open: false,
            }),
        ).toEqual({
            pageRange: 'custom',
            customRange: '1-3, 7',
            languages: ['rus'],
            qualityProfile: 'poor-scan',
            preprocessingMode: 'clean',
            pageSegmentationMode: 11,
            supersessionPolicy: 'replace-all',
            replaceAllAcknowledged: true,
            open: false,
        });
        expect(
            parseAgentOcrRunOptions({
                pageRange: 'selection',
                customRange: '   ',
                selectedLanguages: ['deu'],
                qualityProfile: 'stock',
                preprocessingMode: 'maybe',
                open: 'yes',
            }),
        ).toEqual({});
        expect(parseAgentOcrRunOptions({ languages: ['heb', 'eng', 'ell', 'rus'] })).toEqual({
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(parseAgentOcrRunOptions(null)).toEqual({});
    });

    it('refuses what desktop and browser OCR refuse, with the same reasons', () => {
        expect(() => parseAgentOcrRunOptions({ languages: ['hebx'] })).toThrow('Unsupported OCR language: hebx');
        expect(() => parseAgentOcrRunOptions({ languages: ['hebx', 'eng'] })).toThrow('Unsupported OCR language: hebx');
        expect(() => parseAgentOcrRunOptions({ languages: ['eng', 'fra', 'deu', 'spa', 'ita'] })).toThrow(
            `OCR recognition accepts at most ${OCR_MAX_LANGUAGES_PER_PAGE} languages per request`,
        );
        expect(() => parseAgentOcrRunOptions({ languages: [] })).toThrow('Choose an OCR language to recognize');
        expect(() => parseAgentOcrRunOptions({ languages: 'eng' })).toThrow('Choose an OCR language to recognize');
        expect(() => parseAgentOcrRunOptions({ languages: ['eng', null] })).toThrow('Unsupported OCR language: object');
        // The advertised schema has no null; the parser refuses it instead of reading it as automatic.
        for (const pageSegmentationMode of [14, null]) {
            expect(() => parseAgentOcrRunOptions({ pageSegmentationMode })).toThrow(
                'pageSegmentationMode must be one of the output-capable Tesseract modes',
            );
        }
        expect(() => parseAgentOcrRunOptions({ supersessionPolicy: 'replace-all' })).toThrow(
            'replace-all OCR requires replaceAllAcknowledged=true',
        );
        for (const supersessionPolicy of ['replace-all', 'replace-evb', undefined]) {
            expect(() => parseAgentOcrRunOptions({ supersessionPolicy, replaceAllAcknowledged: 'yes' })).toThrow(
                'replaceAllAcknowledged must be a boolean',
            );
        }
        expect(() => parseAgentOcrRunOptions({ languages: [' eng '] })).toThrow('Unsupported OCR language:  eng ');
        expect(() => parseAgentOcrRunOptions({ languages: ['eng', 'eng'] })).toThrow('Duplicate OCR language: eng');
    });
});
