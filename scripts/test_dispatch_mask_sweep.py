import tempfile
import unittest
from pathlib import Path

from dispatch_mask_sweep import GROUPS, config, summarize


class DispatchMaskSweepTests(unittest.TestCase):
    def test_sweep_covers_both_complete_bit_sets_and_uses_one_group(self):
        events = {event for group in GROUPS.values() for event in group}
        for code in (0xAE, 0xAF):
            for bit in range(8):
                self.assertIn((code, 1 << bit), events)
        for group in GROUPS.values():
            ini = config(group)
            self.assertEqual(len(ini.splitlines()[2].split(',')), 7)
            self.assertIn('0xfffffffe', ini)
        self.assertIn('0x014320af', config([(0xAF, 0x20)]))

    def test_counts_are_cycle_weighted_and_zero_is_observed(self):
        with tempfile.TemporaryDirectory() as temp:
            report = Path(temp) / 'raw.csv'
            report.write_text('Relative Time(ms),Section:raw,aperf,eaf_20\n'
                              '0,,0,0\n1000,,100,0\n2000,,300,200\n2100,,90,90\n', encoding='utf-8')
            result = summarize(report, [(0xAF, 0x20)], 1000)
            self.assertEqual(result['intervals'], 2)
            self.assertEqual(result['pct']['eaf_20'], 50)

    def test_missing_or_invalid_counter_is_not_a_zero(self):
        with tempfile.TemporaryDirectory() as temp:
            report = Path(temp) / 'raw.csv'
            report.write_text('Relative Time(ms),Section:raw,aperf,eaf_20\n'
                              '0,,0,0\n1000,,100,101\n2000,,100,0\n', encoding='utf-8')
            with self.assertRaises(ValueError):
                summarize(report, [(0xAF, 0x20)], 1000)


if __name__ == '__main__':
    unittest.main()
