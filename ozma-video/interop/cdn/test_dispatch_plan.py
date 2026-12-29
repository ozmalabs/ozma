import unittest
from dispatch_plan import plan


class Admission(unittest.TestCase):
    def test_batch(self):
        costs={'avc':(10,80),'av1':(40,35)}
        a=dict(authorized=True,bytes=100,compatible=['avc','av1'])
        b=dict(a,compatible=['avc'])
        def choose(*viewers,**limits):
            return plan(viewers,costs,**dict(dict(compute_us=50,storage=120,egress=160,slots=2),**limits))
        self.assertEqual(choose(a,b,slots=1)['computeUs'],10)
        self.assertEqual(choose(a,b,slots=1)['egressBytes'],160)
        self.assertEqual(choose(a,b,egress=115)['encoders'],['av1','avc'])
        self.assertEqual(choose(a,a,retained=['avc'])['encoders'],[])
        self.assertIsNone(choose(a,b,slots=1,egress=150))
        self.assertIsNone(choose(a,b,egress=114))
        self.assertIsNone(choose(a,dict(b,authorized=False)))
        self.assertIsNone(choose(a,b,storage=79))
