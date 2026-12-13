"""Reflow the four bundled overlays onto the common prototype pipeline panel.

The existing sources, non-pipeline hardware items and optional suffixes are
retained. Graph values are still generated natively by RTSS. A small RGBA
atlas supplies the rounded panel and diagonal hatching, clipped by native
graph masks, rather than approximating the hatch with dozens of PDH sources.
Run from the checkout with Python 3; no dependencies.
"""
from pathlib import Path
import configparser
import re
import struct
import zlib

ROOT = Path(__file__).resolve().parent / "overlays"
PANEL_W, PANEL_H = 356, 348
X, W = 14, 322
ATLAS = "zen2top-prototype.png"
BACKGROUND = "101217"
TRACK = "0D1016"
BORDER = "303640"
FG = "DDE3EA"
MUTED = "8793A1"
FE = "5EC4F2"
BE = "E06464"
MINT = "7EE8B8"
GOLD = "F0C46C"
PURPLE = "B380D6"


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def rgba(color, a=255):
    return bytes.fromhex(color) + bytes([a])


def write_atlas():
    # Reference-sized static accents; dynamic content is drawn by the OVL.
    width = height = 512
    pixels = bytearray(width * height * 4)

    def put(x, y, color):
        i = 4 * (y * width + x)
        pixels[i:i + 4] = color

    def inside(x, y, inset, radius):
        left, top = inset, inset
        right, bottom = PANEL_W - inset, PANEL_H - inset
        if not (left <= x < right and top <= y < bottom):
            return False
        cx = min(max(x + .5, left + radius), right - radius)
        cy = min(max(y + .5, top + radius), bottom - radius)
        return (x + .5 - cx)**2 + (y + .5 - cy)**2 <= radius**2

    for y in range(PANEL_H):
        for x in range(PANEL_W):
            if inside(x, y, 0, 10):
                put(x, y, rgba(BORDER if not inside(x, y, 1, 9) else BACKGROUND, 250))
    for y in (43, 209):
        for x in range(X, X + W):
            put(x, y, rgba("242932"))

    # Two sprites at native resolution. Slash stripes, as in the HTML
    # prototype, are dark on red for BE uncertainty and dark translucent on
    # cyan/mint L2. Mask the non-applicable range with native graph layers.
    for y in range(15):
        for x in range(W):
            put(x, 352 + y, rgba("824348" if (x + y) % 8 < 3 else "3D2228"))
    for y in range(14):
        for x in range(W):
            if (x + y) % 7 < 3:
                put(x, 372 + y, rgba("111820", 220))

    raw = b"".join(b"\0" + pixels[y*width*4:(y+1)*width*4] for y in range(height))
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    (ROOT / ATLAS).write_bytes(png)


def valid(name, source=None):
    return f"<IF {name} valid>%{source or name}%<ELSE>--<IF>"


def pct(name, source=None):
    # The second percent is a literal suffix, not part of the source token.
    return f"<IF {name} valid>%{source or name}%%<ELSE>--<IF>"


def color(c, value):
    return f"<C={c}>{value}<C>"


def convert(path):
    cfg = configparser.ConfigParser(interpolation=None)
    cfg.optionxform = str
    cfg.read_string(path.read_bytes().decode("latin-1"))
    layers = [dict(cfg[s]) for s in cfg.sections() if s.startswith("Layer")]
    sources = [dict(cfg[s]) for s in cfg.sections() if s.startswith("Source")]
    named = {l["Name"]: l for l in layers if l["Name"]}
    boxed = path.name == "zen2top_boxed_overlay.ovl"
    side = "side_by_side" in path.name
    queues = "_6q" in path.name
    panel = layers[1 if boxed else 0]
    old_w = int(panel["ExtentX"])
    # On subsequent runs the generated panel is already before the KPI row.
    first = layers.index(named.get("PMU | Prototype panel", named["PMU | KPI CPI"]))
    prefix = [l for l in layers[:first] if l["Name"] != "Hardware | background"]
    # The old source IDs are not references: all formulas bind by name. Remove
    # only the obsolete stripe formulas, which were one PDH query per stripe.
    obsolete = {"z2 slot ret value", "z2 slot ret exact vis",
                "z2 slot ret estimate vis", "z2 slot flush range"}
    sources = [s for s in sources if s["Name"] not in obsolete
               and not re.match(r"z2 L2 [fd] hatch ", s["Name"])]
    source_names = {s["Name"] for s in sources}
    template = next(s for s in sources if s["Name"] == "z2 full")

    def add_source(name, formula):
        new = dict(template, Name=name, Formula=formula, Units="", Format="%.0f")
        if name in source_names:
            sources[next(i for i,s in enumerate(sources) if s["Name"] == name)] = new
        else:
            sources.append(new)
            source_names.add(name)

    # Exact C1 retirement is already exported as a direct counter. Paint
    # a dispatched prefix purple, then overpaint its exact retiring prefix
    # green. This avoids range-decoding/derived-retirement drift in RTSS.
    add_source("z2 slot dispatched value",
               '(min(100,max(0,"zen2top PMU retiring exact pct"+"z2 pipe flush")))')
    add_source("z2 slot flush visible",
               '("z2 slots valid"*"z2 retiring exact valid")')
    add_source("z2 pipe BE high gap", '(if("z2 pipe BE high valid",max(0,100-"z2 pipe BE high"),100))')
    start = 'min(999,max(0,round(10*"z2 bar f total")))'
    end = 'min(999,max(0,round(1000-10*"z2 bar d total")))'
    add_source("z2 pressure gap range", f'(if("z2 shares valid"*({end}>{start}),{start}+{end}*1000,0))')

    # Preserve the left-side hardware panel and centered hardware header.
    # Side-by-side keeps its 240px hardware region, stacked keeps 35px header.
    ox = 240 if side else 0
    oy = 35 if not boxed and not side else 0
    total_w = PANEL_W + ox
    extra_h = (112 if queues else 52) if not boxed and not side else 0
    total_h = PANEL_H + oy + extra_h
    panel["ExtentX"], panel["ExtentY"] = str(total_w), str(total_h)
    if boxed:
        # Transparent anchor; the atlas supplies the panel surface.
        panel.pop("BgndColor", None)
    if side:
        panel.pop("BgndColor", None)
    # Center-anchored old hardware items retain their absolute x positions
    # relative to the left panel; centered stacked header follows the center.
    if side:
        delta = (old_w - total_w) // 2
        for l in prefix[1:]:
            l["MarginLeft"] = str(int(l.get("MarginLeft", "0")) + delta)
            if l["Name"] == "Panel separator":
                l["ExtentY"] = "94"
    # The old suffix (decode + frametime and optional queue grid) stays
    # outside the reference panel. Reuse its live sources.
    out = list(prefix)
    if side:
        # Independent hardware background; do not extend a black empty
        # rectangle under the much shorter hardware section.
        hw = {"Name":"Hardware | background","Text":"","PositionSticky":"1",
              "ExtentOrigin":"1","MarginLeft":str(120-total_w//2),
              "MarginTop":"0","ExtentX":"240","ExtentY":"94","BgndColor":"D914181E"}
        out.insert(1, hw)

    def place(l, x, y, w, h, horiz=None):
        l = dict(l)
        x += ox
        y += oy
        l["ExtentX"], l["ExtentY"] = str(w), str(h)
        # RTSS applies the left margin to both the sticky extent and
        # the text alignment inside it. The native renderer (not the OVL
        # editor's schematic) showed a 2x/1.5x shift for left/center text
        # anchored at the right edge. Compensate for that extra offset.
        if boxed:
            origin, factor = {"left": (3, 2), "center": (4, 1.5),
                              "right": (5, 1)}[horiz or "right"]
            margin = round((x+w-total_w)/factor)
            l.update(PositionSticky="5", ExtentOrigin=str(origin),
                     MarginLeft=str(margin), MarginTop=str(y+h//2-total_h//2))
        else:
            origin, factor = {"left": (0, 1.5), "center": (1, 1),
                              "right": (2, .5)}[horiz or "center"]
            offset = x+w//2-total_w//2
            # A positive left margin at least as large as the extent is
            # treated only as a sticky position offset, not text padding.
            # The centered right-aligned cells deliberately have either a
            # negative offset or enough room to use that native behavior.
            if origin == 2 and offset >= w:
                margin = offset
            else:
                margin = round(offset/factor)
                if margin >= w:
                    margin = offset
            l.update(PositionSticky="1", ExtentOrigin=str(origin),
                     MarginLeft=str(margin), MarginTop=str(y))
        return l

    def put(name, x, y, w, h, text, col=None, size=None, align=None, vis=None, horiz=None):
        l = {"Name":"PMU | "+name, "Text":text}
        if col is not None: l["TextColor"] = col
        if size is not None: l["Size"] = str(size)
        if align is not None: l["Alignment"] = str(align)
        if vis is not None: l["VisibilitySource"] = vis
        out.append(place(l,x,y,w,h,horiz))

    def copy(name, x, y, w, h, **overrides):
        l = dict(named["PMU | "+name])
        l.update(overrides)
        l["Text"] = re.sub(r"(<G=[^,]+,)\d+,\d+,", rf"\g<1>{w},{h},", l["Text"])
        out.append(place(l,x,y,w,h))

    def graph(name, x, y, w, h, src, col, flags=8, vis=None, packed=False):
        put(name,x,y,w,h,f"<G={src},{w},{h},0,0,{1000 if packed else 100},{flags}>",col,vis=vis)

    def image(name,x,y,w,h,sx,sy,vis=None):
        put(name,x,y,w,h,f"<I={w},{h},{sx},{sy},{w},{h}>",vis=vis)

    def label(name,x,y,w,h,text,col=FG,size=135,align=None,center=False):
        put(name,x,y,w,h,text,col,size,align,
            horiz="center" if center else "right" if align is not None else "left")

    image("Prototype panel",0,0,PANEL_W,PANEL_H,0,0)
    # KPI row. Labels use restrained gray; actual values carry the accent.
    label("KPI CPI",14,16,96,19,"CPI "+color("FFFFFF",valid("z2 actual CPI")),MUTED,150)
    label("KPI IPC",110,16,95,19,"IPC "+color(MINT,valid("z2 IPC")),MUTED,150)
    ret = '<IF z2 retiring exact valid>%zen2top PMU retiring exact pct%%<IF><IF z2 retiring estimated valid>~%zen2top PMU retiring estimated pct%%<IF><IF !z2 retiring valid>--<IF>'
    label("KPI Ret",205,16,68,19,"RET "+color(FE,ret),MUTED,120)
    label("KPI FPS",273,16,63,19,color(GOLD,"<FR>")+"FPS",FG,115,-7)

    # Cycle stall header above the rail, exactly as in the reference.
    label("FE label",X,53,92,17,"FE "+pct("z2 pipe FE"),FE,140)
    label("Stall title",105,53,127,17,
          "STALLS % CYC<IF z2 PMU held> <C=E5BC66>HELD<C><IF><IF !z2 PMU available> <C=8E99AA>NO PMU<C><IF>",MUTED,115,center=True)
    be = '<IF z2 pipe BE low valid>%z2 pipe BE low%<ELSE>--<IF>-<IF z2 pipe BE high valid>%z2 pipe BE high%%<ELSE>--<IF> BE*'
    label("BE label",232,53,104,17,be,BE,130,-12)
    graph("Stall border",X-1,74,W+2,17,"z2 full",BORDER)
    graph("Stall track",X,75,W,15,"z2 full",TRACK)
    # Native full-width sprite, then mask away all pixels outside BE upper
    # bound. Bright lower bound and independent FE are painted afterward.
    image("BE uncertainty hatch",X,75,W,15,0,352,"z2 pipe BE high valid")
    graph("BE high gap",X,75,W,15,"z2 pipe BE high gap",TRACK)
    copy("BE low fill",X,75,W,15)
    copy("FE fill",X,75,W,15)
    copy("Overlap high",X,75,W,15)
    copy("Overlap low",X,75,W,15)

    label("FETCH hdr",X,103,84,17,"FETCH",GOLD,145)
    label("Pressure header",113,103,150,17,
          "M "+valid("z2 modeled","z2 demand cpi")+
          "c ["+valid("z2 modeled","z2 gear ceiling")+"c]<IF z2 partial model>*<IF>",MUTED,130,center=True)
    label("DATA hdr",280,103,56,17,"DATA",BE,145,-6)
    for n in ("Bar border idle","Bar border fast","Bar border heavy","Bar border clipped"):
        copy(n,X-1,124,W+2,26)
    graph("Bar track",X,125,W,24,"z2 full",TRACK)
    # L2 spills are lower 58% of the pressure bar. Color fill + alpha stripe
    # sprite + central gap mask + full-height deeper tiers is a bounded
    # composition: the hatching cannot cross the visible L2 interval.
    copy("FETCH L2 spill",X,135,W,14,TextColor=FE)
    copy("DATA L2 spill",X,135,W,14,TextColor=MINT)
    image("L2 diagonal hatch",X,135,W,14,0,372,"z2 shares valid")
    graph("Pressure gap mask",X,135,W,14,"z2 pressure gap range",TRACK,2000,"z2 pressure gap range",True)
    copy("FETCH L3+",X,125,W,24)
    copy("DATA L3",X,125,W,24)
    copy("DATA DR",X,125,W,24)
    copy("Ghost FETCH",X,125,W,24)
    copy("Ghost DATA",X,125,W,24)
    copy("No stall data",X,131,W,12,Size="120")

    # Control rail has no giant second box. Thin track and independent TLB/BR.
    graph("Ctrl track",X,154,W,7,"z2 full","171B24")
    for n in ("Ctrl dTLB","Ctrl iTLB","Ctrl BR"):
        copy(n,X,154,W,7)
    label("Slots label",X,171,187,15,"SLOTS Flush "+pct("z2 pipe flush"),PURPLE,130)
    label("Slots raw label",236,171,100,15,"("+pct("z2 pipe SPEC")+" disp)",MUTED,125,-12)
    graph("Slots border",X-1,188,W+2,7,"z2 full","303640")
    graph("Slots track",X,189,W,5,"z2 full",TRACK)
    graph("Flush fill",X,189,W,5,"z2 slot dispatched value",PURPLE,
          vis="z2 slot flush visible")
    graph("Ret estimated fill",X,189,W,5,"zen2top PMU retiring estimated pct","3C5D49",
          vis="z2 retiring estimated valid")
    graph("Ret fill",X,189,W,5,"zen2top PMU retiring exact pct","78BB8B",
          vis="z2 retiring exact valid")

    # Four paired rows. Values have their own fixed right-aligned layer,
    # so the text is never stretched across a dynamic fill.
    rows = (
        ("FETCH L3+ row","L3+",GOLD,"z2 L3I share","DATA DR row","DR","E05757","z2 DRAM share"),
        ("FETCH L2 row","L2i",FE,"z2 L2I share","DATA L3 row","L3d","E08C2E","z2 L3 share"),
        ("TLB row","iTLB","4FD1C5","z2 iTLB share","DATA L2 row","L2d",MINT,"z2 L2D share"),
        ("dTLB row","dTLB","9AE66E","z2 dTLB share","BR hdr","BR","B388FF","z2 Br share"),
    )
    for i,(ln,lt,lc,ls,rn,rt,rc,rs) in enumerate(rows):
        y = 216 + i*19
        label(ln,X,y,75,17,lt,lc,140)
        label(ln+" value",123,y,46,17,pct(ls),FG,140,-5)
        label(rn,185,y,68,17,rt,rc,140)
        label(rn+" value",290,y,46,17,pct(rs),FG,140,-5)

    label("DRAM PF label",X,298,145,15,"DRAM Dem "+color("E05757",pct("z2 pipe DR demand")),MUTED,130)
    label("DRAM PF HWPF label",236,298,100,15,"HWPF "+color(FE,pct("z2 pipe DR HWPF")),MUTED,130,-10)
    graph("DRAM PF track",X,314,W,7,"z2 full",TRACK)
    copy("DR demand fill",X,314,W,7,TextColor="E05757")
    copy("DR HWPF fill",X,314,W,7,TextColor="5EC4F2")

    if not boxed and not side:
        y = PANEL_H + 3
        if queues:
            label("6Q title",X,y,W,14,"6Q | dispatch stall % cyc",MUTED,125)
            for i,n in enumerate(("LQ","ALU","SQ","FP","ROB","PRF")):
                qx = X+(i%2)*164
                qy = y+16+(i//2)*15
                for suffix in (" track"," fill"," label"):
                    copy(n+suffix,qx,qy,158,13)
            y += 60
        copy("Exc",X,y,W,11)
        copy("Decode row",X,y+13,W,10)
        copy("Legacy bar",X,y+25,W,6)
        copy("Op-cache bar",X,y+25,W,6)
        l = dict(named["Frametime"])
        l["Text"] = re.sub(r"(<G=[^,]+,)\d+,\d+,",rf"\g<1>{W},14,",l["Text"])
        out.append(place(l,X,y+34,W,14))

    # Drop the old pipeline layers and write contiguous RTSS IDs.
    for sec in list(cfg.sections()):
        if sec.startswith(("Layer","Source")): cfg.remove_section(sec)
    cfg["Settings"]["EmbeddedImage"] = ATLAS
    cfg["General"]["Layers"] = str(len(out))
    cfg["General"]["Sources"] = str(len(sources))
    for i,s in enumerate(sources): cfg[f"Source{i}"] = s
    # RTSS expects Source sections first, then Table, then Layer. Move table.
    tables = [(s,dict(cfg[s])) for s in cfg.sections() if s.startswith("Table")]
    for s,t in tables:
        cfg.remove_section(s)
        cfg[s] = t
    for i,l in enumerate(out): cfg[f"Layer{i}"] = l
    import io
    buf = io.StringIO()
    cfg.write(buf, space_around_delimiters=False)
    path.write_bytes((buf.getvalue().rstrip("\n")+"\n").replace("\n","\r\n").encode("latin-1"))
    print(path.name, total_w,total_h,len(sources),len(out))


if __name__ == "__main__":
    write_atlas()
    for path in sorted(ROOT.glob("*.ovl")):
        convert(path)
