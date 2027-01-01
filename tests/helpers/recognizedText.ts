import type { IPageText } from '@pdf-core/pageText';

function collapseWhitespace(value: string) {
    return value.replace(/\s+/gu, ' ').trim();
}

/** The whole text of an OCR result, after checking that it contains the expected words. */
export function assertRecognizedText(pages: readonly IPageText[], expectedText: string) {
    const recognizedText = collapseWhitespace(pages.map((entry) => entry.text).join(' '));
    if (!recognizedText.toLocaleLowerCase().includes(collapseWhitespace(expectedText).toLocaleLowerCase())) {
        throw new Error(`OCR output did not contain expected semantic text: ${JSON.stringify({ expectedText, recognizedText })}`);
    }
    return recognizedText;
}
