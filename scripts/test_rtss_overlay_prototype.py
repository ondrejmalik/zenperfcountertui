"""Static layout contract for the bundled RTSS pipeline overlays.

This checks RTSS layer geometry and source bindings, not the live renderer.
It requires neither RTSS nor a checkout of an earlier layout.
"""

import ast
import configparser
import operator
from pathlib import Path
import re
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
        if self.boxed:
            if (layer["PositionSticky"], layer["ExtentOrigin"]) != ("5", "5"):
                raise ValueError(f"Unexpected right-center anchor: {layer['Name']}")
            return self.width + x - w, self.height // 2 + y - h // 2, w, h
        if layer["PositionSticky"] != "1" or layer["ExtentOrigin"] not in ("1", "4"):
            raise ValueError(f"Unexpected top-center anchor: {layer['Name']}")
        return self.width // 2 + x - w // 2, y, w, h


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
                    ("BE high fill", "BE high", 48, "54373B"),
                    ("BE low fill", "BE low", 48, "E06464"),
                ):
                    layer = overlay.pmu(name)
                    self.assertEqual(overlay.rect(layer), rail)
                    self.assertEqual(layer["Text"], f"<G=z2 pipe {source},{rail[2]},{rail[3]},0,0,100,{flags}>")
                    self.assertEqual(layer["VisibilitySource"], f"z2 pipe {source} valid")
                    self.assertEqual(layer["TextColor"], color)
                order = [overlay.layers.index(overlay.pmu(n)) for n in (
                    "BE high fill", "BE low fill", "Overlap high", "Overlap low",
                    "FE label", "BE label",
                )]
                self.assertEqual(order, sorted(order))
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
                    "Card FETCH bg", "DRAM PF track",
                )]
                for upper, lower in zip(rects, rects[1:]):
                    self.assertLessEqual(upper[1] + upper[3], lower[1])
                slots = rects[4]
                for name in ("Ret estimated fill", "Ret fill", "Flush fill", "Slots label"):
                    self.assertEqual(overlay.rect(overlay.pmu(name)), slots)
                flush = overlay.pmu("Flush fill")
                self.assertEqual(flush["Text"], f"<G=z2 slot flush range,{slots[2]},{slots[3]},0,0,1000,2000>")
                for name, counter in (("flush", "PMU_pipeline_flush_slots_pct"),
                                      ("undispatched", "PMU_pipeline_undispatched_slots_pct"),
                                      ("SPEC", "PMU_pipeline_speculation_ops_pct")):
                    self.assertEqual(overlay.source["z2 pipe " + name]["CounterName"], counter)
                label = overlay.pmu("Slots label")["Text"]
                self.assertIn("%z2 pipe flush%%", label)
                self.assertIn("%z2 pipe SPEC%%", label)
                self.assertIn("%z2 pipe undispatched%%", label)
                self.assertIn("slot", label)
                self.assertIn("disp", label)
                self.assertEqual(evaluate_range(overlay.source["z2 slot flush range"]["Formula"], {
                    "z2 slots valid": 1, "z2 slot ret value": 30, "z2 pipe undispatched": 60,
                }), 300 + 400 * 1000)
                self.assertEqual(evaluate_range(overlay.source["z2 slot flush range"]["Formula"], {
                    "z2 slots valid": 0, "z2 slot ret value": 30, "z2 pipe undispatched": 60,
                }), 0)
                for prefix, row, source in (("i", "TLB row", "z2 bar tlb i"),
                                            ("d", "dTLB row", "z2 bar tlb total")):
                    layer = overlay.pmu(f"Ctrl {prefix}TLB")
                    self.assertTrue(layer["Text"].startswith(f"<G={source},"))
                    self.assertEqual(layer["VisibilitySource"], f"z2 bar tlb {prefix} vis")
                    self.assertIn(f"%z2 {prefix}TLB share%", overlay.pmu(row)["Text"])
                    self.assertEqual(overlay.rect(layer), rects[3])
                self.assertLess(overlay.rect(overlay.pmu("TLB row"))[1],
                                overlay.rect(overlay.pmu("dTLB row"))[1])

    def test_pressure_l2_hatching_and_kpi_order(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                kpis = [overlay.rect(overlay.pmu("KPI " + name)) for name in ("CPI", "IPC", "Ret", "FPS")]
                for left, right in zip(kpis, kpis[1:]):
                    self.assertEqual(left[1], right[1])
                    self.assertLessEqual(left[0] + left[2], right[0])
                rail = overlay.rect(overlay.pmu("Bar track"))
                for name in ("FETCH L3+", "DATA L3", "DATA DR", "Ghost FETCH", "Ghost DATA"):
                    self.assertEqual(overlay.rect(overlay.pmu(name)), rail)
                for side, prefix in (("f", "FETCH"), ("d", "DATA")):
                    lower = overlay.rect(overlay.pmu(prefix + " L2 spill"))
                    self.assertEqual((lower[0], lower[2]), (rail[0], rail[2]))
                    self.assertEqual(lower[3], round(rail[3] * 0.58))
                    self.assertEqual(lower[1] + lower[3], rail[1] + rail[3])
                    for i in range(10):
                        hatch = overlay.pmu(f"{prefix} L2 hatch {i}")
                        source = f"z2 L2 {side} hatch {i}"
                        self.assertEqual(overlay.rect(hatch), lower)
                        self.assertEqual(hatch["VisibilitySource"], source)
                        self.assertEqual(hatch["Text"], f"<G={source},{lower[2]},{lower[3]},0,0,1000,2000>")
                    source = overlay.source[f"z2 L2 {side} hatch 3"]["Formula"]
                    samples = ({"z2 bar f l3p": 32, "z2 bar f total": 40, "z2 bar f l2 vis": 1}
                               if side == "f" else {"z2 bar d total": 68, "z2 bar d deep": 60, "z2 bar d l2 vis": 1})
                    self.assertEqual(evaluate_range(source, samples), 320 + 345 * 1000)
                    samples[f"z2 bar {side} l2 vis"] = 0
                    self.assertEqual(evaluate_range(source, samples), 0)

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
                self.assertIn("<IF z2 PMU held> <C=E5BC66>HELD<C><IF>", title)
                self.assertIn("<IF !z2 PMU available> <C=8E99AA>NO PMU<C><IF>", title)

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
                else:
                    self.assertFalse(queue_names)
                    self.assertNotIn("PMU | 6Q title", overlay.named)
                start = overlay.layers.index(overlay.pmu("KPI CPI"))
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
