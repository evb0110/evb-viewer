// Orthographic paper curl using the actual source and saved scan as textures.
#include "studio.hpp"
#include <fstream>
using namespace studio;

void studio::compose(Scene& scene, uint32_t) {
    const bool copy = scene.knob("copy", 0, 0, 1) > .5;
    std::ifstream ppm(copy ? ".devkit/optimize-pdf/copy.ppm" : ".devkit/optimize-pdf/original.ppm", std::ios::binary);
    std::string header;
    int w, h, depth;
    if (!(ppm >> header >> w >> h >> depth) || header != "P6" || w <= 0 || h != 980 || depth != 255)
        throw std::runtime_error("Prepare the scan with art.sh.");
    ppm.get();
    std::vector<unsigned char> pixels(w*h*3);
    if (!ppm.read(reinterpret_cast<char*>(pixels.data()), pixels.size()))
        throw std::runtime_error("Missing pixels.");

    scene.height = 4.55;
    const double pitch = -.32, tilt = copy ? -.07 : .07;
    const double width = 4.*w/h;
    auto face = scene.paint([=](V point, V) {
        V q = rx(rz(point, -tilt), -pitch);
        int col = std::clamp(int((q.x/width+.5)*w),0,w-1);
        int row = std::clamp(int((.5-q.y/4.)*h),0,h-1);
        const auto* texel = pixels.data() + (row*w+col)*3;
        auto linear = [](double channel){return pow(channel/255., 2.2);};
        V paper{linear(texel[0]),linear(texel[1]),linear(texel[2])};
        return Surface{paper*(.92+.04*noise(q*265)), .89, 0, .15};
    });
    auto position = [=](double u, double v, double z) {
        double curl = std::max(0., (u-.62)*2.6);
        double lift = curl*curl*(.53-.39*v) + .10*sin(pi*u)*(v-.5);
        return rz(rx({width*(u-.5),4*v-2,z+lift}, pitch), tilt);
    };
    scene.patch(face, 68, 10, [=](double u,double v){return position(u,v,0);});
    auto edge = scene.solid({{.77,.70,.57},.86});
    scene.patch(edge,68,1,[=](double u,double v){return position(u,0,-.032*v);});
    scene.patch(edge,10,1,[=](double u,double v){return position(1,u,-.032*v);});
}
