import {
    resolvePdfRenderPerformancePolicy,
    type IPdfRenderPerformancePolicy,
} from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';
import { resolvePdfPageScaleRounding } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { useWindowDevicePixelRatio } from '@app/composables/useWindowDevicePixelRatio';
import { getPerformanceProfile } from '@app/utils/performanceProfile';

export const usePdfViewerOutputScale = (performancePolicy: IPdfRenderPerformancePolicy) => {
    const pixelRatio = useWindowDevicePixelRatio();
    return computed(() => Math.max(performancePolicy.outputScaleFloor, pixelRatio.value));
};

export const usePdfOpeningDimensionRoundStep = () => {
    const outputScale = usePdfViewerOutputScale(resolvePdfRenderPerformancePolicy(getPerformanceProfile()));
    return computed(() => resolvePdfPageScaleRounding(outputScale.value).scaleRoundY);
};
