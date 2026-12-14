// Orthographic, lifted corner of the same Atlas page used in the demonstration.
#include "studio.hpp"
#include <fstream>
using namespace studio;

void studio::compose(Scene& scene, uint32_t) {
    const int page = int(scene.knob("page", 2, 1, 6));
    const double bend = scene.knob("bend", .8, 0, 1);
    const double tilt = scene.knob("tilt", .08, -.15, .15);
    std::ifstream ppm(".devkit/extract-pages/page-" + std::to_string(page) + ".ppm", std::ios::binary);
    std::string header;
    int w, h, depth;
    if (!(ppm >> header >> w >> h >> depth) || header != "P6" || w != 600 || h != 330 || depth != 255)
        throw std::runtime_error("Render Atlas.pdf at 72 dpi first.");
    ppm.get();
    std::vector<unsigned char> pixels(w*h*3);
    if (!ppm.read(reinterpret_cast<char*>(pixels.data()), pixels.size()))
        throw std::runtime_error("Missing Atlas texture.");

    scene.height = 3.25;
    const double pitch = -.37;
    auto face = scene.paint([=](V point, V) {
        V q = rx(rz(point, -tilt), -pitch);
        int col = std::clamp(int((q.x+2)*150),0,w-1);
        int row = std::clamp(int((1.1-q.y)*150),0,h-1);
        const auto* texel = pixels.data() + (row*w+col)*3;
        auto linear = [](double channel){return pow(channel/255., 2.2);};
        V paper{linear(texel[0]),linear(texel[1]),linear(texel[2])};
        return Surface{paper*(.88+.05*noise(q*265)), .89, 0, .15};
    });
    auto position = [=](double u, double v, double z) {
        double curl = std::max(0., (u-.62)*2.6);
        double lift = bend * (curl*curl*(.61-.37*v) + .12*sin(pi*u)*(v-.5));
        return rz(rx({4*u-2,2.2*v-1.1,z+lift}, pitch), tilt);
    };
    scene.patch(face, 68, 10, [=](double u,double v){return position(u,v,0);});
    auto edge = scene.solid({{.77,.70,.57},.86});
    scene.patch(edge,68,1,[=](double u,double v){return position(u,0,-.032*v);});
    scene.patch(edge,10,1,[=](double u,double v){return position(1,u,-.032*v);});
}
