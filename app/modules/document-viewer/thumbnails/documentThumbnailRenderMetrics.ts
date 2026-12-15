export interface IThumbnailStyleLike {
    getPropertyValue(property: string): string;
}

export interface IResolveThumbnailRenderWidthOptions {
    containerClientWidth: number;
    containerStyle: IThumbnailStyleLike;
    minWidth: number;
    thumbnailStyle: IThumbnailStyleLike | null;
}

export interface IResolveThumbnailItemChromeHeightOptions {
    labelHeight: number;
    thumbnailStyle: IThumbnailStyleLike;
}

const DEFAULT_THUMBNAIL_RASTER_WIDTH_BUCKET = 32;
export const THUMBNAIL_VIRTUAL_OVERSCAN_PX_DEFAULT = 700;
export const THUMBNAIL_VIRTUAL_OVERSCAN_PX_LOW_TIER = 320;
export const THUMBNAIL_RENDER_OVERSCAN_PX_DEFAULT = 420;
export const THUMBNAIL_RENDER_OVERSCAN_PX_LOW_TIER = 120;

export interface IThumbnailOverscanMetrics {
    readonly virtualOverscanPx: number;
    readonly renderOverscanPx: number;
}

export function resolveThumbnailOverscanMetrics(lowTier: boolean): IThumbnailOverscanMetrics {
    if (lowTier) {
        return {
            virtualOverscanPx: THUMBNAIL_VIRTUAL_OVERSCAN_PX_LOW_TIER,
            renderOverscanPx: THUMBNAIL_RENDER_OVERSCAN_PX_LOW_TIER,
        };
    }
    return {
        virtualOverscanPx: THUMBNAIL_VIRTUAL_OVERSCAN_PX_DEFAULT,
        renderOverscanPx: THUMBNAIL_RENDER_OVERSCAN_PX_DEFAULT,
    };
}

function parseCssPixelValue(value: string) {
    const parsed = Number.parseFloat(value);
    return Number.isFinite(parsed) ? parsed : 0;
}

function resolveHorizontalInset(style: IThumbnailStyleLike, ...properties: string[]) {
    return properties.reduce((total, property) => {
        const value = style.getPropertyValue(property);
        return total + parseCssPixelValue(value);
    }, 0);
}

export function resolveThumbnailItemChromeHeightFromStyles({ labelHeight, thumbnailStyle }: IResolveThumbnailItemChromeHeightOptions) {
    const verticalInset = resolveHorizontalInset(
        thumbnailStyle,
        'padding-top',
        'padding-bottom',
        'border-top-width',
        'border-bottom-width',
    );
    const rowGap = parseCssPixelValue(thumbnailStyle.getPropertyValue('row-gap') || thumbnailStyle.getPropertyValue('gap'));

    return Math.max(0, verticalInset + rowGap + Math.max(0, labelHeight));
}

export interface IThumbnailHorizontalInsets {
    readonly containerHorizontalInset: number;
    readonly thumbnailHorizontalInset: number;
}

export function resolveThumbnailHorizontalInsetsFromStyles(
    containerStyle: IThumbnailStyleLike,
    thumbnailStyle: IThumbnailStyleLike | null,
): IThumbnailHorizontalInsets {
    return {
        containerHorizontalInset: resolveHorizontalInset(containerStyle, 'padding-left', 'padding-right'),
        thumbnailHorizontalInset: thumbnailStyle
            ? resolveHorizontalInset(thumbnailStyle, 'padding-left', 'padding-right', 'border-left-width', 'border-right-width')
            : 0,
    };
}

export function resolveThumbnailRenderWidthFromStyles({
    containerClientWidth,
    containerStyle,
    minWidth,
    thumbnailStyle,
}: IResolveThumbnailRenderWidthOptions) {
    const { containerHorizontalInset, thumbnailHorizontalInset } = resolveThumbnailHorizontalInsetsFromStyles(
        containerStyle,
        thumbnailStyle,
    );

    return Math.max(minWidth, Math.floor(containerClientWidth - containerHorizontalInset - thumbnailHorizontalInset));
}

export function resolveThumbnailRasterWidth(cssWidth: number, bucketSize = DEFAULT_THUMBNAIL_RASTER_WIDTH_BUCKET) {
    const normalizedBucketSize = Math.max(1, Math.round(bucketSize));
    return Math.max(1, Math.ceil(Math.max(1, cssWidth) / normalizedBucketSize) * normalizedBucketSize);
}

export function resolveThumbnailOutputScale(devicePixelRatio: number) {
    return Number.isFinite(devicePixelRatio) && devicePixelRatio > 0 ? devicePixelRatio : 1;
}
