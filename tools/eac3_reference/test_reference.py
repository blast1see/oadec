"""Small analytic checks independent of the expected-result generator."""
import sys
import unittest
from fractions import Fraction as F
from pathlib import Path
import numpy as np
sys.path.insert(0, str(Path(__file__).resolve().parent))
import reference as r


def forward(x, short):
    """7.2.3.1-2, direct cosine sum with analysis window."""
    w = np.array(r.WINDOW)
    x = np.array(x)*np.r_[w,w[::-1]]

    def cos_sum(x, alpha):
        N = len(x)
        n = np.arange(N)
        k = np.arange(N//2)[:,None]
        phase = 2*np.pi/(4*N)*(2*n+1)*(2*k+1) + np.pi/4*(2*k+1)*(1+alpha)
        return (-2/N)*np.sum(x*np.cos(phase), axis=1)

    if short:
        return np.column_stack((cos_sum(x[:256],-1),cos_sum(x[256:],1))).ravel()
    return cos_sum(x,0)


class Stages(unittest.TestCase):
    def test_exponents(self):
        # 14 = (0,2,4), 86 = (3,2,1)
        a = r.exponents("lfe",0,6,1,4,[14,86])
        self.assertEqual(a["exp"],[4,2,2,4,5,5,4])
        self.assertEqual(a["bits"],18)
        self.assertEqual(r.exponents("lfe",0,6,0,previous=a["exp"])["bits"],0)
        self.assertEqual(r.exponents("ecpl",13,24+48,3,3,[14]+[62]*4)["exp"][:12],
                         [4]*8+[6]*4)
        self.assertEqual(r.frame_strategy(18),[3,2,0,0,2,0])
        for word in (-1,125,127):
            with self.assertRaises(ValueError):
                r.exponents("lfe",0,6,1,7,[word,62])
        with self.assertRaises(ValueError):
            r.exponents("lfe",0,6,1,1,[0,0])

    def test_allocation(self):
        params = dict(kind="lfe", first=0,last=6,exp=[8]*7, fscod=0, sdcycod=0,fdcycod=0,
                      sgaincod=0,dbpbcod=0,floorcod=0,csnroffst=15,fsnroffst=0,fgaincod=0)
        a = r.bit_allocation(**params)
        for key in ("psd","bndpsd"):
            self.assertEqual(a[key],[2048]*7)
        for key in ("excite","mask"):
            self.assertEqual(a[key],[1920]*7)
        self.assertEqual(a["mask_final"],[1904]*7)  # 752 + 36*32
        self.assertEqual(a["bap"],[1]*7)  # address 4
        params.update(fsnroffst=8)
        self.assertEqual(r.bit_allocation(**params,additive_snr=True)["mask_final"],[1872]*7)
        params.update(csnroffst=0,fsnroffst=0,block_fine=[0,0,0])
        self.assertIsNone(r.bit_allocation(**params)["psd"])
        params["block_fine"][1] = 1
        self.assertEqual(r.bit_allocation(**params)["psd"],[2048]*7)
        params.update(kind="cpl",first=37,last=48,exp=[8]*12,cplfleak=0,cplsleak=0)
        self.assertEqual(r.bit_allocation(**params)["bndpsd"],[2149]*4)
        self.assertEqual(r.delta_bands(0,1,[1,2],[2,1],[0,7],"fbw"),
                         [(1,-512),(2,-512),(5,512)])
        with self.assertRaises(ValueError):
            r.delta_bands(1,1,[31,19],[1,1],[0,1],"fbw")

    def test_words(self):
        ch = dict(first=0,bap=[1],exp=[1],dithflag=0)
        ch2 = dict(first=0,bap=[1,1,0,3,6],exp=[0,2,3,0,3],dithflag=1)
        # 00101 -> 0,1,2. 111 undefined. 10000 -> -1.
        a = r.mantissas(bytes.fromhex("2f80"),0,[[ch,ch2]],[F(-1,2)])
        c,d = a["blocks"][0]["channels"]
        self.assertEqual(c["end_bit"],5)
        self.assertEqual(c["bins"][0]["coefficient"],F(-1,3))
        self.assertEqual([b["coefficient"] for b in d["bins"]],
                         [0,F(1,6),F(-1,16),None,F(-1,8)])
        self.assertEqual(d["end_bit"],13)
        with self.assertRaises(ValueError):
            r.mantissas(b"",0,[[ch]])

    def test_rematrix(self):
        a = r.rematrix([F(3,8)]*253,[F(1,8)]*253,252,72,0,previous=[1,0,0,1])
        self.assertEqual([a["right"][k] for k in (12,13,24,25,60,61,72,73)],
                         [F(i,8) for i in (1,2,2,1,1,2,2,1)])
        b = r.rematrix([1]*253,[1]*253,252,252,1,[1]*3,cplinu=1,cplbegf=1)
        self.assertEqual(b["left"][48:50],[2,1])

    def test_transform(self):
        # Short odd coefficient contributes to the delayed half only.
        a = r.inverse_transform([0,0.25]+[0]*254,1)
        self.assertEqual(a["pcm"],[0]*256)
        self.assertAlmostEqual(a["delay"][0],0.25*np.sin(np.pi/512))
        b = r.inverse_transform([0]*256,0,a["delay"])
        np.testing.assert_allclose(b["pcm"],2*np.array(a["delay"]))
        clipped = r.inverse_transform([0]*256,1,[0.75,-0.75]*128)
        self.assertEqual(clipped["pcm"],[1,-1]*128)

    def test_round_trip(self):
        rng = np.random.default_rng(102366)
        s = rng.uniform(-0.8,0.8,256*6)
        w = np.array(r.WINDOW)
        norm = w*w + w[::-1]**2
        self.assertLess(np.max(abs(norm-1)),1.5e-5)
        delay = None
        for i,short in enumerate([0,0,1,1,0]):
            x = s[i*256:i*256+512]
            a = r.inverse_transform(forward(x,short),short,delay)
            if i:
                np.testing.assert_allclose(a["pcm_before"],x[:256]*norm,atol=3e-13,rtol=0)
            delay = a["delay"]


    def test_coupling(self):
        a = dict(mstrcplco=0,cplcoexp=[1,15],cplcomant=[0,8])
        b = dict(mstrcplco=1,cplcoexp=[0,15],cplcomant=[8,0])
        y = r.coupling(0,0,[F(1,8)]*36,[a,b],[1,0],[1,0])
        self.assertEqual(y["sizes"],[24,12])
        self.assertEqual(y["channels"][0]["chmant"],[F(1,4)]*24+[F(1,65536)]*12)
        self.assertEqual(y["channels"][1]["chmant"],[F(-3,32)]*24+[0]*12)
        with self.assertRaises(ValueError):
            r.coupling(3,0,[],[a,b])

    def test_extension(self):
        # Copy 37..48 to three consecutive bands. A coordinate of 1/32
        # cancels the final multiplier. Blend 31/32 suppresses all noise.
        a = r.spectral_extension([0]*37+[0.25]*12,1,0,0,31,0,[4]*3,[0]*3,
                                 [1]*36,[0,0],14)
        self.assertEqual(a["origins"],list(range(37,49))*3)
        self.assertEqual(a["wrapflag"],[0,1,1])
        self.assertEqual(a["rmsenergy"],[0.25]*3)
        self.assertEqual(a["spxco"],[F(1,32)]*3)
        for center in (49,61,73):
            self.assertEqual(a["tc"][center-2:center+3],[0.125,0.0625,0.03125,0.0625,0.125])
        b = r.spectral_extension([0]*25+[0.5]*24,0,0,0,0,0,[4],[0],[-1]*36,[1,1])
        self.assertEqual(b["origins"],list(range(25,49))+list(range(25,37)))
        self.assertAlmostEqual(b["tc"][49],(np.sqrt(18/85)-np.sqrt(67/85))/2)
        with self.assertRaises(ValueError):
            r.spectral_extension([0]*49,2,0,0,0,0,[0],[0],[0]*36,[1,1])

    def test_invalid_inputs(self):
        for kind, first, last in (("lfe",0,7),("ecpl",19,72),("cpl",37,253),
                                  ("fbw",0,70),("fbw",1,72)):
            with self.assertRaises(ValueError):
                r.bin_count(kind,first,last)
        with self.assertRaises(ValueError):
            r.rematrix([0]*253,[0]*253,252,252,0)
        with self.assertRaises(ValueError):
            r.inverse_transform([0]*255,1)
        with self.assertRaises(ValueError):
            r.inverse_transform([float("nan")]*256,0)
        with self.assertRaises(ValueError):
            r.frame_strategy(32)
        with self.assertRaises(ValueError):
            r.delta_bands(3,None,[],[],[],"fbw")


if __name__ == "__main__":
    unittest.main()

