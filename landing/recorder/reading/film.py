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

    elif slug == "split-view":
        if t < 6:
            shot("Coast-open" if t < 3 else "Coast-split",(0,0,350,280),658,
                 mark=(2,51,107,96,2.85) if t < 3 else (45,164,246,199,5.85))
            paper(1,889,322,348)
        elif t < 12:
            shot("Coast-both" if t < 9 else "Coast-different",(0,0,1200,631),995,544,288)
            paper(1,289,565,243)
            paper(1 if t < 9 else 3,797,565,243)
            if 7 < t < 9:
                y = round(113 + 152 * ease((t-7)/1.65))
                d.line((792,87,792,y),fill="#ffb13e",width=9)
                d.polygon([(770,y),(814,y),(792,y+23)],fill="#ffb13e")
        elif t < 15:
            shot("Coast-different",(453,0,432,334),674,mark=(669,57,705,94,14.85))
            paper(1,889,211,342)
            paper(3,889,432,342)
        else:
            shot("Coast-joined",(0,0,1200,767),683)
            paper(1,887,317,353)
    elif slug == "find-text":
        if t < 2.5:
            shot("Coast-joined",(0,0,345,322),623,351,mark=(94,6,132,50,2.35))
        elif t < 5:
            shot("Coast-sidebar",(0,0,311,284),628,351,mark=(203,97,266,131,4.85))
        elif t < 8:
            shot("Coast-search",(0,85,290,283),605,351,mark=(7,135,263,177,7.85))
        elif t < 11:
            shot("Coast-bay",(0,101,285,370),470,351,mark=(45,176,86,210,10.85))
        elif t < 14:
            shot("Coast-selected",(0,101,285,370),470,351,mark=(202,175,265,211,13.85))
        elif t < 17:
            shot("Coast-whole",(0,101,285,370),470,351,mark=(12,282,260,389,16.85))
        else:
            shot("Coast-jump",(310,578,505,393),607,341)
        q = ease((t-13.85)/.65)
        if q < 1:
            paper(1,849+500*q,198,381)
        paper(2,849,462-131*q,381)
    elif slug == "bookmarks":
        if t < 2.5:
            shot("Coast-joined",(0,0,279,94),591,346,mark=(94,6,132,50,2.35))
        elif t < 5:
            shot("Coast-sidebar",(0,0,276,158),590,346,mark=(135,96,201,132,4.85))
        elif t < 8:
            shot("Coast-empty",(0,0,303,276),615,351,mark=(224,142,262,183,7.85))
        elif t < 11:
            shot("Coast-edit",(0,0,303,276),615,351,mark=(191,141,229,183,10.85))
        elif t < 14:
            shot("Coast-new",(0,0,303,276),615,351,mark=(75,193,208,240,13.85))
        elif t < 17:
            shot("Coast-typed",(0,0,303,276),615,351,mark=(224,142,262,183,16.85))
        elif t < 20:
            shot("Coast-named",(0,0,303,276),615,351,mark=(135,6,172,48,19.85))
        else:
            shot("Coast-save",(0,0,303,276),615,351)
        paper(2,861,320,398)
        if t > 11:
            y = round(207 - 137*(1-ease((t-11)/.65)))
            d.polygon([(925,y),(966,y-2),(971,y+111),(947,y+92),(930,y+113)],fill="#ffc36a")
    elif slug == "resume-reading":
        if t < 3:
            shot("resume-start",(15,110,312,267),602,346,mark=(37,253,288,306,2.85))
        elif t < 6:
            shot("resume-settings",(301,436,603,316),696,369,mark=(570,619,862,668,5.85))
        elif t < 8.5:
            shot("resume-on",(544,499,360,221),652,369)
        elif t < 11.5:
            shot("resume-open",(302,0,384,285),645,348,mark=(419,4,566,49,11.35))
        elif t < 14:
            shot("resume-jump",(302,0,384,285),645,348,mark=(427,5,563,49,13.85))
        elif t < 17:
            shot("resume-four",(0,0,577,473),671,359,mark=(60,53,102,94,16.85))
        elif t < 20:
            shot("resume-recent",(302,201,360,264),642,354,mark=(329,311,602,374,19.85))
        else:
            shot("resume-back",(0,0,577,473),671,359)
        q = ease((t-13.7)/.70)
        if q < 1:
            paper(1,883+397*q,319,353)
        if q > 0:
            paper(4,883+397*(1-q),319,353)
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


films = {"equalize-widths":(20,6), "facing-pages":(20,6), "split-view":(18,10), "find-text":(20,9), "bookmarks":(22,10), "resume-reading":(23,4)}
for key in sys.argv[1:] or films:
    render(key,*films[key])
