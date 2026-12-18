export const PDF_RASTER_LAYER_POLICIES = ['intent-usage', 'pdf-default'] as const;
export type TPdfRasterLayerPolicy = (typeof PDF_RASTER_LAYER_POLICIES)[number];
export const PDF_RASTER_ANNOTATION_MODES = ['disable', 'enable', 'enable-forms', 'enable-storage'] as const;
