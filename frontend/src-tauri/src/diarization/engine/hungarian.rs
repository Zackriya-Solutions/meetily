//! Linear assignment (Hungarian / Kuhn-Munkres, O(n^2 m)) for rectangular matrices.
//! Equivalent of `scipy.optimize.linear_sum_assignment(cost, maximize=true)`.

/// Returns `(row, col)` pairs maximising the total score; `min(rows, cols)` pairs are returned.
/// `score` is row-major `[rows, cols]`.
pub fn assign_maximize(score: &[f64], rows: usize, cols: usize) -> Vec<(usize, usize)> {
    if rows == 0 || cols == 0 {
        return Vec::new();
    }
    // work on cost = -score with rows <= cols
    let transposed = rows > cols;
    let (n, m) = if transposed { (cols, rows) } else { (rows, cols) };
    let cost = |i: usize, j: usize| -> f64 {
        if transposed {
            -score[j * cols + i]
        } else {
            -score[i * cols + j]
        }
    };
    let inf = f64::INFINITY;
    let mut u = vec![0.0f64; n + 1];
    let mut v = vec![0.0f64; m + 1];
    let mut p = vec![0usize; m + 1]; // p[j] = row assigned to column j (1-based), 0 = free
    let mut way = vec![0usize; m + 1];
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![inf; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = inf;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cur = cost(i0 - 1, j - 1) - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut out = Vec::new();
    for j in 1..=m {
        if p[j] != 0 {
            let (r, c) = (p[j] - 1, j - 1);
            if transposed {
                out.push((c, r));
            } else {
                out.push((r, c));
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_assignment() {
        // best: row0->col1 (9), row1->col0 (8), row2->col2 (7)
        let s = [1.0, 9.0, 2.0, 8.0, 3.0, 1.0, 2.0, 1.0, 7.0];
        assert_eq!(assign_maximize(&s, 3, 3), vec![(0, 1), (1, 0), (2, 2)]);
    }

    #[test]
    fn more_columns_than_rows() {
        let s = [1.0, 5.0, 3.0, 4.0, 0.0, 0.0, 6.0, 0.0];
        // rows 2, cols 4: row0 best col1 (5), row1 best col2 (6)
        assert_eq!(assign_maximize(&s, 2, 4), vec![(0, 1), (1, 2)]);
    }

    #[test]
    fn more_rows_than_columns_leaves_a_row_unassigned() {
        // 3 rows, 2 cols: rows 0 and 2 are the best matches
        let s = [10.0, 0.0, 1.0, 1.0, 0.0, 10.0];
        assert_eq!(assign_maximize(&s, 3, 2), vec![(0, 0), (2, 1)]);
    }

    #[test]
    fn conflict_is_resolved_globally() {
        // both rows prefer col 0; global optimum gives col0 to row1
        let s = [5.0, 4.9, 9.0, 1.0];
        assert_eq!(assign_maximize(&s, 2, 2), vec![(0, 1), (1, 0)]);
    }

    #[test]
    fn empty() {
        assert!(assign_maximize(&[], 0, 3).is_empty());
    }
}
