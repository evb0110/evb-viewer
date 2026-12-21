// Read only the selected reader window on the rehearsal's 24-bit Xvfb
// display. libxcb headers come with the existing libxkbcommon-x11-dev.
#include <png.h>
#include <stdio.h>
#include <stdlib.h>
#include <xcb/xcb.h>

// Look for a solid run inside the test PDF's magenta square. Ignore the
// edges, which vary with zoom, and the unused high byte of each pixel.
static int painted(const unsigned char *pixels, int width, int height) {
    for (int y = 0; y < height; y++) {
        int run = 0;
        for (int x = 0; x < width; x++, pixels += 4) {
            if (pixels[0] >= 248 && pixels[1] <= 7 && pixels[2] >= 248) {
                if (++run == 12) return 1;
            } else {
                run = 0;
            }
        }
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) return 1;
    xcb_window_t window = strtoul(argv[1], NULL, 10);
    xcb_connection_t *display = xcb_connect(NULL, NULL);
    if (xcb_connection_has_error(display)) return 1;
    xcb_get_geometry_reply_t *bounds = xcb_get_geometry_reply(display, xcb_get_geometry(display, window), NULL);
    if (!bounds) return 1;
    int width = bounds->width, height = bounds->height;
    free(bounds);
    xcb_get_image_cookie_t request = xcb_get_image(display, XCB_IMAGE_FORMAT_Z_PIXMAP, window,
                                                   0, 0, width, height, UINT32_MAX);
    xcb_get_image_reply_t *image = xcb_get_image_reply(display, request, NULL);
    if (!image || xcb_get_image_data_length(image) != 4L * width * height) return 1;
    unsigned char *pixels = xcb_get_image_data(image);
    if (argc == 3) {
        // Xvfb stores BGRX. A zero padding byte must not hide a visible frame.
        png_image png = { .version = PNG_IMAGE_VERSION, .width = width, .height = height, .format = PNG_FORMAT_BGRA };
        for (long i = 3; i < 4L * width * height; i += 4) pixels[i] = 255;
        if (!png_image_write_to_file(&png, argv[2], 0, pixels, 0, NULL)) return 1;
    }
    puts(painted(pixels, width, height) ? "painted" : "pending");
    free(image);
    xcb_disconnect(display);
    return 0;
}
