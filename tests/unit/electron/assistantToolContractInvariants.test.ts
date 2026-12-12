import { describe, expect, it } from 'vitest';
import { AGENT_CAPABILITY_TEMPLATES } from '@electron/features/agent/mcp/agentCapabilityTemplates';
import { validateJsonObjectAgainstSchema, validateMcpToolArguments } from '@electron/features/agent/mcp/mcpToolDefinitions';
import { AGENT_OCR_RUN_INPUT_SCHEMA } from '@contracts/agentOcr';

describe('assistant tool contract invariants', () => {
    it('uses the advertised schema itself as the recursive runtime validator', () => {
        const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === 'document.search');
        if (!template) {
            throw new Error('document.search template is missing');
        }
        expect(() =>
            validateJsonObjectAgainstSchema(
                'document.search',
                {
                    query: 'needle',
                    unexpected: true,
                },
                template.inputSchema,
            ),
        ).toThrow(/advertised schema/u);
        expect(() => validateJsonObjectAgainstSchema('document.search', { query: 'needle' }, template.inputSchema)).not.toThrow();
    });

    it.each([
        ['annotation.open_note', {}],
        ['annotation.update_note', { text: '' }],
    ])('rejects absent and blank annotation references for %s at the MCP boundary', (id, extra) => {
        for (const ref of [
            {},
            { stableKey: '' },
            {
                stableKey: ' \t\n',
                annotationId: '\u00a0',
                id: '\u2003\ufeff',
            },
        ]) {
            expect(() =>
                validateMcpToolArguments('evb_run_action', {
                    id,
                    input: {
                        ...ref,
                        ...extra,
                    },
                }),
            ).toThrow(/advertised schema.*non-blank/u);
        }
        for (const key of ['stableKey', 'annotationId', 'id']) {
            const input = {
                stableKey: ' ',
                annotationId: '',
                id: '\t',
                [key]: ' annotation-1 ',
                ...extra,
            };
            expect(
                validateMcpToolArguments('evb_run_action', {
                    id,
                    input,
                }),
            ).toEqual({
                id,
                input,
            });
        }
    });

    it('advertises the shared OCR contract and enforces replace-all acknowledgement', () => {
        const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === 'ocr.start');
        if (!template) {
            throw new Error('ocr.start template is missing');
        }
        expect(template.inputSchema).toBe(AGENT_OCR_RUN_INPUT_SCHEMA);
        expect(() => validateJsonObjectAgainstSchema('ocr.start', { supersessionPolicy: 'replace-all' }, template.inputSchema)).toThrow(
            /advertised schema/u,
        );
        expect(() =>
            validateJsonObjectAgainstSchema(
                'ocr.start',
                {
                    languages: ['heb', 'eng', 'ell', 'rus'],
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                    open: false,
                },
                template.inputSchema,
            ),
        ).not.toThrow();
        for (const languages of [[], ['hebx'], ['hebx', 'eng'], ['eng', 'eng'], ['eng', 'rus', 'ell', 'heb', 'deu']]) {
            expect(() => validateJsonObjectAgainstSchema('ocr.start', { languages }, template.inputSchema)).toThrow(/advertised schema/u);
        }
        expect(() => validateJsonObjectAgainstSchema('ocr.start', { selectedLanguages: ['eng'] }, template.inputSchema)).toThrow(
            /advertised schema/u,
        );
    });
});
