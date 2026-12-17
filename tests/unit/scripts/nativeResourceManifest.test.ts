import { describe, expect, it } from 'vitest';
import { renderElectronBuilderResources } from '@scripts/generateElectronBuilderResources';

describe('native resource manifest', () => {
    it('omits poppler and scan-cleanup from rendered Electron Builder extraResources', () => {
        const renderedResources = renderElectronBuilderResources();
        expect(renderedResources).not.toContain('poppler');
        expect(renderedResources).not.toContain('scan-cleanup');
        expect(renderedResources).toContain('.tmp/pdf-print-dialog/darwin-${arch}');
        expect(renderedResources).toContain('.tmp/evb-engine/linux-${arch}');
        expect(renderedResources).toContain('.tmp/windows-job-launcher/win32-${arch}');
    });
});
