// An illustrated binding for the landing film. The leaves use the actual scans,
// not synthetic type. See renderFolio.mjs for texture extraction and the camera move.
#include "studio.hpp"
#include <cstdlib>
#include <fstream>
#include <memory>

namespace studio {
namespace {
struct Paper {
    int h;
    std::vector<unsigned char> rgb;
    std::array<double,256> linear;
    Paper(int page, int height): h(height), rgb(1400 * h * 3) {
        const auto *root = std::getenv("FOLIO_TEXTURES");
        if (!root) throw std::runtime_error("Set FOLIO_TEXTURES to the extracted pages");
        std::ifstream input(std::string(root)+"/"+std::to_string(page)+".rgb",std::ios::binary);
        if (!input.read(reinterpret_cast<char*>(rgb.data()),rgb.size()))
            throw std::runtime_error("Missing or incomplete scan texture");
        for (int i=0;i<256;i++) linear[i]=pow(i/255.,2.2);
    }
    V sample(double u,double v) const {
        double x=sat(u)*1399,y=sat(v)*(h-1);
        int i=std::min(int(x),1398),j=std::min(int(y),h-2);
        auto pixel=[&](int px,int py){
            auto k=3*(1400*py+px);
            return V{linear[rgb[k]],linear[rgb[k+1]],linear[rgb[k+2]]};
        };
        return mix(mix(pixel(i,j),pixel(i+1,j),x-i),mix(pixel(i,j+1),pixel(i+1,j+1),x-i),y-j);
    }
};
}

void compose(Scene& s,uint32_t) {
    constexpr double width=2.25, half=1.665;
    double t=s.knob("pose",0,0,1);
    double spin=.169*(1-t), tip=-.455*(1-t), lean=.15*(1-t);
    s.height=mix(4.86,600*width/919,t);
    V center=mix(V{0,0,0}, V{465*width/919,half-216*width/919,0}, t);
    auto project=[=](V p){return rx(ry(rz(p-center,spin),lean),tip);};
    auto local=[=](V p){return rz(ry(rx(p,-tip),-lean),-spin)+center;};
    s.key={-.64,.32,1};
    s.rim={.55,.6,-.24};

    // Woven cloth boards; the open face of the book bows out from the gutter.
    auto cloth=s.paint([=](V p,V){
        auto q=local(p);
        double weave=sin(495*q.x)*cos(510*q.y);
        double grain=noise(q*175);
        return Surface{V{.011,.102,.21}*(.7+.5*grain+.15*weave),.68,.04,.1,{.03*weave,0,0}};
    });
    auto edge=s.paint([=](V p,V){
        auto q=local(p);
        double cut=.63+.34*noise({q.x*2,q.y*2,q.z*148})+.07*sin(672*q.z);
        return Surface{V{.68,.47,.27}*cut,.8,0,.18};
    });
    auto leaf=s.solid({{.83,.72,.51},.85,0,.16});
    auto gilt=s.solid({{.82,.46,.14},.31,.64,.1});
    for (int side:{-1,1}){
        auto page=std::make_shared<Paper>(side==1?0:3,side==1?2070:2100);
        auto rise=[=](double u){
            return (.305*(1-exp(-10*u))-.235*u+.025*sin(5*u))*(1-t);
        };
        auto top=s.paint([=](V p,V){
            auto q=local(p);
            double u=q.x*side/width;
            V ink=page->sample(side>0?u:1-u,.5-q.y/(2*half));
            return Surface{ink*(.68*(1-.44*exp(-30*u)*(1-t))),.95,0,.09};
        });
        // Cover overhang, rounded back and soft-bound edges.
        auto slab=[&](int mat,double w,double h,double bottom,double cap){
            auto point=[=](double u,double v,double z){
                return project({side*w*u,h*(2*v-1),mix(bottom,cap,z)});
            };
            s.patch(mat,4,2,[=](double u,double v){return point(u,v,1);});
            s.patch(mat,2,2,[=](double v,double z){return point(1,v,z);});
            for (int end:{0,1})
                s.patch(mat,4,2,[=](double u,double z){return point(u,end,z);});
        };
        slab(cloth,width+.12,half+.105,-.34,-.257);
        slab(gilt,width+.087,half+.074,-.256,-.25);
        slab(cloth,width+.073,half+.061,-.249,-.243);
        auto block=[=](double u,double v,double z){
            return project({side*(width-.045*z)*u,half*(2*v-1),mix(-.242,rise(u)-.078,z)});
        };
        s.patch(edge,56,2,[=](double u,double v){return block(u,v,1);});
        s.patch(edge,2,4,[=](double v,double z){return block(1,v,z);});
        for(int end:{0,1})
            s.patch(edge,56,3,[=](double u,double z){return block(u,end,z);});
        // Loose leaves fan out over the page block.
        for(int k=0;k<5;k++){
            s.patch(k==4?top:leaf,88,12,[=](double u,double v){
                double turn=(k+1)*.2;
                double lift=pow(u,5)*(.04+.12*pow(v,3))*(1-t);
                return project({side*u*(width-.045*(1-turn)),half*(2*v-1),
                    rise(u)-.077*(1-turn)+lift*turn*turn});
            });
        }
    }
    // Silk place marker tucked into the spine, with a forked, stitched tail.
    int silk=s.paint([=](V p,V){
        auto q=local(p);
        double w=q.x+.18+.07*(half-q.y);
        double line=smooth((std::abs(w)-.062)*440)*(1-smooth((std::abs(w)-.073)*500));
        return Surface{mix(V{.59,.043,.012},V{1,.55,.16},line)*(.92+.07*cos(320*w)),.46,.08,.09};
    });
    s.patch(silk,18,100,[=](double u,double v){
        double w=(u-.5)*.17;
        double y=mix(half+.02,-half-.43+.077*(1-std::abs(u*2-1)),v);
        double x=w-.18-.07*(half-y);
        double z=(.203+.021*v+.012*sin(v*10)+.009*sin(u*pi))*(1-t)+.01;
        return project({x,y,z-.19*smooth((-half+.02-y)*3)});
    });
}
}
