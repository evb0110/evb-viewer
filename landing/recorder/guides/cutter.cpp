// A miniature sailing cutter for the numbered Bay and Atlas sample PDFs.
// Usage and fixed render settings: ../guides/README.md. No viewer UI is drawn.
#include "studio.hpp"

namespace studio {
void compose(Scene& s, uint32_t) {
    s.height = 4.3;
    const double heel = s.knob("heel", -.067, -.15, .15);
    const int color = int(s.knob("color", 0, 0, 2));
    const V glazes[] = {{.75, .061, .016}, {.014, .25, .29}, {.94, .34, .025}};
    const V glaze = glazes[color];
    const auto at = [=](V p) { return rz(p + V{0, -.03, 0}, heel); };
    int cream = s.solid({{.98, .855, .64}, .44, .04, .16});
    int dark = s.solid({{.019, .062, .10}, .25, .1});
    int lacquer = s.solid({glaze, .31, .13, .05});
    int brass = s.solid({{.93, .56, .13}, .32, .78, .08});
    int timber = s.paint([](V p, V) {
        return Surface{V{.52, .23, .083} * (.84 + .16 * noise({12*p.x, 1.3*p.y, 3*p.z})), .52};
    });

    // Shaped clinker hull, dark keel, gleaming brass rubbing strip.
    auto plank = [&](int mat, double a, double b) {
        s.patch(mat, 84, 6, [=](double u, double v) {
            double x = u*2-1, y = mix(a, b, v);
            double taper = .74 + .26*y;
            return at({x*1.97*taper, -1.64 + .7*y + .21*x*x, .25 + .18*sin(y*pi*.66) - .27*x*x});
        });
    };
    plank(dark, 0, .26);
    plank(lacquer, .26, .77);
    plank(cream, .77, .88);
    plank(timber, .88, .94);
    plank(brass, .94, 1);
    s.oval(timber, at({-.18, .47, -.025}), {.041, 1.59, .041}, 40, heel, .56);
    s.oval(brass, at({-.18, 2.01, -.025}), {.075, .08, .072}, 36, heel);
    s.oval(timber, at({-.94, -.63, .04}), {.84, .034, .041}, 40, heel + .044, .35);
    for (int k=-2; k<=2; k++) {
        double x = k*.44;
        V c = at({x, -1.25+.055*x*x, .49-.098*x*x});
        s.oval(brass, c, {.08, .08, .03}, 32);
        s.oval(dark, c+V{0,0,.026}, {.051, .051, .02}, 32);
    }

    auto sail = [&](bool port) {
        int linen = s.paint([=](V p, V) {
            double t = rz(p, -heel).y;
            bool stripe = t > -.33 && t < -.18;
            V cloth = port ? V{1,.90,.72} : V{.98,.77,.43};
            double weave = .96 + .04 * noise(p*138);
            return Surface{(stripe ? glaze : cloth)*weave, .82, 0, .28};
        });
        s.patch(linen, 68, 68, [=](double u, double v) {
            double w = (1-v)*(.98+.10*sin(v*pi));
            double x = (port ? -.26 : -.10) + (port ? -1.48 : 1.94)*w*u;
            double y = -.56 + (port ? 2.28 : 2.12)*v + .07*u*u - .06*sin(pi*u);
            return at({x, y, .01 + .60*sin(pi*u)*w + .055*sin(pi*v)});
        });
    };
    sail(true);
    sail(false);
    s.patch(lacquer, 30, 6, [=](double u, double v) {
        return at({-.22-.81*u, 1.80 + .22*(1-u)*v+.058*sin(u*6), .03+.07*sin(u*5)});
    });
}
}
