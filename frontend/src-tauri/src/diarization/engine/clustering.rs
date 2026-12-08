//! Clustering of speaker embeddings, ported from `pyannote.audio.pipelines.clustering`
//! (`BaseClustering.__call__` + `AgglomerativeClustering.cluster`, method "centroid").
//!
//! Embedding counts are bounded: when more than `max_embeddings` embeddings are active, an evenly
//! spaced subset is clustered (the pairwise matrix is `n^2/2` floats) and *all* embeddings are
//! then assigned to the resulting centroids, exactly as pyannote assigns the non-"train" ones.

use super::hungarian::assign_maximize;

/// One merge of the dendrogram (scipy `linkage` row).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Merge {
    /// Cluster ids (`< n` are observations, `n + k` is the cluster created by merge `k`).
    pub a: usize,
    pub b: usize,
    pub dist: f64,
    /// Number of observations in the new cluster.
    pub size: usize,
}

fn tri(n: usize, i: usize, j: usize) -> usize {
    debug_assert!(i < j);
    i * n - i * (i + 1) / 2 + (j - i - 1)
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let chunks = a.len() / 8;
    for c in 0..chunks {
        for k in 0..8 {
            acc[k] += a[c * 8 + k] * b[c * 8 + k];
        }
    }
    let mut s: f32 = acc.iter().sum();
    for k in chunks * 8..a.len() {
        s += a[k] * b[k];
    }
    s
}

pub fn l2_normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 && n.is_finite() {
        for x in v.iter_mut() {
            *x /= n;
        }
    }
}

/// Cosine distance `1 - cos(a, b)` in `[0, 2]` (0 for zero vectors, like a missing signal).
pub fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    let na = dot(a, a).sqrt();
    let nb = dot(b, b).sqrt();
    if na == 0.0 || nb == 0.0 {
        return 1.0;
    }
    1.0 - dot(a, b) / (na * nb)
}

/// Hierarchical clustering with centroid linkage on the Euclidean distance of the given
/// (already unit-normalised) rows, identical to `scipy.cluster.hierarchy.linkage(X, "centroid")`.
/// Memory: `n (n-1) / 2` f32 distances.
pub fn linkage_centroid(unit: &[f32], n: usize, dim: usize, threads: usize) -> Vec<Merge> {
    if n < 2 {
        return Vec::new();
    }
    let mut d = vec![0.0f32; n * (n - 1) / 2];
    // initial euclidean distances, parallel over rows
    {
        let threads = threads.clamp(1, 16);
        let row_offsets: Vec<usize> = (0..n).map(|i| i * n - i * (i + 1) / 2).collect();
        // split d into per-row slices
        let mut rows: Vec<&mut [f32]> = Vec::with_capacity(n - 1);
        let mut rest: &mut [f32] = &mut d;
        for i in 0..n - 1 {
            let (head, tail) = rest.split_at_mut(n - 1 - i);
            rows.push(head);
            rest = tail;
        }
        let _ = row_offsets;
        let per = rows.len().div_ceil(threads).max(1);
        // interleave rows across threads for balance
        let mut buckets: Vec<Vec<(usize, &mut [f32])>> = (0..threads).map(|_| Vec::new()).collect();
        for (i, r) in rows.into_iter().enumerate() {
            buckets[i % threads].push((i, r));
        }
        let _ = per;
        std::thread::scope(|scope| {
            for bucket in buckets {
                scope.spawn(move || {
                    for (i, row) in bucket {
                        let a = &unit[i * dim..(i + 1) * dim];
                        for (k, slot) in row.iter_mut().enumerate() {
                            let j = i + 1 + k;
                            let b = &unit[j * dim..(j + 1) * dim];
                            let c = dot(a, b);
                            *slot = (2.0 - 2.0 * c).max(0.0).sqrt();
                        }
                    }
                });
            }
        });
    }

    let get = |d: &[f32], i: usize, j: usize| -> f32 {
        if i < j {
            d[tri(n, i, j)]
        } else {
            d[tri(n, j, i)]
        }
    };
    let mut active = vec![true; n];
    let mut size = vec![1usize; n];
    let mut cid: Vec<usize> = (0..n).collect();
    let mut nn: Vec<(usize, f32)> = vec![(usize::MAX, f32::INFINITY); n];

    let rescan = |i: usize, d: &[f32], active: &[bool]| -> (usize, f32) {
        let mut best = (usize::MAX, f32::INFINITY);
        for j in 0..n {
            if j != i && active[j] {
                let v = get(d, i, j);
                if v < best.1 {
                    best = (j, v);
                }
            }
        }
        best
    };
    for i in 0..n {
        nn[i] = rescan(i, &d, &active);
    }

    let mut merges = Vec::with_capacity(n - 1);
    for step in 0..n - 1 {
        // closest pair
        let mut x = usize::MAX;
        let mut best = f32::INFINITY;
        for i in 0..n {
            if active[i] && nn[i].1 < best {
                best = nn[i].1;
                x = i;
            }
        }
        if x == usize::MAX {
            break;
        }
        let y = nn[x].0;
        let (x, y) = if x < y { (x, y) } else { (y, x) };
        let dxy = get(&d, x, y) as f64;
        let (sx, sy) = (size[x] as f64, size[y] as f64);
        let (ida, idb) = if cid[x] < cid[y] { (cid[x], cid[y]) } else { (cid[y], cid[x]) };
        merges.push(Merge { a: ida, b: idb, dist: dxy, size: size[x] + size[y] });

        // Lance-Williams update (scipy `_centroid`), the merged cluster lives in slot x
        for m in 0..n {
            if m == x || m == y || !active[m] {
                continue;
            }
            let dxm = get(&d, x, m) as f64;
            let dym = get(&d, y, m) as f64;
            let v = (((sx * dxm * dxm + sy * dym * dym) - (sx * sy * dxy * dxy) / (sx + sy)) / (sx + sy)).max(0.0).sqrt();
            let idx = if x < m { tri(n, x, m) } else { tri(n, m, x) };
            d[idx] = v as f32;
        }
        active[y] = false;
        size[x] += size[y];
        cid[x] = n + step;

        nn[x] = rescan(x, &d, &active);
        for m in 0..n {
            if !active[m] || m == x {
                continue;
            }
            if nn[m].0 == x || nn[m].0 == y {
                nn[m] = rescan(m, &d, &active);
            } else {
                let v = get(&d, m, x);
                if v < nn[m].1 {
                    nn[m] = (x, v);
                }
            }
        }
    }
    merges
}

/// Dense labels after replaying only the first `count` merges (scipy `fcluster` on a dendrogram
/// whose heights are the merge indices, cut at `count - 1`).
pub fn labels_after_merges(merges: &[Merge], n: usize, count: usize) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..n + merges.len()).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for (k, m) in merges.iter().enumerate().take(count) {
        let ra = find(&mut parent, m.a);
        let rb = find(&mut parent, m.b);
        parent[ra] = n + k;
        parent[rb] = n + k;
    }
    densify((0..n).map(|i| find(&mut parent, i)).collect())
}

fn densify(roots: Vec<usize>) -> Vec<usize> {
    let mut map = std::collections::HashMap::new();
    let mut next = 0usize;
    roots
        .iter()
        .map(|r| {
            *map.entry(*r).or_insert_with(|| {
                next += 1;
                next - 1
            })
        })
        .collect()
}

/// `fcluster(Z, t, criterion="distance")`: flat clusters so that no cluster contains a merge
/// above `t` (cophenetic distance criterion; works for non-monotone centroid dendrograms).
pub fn fcluster_distance(merges: &[Merge], n: usize, t: f64) -> Vec<usize> {
    if n == 1 {
        return vec![0];
    }
    // max merge height inside every node's subtree
    let mut maxd = vec![0.0f64; n + merges.len()];
    for (k, m) in merges.iter().enumerate() {
        maxd[n + k] = m.dist.max(maxd[m.a]).max(maxd[m.b]);
    }
    let mut labels = vec![usize::MAX; n];
    let mut next = 0usize;
    let root = n + merges.len() - 1;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node < n || maxd[node] <= t {
            // whole subtree is one cluster
            let mut leaves = vec![node];
            while let Some(x) = leaves.pop() {
                if x < n {
                    labels[x] = next;
                } else {
                    let m = &merges[x - n];
                    leaves.push(m.b);
                    leaves.push(m.a);
                }
            }
            next += 1;
        } else {
            let m = &merges[node - n];
            stack.push(m.b);
            stack.push(m.a);
        }
    }
    labels
}

fn counts(labels: &[usize]) -> Vec<usize> {
    let k = labels.iter().copied().max().map_or(0, |m| m + 1);
    let mut c = vec![0usize; k];
    for &l in labels {
        c[l] += 1;
    }
    c
}

/// Python `round()` (half to even) of a non-negative float.
fn py_round(x: f64) -> usize {
    x.round_ties_even() as usize
}

/// `AgglomerativeClustering.cluster` of pyannote 3.1.
#[allow(clippy::too_many_arguments)]
pub fn agglomerative_cluster(
    embeddings: &[f32],
    n: usize,
    dim: usize,
    min_clusters: usize,
    max_clusters: usize,
    num_clusters: Option<usize>,
    threshold: f64,
    min_cluster_size_param: usize,
    threads: usize,
    keep_largest: bool,
) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let mut min_cluster_size = min_cluster_size_param.min(1.max(py_round(0.1 * n as f64)));
    if n == 1 {
        return vec![0];
    }
    let mut unit = embeddings.to_vec();
    for row in unit.chunks_mut(dim) {
        l2_normalize(row);
    }
    let merges = linkage_centroid(&unit, n, dim, threads);

    let mut clusters = fcluster_distance(&merges, n, threshold);
    let mut cnt = counts(&clusters);
    fn n_large_with(cnt: &[usize], mcs: usize) -> usize {
        cnt.iter().filter(|&&c| c >= mcs).count()
    }
    let mut num_large = n_large_with(&cnt, min_cluster_size);
    let mut num_clusters = num_clusters;

    if num_large < min_clusters {
        num_clusters = Some(min_clusters);
    } else if num_large > max_clusters {
        if keep_largest {
            // too many speakers for the constraint: keep the `max_clusters` biggest clusters of the
            // threshold cut and fold every other one into its nearest neighbour, instead of
            // merging the closest pair of clusters (which may be two real speakers).
            let mut sizes: Vec<usize> = cnt.clone();
            sizes.sort_unstable_by(|a, b| b.cmp(a));
            min_cluster_size = min_cluster_size.max(sizes[max_clusters - 1]);
            num_large = n_large_with(&cnt, min_cluster_size);
            // Ties at the cut (sizes [50, 40, 30, 30] with 3 allowed keep all four) leave more
            // large clusters than allowed. When the caller forced an exact count, keep it as the
            // target so the merge-to-target path below ends with exactly that many clusters.
            if num_large > max_clusters && num_clusters.is_some() {
                num_clusters = Some(max_clusters);
            } else {
                num_clusters = None;
            }
        } else {
            num_clusters = Some(max_clusters);
        }
    }

    if let Some(target) = num_clusters {
        if num_large != target {
            let mut best_iteration = n - 1;
            let mut best_num_large = 1usize;
            let mut order: Vec<usize> = (0..merges.len()).collect();
            order.sort_by(|&a, &b| {
                (merges[a].dist - threshold)
                    .abs()
                    .partial_cmp(&(merges[b].dist - threshold).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for &iteration in &order {
                if merges[iteration].size < min_cluster_size {
                    continue;
                }
                clusters = labels_after_merges(&merges, n, iteration + 1);
                cnt = counts(&clusters);
                num_large = n_large_with(&cnt, min_cluster_size);
                if num_large.abs_diff(target) < best_num_large.abs_diff(target) {
                    best_iteration = iteration;
                    best_num_large = num_large;
                }
                if num_large == target {
                    break;
                }
            }
            if best_num_large != target {
                clusters = labels_after_merges(&merges, n, (best_iteration + 1).min(merges.len()));
                cnt = counts(&clusters);
                num_large = n_large_with(&cnt, min_cluster_size);
            }
        }
    }

    if num_large == 0 {
        return vec![0; n];
    }
    let small: Vec<usize> = (0..cnt.len()).filter(|&k| cnt[k] < min_cluster_size).collect();
    if small.is_empty() {
        return clusters;
    }
    let large: Vec<usize> = (0..cnt.len()).filter(|&k| cnt[k] >= min_cluster_size).collect();
    let centroid = |k: usize| -> Vec<f32> {
        let mut c = vec![0.0f32; dim];
        let mut m = 0usize;
        for (i, &l) in clusters.iter().enumerate() {
            if l == k {
                for (a, b) in c.iter_mut().zip(&unit[i * dim..(i + 1) * dim]) {
                    *a += b;
                }
                m += 1;
            }
        }
        for a in c.iter_mut() {
            *a /= m.max(1) as f32;
        }
        c
    };
    let large_c: Vec<Vec<f32>> = large.iter().map(|&k| centroid(k)).collect();
    let mut remap: Vec<usize> = (0..cnt.len()).collect();
    for &s in &small {
        let sc = centroid(s);
        let mut best = (large[0], f32::INFINITY);
        for (li, lc) in large_c.iter().enumerate() {
            let dd = cosine_distance(lc, &sc);
            if dd < best.1 {
                best = (large[li], dd);
            }
        }
        remap[s] = best.0;
    }
    let merged: Vec<usize> = clusters.iter().map(|&l| remap[l]).collect();
    // np.unique(return_inverse): dense renumbering in increasing old-label order
    let mut uniq: Vec<usize> = merged.clone();
    uniq.sort_unstable();
    uniq.dedup();
    merged.iter().map(|l| uniq.binary_search(l).unwrap()).collect()
}

/// `set_num_clusters` of pyannote's `BaseClustering`.
pub fn set_num_clusters(
    num_embeddings: usize,
    num_clusters: Option<usize>,
    min_clusters: Option<usize>,
    max_clusters: Option<usize>,
) -> (Option<usize>, usize, usize) {
    let min_c = num_clusters.filter(|&v| v > 0).or(min_clusters.filter(|&v| v > 0)).unwrap_or(1);
    let min_c = 1.max(num_embeddings.min(min_c));
    let max_c = num_clusters.filter(|&v| v > 0).or(max_clusters.filter(|&v| v > 0)).unwrap_or(num_embeddings);
    let max_c = 1.max(num_embeddings.min(max_c));
    let (min_c, max_c) = if min_c > max_c { (max_c, max_c) } else { (min_c, max_c) };
    let nc = if min_c == max_c { Some(min_c) } else { None };
    (nc, min_c, max_c)
}

/// Result of [`cluster_embeddings`].
#[derive(Debug, Clone)]
pub struct ClusterResult {
    /// Per embedding row: cluster index.
    pub hard: Vec<usize>,
    /// Centroids: mean of the raw embeddings of each cluster (pyannote `assign_embeddings`).
    pub centroids: Vec<Vec<f32>>,
    pub num_clusters: usize,
}

#[derive(Debug, Clone)]
pub struct ClusterParams {
    pub num_speakers: Option<usize>,
    pub min_speakers: Option<usize>,
    pub max_speakers: Option<usize>,
    pub threshold: f64,
    pub min_cluster_size: usize,
    pub max_embeddings: usize,
    pub threads: usize,
    /// When the threshold cut yields more large clusters than allowed, keep the biggest ones
    /// (instead of pyannote's "merge the closest pair near the threshold").
    pub keep_largest: bool,
}

/// `BaseClustering.__call__`: cluster a (possibly sub-sampled) set of embeddings and assign every
/// embedding to the nearest centroid. `groups[i]` is the window of embedding `i`; with
/// `constrained`, embeddings of one window are assigned to distinct clusters (Hungarian).
pub fn cluster_embeddings(
    data: &[f32],
    dim: usize,
    groups: &[u32],
    params: &ClusterParams,
    constrained: bool,
) -> ClusterResult {
    let n_all = groups.len();
    if n_all == 0 {
        return ClusterResult { hard: Vec::new(), centroids: Vec::new(), num_clusters: 0 };
    }
    // evenly spaced training subset
    let train_idx: Vec<usize> = if n_all > params.max_embeddings {
        (0..params.max_embeddings).map(|i| i * n_all / params.max_embeddings).collect()
    } else {
        (0..n_all).collect()
    };
    let n = train_idx.len();
    let (num_clusters, min_c, max_c) =
        set_num_clusters(n, params.num_speakers, params.min_speakers, params.max_speakers);

    let mean_of = |rows: &mut dyn Iterator<Item = usize>| -> Vec<f32> {
        let mut c = vec![0.0f32; dim];
        let mut m = 0usize;
        for i in rows {
            for (a, b) in c.iter_mut().zip(&data[i * dim..(i + 1) * dim]) {
                *a += b;
            }
            m += 1;
        }
        for a in c.iter_mut() {
            *a /= m.max(1) as f32;
        }
        c
    };

    if max_c < 2 {
        let c = mean_of(&mut train_idx.iter().copied());
        return ClusterResult { hard: vec![0; n_all], centroids: vec![c], num_clusters: 1 };
    }

    let mut train: Vec<f32> = Vec::with_capacity(n * dim);
    for &i in &train_idx {
        train.extend_from_slice(&data[i * dim..(i + 1) * dim]);
    }
    let train_labels = agglomerative_cluster(
        &train,
        n,
        dim,
        min_c,
        max_c,
        num_clusters,
        params.threshold,
        params.min_cluster_size,
        params.threads,
        params.keep_largest,
    );
    let k = train_labels.iter().copied().max().map_or(0, |m| m + 1);
    let centroids: Vec<Vec<f32>> =
        (0..k).map(|c| mean_of(&mut train_idx.iter().zip(&train_labels).filter(move |(_, &l)| l == c).map(|(&i, _)| i))).collect();

    // soft = 2 - cosine distance
    let mut soft = vec![0.0f64; n_all * k];
    for i in 0..n_all {
        for (c, cen) in centroids.iter().enumerate() {
            soft[i * k + c] = 2.0 - cosine_distance(&data[i * dim..(i + 1) * dim], cen) as f64;
        }
    }
    let mut hard = vec![0usize; n_all];
    if constrained {
        // group consecutive rows of the same window
        let mut start = 0usize;
        while start < n_all {
            let mut end = start + 1;
            while end < n_all && groups[end] == groups[start] {
                end += 1;
            }
            let rows = end - start;
            let sub = &soft[start * k..end * k];
            let pairs = assign_maximize(sub, rows, k);
            let mut assigned = vec![false; rows];
            for (r, c) in pairs {
                hard[start + r] = c;
                assigned[r] = true;
            }
            for r in 0..rows {
                if !assigned[r] {
                    // more speakers than clusters in this window: fall back to the nearest centroid
                    let row = &soft[(start + r) * k..(start + r + 1) * k];
                    hard[start + r] = super::powerset::argmax(&row.iter().map(|&v| v as f32).collect::<Vec<_>>());
                }
            }
            start = end;
        }
    } else {
        for i in 0..n_all {
            let row = &soft[i * k..(i + 1) * k];
            let mut best = 0usize;
            for c in 1..k {
                if row[c] > row[best] {
                    best = c;
                }
            }
            hard[i] = best;
        }
    }
    ClusterResult { hard, centroids, num_clusters: k }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }

    /// `groups` speakers around orthogonal axes in 16-d, `per` embeddings each, interleaved.
    fn synthetic(groups: usize, per: usize, jitter: f32) -> (Vec<f32>, Vec<usize>) {
        let mut seed = 7u64;
        let mut data = Vec::new();
        let mut truth = Vec::new();
        for _ in 0..per {
            for g in 0..groups {
                let mut v = vec![0.0f32; 16];
                v[g] = 1.0;
                for x in v.iter_mut() {
                    *x += jitter * noise(&mut seed);
                }
                data.extend(v);
                truth.push(g);
            }
        }
        (data, truth)
    }

    fn same_partition(a: &[usize], b: &[usize]) -> bool {
        for i in 0..a.len() {
            for j in 0..a.len() {
                if (a[i] == a[j]) != (b[i] == b[j]) {
                    return false;
                }
            }
        }
        true
    }

    fn params() -> ClusterParams {
        ClusterParams {
            num_speakers: None,
            min_speakers: None,
            max_speakers: None,
            threshold: 0.7045654963945799,
            min_cluster_size: 12,
            max_embeddings: 10_000,
            threads: 2,
            keep_largest: false,
        }
    }

    /// Four well separated speakers of sizes 50/40/30/30 and an exact count of 3: the cut gives
    /// four large clusters (a tie at the third size), and the result must still be exactly 3.
    #[test]
    fn keep_largest_with_a_forced_count_still_ends_with_exactly_k_clusters() {
        let sizes = [50usize, 40, 30, 30];
        let mut seed = 11u64;
        let mut data: Vec<f32> = Vec::new();
        let mut truth: Vec<usize> = Vec::new();
        for (g, &count) in sizes.iter().enumerate() {
            for _ in 0..count {
                let mut v = vec![0.0f32; 16];
                v[g] = 1.0;
                for x in v.iter_mut() {
                    *x += 0.05 * noise(&mut seed);
                }
                data.extend(v);
                truth.push(g);
            }
        }
        let n = truth.len();
        let labels = agglomerative_cluster(&data, n, 16, 3, 3, Some(3), 0.7045654963945799, 12, 2, true);
        let k = labels.iter().copied().max().unwrap() + 1;
        assert_eq!(k, 3, "labels: {labels:?}");
        // The kept speakers stay whole. Only the one speaker that has to go (one of the two
        // tied 30s) may be spread over the rest: like pyannote, its embeddings are reassigned
        // one by one to the nearest kept centroid, and here all are equally far.
        let split: Vec<usize> = (0..sizes.len())
            .filter(|&g| {
                let mine: Vec<usize> = (0..n).filter(|&i| truth[i] == g).map(|i| labels[i]).collect();
                !mine.iter().all(|&l| l == mine[0])
            })
            .collect();
        assert!(split.len() <= 1 && split.iter().all(|&g| g >= 2), "split speakers: {split:?}");
    }

    #[test]
    fn linkage_matches_known_dendrogram() {
        // 4 points on a line (unit vectors are required, use an arc): angles 0, 10, 50, 55 degrees
        let ang = |d: f32| [d.to_radians().cos(), d.to_radians().sin()];
        let pts: Vec<f32> = [0.0, 10.0, 50.0, 55.0].iter().flat_map(|&d| ang(d)).collect();
        let z = linkage_centroid(&pts, 4, 2, 1);
        assert_eq!(z.len(), 3);
        // closest pair first: (2,3) at chord(5 deg) then (0,1) at chord(10 deg)
        assert_eq!((z[0].a, z[0].b, z[0].size), (2, 3, 2));
        assert!((z[0].dist - 2.0 * (2.5f64.to_radians()).sin()).abs() < 1e-4);
        assert_eq!((z[1].a, z[1].b, z[1].size), (0, 1, 2));
        assert_eq!((z[2].a, z[2].b, z[2].size), (4, 5, 4));
        // centroid linkage distance = distance between cluster centroids (mean of the points)
        let c1 = [(pts[0] + pts[2]) / 2.0, (pts[1] + pts[3]) / 2.0];
        let c2 = [(pts[4] + pts[6]) / 2.0, (pts[5] + pts[7]) / 2.0];
        let want = (((c1[0] - c2[0]) as f64).powi(2) + ((c1[1] - c2[1]) as f64).powi(2)).sqrt();
        assert!((z[2].dist - want).abs() < 1e-4, "{} vs {}", z[2].dist, want);
    }

    #[test]
    fn fcluster_cuts_by_distance() {
        let ang = |d: f32| [d.to_radians().cos(), d.to_radians().sin()];
        let pts: Vec<f32> = [0.0, 10.0, 50.0, 55.0].iter().flat_map(|&d| ang(d)).collect();
        let z = linkage_centroid(&pts, 4, 2, 1);
        assert_eq!(fcluster_distance(&z, 4, 0.01).len(), 4);
        let l = fcluster_distance(&z, 4, 0.2);
        assert_eq!(l[0], l[1]);
        assert_eq!(l[2], l[3]);
        assert_ne!(l[0], l[2]);
        let all = fcluster_distance(&z, 4, 5.0);
        assert!(all.iter().all(|&v| v == all[0]));
        // replaying 2 merges is the same partition as t=0.2
        assert!(same_partition(&labels_after_merges(&z, 4, 2), &l));
    }

    #[test]
    fn threshold_finds_number_of_speakers() {
        let (data, truth) = synthetic(3, 20, 0.1);
        let r = cluster_embeddings(&data, 16, &vec![0; truth.len()], &params(), false);
        assert_eq!(r.num_clusters, 3);
        assert!(same_partition(&r.hard, &truth));
    }

    #[test]
    fn num_speakers_constraint_is_honoured() {
        let (data, truth) = synthetic(3, 20, 0.1);
        let groups = vec![0u32; truth.len()];
        let mut p = params();
        p.num_speakers = Some(2);
        let r = cluster_embeddings(&data, 16, &groups, &p, false);
        assert_eq!(r.num_clusters, 2);
        p.num_speakers = Some(1);
        let r1 = cluster_embeddings(&data, 16, &groups, &p, false);
        assert_eq!(r1.num_clusters, 1);
        assert!(r1.hard.iter().all(|&h| h == 0));
        // asking for more than the natural number splits a cluster (needs small clusters allowed)
        p.num_speakers = Some(4);
        p.min_cluster_size = 1;
        let r4 = cluster_embeddings(&data, 16, &groups, &p, false);
        assert_eq!(r4.num_clusters, 4);
    }

    #[test]
    fn min_and_max_speakers_bound_the_count() {
        let (data, truth) = synthetic(4, 20, 0.1);
        let groups = vec![0u32; truth.len()];
        let mut p = params();
        p.max_speakers = Some(2);
        assert_eq!(cluster_embeddings(&data, 16, &groups, &p, false).num_clusters, 2);
        let mut p = params();
        p.min_speakers = Some(6);
        p.min_cluster_size = 1;
        let r = cluster_embeddings(&data, 16, &groups, &p, false);
        assert_eq!(r.num_clusters, 6);
        // natural count (4) is inside [2, 6]
        let mut p = params();
        p.min_speakers = Some(2);
        p.max_speakers = Some(6);
        assert_eq!(cluster_embeddings(&data, 16, &groups, &p, false).num_clusters, 4);
    }

    #[test]
    fn small_clusters_are_absorbed_by_min_cluster_size() {
        // two real speakers (20 each) plus 3 outliers around a third axis: outliers are < 12 and
        // get merged into the nearest large cluster
        let (mut data, mut truth) = synthetic(2, 20, 0.05);
        for _ in 0..3 {
            let mut v = vec![0.0f32; 16];
            v[5] = 1.0;
            data.extend(v);
            truth.push(9);
        }
        let groups = vec![0u32; truth.len()];
        let r = cluster_embeddings(&data, 16, &groups, &params(), false);
        assert_eq!(r.num_clusters, 2);
    }

    #[test]
    fn single_and_tiny_inputs() {
        let one = vec![1.0f32; 16];
        let r = cluster_embeddings(&one, 16, &[0], &params(), false);
        assert_eq!(r.hard, vec![0]);
        assert_eq!(r.num_clusters, 1);
        let r = cluster_embeddings(&[], 16, &[], &params(), false);
        assert!(r.hard.is_empty());
        // two embeddings, num_speakers=2 -> two clusters even though min_cluster_size is 12
        let (data, _) = synthetic(2, 1, 0.01);
        let mut p = params();
        p.num_speakers = Some(2);
        let r = cluster_embeddings(&data, 16, &[0, 1], &p, false);
        assert_eq!(r.num_clusters, 2);
    }

    #[test]
    fn one_speaker_gives_one_cluster() {
        let (data, truth) = synthetic(1, 40, 0.1);
        let r = cluster_embeddings(&data, 16, &vec![0; truth.len()], &params(), false);
        assert_eq!(r.num_clusters, 1);
    }

    #[test]
    fn constrained_assignment_separates_embeddings_of_one_window() {
        // two clusters; window 0 has two embeddings that both lean to cluster 0
        let (mut data, mut truth) = synthetic(2, 20, 0.05);
        let mut groups: Vec<u32> = (0..truth.len() as u32).map(|i| i + 1).collect();
        // two extra rows in window 0, close to speaker 0 but one slightly closer to speaker 1
        let mut a = vec![0.0f32; 16];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 16];
        b[0] = 1.0;
        b[1] = 0.6;
        data.extend(a);
        data.extend(b);
        truth.extend([0, 1]);
        groups.extend([0, 0]);
        // sort by group so rows of one window are consecutive (as the pipeline produces them)
        let mut order: Vec<usize> = (0..groups.len()).collect();
        order.sort_by_key(|&i| groups[i]);
        let data_s: Vec<f32> = order.iter().flat_map(|&i| data[i * 16..(i + 1) * 16].to_vec()).collect();
        let groups_s: Vec<u32> = order.iter().map(|&i| groups[i]).collect();
        let free = cluster_embeddings(&data_s, 16, &groups_s, &params(), false);
        assert_eq!(free.hard[0], free.hard[1]); // both lean to speaker 0
        let con = cluster_embeddings(&data_s, 16, &groups_s, &params(), true);
        assert_ne!(con.hard[0], con.hard[1]); // forced apart
    }

    #[test]
    fn subsampling_keeps_all_embeddings_assigned() {
        let (data, truth) = synthetic(3, 60, 0.1);
        let mut p = params();
        p.max_embeddings = 50;
        let r = cluster_embeddings(&data, 16, &vec![0; truth.len()], &p, false);
        assert_eq!(r.hard.len(), truth.len());
        assert!(same_partition(&r.hard, &truth));
    }

    #[test]
    fn set_num_clusters_matches_pyannote() {
        assert_eq!(set_num_clusters(10, None, None, None), (None, 1, 10));
        assert_eq!(set_num_clusters(10, Some(3), None, None), (Some(3), 3, 3));
        assert_eq!(set_num_clusters(2, Some(5), None, None), (Some(2), 2, 2));
        assert_eq!(set_num_clusters(10, None, Some(2), Some(4)), (None, 2, 4));
        assert_eq!(set_num_clusters(1, None, None, None), (Some(1), 1, 1));
    }
}
