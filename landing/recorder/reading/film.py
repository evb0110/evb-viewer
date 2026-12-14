# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Pair real viewer clicks with the matching pages, curled in cpp-renderer."""
from functools import cache
from pathlib import Path
import subprocess
import sys
from PIL import Image, ImageDraw

work = Path(".devkit/reading")
public = Path("landing/public/films")
fps = 24
W, H = 1088, 816


@cache
def image(name):
    return Image.open(work / (name + ".png")).convert("RGBA")


@cache
def window(name, box, w):
    left, top, width, height = box
    h = round(height * w / width)
    view = image(name).crop(tuple(round(v * 1.5) for v in (left, top, left + width, top + height)))
    return view.resize((w, h), Image.Resampling.LANCZOS)


def ease(u):
    u = max(0, min(1, u))
    return u*u*(3-2*u)


def board(slug, t):
    frame = Image.new("RGB", (W, H), "#113948")
    d = ImageDraw.Draw(frame)

    def shot(name, box, width, center=385, y=335, mark=None):
        crop = window(name, box, width)
        xy = center - width//2, y - crop.height//2
        d.rounded_rectangle((xy[0]-6, xy[1]-6, xy[0]+crop.width+6, xy[1]+crop.height+6), radius=7, fill="#edf0ed")
        frame.paste(crop, xy)
        if mark:
            x1,y1,x2,y2,click = mark
            l, r = (xy[0]+round((n-box[0])*width/box[2]) for n in (x1,x2))
            a, b = (xy[1]+round((n-box[1])*width/box[2]) for n in (y1,y2))
            d.rounded_rectangle((l,a,r,b), radius=10, outline="#b04300", width=5)
            x, y1 = round(l+(r-l)*.70), b-3
            size = round(34*(1-.23*ease((t-click+.30)*4)+.23*ease((t-click)*4)))
            shape = [(x+round(i*size), y1+round(j*size)) for i,j in [(0,0),(.84,.55),(.5,.64),(.77,1.04),(.54,1.19),(.28,.79),(.03,1.04),(0,0)]]
            d.polygon(shape, fill="#ffb13e")
            d.line(shape, fill="#442610", width=3, joint="curve")

    def paper(n, x,y,w):
        art = image("art"+str(n))
        w = round(w)
        size = w,round(w*art.height/art.width)
        layer = art.resize(size,Image.Resampling.BILINEAR)
        frame.paste(layer,(round(x-size[0]/2), round(y-size[1]/2)),layer)

    if slug in ("equalize-widths", "facing-pages"):
        mixed = slug == "equalize-widths"
        base = "Tides" if mixed else "Coast"
        result = "-even" if mixed else "-cover"
        if t<2.5:
            shot(base+"-open", (0,0,1200,1414), 530)
        elif t<8.5:
            opened = t>=5
            target = (585,166,866,199,8.35) if mixed else (787,207,901,243,8.35)
            shot(base+("-view" if opened else "-open"), (498,0,462,328), 676, mark=target if opened else (679,5,780,50,4.85))
        elif t<11:
            shot(base+result, (0,0,1200,1414 if mixed else 770), 530 if mixed else 608)
        elif t<13.5:
            shot(base+"-phone-open",(0,0,390,340),595,mark=(336,1,383,42,13.35))
        elif t<17:
            shot(base+"-phone-view",(56,50 if mixed else 169,332,451),451,mark=(70,423,374,464,16.85))
        else:
            shot(base+"-phone"+result,(0,0,390,605),401)
        q = ease((t-8.4)/.8)
        if mixed:
            paper(1,886,205,360)
            paper(2,886,439,180+180*q)
        else:
            paper(1,886,143+40*q,277-74*q)
            paper(2,886-94*q,332+50*q,277-74*q)
            paper(3,886+94*q,521-139*q,277-74*q)

    return frame


def render(slug, duration, poster):
    out = public / slug
    out.mkdir(exist_ok=True,parents=True)
    board(slug, poster).save(out / "demo.webp", quality=90)
    command = ["ffmpeg","-loglevel","error","-y","-f","rawvideo","-pix_fmt","rgb24","-s",f"{W}x{H}","-r",str(fps),"-i","-","-c:v","libx264","-threads","3","-preset","fast","-crf","21","-pix_fmt","yuv420p","-movflags","+faststart","-an",str(out/"demo.mp4")]
    with subprocess.Popen(command, stdin=subprocess.PIPE) as process:
        with process.stdin:
            for i in range(duration*fps):
                process.stdin.write(board(slug,i/fps).tobytes())
        if process.wait():
            raise RuntimeError(slug)


films = {"equalize-widths":(20,6), "facing-pages":(20,6)}
for key in sys.argv[1:] or films:
    render(key,*films[key])
