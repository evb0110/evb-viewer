import { describe, expect, it } from 'vitest';
import { buildPdfCommittedOpenPageShellStyle } from '@app/modules/pdf-viewer/engine/pdf-initial-surface-placeholder/buildPdfCommittedOpenPageShellStyle';

describe('buildPdfCommittedOpenPageShellStyle', () => {
    it('keeps a cold open on committed empty pixels instead of fabricating paper geometry', () => {
        expect(buildPdfCommittedOpenPageShellStyle({ pageStyle: null })).toBeNull();
        expect(
            buildPdfCommittedOpenPageShellStyle({
                pageStyle: {
                    width: 'calc(100% - 2.5rem)',
                    height: '1224.51px',
                },
            }),
        ).toBeNull();
    });
});
