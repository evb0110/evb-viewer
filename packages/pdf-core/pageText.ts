import type { IDocumentTextPageLayout } from '@contracts/documentTextCatalog';

export interface IPageText {
    pageNumber: number;
    text: string;
    /** The page could not be decoded. A blank page leaves this absent. */
    textUnavailable?: true;
    incompleteText?: true;
    /** How the page sets its text, where an EVB OCR layer records it. */
    layout?: IDocumentTextPageLayout;
    /** True when extraction stopped because this page exceeded its single-page byte cap. */
    overBudget?: true;
}
