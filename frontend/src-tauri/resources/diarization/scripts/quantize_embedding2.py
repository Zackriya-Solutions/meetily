"""Static int8 (QDQ) quantisation of the masked WeSpeaker ResNet34-LM ONNX, calibrated on AMI
training audio (real fbank windows, random speaker masks).  Reports the cosine similarity between
fp32 and int8 embeddings and the per-window time of both on this CPU."""
import sys, os, time
import numpy as np, soundfile as sf, torch, torchaudio.compliance.kaldi as kaldi
import onnxruntime as ort
from onnxruntime.quantization import quantize_static, CalibrationDataReader, QuantFormat, QuantType, CalibrationMethod

R = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = f"{R}/models/wespeaker_resnet34_lm_masked.onnx"
VAR = sys.argv[1] if len(sys.argv) > 1 else 'A'
DST = f"{R}/models/wespeaker_resnet34_lm_masked_int8{VAR}.onnx"
rng = np.random.RandomState(0)
EXCL = {'A': ['/conv1/Conv', '/seg_1/MatMul'], 'B': ['/conv1/Conv', '/seg_1/MatMul', '/layer4/layer4.0/conv1/Conv', '/layer4/layer4.0/conv2/Conv', '/layer4/layer4.0/shortcut/shortcut.0/Conv', '/layer4/layer4.1/conv1/Conv', '/layer4/layer4.1/conv2/Conv', '/layer4/layer4.2/conv1/Conv', '/layer4/layer4.2/conv2/Conv'], 'C': ['/conv1/Conv', '/seg_1/MatMul']}


def window_batch(wav, start):
    seg = wav[start:start + 160000]
    fb = kaldi.fbank(torch.from_numpy(seg)[None] * 32768, num_mel_bins=80, frame_length=25, frame_shift=10,
                     dither=0.0, sample_frequency=16000, window_type='hamming', use_energy=False)
    fb = (fb - fb.mean(0, keepdim=True)).numpy()[None].astype(np.float32)
    w = np.zeros((1, 3, 125), np.float32)
    for s in range(3):
        a = rng.randint(0, 100); b = min(125, a + rng.randint(5, 80)); w[0, s, a:b] = 1
    return fb, w


class Reader(CalibrationDataReader):
    def __init__(self, items):
        self.it = iter(items)
    def get_next(self):
        try:
            fb, w = next(self.it)
            return {'fbank': fb, 'weights': w}
        except StopIteration:
            return None


def main():
    meetings = ['ES2002a', 'IS1002b', 'TS3005a', 'EN2001a', 'ES2010a', 'TS3009a']
    items = []
    for m in meetings:
        p = f"{R}/data/train/{m}.Mix-Headset.wav"
        if not os.path.exists(p):
            continue
        wav, _ = sf.read(p, dtype='float32')
        for st in rng.randint(0, len(wav) - 160000, 12):
            items.append(window_batch(wav, int(st)))
    print('calibration windows', len(items))
    quantize_static(SRC, DST, Reader(items), quant_format=QuantFormat.QDQ, activation_type=QuantType.QUInt8,
                    weight_type=QuantType.QInt8, per_channel=True, calibrate_method=CalibrationMethod.Percentile if VAR in 'AB' else CalibrationMethod.MinMax,
                    nodes_to_exclude=EXCL[VAR],
                    extra_options={'ActivationSymmetric': False, 'WeightSymmetric': True, 'CalibPercentile': 99.99})
    # compare on held-out windows
    so = ort.SessionOptions(); so.intra_op_num_threads = 8
    a = ort.InferenceSession(SRC, so); b = ort.InferenceSession(DST, so)
    test = []
    for m in ['ES2004a', 'IS1009a', 'TS3003a']:
        wav, _ = sf.read(f"{R}/data/{m}.Mix-Headset.wav", dtype='float32')
        for st in rng.randint(0, len(wav) - 160000, 10):
            test.append(window_batch(wav, int(st)))
    cos = []
    for fb, w in test:
        ea = a.run(None, {'fbank': fb, 'weights': w})[0][0]; eb = b.run(None, {'fbank': fb, 'weights': w})[0][0]
        for s in range(3):
            cos.append(float(ea[s] @ eb[s] / np.linalg.norm(ea[s]) / np.linalg.norm(eb[s])))
    print('cosine fp32 vs int8: mean %.4f min %.4f' % (np.mean(cos), np.min(cos)))
    fb, w = test[0]
    for name, s in (('fp32', a), ('int8', b)):
        s.run(None, {'fbank': fb, 'weights': w})
        t = time.time()
        for _ in range(6):
            s.run(None, {'fbank': fb, 'weights': w})
        print(name, 'sec/window', (time.time() - t) / 6)


main()
