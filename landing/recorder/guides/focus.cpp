// Offline guide compositor: preserve the real workspace. Only paint its focus
// keyline and the input gesture. No UI text, decoration or moving camera.
#include <png.h>
#include <webp/encode.h>
extern "C" {
#include <libswscale/swscale.h>
}
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <iostream>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

using Pixels = std::vector<unsigned char>;
using Color = std::array<int, 3>;
constexpr Color ink{20, 36, 55}, rust{163, 61, 0}, white{255, 255, 255};
double ramp(double t) { return std::clamp(t, 0., 1.); }

struct Point { double x, y; };
struct Box { double x, y, w, h; };

struct Canvas {
    int width, height;
    double scale;
    Pixels pixels;
    Canvas(int w, int h, double factor) : width(w), height(h), scale(factor), pixels(w * h * 3 + 64) {}

    // Do not manufacture resolution from smaller, already rasterized captures.
    void open(const std::string& path) {
        png_image image{};
        image.version = PNG_IMAGE_VERSION;
        if (!png_image_begin_read_from_file(&image, path.c_str()))
            throw std::runtime_error("Cannot read " + path);
        image.format = PNG_FORMAT_RGB;
        const int w = int(image.width), h = int(image.height);
        Pixels source(PNG_IMAGE_SIZE(image) + 64);
        const png_color bg{255, 255, 255};
        if (!png_image_finish_read(&image, &bg, source.data(), 0, nullptr))
            throw std::runtime_error("Cannot decode " + path);
        if (w != width || h != height)
            throw std::runtime_error("Source must match the native high-DPI viewport: " + path);
        pixels.swap(source);
    }

    void downsample(const Canvas& full) {
        const int w = full.width, h = full.height;
        auto* ctx = sws_getContext(w, h, AV_PIX_FMT_RGB24, width, height, AV_PIX_FMT_RGB24,
                                   SWS_LANCZOS | SWS_ACCURATE_RND, nullptr, nullptr, nullptr);
        if (!ctx) throw std::runtime_error("Could not prepare image scaler");
        const unsigned char* input[] = {full.pixels.data(), nullptr, nullptr, nullptr};
        unsigned char* output[] = {pixels.data(), nullptr, nullptr, nullptr};
        const int from[] = {3 * w, 0, 0, 0}, to[] = {3 * width, 0, 0, 0};
        const int lines = sws_scale(ctx, input, from, 0, h, output, to);
        sws_freeContext(ctx);
        if (lines != height) throw std::runtime_error("Frame conversion incomplete");
    }

    static void blend(unsigned char* p, Color color, double alpha) {
        if (alpha <= 0) return;
        for (int k = 0; k < 3; ++k)
            p[k] = static_cast<unsigned char>(p[k] + (color[k] - p[k]) * ramp(alpha) + .5);
    }

    template<class Draw> void paint(Box b, Draw draw) {
        int x0 = std::max(0, int(std::floor(b.x * scale)));
        int y0 = std::max(0, int(std::floor(b.y * scale)));
        int x1 = std::min(width, int(std::ceil((b.x + b.w) * scale)));
        int y1 = std::min(height, int(std::ceil((b.y + b.h) * scale)));
        for (int j = y0; j < y1; ++j)
            for (int i = x0; i < x1; ++i)
                draw((i + .5) / scale, (j + .5) / scale, pixels.data() + (j * width + i) * 3);
    }

    void outline(Box b) {
        // Signed distance field: keep the stroke clear of the label. Shift
        // the outline inside only at the edge of the physical framebuffer.
        const double l = std::max(2.5, b.x - 2), t = std::max(2.5, b.y - 2);
        const double r = std::min(width / scale - 2.5, b.x + b.w + 2);
        const double d = std::min(height / scale - 2.5, b.y + b.h + 2);
        const double radius = std::min({6., (r - l) * .45, (d - t) * .45});
        paint({l - 4, t - 4, r - l + 8, d - t + 8}, [&](double x, double y, auto p) {
            double a = std::max(l - x, x - r) + radius;
            double b0 = std::max(t - y, y - d) + radius;
            if (std::max(a, b0) < radius - 3.5) return;
            double distance = std::abs(std::hypot(std::max(a, 0.), std::max(b0, 0.))
                                      + std::min(std::max(a, b0), 0.) - radius);
            blend(p, white, .5 + (2.35 - distance) * scale);
            blend(p, rust, .5 + (1.3 - distance) * scale);
        });
    }

    void contact(Point c, double radius, double opacity) {
        const double edge = radius + 3;
        paint({c.x - edge, c.y - edge, edge * 2, edge * 2}, [&](double x, double y, auto p) {
            const double distance = std::abs(std::hypot(x - c.x, y - c.y) - radius);
            blend(p, white, opacity * ramp(.5 + (2.3 - distance) * scale));
            blend(p, rust, opacity * ramp(.5 + (1.15 - distance) * scale));
        });
    }

    void pointer(Point c) {
        // Small, high-contrast cursor with the active point at the tip.
        const double dx = c.x > width / scale - 18 ? -1 : 1;
        const double dy = c.y > height / scale - 24 ? -1 : 1;
        constexpr Point shape[] = {{0,0},{.75,17},{5.1,12.5},{8.9,20},{12.1,18.4},{8.4,11},{14.9,11}};
        paint({c.x - 17, c.y - 22, 34, 44}, [&](double x, double y, auto p) {
            x = (x - c.x) * dx; y = (y - c.y) * dy;
            bool inside = false;
            double least = 1e6;
            for (int i = 0, prev = 6; i < 7; prev = i++) {
                const auto a = shape[prev], b = shape[i];
                double vx = b.x - a.x, vy = b.y - a.y;
                if ((a.y > y) != (b.y > y) && x < a.x + vx * (y - a.y) / vy) inside = !inside;
                double u = ramp(((x - a.x) * vx + (y - a.y) * vy) / (vx * vx + vy * vy));
                least = std::min(least, std::hypot(x - a.x - vx * u, y - a.y - vy * u));
            }
            const double dist = inside ? -least : least;
            blend(p, white, .5 + (1.5 - dist) * scale);
            blend(p, ink, .5 - dist * scale);
        });
    }
};

// Each row comes from the same PNG as the corresponding workspace shot, before
// video downsampling and chroma subsampling. Only the gesture moves during a shot.
struct DetailStrip {
    int width, height, row = 0;
    Pixels pixels;
    DetailStrip(int w, int h) : width(w), height(h), pixels(size_t(w) * h * 3, 255) {}

    void append(const Canvas& raw, Box focus, int x, int y, int w, int h) {
        if (x < 0 || y < 0 || x + w > raw.width || y + h > raw.height || w > width || row + h > height)
            throw std::runtime_error("Invalid high-density detail crop");
        Canvas detail(w, h, raw.scale);
        for (int i = 0; i < h; ++i) {
            auto* src = raw.pixels.data() + ((y + i) * raw.width + x) * 3;
            std::copy_n(src, w * 3, detail.pixels.data() + i * w * 3);
        }
        if (focus.w > 0)
            detail.outline({focus.x - x / raw.scale, focus.y - y / raw.scale, focus.w, focus.h});
        for (int i = 0; i < h; ++i)
            std::copy_n(detail.pixels.data() + i * w * 3, w * 3, pixels.data() + (row + i) * width * 3);
        row += h;
    }

    void save(const char* path) const {
        if (row != height) throw std::runtime_error("Incomplete detail strip");
        unsigned char* data = nullptr;
        const size_t size = WebPEncodeLosslessRGB(pixels.data(), width, height, width * 3, &data);
        if (!size) throw std::runtime_error("WebP encoding failed");
        std::ofstream out(path, std::ios::binary);
        out.write(reinterpret_cast<const char*>(data), size);
        WebPFree(data);
        if (!out) throw std::runtime_error("Could not write detail strip");
    }
};

int main(int argc, char** argv) try {
    if (argc != 7) throw std::runtime_error("Expected width height scale phone timeline strip");
    Canvas base(std::stoi(argv[1]), std::stoi(argv[2]), std::stod(argv[3]));
    Canvas screen = base;
    const bool touch = std::stoi(argv[4]) != 0;
    std::ifstream timeline(argv[5]);
    int nativeWidth, nativeHeight, density, stripWidth, stripHeight;
    if (!(timeline >> nativeWidth >> nativeHeight >> density >> stripWidth >> stripHeight))
        throw std::runtime_error("Missing input timeline");
    Canvas raw(nativeWidth, nativeHeight, density);
    DetailStrip strip(stripWidth, stripHeight);
    std::string current, path;
    int count, visible, x, y, w, h;
    Box focus;
    while (timeline >> count >> visible >> focus.x >> focus.y >> focus.w >> focus.h >> x >> y >> w >> h) {
        if (timeline.get() != '\t' || !std::getline(timeline, path))
            throw std::runtime_error("Invalid frame description");
        if (current != path) {
            raw.open(path);
            base.downsample(raw);
            current = path;
        }
        if (w > 0) strip.append(raw, focus, x, y, w, h);
        Point last{}, tip{};
        double radius = 0, opacity = 0, previous = 0;
        for (int i = 0; i < count; ++i) {
            if (visible && !(timeline >> tip.x >> tip.y >> radius >> opacity))
                throw std::runtime_error("Missing input gesture");
            if (i == 0 || tip.x != last.x || tip.y != last.y || radius != previous) {
                screen.pixels = base.pixels;
                if (focus.w > 0) screen.outline(focus);
                if (radius > 0) screen.contact(tip, radius, opacity);
                if (visible && !touch) screen.pointer(tip);
                last = tip;
                previous = radius;
            }
            size_t size = size_t(screen.width) * screen.height * 3;
            if (std::fwrite(screen.pixels.data(), 1, size, stdout) != size)
                throw std::runtime_error("Encoder closed its input");
        }
    }
    strip.save(argv[6]);
    return 0;
} catch (const std::exception& e) {
    std::cerr << "Guide compositor: " << e.what() << '\n';
    return 1;
}
