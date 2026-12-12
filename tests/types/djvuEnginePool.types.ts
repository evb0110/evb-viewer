import { renderDjvuPageToImage } from '@electron/features/djvu/main/ddjvuConversion';
import type { IDjvuEngineDocInfoResult, IDjvuEngineRenderToFileResult } from '@electron/features/djvu/main/djvuEngineProtocol';
import { runDjvuEngine } from '@electron/features/djvu/main/djvuEnginePool';
import { detectDjvuHasText } from '@electron/features/djvu/main/textSearch';
import type { IJobBrokerRunContext } from '@electron/resources/jobBroker';

export function verifyDjvuEngineInference(brokerRun: IJobBrokerRunContext) {
    const docInfo: Promise<IDjvuEngineDocInfoResult> = runDjvuEngine(
        {
            type: 'getDocInfo',
            djvuPath: '/tmp/sample.djvu',
        },
        { memoryAdmissionTimeoutMs: null },
    );
    const hasText: Promise<boolean> = runDjvuEngine(
        {
            type: 'hasText',
            djvuPath: '/tmp/sample.djvu',
        },
        { memoryAdmissionTimeoutMs: 20_000 },
    );
    const rendered: Promise<IDjvuEngineRenderToFileResult> = runDjvuEngine(
        {
            type: 'renderPageToFile',
            djvuPath: '/tmp/sample.djvu',
            pageNumber: 1,
            outputPath: '/tmp/page-1.ppm',
            options: { format: 'ppm' },
        },
        { brokerRun },
    );

    void runDjvuEngine(
        // @ts-expect-error getPageInfo requires pageNumber
        {
            type: 'getPageInfo',
            djvuPath: '/tmp/sample.djvu',
        },
        { memoryAdmissionTimeoutMs: null },
    );

    void runDjvuEngine(
        // @ts-expect-error getPageText requires includeZones
        {
            type: 'getPageText',
            djvuPath: '/tmp/sample.djvu',
            pageNumber: 1,
        },
        { memoryAdmissionTimeoutMs: null },
    );

    void runDjvuEngine(
        {
            type: 'getDocInfo',
            djvuPath: '/tmp/sample.djvu',
            // @ts-expect-error excess properties on inline request literals are rejected
            extraField: true,
        },
        { memoryAdmissionTimeoutMs: null },
    );

    // @ts-expect-error missing memoryAdmissionTimeoutMs without brokerRun is rejected
    void runDjvuEngine({ type: 'getDocInfo', djvuPath: '/tmp/sample.djvu' }, {});

    // @ts-expect-error renderDjvuPageToImage requires brokerRun or memoryAdmissionTimeoutMs
    void renderDjvuPageToImage('/tmp/sample.djvu', '/tmp/page-1.ppm', 1, 'job-1', { format: 'ppm' });

    // @ts-expect-error detectDjvuHasText requires explicit memoryAdmissionTimeoutMs option
    void detectDjvuHasText('/tmp/sample.djvu');

    // @ts-expect-error the options object requires memoryAdmissionTimeoutMs
    void detectDjvuHasText('/tmp/sample.djvu', undefined, undefined, {});

    return {
        docInfo,
        hasText,
        rendered,
    };
}
