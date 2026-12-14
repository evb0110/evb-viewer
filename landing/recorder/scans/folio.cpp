// The corner curves away from the text block; the loupe moves across the sheet.
#include "studio.hpp"
using namespace studio;

void studio::compose(Scene& s, uint32_t) {
    const int step = int(s.knob("step",1,1,4));
    s.height=5.55;
    const int cover=s.solid({{.015,.11,.29},.68});
    const int brass=s.solid({{.98,.55,.14},.35,.6});
    const int teal=s.solid({{.06,.56,.56},.4,.14});
    for(int n=0;n<4;n++){
        const double angle=.11-n*.04;
        int paper=s.paint([=](V point,V) {
            V p=rz(point,-angle);
            double row=(1.40-p.y)/.23;
            bool type=n==0 && row>=0 && row<14 && row-floor(row)<.35 && p.x>-.99 && p.x<(.97-.36*(int(row)%3==2));
            V c=type ? V{.10,.18,.23} : V{.94,.88,.74};
            if(n==0 && p.x>-.99 && p.x<.31 && p.y>1.61 && p.y<1.78) c={.03,.43,.41};
            if(type && int(row)==step*3-2) c={.92,.44,.03};
            return Surface{c*(.95+.05*noise(p*130)),.83};
        });
        s.patch(n==3?cover:paper,48,28,[=](double u,double v){
            double curl=std::pow(std::max(0.,u-v-.56)*2.25,2);
            return rz({2.76*(u-.5)-.17*curl,4*(v-.5)-.18*n+.12*curl,.39*curl-.065*n},angle);
        });
    }
    V center{.31,.93-.47*step,.51};
    V arm{.69,-.73,0};
    s.oval(cover,center+arm*1.19,{.59,.155,.14},40,-.81,.46);
    s.oval(brass,center+arm*.88,{.11,.157,.15},40,-.81,.42);
    s.patch(brass,112,24,[=](double u,double v){
        const double r=.75+.1*cos(v*tau);
        return center+V{r*cos(u*tau),r*sin(u*tau),.12*sin(v*tau)};
    },true,true);
    s.patch(teal,48,12,[=](double u,double v){
        double a=1.9+u*.95,r=.54+.05*cos(v*tau);
        return center+V{r*cos(a),r*sin(a),.04*sin(v*tau)};
    },false,true);
}
