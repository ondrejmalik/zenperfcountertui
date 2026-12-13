"""Static layout contract for the bundled RTSS pipeline overlays.

This checks RTSS layer geometry and source bindings, not the live renderer.
It requires neither RTSS nor a checkout of an earlier layout.
"""

import ast
import configparser
import operator
from pathlib import Path
import re
import struct
import zlib
import unittest


OVERLAYS = Path(__file__).resolve().parent / "rtss" / "overlays"
LAYOUTS = (
    "minimal_centered_overlay_cache_levels.ovl",
    "minimal_centered_overlay_cache_levels_6q.ovl",
    "minimal_centered_overlay_side_by_side.ovl",
    "zen2top_boxed_overlay.ovl",
)
QUEUES = ("LQ", "ALU", "SQ", "FP", "ROB", "PRF")


def evaluate_range(formula, samples):
    """Evaluate the arithmetic subset of the RTSS packed-range formulas.

    This tests the shipped formula's endpoints without loading RTSS; it is
    not a general implementation of the OverlayEditor expression engine.
    """
    expr = re.sub(r'"([^"]+)"', lambda m: str(samples[m[1]]), formula)
    root = ast.parse(expr.replace("if(", "choose("), mode="eval")
    functions = {"choose": lambda c, yes, no: yes if c else no,
                 "min": min, "max": max, "round": round}
    operations = {ast.Add: operator.add, ast.Sub: operator.sub,
                  ast.Mult: operator.mul, ast.Gt: operator.gt}

    def visit(node):
        if isinstance(node, ast.Constant):
            return node.value
        if isinstance(node, ast.Call):
            return functions[node.func.id](*(visit(arg) for arg in node.args))
        if isinstance(node, ast.BinOp):
            return operations[type(node.op)](visit(node.left), visit(node.right))
        if isinstance(node, ast.Compare) and len(node.ops) == 1:
            return operations[type(node.ops[0])](visit(node.left), visit(node.comparators[0]))
        raise ValueError(f"Unsupported expression {ast.dump(node)}")

    return visit(root.body)


class Overlay:
    def __init__(self, filename):
        self.config = configparser.ConfigParser(interpolation=None)
        self.config.optionxform = str
        # RTSS layouts use legacy Windows text encoding; Latin-1 preserves
        # every byte, including non-ASCII hardware units irrelevant to geometry.
        self.config.read_string((OVERLAYS / filename).read_bytes().decode("latin-1"))
        self.layers = [self.config[s] for s in self.config.sections() if s.startswith("Layer")]
        self.sources = [self.config[s] for s in self.config.sections() if s.startswith("Source")]
        self.source = {s["Name"]: s for s in self.sources}
        self.named = {layer["Name"]: layer for layer in self.layers if layer["Name"]}
        self.boxed = filename == "zen2top_boxed_overlay.ovl"
        panel = self.layers[1 if self.boxed else 0]
        self.width = panel.getint("ExtentX")
        self.height = panel.getint("ExtentY")

    def pmu(self, name):
        return self.named["PMU | " + name]

    def rect(self, layer):
        """Resolve panel-local bounds using the layouts' RTSS anchor modes."""
        w, h = layer.getint("ExtentX"), layer.getint("ExtentY")
        x, y = layer.getint("MarginLeft", fallback=0), layer.getint("MarginTop", fallback=0)
        origin = layer.getint("ExtentOrigin")
        if self.boxed:
            if layer["PositionSticky"] != "5" or origin not in (3, 4, 5):
                raise ValueError(f"Unexpected right-center anchor: {layer['Name']}")
            return self.width + round(x*(2,1.5,1)[origin-3]) - w, self.height // 2 + y - h // 2, w, h
        if layer["PositionSticky"] != "1" or origin not in (0, 1, 2):
            raise ValueError(f"Unexpected top-center anchor: {layer['Name']}")
        factor = 1 if x >= w else (1.5,1,.5)[origin]
        return self.width // 2 + round(x*factor) - w//2, y, w, h



class RtssOverlayPrototypeTests(unittest.TestCase):
    def test_source_references_and_layer_ids(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                config = overlay.config
                for kind in ("Source", "Layer", "Table"):
                    count = config["General"].getint(kind + "s")
                    self.assertEqual(
                        [s for s in config.sections() if s.startswith(kind)],
                        [f"{kind}{i}" for i in range(count)],
                    )
                self.assertEqual(len(overlay.named), sum(bool(l["Name"]) for l in overlay.layers))
                sources = {source["Name"] for source in overlay.sources}
                self.assertIn("zen2top PDH keepalive", sources)
                for source in overlay.sources:
                    for reference in re.findall(r'"([^"]+)"', source.get("Formula", "")):
                        self.assertIn(reference, sources, source["Name"])
                for layer in overlay.layers:
                    text = layer["Text"]
                    references = re.findall(r"<G=([^,]+),", text)
                    references += re.findall(r"<IF !?([^>]+)>", text)
                    # The inherited hardware label starts with literal `1%`;
                    # its source name also contains a percent sign.
                    value_text = text.removeprefix("1% ")
                    references += re.findall(r"%(Framerate 1% Low|[A-Za-z][^%<>]*)%", value_text)
                    if layer.get("VisibilitySource"):
                        references.append(layer["VisibilitySource"])
                    for reference in references:
                        self.assertIn(reference, sources, layer["Name"])
                    if layer["Name"].startswith("PMU | "):
                        for w, h in re.findall(r"<G=[^,]+,(\d+),(\d+),", text):
                            self.assertEqual((w, h), (layer["ExtentX"], layer["ExtentY"]), layer["Name"])
                for section in config.sections():
                    if section.startswith("Table"):
                        for key, value in config[section].items():
                            if key.endswith("Source"):
                                self.assertIn(value, sources, section)

    def test_full_width_stalls_and_geometric_overlap(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                rail = overlay.rect(overlay.pmu("Stall track"))
                pressure = overlay.rect(overlay.pmu("Bar track"))
                self.assertEqual((rail[0], rail[2]), (pressure[0], pressure[2]))
                for name, source, flags, color in (
                    ("FE fill", "FE", 8, "5EC4F2"),
                    ("BE low fill", "BE low", 48, "E06464"),
                ):
                    layer = overlay.pmu(name)
                    self.assertEqual(overlay.rect(layer), rail)
                    self.assertEqual(layer["Text"], f"<G=z2 pipe {source},{rail[2]},{rail[3]},0,0,100,{flags}>")
                    self.assertEqual(layer["VisibilitySource"], f"z2 pipe {source} valid")
                    self.assertEqual(layer["TextColor"], color)
                order = [overlay.layers.index(overlay.pmu(n)) for n in (
                    "BE uncertainty hatch", "BE high gap", "BE low fill", "FE fill",
                    "Overlap high", "Overlap low",
                )]
                self.assertEqual(order, sorted(order))
                hatch = overlay.pmu("BE uncertainty hatch")
                self.assertEqual(overlay.rect(hatch), rail)
                self.assertEqual(hatch["Text"], f"<I={rail[2]},{rail[3]},0,352,{rail[2]},{rail[3]}>")
                self.assertEqual(hatch["VisibilitySource"], "z2 pipe BE high valid")
                gap = overlay.pmu("BE high gap")
                self.assertEqual(overlay.rect(gap), rail)
                self.assertEqual(gap["Text"], f"<G=z2 pipe BE high gap,{rail[2]},{rail[3]},0,0,100,8>")
                formula = overlay.source["z2 pipe BE high gap"]["Formula"]
                for high, valid, expected in ((70, 1, 30), (100, 1, 0), (0, 1, 100), (90, 0, 100)):
                    self.assertEqual(evaluate_range(formula, {"z2 pipe BE high": high, "z2 pipe BE high valid": valid}), expected)
                for n in ("FE label", "Stall title", "BE label"):
                    x, y, w, h = overlay.rect(overlay.pmu(n))
                    self.assertLessEqual(y+h, rail[1])
                for bound, color in (("high", "6A4D7B"), ("low", "B380D6")):
                    source_name = "z2 pipe overlap " + bound
                    layer = overlay.pmu("Overlap " + bound)
                    self.assertEqual(overlay.rect(layer), rail)
                    self.assertEqual(layer["Text"], f"<G={source_name},{rail[2]},{rail[3]},0,0,1000,2000>")
                    self.assertEqual(layer["TextColor"], color)
                    self.assertEqual(layer["VisibilitySource"], source_name)
                    formula = overlay.source[source_name]["Formula"]
                    for fe, be, fe_valid, be_valid, expected in (
                        (20, 50, 1, 1, 0), (50, 50, 1, 1, 0),
                        (70, 60, 1, 1, 400 + 700 * 1000),
                        (70, 60, 0, 1, 0), (70, 60, 1, 0, 0),
                        (100, 100, 1, 1, 999 * 1000),
                    ):
                        samples = {"z2 pipe FE": fe, "z2 pipe BE " + bound: be,
                                   "z2 pipe FE valid": fe_valid, "z2 pipe BE " + bound + " valid": be_valid}
                        self.assertEqual(evaluate_range(formula, samples), expected)
                for source_name, counter in (
                    ("FE", "PMU_pipeline_frontend_stall_pct"),
                    ("BE low", "PMU_pipeline_backend_stall_lower_bound_pct"),
                    ("BE high", "PMU_pipeline_backend_stall_upper_bound_pct"),
                ):
                    source = overlay.source["z2 pipe " + source_name]
                    self.assertEqual(source["CounterName"], counter)
                    self.assertEqual(source["ObjectName"], "zen2topMetrics")
                    self.assertEqual(source["Formula"], "x / (1000 * (x < 1099511627776.0))")

    def test_rails_and_split_tlb(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                rects = [overlay.rect(overlay.pmu(name)) for name in (
                    "Stall track", "Pressure header", "Bar track", "Ctrl BR", "Slots track",
                    "FETCH L3+ row", "DRAM PF track",
                )]
                for upper, lower in zip(rects, rects[1:]):
                    self.assertLessEqual(upper[1] + upper[3], lower[1])
                slots = rects[4]
                for name in ("Ret estimated fill", "Ret fill", "Flush fill"):
                    self.assertEqual(overlay.rect(overlay.pmu(name)), slots)
                flush = overlay.pmu("Flush fill")
                self.assertEqual(flush["Text"], f"<G=z2 slot dispatched value,{slots[2]},{slots[3]},0,0,100,8>")
                ret = overlay.pmu("Ret fill")
                self.assertEqual(ret["Text"], f"<G=zen2top PMU retiring exact pct,{slots[2]},{slots[3]},0,0,100,8>")
                self.assertLess(overlay.layers.index(flush), overlay.layers.index(ret))
                self.assertEqual(flush["VisibilitySource"], "z2 slot flush visible")
                self.assertEqual(ret["VisibilitySource"], "z2 retiring exact valid")
                for name, counter in (("flush", "PMU_pipeline_flush_slots_pct"),
                                      ("undispatched", "PMU_pipeline_undispatched_slots_pct"),
                                      ("SPEC", "PMU_pipeline_speculation_ops_pct")):
                    self.assertEqual(overlay.source["z2 pipe " + name]["CounterName"], counter)
                label = overlay.pmu("Slots label")
                raw = overlay.pmu("Slots raw label")
                self.assertIn("%z2 pipe flush%%", label["Text"])
                self.assertIn("%z2 pipe SPEC%%", raw["Text"])
                self.assertIn("Flush", label["Text"])
                ret_label = overlay.pmu("Slots ret label")
                self.assertIn("%zen2top PMU retiring exact pct%%", ret_label["Text"])
                self.assertIn("%zen2top PMU retiring estimated pct%%", ret_label["Text"])
                self.assertEqual(ret_label["TextColor"], "5DC27F")
                self.assertEqual(ret["TextColor"], "458D60")
                self.assertIn("disp", raw["Text"])
                for l in (ret_label, label, raw):
                    _, y, _, h = overlay.rect(l)
                    self.assertLessEqual(y+h, slots[1])
                self.assertEqual(slots[3], 4)
                formula = overlay.source["z2 slot dispatched value"]["Formula"]
                self.assertEqual(evaluate_range(formula, {
                    "zen2top PMU retiring exact pct": 30, "z2 pipe flush": 10,
                }), 40)
                self.assertEqual(evaluate_range(formula, {
                    "zen2top PMU retiring exact pct": 90, "z2 pipe flush": 20,
                }), 100)
                vis = overlay.source["z2 slot flush visible"]["Formula"]
                for slots_valid, ret_valid, expected in ((1,1,1),(0,1,0),(1,0,0)):
                    self.assertEqual(evaluate_range(vis, {
                        "z2 slots valid": slots_valid, "z2 retiring exact valid": ret_valid,
                    }), expected)
                for prefix, row, source in (("i", "TLB row", "z2 bar tlb i"),
                                            ("d", "dTLB row", "z2 bar tlb total")):
                    layer = overlay.pmu(f"Ctrl {prefix}TLB")
                    self.assertTrue(layer["Text"].startswith(f"<G={source},"))
                    self.assertEqual(layer["VisibilitySource"], f"z2 bar tlb {prefix} vis")
                    self.assertIn(f"%z2 {prefix}TLB share%", overlay.pmu(row+" value")["Text"])
                    self.assertEqual(overlay.rect(layer), rects[3])
                self.assertLess(overlay.rect(overlay.pmu("TLB row"))[1],
                                overlay.rect(overlay.pmu("dTLB row"))[1])

    def test_pressure_l2_hatching_and_kpi_order(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                kpis = [overlay.rect(overlay.pmu("KPI " + name)) for name in ("CPI", "IPC")]
                for left, right in zip(kpis, kpis[1:]):
                    self.assertEqual(left[1], right[1])
                    self.assertLessEqual(left[0] + left[2], right[0] + 1)
                rail = overlay.rect(overlay.pmu("Bar track"))
                for name in ("FETCH L3+", "DATA L3", "DATA DR", "Ghost FETCH", "Ghost DATA"):
                    self.assertEqual(overlay.rect(overlay.pmu(name)), rail)
                for side, prefix in (("f", "FETCH"), ("d", "DATA")):
                    lower = overlay.rect(overlay.pmu(prefix + " L2 spill"))
                    self.assertEqual((lower[0], lower[2]), (rail[0], rail[2]))
                    self.assertEqual(lower[3], round(rail[3] * 0.58))
                    self.assertEqual(lower[1] + lower[3], rail[1] + rail[3])
                    self.assertEqual(lower, overlay.rect(overlay.pmu("L2 diagonal hatch")))
                    self.assertEqual(lower, overlay.rect(overlay.pmu("Pressure gap mask")))
                hatch = overlay.pmu("L2 diagonal hatch")
                lower = overlay.rect(hatch)
                self.assertEqual(hatch["Text"], f"<I={lower[2]},{lower[3]},0,372,{lower[2]},{lower[3]}>")
                self.assertEqual(hatch["VisibilitySource"], "z2 shares valid")
                order = [overlay.layers.index(overlay.pmu(n)) for n in (
                    "FETCH L2 spill", "DATA L2 spill", "L2 diagonal hatch",
                    "Pressure gap mask", "FETCH L3+", "DATA L3", "DATA DR",
                    "Ghost FETCH", "Ghost DATA",
                )]
                self.assertEqual(order, sorted(order))
                formula = overlay.source["z2 pressure gap range"]["Formula"]
                for fetch, data, valid, expected in (
                    (30, 40, 1, 300+600*1000), (60, 40, 1, 0),
                    (0, 0, 1, 999*1000), (30, 40, 0, 0),
                ):
                    self.assertEqual(evaluate_range(formula, {
                        "z2 bar f total": fetch, "z2 bar d total": data,
                        "z2 shares valid": valid,
                    }), expected)

    def test_reference_panel_geometry(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                o = Overlay(filename)
                panel = o.rect(o.pmu("Prototype panel"))
                self.assertEqual(panel[2:], (220, 204))
                self.assertEqual(o.config["Settings"]["EmbeddedImage"], "zen2top-prototype.png")
                self.assertEqual(o.pmu("Prototype panel")["Text"], "<I=220,204,0,0,220,204>")
                self.assertEqual((OVERLAYS / o.config["Settings"]["EmbeddedImage"]).read_bytes()[:8], b"\x89PNG\r\n\x1a\n")
                for name, expected in (
                    ("Stall track", (8, 42, 204, 10)),
                    ("Bar track", (8, 74, 204, 15)),
                    ("Ctrl track", (8, 92, 204, 4)),
                    ("Slots track", (8, 114, 204, 4)),
                    ("DRAM PF track", (8, 191, 204, 5)),
                ):
                    x,y,w,h = o.rect(o.pmu(name))
                    self.assertEqual((x-panel[0],y-panel[1],w,h), expected, name)
                for i,(l,r) in enumerate((
                    ("FETCH L3+ row","DATA DR row"), ("FETCH L2 row","DATA L3 row"),
                    ("TLB row","DATA L2 row"), ("dTLB row","BR hdr"),
                )):
                    y = panel[1] + 124 + 12*i
                    for n in (l,r,l+" value",r+" value"):
                        self.assertEqual(o.rect(o.pmu(n))[1],y)
                    for n in (l,r):
                        self.assertEqual(o.pmu(n+" value")["Alignment"], "-5")
                for n in ("FE label","FETCH hdr","Slots ret label","DRAM PF label",
                          "FETCH L3+ row","DATA DR row","TLB row","BR hdr"):
                    self.assertEqual(o.pmu(n)["ExtentOrigin"], "3" if o.boxed else "0")
                for n in ("BE label","DATA hdr","Slots raw label","DRAM PF HWPF label",
                          "FETCH L3+ row value","DATA DR row value"):
                    self.assertEqual(o.pmu(n)["ExtentOrigin"], "5" if o.boxed else "2")
                for n in ("KPI IPC","BE label","DATA hdr","Slots raw label",
                          "DRAM PF HWPF label","DATA DR row value"):
                    x,y,w,h = o.rect(o.pmu(n))
                    self.assertLessEqual(abs(x+w-(panel[0]+panel[2]-8)),1,n)
                for n in ("Stall title","Pressure header","Slots label"):
                    self.assertEqual(o.pmu(n)["ExtentOrigin"], "4" if o.boxed else "1")
                self.assertNotIn("PMU | KPI FPS",o.named)
                self.assertNotIn("PMU | KPI Ret",o.named)
                self.assertEqual(sum("<FR>" in l["Text"] for l in o.layers), 1)
                self.assertEqual(sum("%zen2top PMU retiring exact pct%" in l["Text"] for l in o.layers), 1)
                self.assertIn("Hardware | Surface",o.named)
                for name in ("CPU clock","GPU clock","CPU temp / power","GPU temp / power",
                             "CPU load","GPU load","RAM","VRAM","Process"):
                    self.assertIn("Hardware | "+name,o.named)
                self.assertNotIn("PMU | Card FETCH bg",o.named)
                self.assertNotIn("PMU | Card DATA bg",o.named)
                self.assertLessEqual(o.rect(o.pmu("DRAM PF label"))[1] + 11,
                                     o.rect(o.pmu("DRAM PF track"))[1])

    def test_shared_translucent_panel_texture(self):
        png = (OVERLAYS / "zen2top-prototype.png").read_bytes()
        offset, data = 8, bytearray()
        while offset < len(png):
            length = struct.unpack_from(">I", png, offset)[0]
            kind = png[offset+4:offset+8]
            payload = png[offset+8:offset+8+length]
            if kind == b"IHDR":
                width, height, depth, mode, *_ = struct.unpack(">IIBBBBB", payload)
                self.assertEqual((depth, mode), (8, 6))
            if kind == b"IDAT":
                data.extend(payload)
            offset += length+12
        raw = zlib.decompress(data)
        def pixel(x,y):
            base = y*(width*4+1)
            self.assertEqual(raw[base], 0)
            i = base+1+x*4
            return tuple(raw[i:i+4])
        for x,y in ((100,100),(350,60),(100,450),(100,540),(100,640)):
            self.assertEqual(pixel(x,y),(16,18,23,217))
        self.assertEqual(pixel(0,0)[3],0)

    def test_held_observations_are_marked_distinctly_from_unavailable(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                held = overlay.source["z2 PMU held"]
                self.assertEqual(held["CounterName"], "PMU_held")
                self.assertEqual(held["Formula"], "x / (1000 * (x < 1099511627776.0))")
                self.assertEqual(overlay.source["z2 PMU available"]["Formula"],
                                 '(validate("z2 PMU held"))')
                title = overlay.pmu("Stall title")["Text"]
                self.assertIn("<IF z2 PMU held><C=E5BC66>HELD<C>", title)
                self.assertIn("<IF !z2 PMU available><C=8E99AA>NO PMU<C><IF>", title)
                self.assertIn("<IF z2 PMU fresh>STALL % CYC<IF>", title)
                formula = overlay.source["z2 PMU fresh"]["Formula"]
                for available, held, expected in ((1,0,1),(1,1,0),(0,0,0)):
                    self.assertEqual(evaluate_range(formula, {
                        "z2 PMU available": available, "z2 PMU held": held,
                    }), expected)

    def test_queue_grid_and_panel_bounds(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                queue_names = {name for name in QUEUES if "PMU | " + name + " track" in overlay.named}
                if "_6q" in filename:
                    self.assertEqual(queue_names, set(QUEUES))
                    rects = [overlay.rect(overlay.pmu(name + " track")) for name in QUEUES]
                    self.assertEqual(len({r[0] for r in rects}), 2)
                    self.assertEqual(len({r[1] for r in rects}), 3)
                    self.assertEqual(len({(r[0], r[1]) for r in rects}), 6)
                    for name, rect in zip(QUEUES, rects):
                        self.assertEqual(overlay.rect(overlay.pmu(name + " fill")), rect)
                        self.assertEqual(overlay.rect(overlay.pmu(name + " label")), rect)
                        self.assertIn(f"%z2 pipe {name}%", overlay.pmu(name + " label")["Text"])
                    self.assertIn("dispatch stall % cyc", overlay.pmu("6Q title")["Text"])
                    self.assertLessEqual(max(y+h for _,y,_,h in rects),
                                         overlay.rect(overlay.pmu("Exc"))[1])
                    self.assertLessEqual(overlay.rect(overlay.pmu("6Q title"))[1]+14,
                                         min(y for _,y,_,_ in rects))
                else:
                    self.assertFalse(queue_names)
                    self.assertNotIn("PMU | 6Q title", overlay.named)
                start = overlay.layers.index(overlay.pmu("Prototype panel"))
                for layer in overlay.layers[start:]:
                    x, y, w, h = overlay.rect(layer)
                    self.assertGreater(w, 0, layer["Name"])
                    self.assertGreater(h, 0, layer["Name"])
                    self.assertGreaterEqual(x, 0, layer["Name"])
                    self.assertGreaterEqual(y, 0, layer["Name"])
                    self.assertLessEqual(x + w, overlay.width, layer["Name"])
                    self.assertLessEqual(y + h, overlay.height, layer["Name"])


if __name__ == "__main__":
    unittest.main()
