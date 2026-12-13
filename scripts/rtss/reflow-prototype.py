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
PANEL_W, PANEL_H = 220, 204
X, W = 8, 204
HW_W, HW_H = 148, 126
HEADER_H = 84
PANEL_ALPHA = 217  # match the previous hardware panel's 85% opacity
RET_GREEN = "5DC27F"
RET_FILL = "458D60"  # 70% green composited on the dark rail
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
    width, height = 512, 1024
    pixels = bytearray(width * height * 4)

    def put(x, y, color):
        i = 4 * (y * width + x)
        pixels[i:i + 4] = color

    def rounded_panel(sx, sy, w, h, dividers=()):
        def inside(x, y, inset, radius):
            left, top, right, bottom = inset, inset, w-inset, h-inset
            if not (left <= x < right and top <= y < bottom):
                return False
            cx = min(max(x+.5, left+radius), right-radius)
            cy = min(max(y+.5, top+radius), bottom-radius)
            return (x+.5-cx)**2+(y+.5-cy)**2 <= radius**2

        for y in range(h):
            for x in range(w):
                if inside(x,y,0,8):
                    put(sx+x,sy+y,rgba(BACKGROUND,PANEL_ALPHA) if inside(x,y,1,7)
                        else rgba(BORDER,150))
        for y in dividers:
            for x in range(X,w-X):
                put(sx+x,sy+y,rgba("303640",180))

    rounded_panel(0,0,PANEL_W,PANEL_H,(25,120))
    rounded_panel(300,0,HW_W,HW_H,(19,80))
    rounded_panel(0,400,PANEL_W,HEADER_H,(19,))
    rounded_panel(0,512,PANEL_W,52)
    rounded_panel(0,584,PANEL_W,108)

    # Two sprites at native resolution. Slash stripes, as in the HTML
    # prototype, are dark on red for BE uncertainty and dark translucent on
    # cyan/mint L2. Mask the non-applicable range with native graph layers.
    for y in range(10):
        for x in range(W):
            put(x, 352 + y, rgba("824348" if (x + y) % 8 < 3 else "3D2228"))
    for y in range(9):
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
    # New hardware and pipeline layers are generated from the same tokens.
    # Retain source IDs by name and reuse the graph/visibility contracts below.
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
    # RTSS conditional tags are flat, not nestable. Keep fresh/held/missing
    # mutually exclusive without expanding the compact title into its neighbors.
    add_source("z2 PMU fresh", '(if("z2 PMU available",1-"z2 PMU held",0))')
    add_source("z2 pipe BE high gap", '(if("z2 pipe BE high valid",max(0,100-"z2 pipe BE high"),100))')
    start = 'min(999,max(0,round(10*"z2 bar f total")))'
    end = 'min(999,max(0,round(1000-10*"z2 bar d total")))'
    add_source("z2 pressure gap range", f'(if("z2 shares valid"*({end}>{start}),{start}+{end}*1000,0))')

    ox = HW_W + 8 if side else 0
    oy = HEADER_H + 6 if not boxed and not side else 0
    total_w = PANEL_W + ox
    extra_h = (114 if queues else 58) if not boxed and not side else 0
    total_h = PANEL_H + oy + extra_h
    out = []
    if boxed:
        out.append({"Name":"Hardware | Panel","Text":"","PositionSticky":"3",
                    "ExtentOrigin":"0","ExtentX":str(HW_W),"ExtentY":str(HW_H)})
        out.append({"Name":"Stalls | Panel","Text":"","PositionSticky":"5",
                    "ExtentOrigin":"5","ExtentX":str(total_w),"ExtentY":str(total_h)})
    else:
        out.append({"Name":"","Text":"","PositionSticky":"1","ExtentOrigin":"0",
                    "ExtentX":str(total_w),"ExtentY":str(total_h)})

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

    def hardware_layer(name,x,y,w,h,body,col=None,size=None,vis=None,image_layer=False):
        l = {"Name":"Hardware | "+name,"Text":body}
        if col: l["TextColor"] = col
        if size: l["Size"] = str(size)
        if vis: l["VisibilitySource"] = vis
        if boxed:
            # Left-edge panel: the native text renderer applies the top
            # margin to its extent and text position. Centered y offsets
            # compensate for that behavior just as the right panel does.
            offset = y+h/2-HW_H/2
            # Negative margins above screen center receive extra padding;
            # positive margins below it do not.
            margin = round(offset / (1.5 if offset < 0 else 1))
            l.update(PositionSticky="3",ExtentOrigin="0",
                     ExtentX=str(w),ExtentY=str(h),MarginLeft=str(x),
                     MarginTop=str(0 if image_layer else margin))
        else:
            l = place(l,x-ox,y-oy,w,h,"center" if image_layer else "left")
        out.append(l)

    hw_width = HW_W if boxed or side else PANEL_W
    hw_height = HW_H if boxed or side else HEADER_H
    sx, sy = (300,0) if boxed or side else (0,400)
    hardware_layer("Surface",0,0,hw_width,hw_height,
                   f"<I={hw_width},{hw_height},{sx},{sy},{hw_width},{hw_height}>",image_layer=True)
    cw = (hw_width-2*X-4)//2
    rx = hw_width-X-cw
    # Keep one FPS readout on the hardware side, not a second one on the
    # pipeline card. Remove the hardware IPC/RET duplicates as well.
    hardware_layer("FPS",X,5,cw,12,color(GOLD,"<FR>")+" FPS",FG,110)
    hardware_layer("1% low",rx,5,cw,12,"1% %Framerate 1% Low%",MUTED,100,"Framerate 1% Low")
    hardware_rows = (
        ("CPU clock","CPU %CPU clock%M",FE,"GPU clock","GPU %Core clock%M",BE),
        ("CPU temp / power","%CPU temperature%\xb0C %CPU power%W",FG,
         "GPU temp / power","%GPU1 temperature 2%\xb0C %GPU1 power%W",FG),
        ("CPU load","Load %CPU usage%%",MUTED,"GPU load","Load %GPU usage%%",MUTED),
        ("RAM","RAM %RAM usage%M",MINT,"VRAM","VR %Gpu Memory usage%M",MINT),
        ("Process","P %Memory usage \\ process%M",MINT,"Excess",
         '<C=8793A1>Exc<IF z2 partial model>*<IF><C> <IF z2 excess full valid>%z2 excess pct%%<IF><IF z2 excess partial valid>>=%z2 excess pct%%<IF><IF !z2 excess valid>--<IF>',FG),
    )
    for i,(ln,lt,lc,rn,rt,rc) in enumerate(hardware_rows):
        yy=22+i*11
        hardware_layer(ln,X,yy,cw,11,lt,lc,100)
        if i!=4 or boxed or side:
            hardware_layer(rn,rx,yy,cw,11,rt,rc,100)
    if boxed or side:
        hardware_layer("OpC",X,82,cw,11,"OpC "+pct("z2 decode","zen2top PMU opcache hit pct"),RET_GREEN,100)
        hardware_layer("Legacy",rx,82,cw,11,"Leg "+pct("z2 decode","zen2top PMU legacy decode pct"),BE,100)
        for n,src,col in (("Decode track","z2 decode full",BE),("OpC fill","zen2top PMU opcache hit pct",RET_FILL)):
            hardware_layer(n,X,95,hw_width-2*X,4,f"<G={src},{hw_width-2*X},4,0,0,100,8>",col,vis="z2 decode valid")
        hardware_layer("Frametime",X,104,hw_width-2*X,14,
                       f"<G=Frametime,{hw_width-2*X},14,1,0,33,0>",RET_GREEN)

    image("Prototype panel",0,0,PANEL_W,PANEL_H,0,0)
    label("KPI CPI",X,6,82,15,"CPI "+color("FFFFFF",valid("z2 actual CPI")),MUTED,110)
    label("KPI IPC",154,6,58,15,"IPC "+color(MINT,valid("z2 IPC")),MUTED,110,-10)
    ret = '<IF z2 retiring exact valid>%zen2top PMU retiring exact pct%%<IF><IF z2 retiring estimated valid>~%zen2top PMU retiring estimated pct%%<IF><IF !z2 retiring valid>--<IF>'

    # Cycle stall header above the rail, exactly as in the reference.
    label("FE label",X,28,48,12,"FE "+pct("z2 pipe FE"),FE,105)
    label("Stall title",58,28,80,12,
          "<IF z2 PMU fresh>STALL % CYC<IF><IF z2 PMU held><C=E5BC66>HELD<C><IF><IF !z2 PMU available><C=8E99AA>NO PMU<C><IF>",MUTED,90,center=True)
    be = '<IF z2 pipe BE low valid>%z2 pipe BE low%<ELSE>--<IF>-<IF z2 pipe BE high valid>%z2 pipe BE high%%<ELSE>--<IF> BE*'
    label("BE label",150,28,62,12,be,BE,95,-12)
    graph("Stall border",X-1,41,W+2,12,"z2 full",BORDER)
    graph("Stall track",X,42,W,10,"z2 full",TRACK)
    # Native full-width sprite, then mask away all pixels outside BE upper
    # bound. Bright lower bound and independent FE are painted afterward.
    image("BE uncertainty hatch",X,42,W,10,0,352,"z2 pipe BE high valid")
    graph("BE high gap",X,42,W,10,"z2 pipe BE high gap",TRACK)
    copy("BE low fill",X,42,W,10)
    copy("FE fill",X,42,W,10)
    copy("Overlap high",X,42,W,10)
    copy("Overlap low",X,42,W,10)

    label("FETCH hdr",X,60,44,12,"FETCH",GOLD,110)
    label("Pressure header",52,60,116,12,
          "M "+valid("z2 modeled","z2 demand cpi")+
          "c ["+valid("z2 modeled","z2 gear ceiling")+"c]<IF z2 partial model>*<IF>",MUTED,100,center=True)
    label("DATA hdr",174,60,38,12,"DATA",BE,110,-6)
    for n in ("Bar border idle","Bar border fast","Bar border heavy","Bar border clipped"):
        copy(n,X-1,73,W+2,17)
    graph("Bar track",X,74,W,15,"z2 full",TRACK)
    # L2 spills are lower 58% of the pressure bar. Color fill + alpha stripe
    # sprite + central gap mask + full-height deeper tiers is a bounded
    # composition: the hatching cannot cross the visible L2 interval.
    copy("FETCH L2 spill",X,80,W,9,TextColor=FE)
    copy("DATA L2 spill",X,80,W,9,TextColor=MINT)
    image("L2 diagonal hatch",X,80,W,9,0,372,"z2 shares valid")
    graph("Pressure gap mask",X,80,W,9,"z2 pressure gap range",TRACK,2000,"z2 pressure gap range",True)
    copy("FETCH L3+",X,74,W,15)
    copy("DATA L3",X,74,W,15)
    copy("DATA DR",X,74,W,15)
    copy("Ghost FETCH",X,74,W,15)
    copy("Ghost DATA",X,74,W,15)
    copy("No stall data",X,75,W,12,Size="100")

    # Control rail has no giant second box. Thin track and independent TLB/BR.
    graph("Ctrl track",X,92,W,4,"z2 full","171B24")
    for n in ("Ctrl dTLB","Ctrl iTLB","Ctrl BR"):
        copy(n,X,92,W,4)
    label("Slots ret label",X,98,56,12,"RET "+ret,RET_GREEN,100)
    label("Slots label",64,98,66,12,"Flush "+pct("z2 pipe flush"),PURPLE,95,center=True)
    label("Slots raw label",150,98,62,12,"("+pct("z2 pipe SPEC")+" disp)",MUTED,85,-12)
    graph("Slots border",X-1,113,W+2,6,"z2 full","303640")
    graph("Slots track",X,114,W,4,"z2 full",TRACK)
    graph("Flush fill",X,114,W,4,"z2 slot dispatched value",PURPLE,
          vis="z2 slot flush visible")
    graph("Ret estimated fill",X,114,W,4,"zen2top PMU retiring estimated pct","3C5D49",
          vis="z2 retiring estimated valid")
    graph("Ret fill",X,114,W,4,"zen2top PMU retiring exact pct",RET_FILL,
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
        y = 124 + i*12
        label(ln,X,y,46,11,lt,lc,105)
        label(ln+" value",74,y,26,11,pct(ls),FG,105,-5)
        label(rn,118,y,42,11,rt,rc,105)
        label(rn+" value",186,y,26,11,pct(rs),FG,105,-5)

    label("DRAM PF label",X,175,114,11,"DRAM Dem "+color("E05757",pct("z2 pipe DR demand")),MUTED,100)
    label("DRAM PF HWPF label",150,175,62,11,"HWPF "+color(FE,pct("z2 pipe DR HWPF")),MUTED,100,-10)
    graph("DRAM PF track",X,191,W,5,"z2 full",TRACK)
    copy("DR demand fill",X,191,W,5,TextColor="E05757")
    copy("DR HWPF fill",X,191,W,5,TextColor="5EC4F2")

    if not boxed and not side:
        y = PANEL_H + 10
        image("Footer surface",0,PANEL_H+6,PANEL_W,extra_h-6,0,584 if queues else 512)
        if queues:
            label("6Q title",X,y,W,14,"6Q | dispatch stall % cyc",MUTED,100)
            for i,n in enumerate(("LQ","ALU","SQ","FP","ROB","PRF")):
                qx = X+(i%2)*104
                qy = y+15+(i//2)*13
                for suffix in (" track"," fill"," label"):
                    copy(n+suffix,qx,qy,100,11)
            y += 54
        copy("Exc",X,y,W,11)
        copy("Decode row",X,y+11,W,10)
        copy("Legacy bar",X,y+23,W,4)
        copy("Op-cache bar",X,y+23,W,4)
        l = dict(named["Frametime"])
        l["Text"] = re.sub(r"(<G=[^,]+,)\d+,\d+,",rf"\g<1>{W},12,",l["Text"])
        out.append(place(l,X,y+30,W,12))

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
