import type { TAnnotationTool } from '@app/types/annotations';

export const ANNOTATION_MENU_TOOLS = [
    { tool: 'draw', label: 'annotations.draw', icon: 'i-ph-pen-nib' },
    { tool: 'text', label: 'annotations.text', icon: 'i-ph-text-t' },
    { tool: 'note', label: 'annotations.createNotes', icon: 'i-ph-chat-circle-dots' },
    { tool: 'highlight', label: 'annotations.highlight', icon: 'i-ph-highlighter' },
    { tool: 'underline', label: 'annotations.underline', icon: 'i-ph-text-underline' },
    { tool: 'strikethrough', label: 'annotations.strikethrough', icon: 'i-ph-text-strikethrough' },
    { tool: 'squiggly', label: 'annotations.squiggly', icon: 'i-ph-wave-sine' },
    { tool: 'rectangle', label: 'annotations.rectangle', icon: 'i-ph-rectangle' },
    { tool: 'circle', label: 'annotations.circle', icon: 'i-ph-circle' },
    { tool: 'line', label: 'annotations.line', icon: 'i-ph-line-segment' },
    { tool: 'arrow', label: 'annotations.arrow', icon: 'i-ph-arrow-up-right' },
] as const satisfies readonly { readonly tool: TAnnotationTool; readonly label: string; readonly icon: string }[];
