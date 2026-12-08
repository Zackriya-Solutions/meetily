import torch, torch.nn as nn
class StatsPool(nn.Module):
    """Weighted mean/unbiased-std pooling, same maths as pyannote StatsPool._pool,
    export friendly (weights already at the resnet frame resolution)."""
    def forward(self, sequences, weights=None):
        if weights is None:
            return torch.cat([sequences.mean(dim=-1), sequences.std(dim=-1, correction=1)], dim=-1)
        # sequences (B, C, F, T) flattened by caller? In resnet it is (B, C, F, T)
        B = sequences.shape[0]
        seq = sequences.reshape(B, -1, sequences.shape[-1])  # (B, C*F, T)
        w = weights.unsqueeze(1)  # (B,1,T)
        v1 = w.sum(dim=2) + 1e-8
        mean = (seq * w).sum(dim=2) / v1
        dx2 = (seq - mean.unsqueeze(2)) ** 2
        v2 = (w ** 2).sum(dim=2)
        var = (dx2 * w).sum(dim=2) / (v1 - v2 / v1 + 1e-8)
        return torch.cat([mean, var.sqrt()], dim=1)
