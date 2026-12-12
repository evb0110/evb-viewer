import { expect, it } from 'vitest';
import { QPDF_ENGINE_GLUE_SHA256 } from '@contracts/diagnostics/replayReceipt';
import { PREBUILT_WASM_FILES } from '../../../scripts/wasm-artifacts.mjs';

it('keeps the replay receipt glue pin in sync with the staged qpdf engine', () => {
    const stagedGlue = PREBUILT_WASM_FILES.find(({ publicRelativePath }) => publicRelativePath === 'public/wasm/evb-qpdf.mjs');
    expect(stagedGlue?.sha256).toBe(QPDF_ENGINE_GLUE_SHA256);
});
