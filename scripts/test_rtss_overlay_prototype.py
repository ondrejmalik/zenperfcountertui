"""Static layout contract for the bundled RTSS pipeline overlays.

This checks RTSS layer geometry and source bindings, not the live renderer.
It requires neither RTSS nor a checkout of an earlier layout.
"""

import configparser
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


class Overlay:
    def __init__(self, filename):
        self.config = configparser.ConfigParser(interpolation=None)
        self.config.optionxform = str
        # RTSS layouts use legacy Windows text encoding; Latin-1 preserves
        # every byte, including non-ASCII hardware units irrelevant to geometry.
        self.config.read_string((OVERLAYS / filename).read_bytes().decode("latin-1"))
        self.layers = [self.config[s] for s in self.config.sections() if s.startswith("Layer")]
        self.sources = [self.config[s] for s in self.config.sections() if s.startswith("Source")]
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

    def test_paired_stalls_are_independent_and_opposing(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                left = overlay.rect(overlay.pmu("FE track"))
                right = overlay.rect(overlay.pmu("BE track"))
                pressure = overlay.rect(overlay.pmu("Bar track"))
                self.assertEqual(left[1:], right[1:])  # Same y, width and height.
                self.assertGreaterEqual(right[0], left[0] + left[2])
                self.assertEqual(left[0], pressure[0])
                self.assertEqual(right[0] + right[2], pressure[0] + pressure[2])
                for name, source, flags, rect in (
                    ("FE fill", "FE", 8, left),
                    ("BE high fill", "BE high", 48, right),
                    ("BE low fill", "BE low", 48, right),
                ):
                    layer = overlay.pmu(name)
                    self.assertEqual(overlay.rect(layer), rect)
                    self.assertEqual(layer["Text"], f"<G=z2 pipe {source},{rect[2]},{rect[3]},0,0,100,{flags}>")
                    self.assertEqual(layer["VisibilitySource"], f"z2 pipe {source} valid")
                # The bright lower bound must be painted on top of the upper bound.
                self.assertLess(overlay.layers.index(overlay.pmu("BE high fill")),
                                overlay.layers.index(overlay.pmu("BE low fill")))
                for source_name, counter in (
                    ("FE", "PMU_pipeline_frontend_stall_pct"),
                    ("BE low", "PMU_pipeline_backend_stall_lower_bound_pct"),
                    ("BE high", "PMU_pipeline_backend_stall_upper_bound_pct"),
                ):
                    source = next(s for s in overlay.sources if s["Name"] == "z2 pipe " + source_name)
                    self.assertEqual(source["CounterName"], counter)
                    self.assertEqual(source["ObjectName"], "zen2topMetrics")
                    self.assertEqual(source["Formula"], "x / (1000 * (x < 1099511627776.0))")

    def test_rails_and_split_tlb(self):
        for filename in LAYOUTS:
            with self.subTest(layout=filename):
                overlay = Overlay(filename)
                rects = [overlay.rect(overlay.pmu(name)) for name in (
                    "FE track", "SPEC track", "Pressure header", "Bar track", "Ctrl BR",
                    "Card FETCH bg", "DRAM PF track",
                )]
                for upper, lower in zip(rects, rects[1:]):
                    self.assertLessEqual(upper[1] + upper[3], lower[1])
                spec = overlay.pmu("SPEC fill")
                self.assertEqual(overlay.rect(spec), rects[1])
                self.assertEqual(spec["Text"], f"<G=z2 pipe SPEC,{rects[1][2]},{rects[1][3]},0,0,100,48>")
                self.assertIn("SPEC ops", overlay.pmu("SPEC label")["Text"])
                for prefix, row, source in (("i", "TLB row", "z2 bar tlb i"),
                                            ("d", "dTLB row", "z2 bar tlb total")):
                    layer = overlay.pmu(f"Ctrl {prefix}TLB")
                    self.assertTrue(layer["Text"].startswith(f"<G={source},"))
                    self.assertEqual(layer["VisibilitySource"], f"z2 bar tlb {prefix} vis")
                    self.assertIn(f"%z2 {prefix}TLB share%", overlay.pmu(row)["Text"])
                    self.assertEqual(overlay.rect(layer), rects[4])
                self.assertLess(overlay.rect(overlay.pmu("TLB row"))[1],
                                overlay.rect(overlay.pmu("dTLB row"))[1])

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
