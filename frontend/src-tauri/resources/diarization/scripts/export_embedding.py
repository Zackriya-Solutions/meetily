"""Export pyannote/wespeaker-voxceleb-resnet34-LM (CC-BY-4.0) to ONNX with
pyannote's mask-weighted statistics pooling, for S speaker masks sharing one ResNet pass.
 inputs : fbank   [B, T, 80]   (mean-normalised Kaldi fbank of the chunk)
          weights [B, S, T8]   (speaker masks resampled to the ResNet frame rate, T8 = ceil(T/8))
 output : embedding [B, S, 256]"""
import pickle, torch, sys
sys.path.insert(0, '.')
import torch.nn.functional as F
from wespeaker_resnet import ResNet34
class Dummy:
    def __init__(self,*a,**k): pass
    def __setstate__(self, s): self.state=s
class U(pickle.Unpickler):
    def find_class(self, module, name):
        try: return super().find_class(module, name)
        except Exception: return Dummy
class PM:
    Unpickler = U
    load = staticmethod(pickle.load)
ck = torch.load('../models/pyannote_wespeaker_pytorch_model.bin', map_location='cpu', pickle_module=PM, weights_only=False)
sd = {k[len('resnet.'):]: v for k, v in ck['state_dict'].items() if k.startswith('resnet.')}
net = ResNet34(80, 256, pooling_func="TSTP", two_emb_layer=False)
net.load_state_dict(sd, strict=True)
net.eval()
class Wrap(torch.nn.Module):
    def __init__(s, n): super().__init__(); s.n = n
    def forward(s, fbank, weights):
        n = s.n
        x = fbank.permute(0, 2, 1).unsqueeze(1)
        out = F.relu(n.bn1(n.conv1(x)))
        out = n.layer4(n.layer3(n.layer2(n.layer1(out))))
        B = out.shape[0]
        seq = out.reshape(B, -1, out.shape[-1]).unsqueeze(1)      # (B,1,D,T)
        w = weights.unsqueeze(2)                                   # (B,S,1,T)
        v1 = w.sum(dim=3) + 1e-8                                   # (B,S,1)
        mean = (seq * w).sum(dim=3) / v1                           # (B,S,D)
        dx2 = (seq - mean.unsqueeze(3)) ** 2                       # (B,S,D,T)
        v2 = (w ** 2).sum(dim=3)
        var = (dx2 * w).sum(dim=3) / (v1 - v2 / v1 + 1e-8)
        stats = torch.cat([mean, var.sqrt()], dim=2)               # (B,S,2D)
        return n.seg_1(stats)
w = Wrap(net).eval()
if __name__ == '__main__':
    fb = torch.randn(2, 998, 80); wt = torch.ones(2, 3, 125)
    with torch.no_grad(): print(w(fb, wt).shape)
    torch.onnx.export(w, (fb, wt), '../models/wespeaker_resnet34_lm_masked.onnx',
        input_names=['fbank', 'weights'], output_names=['embedding'],
        dynamic_axes={'fbank': {0: 'batch', 1: 'frames'}, 'weights': {0: 'batch', 1: 'speakers', 2: 'wframes'}, 'embedding': {0: 'batch', 1: 'speakers'}},
        opset_version=17, dynamo=False)
    print('exported')
