import { describe, expect, it, vi } from 'vitest';
import { OCR_PLATFORM_FEATURE } from '@contracts/ocrPlatformFeature';
import { decodeOcrLanguages } from '@contracts/ocrLanguages';
import { createPlatformFeaturePreloadClient } from '@electron/preload/ipcClient';
import type { IpcRenderer } from 'electron';

describe('OCR platform feature', () => {
    it('forwards trusted main OCR language results in preload while decodeOcrLanguages validates wire payloads', async () => {
        let result: unknown = [
            {
                code: 'eng',
                script: 'latin',
                direction: 'ltr',
                modelState: 'installed',
                earlyPrintModelState: 'missing',
            },
            {
                code: 'ara',
                script: 'arabic',
                direction: 'rtl',
            },
        ];
        const ipcRenderer: Pick<IpcRenderer, 'invoke' | 'on' | 'removeListener'> = {
            invoke: vi.fn(async () => result),
            on: vi.fn(),
            removeListener: vi.fn(),
        };
        const client = createPlatformFeaturePreloadClient(ipcRenderer as IpcRenderer, OCR_PLATFORM_FEATURE);

        expect(decodeOcrLanguages(result)).toEqual(result);
        await expect(client.getLanguages()).resolves.toEqual(result);

        for (result of [
            {
                code: 'eng',
                script: 'latin',
                direction: 'ltr',
            },
            [
                {
                    code: 'ENG',
                    script: 'latin',
                    direction: 'ltr',
                },
            ],
            [
                {
                    code: 'eng',
                    script: 'future-script',
                    direction: 'ltr',
                },
            ],
            [
                {
                    code: 'eng',
                    script: 'latin',
                    direction: 'ltr',
                },
                {
                    code: 'eng',
                    script: 'latin',
                    direction: 'ltr',
                },
            ],
        ]) {
            expect(decodeOcrLanguages(result)).toBeNull();
            await expect(client.getLanguages()).resolves.toEqual(result);
        }
    });
});
