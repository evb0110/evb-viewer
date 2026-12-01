import {describe, expect, it} from 'vitest';
import {AGENT_OCR_PAGE_SEGMENTATION_MODES, AGENT_OCR_RUN_INPUT_SCHEMA, parseAgentOcrRunOptions} from '@contracts/agentOcr';
import {AVAILABLE_OCR_LANGUAGES, OCR_MAX_LANGUAGES_PER_PAGE} from '@contracts/ocrLanguages';
import * as v from 'valibot';
import {toJsonSchema} from '@valibot/to-json-schema';
import {AGENT_INPUT_JSON_SCHEMA_CONFIG} from '@electron/features/agent/mcp/mcpCapabilityDescriptors';

function advertise() {
    return toJsonSchema(AGENT_OCR_RUN_INPUT_SCHEMA, AGENT_INPUT_JSON_SCHEMA_CONFIG);
}

describe('agent OCR contract', () => {
    it('keeps the advertised fields and canonical enum values in one schema', () => {
        const advertised = advertise() as {
            properties: Record<
                string,
                {
                    enum?: unknown[];
                    type?: unknown;
                }
            >;
            additionalProperties: boolean;
            if: unknown;
            then: unknown;
        };
        expect(Object.keys(advertised.properties)).toEqual([
            'pageRange',
            'customRange',
            'languages',
            'qualityProfile',
            'preprocessingMode',
            'pageSegmentationMode',
            'supersessionPolicy',
            'replaceAllAcknowledged',
            'open',
        ]);
        expect(advertised.properties.supersessionPolicy?.enum).toEqual(['missing-only', 'replace-evb', 'replace-all']);
        expect(advertised.properties.pageSegmentationMode?.enum).toEqual(AGENT_OCR_PAGE_SEGMENTATION_MODES);
        expect(advertised.properties.pageSegmentationMode?.type).toBe('integer');
        expect(advertised.properties.replaceAllAcknowledged?.type).toBe('boolean');
        expect(advertised.additionalProperties).toBe(false);
        expect(advertised.if).toEqual({properties: {supersessionPolicy: {const: 'replace-all'}}, required: ['supersessionPolicy']});
        expect(advertised.then).toEqual({
            properties: {replaceAllAcknowledged: {const: true}},
            required: ['replaceAllAcknowledged'],
        });
    });

    it('does not advertise OSD-only Tesseract modes as output OCR modes', () => {
        for (const mode of [0, 2, 12]) {
            expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {pageSegmentationMode: mode}).success).toBe(false);
        }
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {pageSegmentationMode: 13}).success).toBe(true);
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
        expect(parseAgentOcrRunOptions({languages: ['heb', 'eng', 'ell', 'rus']})).toEqual({
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(parseAgentOcrRunOptions(null)).toEqual({});
    });

    it('refuses what desktop and browser OCR refuse, with the same reasons', () => {
        expect(() => parseAgentOcrRunOptions({languages: ['hebx']})).toThrow('Unsupported OCR language: hebx');
        expect(() => parseAgentOcrRunOptions({languages: ['hebx', 'eng']})).toThrow('Unsupported OCR language: hebx');
        expect(() => parseAgentOcrRunOptions({languages: ['eng', 'fra', 'deu', 'spa', 'ita']})).toThrow(
            `OCR recognition accepts at most ${OCR_MAX_LANGUAGES_PER_PAGE} languages per request`,
        );
        expect(() => parseAgentOcrRunOptions({languages: []})).toThrow('Choose an OCR language to recognize');
        expect(() => parseAgentOcrRunOptions({languages: 'eng'})).toThrow('Choose an OCR language to recognize');
        expect(() => parseAgentOcrRunOptions({languages: ['eng', null]})).toThrow('Unsupported OCR language: object');
        // The advertised schema has no null; the parser refuses it instead of reading it as automatic.
        for (const pageSegmentationMode of [14, null]) {
            expect(() => parseAgentOcrRunOptions({pageSegmentationMode})).toThrow(
                'pageSegmentationMode must be one of the output-capable Tesseract modes',
            );
        }
        expect(() => parseAgentOcrRunOptions({supersessionPolicy: 'replace-all'})).toThrow(
            'replace-all OCR requires replaceAllAcknowledged=true',
        );
        for (const supersessionPolicy of ['replace-all', 'replace-evb', undefined]) {
            expect(() => parseAgentOcrRunOptions({supersessionPolicy, replaceAllAcknowledged: 'yes'})).toThrow(
                'replaceAllAcknowledged must be a boolean',
            );
        }
        expect(() => parseAgentOcrRunOptions({languages: [' eng ']})).toThrow('Unsupported OCR language:  eng ');
        expect(() => parseAgentOcrRunOptions({languages: ['eng', 'eng']})).toThrow('Duplicate OCR language: eng');
    });

    it('advertises only registry language codes, bounded by the shared language limit', () => {
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {languages: ['eng']}).success).toBe(true);
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {languages: ['heb', 'eng', 'ell', 'rus']}).success).toBe(true);
        for (const languages of [['hebx'], ['hebx', 'eng'], ['eng', 'fra', 'deu', 'spa', 'ita'], [' eng '], ['eng', 'eng'], []]) {
            expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {languages}).success).toBe(false);
        }
        const advertised = advertise() as {
            properties: {languages: {type: string; items: {enum: unknown[]}; minItems: number; maxItems: number; uniqueItems: boolean}};
        };
        expect(advertised.properties.languages).toMatchObject({
            type: 'array',
            items: {enum: AVAILABLE_OCR_LANGUAGES.map((language) => language.code)},
            minItems: 1,
            maxItems: OCR_MAX_LANGUAGES_PER_PAGE,
            uniqueItems: true,
        });
    });

    it('requires explicit acknowledgement for replace-all and rejects unknown fields', () => {
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {supersessionPolicy: 'replace-all'}).success).toBe(false);
        expect(
            v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {
                supersessionPolicy: 'replace-all',
                replaceAllAcknowledged: true,
            }).success,
        ).toBe(true);
        expect(v.safeParse(AGENT_OCR_RUN_INPUT_SCHEMA, {selectedLanguages: ['eng']}).success).toBe(false);
    });
});
