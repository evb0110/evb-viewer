import unittest
import cv2 as cv
import numpy as np
from scan_unseen import judge, judge_sheets
from scan_unseen_report import classify


class PlantedFaults(unittest.TestCase):
    def test_refusals_and_unknowns(self):
        self.assertEqual(classify(['refused']), {'refused', 'serious', 'any'})
        self.assertEqual(classify(['unknown', 'dirt']), {'unknown', 'dirt', 'uncertain', 'any'})
        self.assertEqual(classify(['size']), {'size', 'cosmetic', 'any'})
        self.assertEqual(classify([]), set())

    def test_faults(self):
        rng = np.random.default_rng(20261228)
        page = np.full((1000, 750), 255, np.uint8)
        for y in range(80, 950, 35):
            cv.putText(page, ''.join(rng.choice(list('abcdefXYZ'), 36)), (75, y),
                       cv.FONT_HERSHEY_SIMPLEX, .8, 0, 2)
        page[320:560, 240:480] = rng.integers(60, 185, (240, 240), dtype=np.uint8)
        other = cv.flip(page, 0)
        original = [page, other, page]
        self.assertEqual(judge(original, original), [set(), set(), set()])
        for kind, region, tone in [
            ('print', np.s_[60:205, :], 255),
            ('picture', np.s_[320:560, 240:480], 255),
            ('dirt', np.s_[:, :12], 0),
        ]:
            changed = page.copy()
            changed[region] = tone
            self.assertIn(kind, judge(original, [changed, other, page])[0])
        self.assertEqual(judge(original, [page, other]), [set(), set(), {'leaves', 'unknown'}])
        spread = np.hstack([page, other])
        self.assertEqual(judge_sheets([spread], [page, other], {'1': .5})[0], [set()])
        self.assertIn('leaves', judge_sheets([spread], [page], {'1': .5})[0][0])
        self.assertIn('order', judge(original, [other, page, page])[0])
        self.assertIn('blank', judge(original, [np.full_like(page, 255), other, page])[0])
        debris = page.copy()
        debris[970:982, 52:68] = 0
        self.assertIn('dirt', judge(original, [debris, other, page])[0])
        self.assertIn('unknown', judge(original, [page*0, other, page])[0])
        self.assertIn('placement', judge(original, [np.roll(page, 90, axis=1), other, page])[0])
        small = cv.resize(page, (375, 500))
        self.assertIn('size', judge(original, [small, other, page])[0])


if __name__ == '__main__':
    unittest.main()
