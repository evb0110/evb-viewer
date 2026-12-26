import type { IPageText } from '@pdf-core/pageText';

function normalizeSemanticText(value: string) {
    return value.replace(/\s+/gu, ' ').trim().toLocaleLowerCase();
}

/** The whole text of an OCR result, after checking that it contains the expected words. */
export function assertRecognizedText(pages: readonly IPageText[], expectedText: string) {
    const recognizedText = pages
        .map((entry) => entry.text)
        .join(' ')
        .replace(/\s+/gu, ' ')
        .trim();
    if (!normalizeSemanticText(recognizedText).includes(normalizeSemanticText(expectedText))) {
        throw new Error(`OCR output did not contain expected semantic text: ${JSON.stringify({ expectedText, recognizedText })}`);
    }
    return recognizedText;
}
