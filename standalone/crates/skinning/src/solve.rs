//! Sparse symmetric positive-definite solves through faer's sparse
//! Cholesky (ADR-0019). faer is built without rayon, so factorisation and
//! solves are sequential and reproducible.

use crate::topology::Rows;
use faer::linalg::solvers::Solve;
use faer::sparse::linalg::solvers::Llt;
use faer::sparse::{SparseColMat, Triplet};
use faer::{Mat, Side};

/// A factorised SPD matrix.
pub struct SpdSolver {
    llt: Llt<usize, f64>,
    n: usize,
}

impl SpdSolver {
    /// Factorise the CSR matrix given as sorted rows (full symmetric
    /// storage; only the lower triangle is read).
    pub fn new(rows: &Rows) -> Result<Self, String> {
        let n = rows.indptr.len() - 1;
        let mut trips: Vec<Triplet<usize, usize, f64>> = Vec::new();
        for r in 0..n {
            let (s, e) = rows.row_range(r);
            for k in s..e {
                let c = rows.cols[k] as usize;
                let v = rows.vals[k];
                if c <= r {
                    if !v.is_finite() {
                        return Err(format!("non-finite matrix entry at ({r}, {c})"));
                    }
                    trips.push(Triplet::new(r, c, v));
                }
            }
        }
        let a = SparseColMat::<usize, f64>::try_new_from_triplets(n, n, &trips).map_err(|e| format!("sparse matrix: {e:?}"))?;
        let llt = a.sp_cholesky(Side::Lower).map_err(|e| format!("Cholesky failed (matrix not positive definite): {e:?}"))?;
        Ok(Self { llt, n })
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Solve `A·X = B` for the columns of `b` (each of length `n`), in place.
    pub fn solve_columns(&self, b: &mut [Vec<f64>]) {
        if b.is_empty() || self.n == 0 {
            return;
        }
        let mut m = Mat::<f64>::zeros(self.n, b.len());
        for (j, col) in b.iter().enumerate() {
            m.col_as_slice_mut(j).copy_from_slice(&col[..self.n]);
        }
        self.llt.solve_in_place(m.as_mut());
        for (j, col) in b.iter_mut().enumerate() {
            col[..self.n].copy_from_slice(m.col_as_slice(j));
        }
    }
}

/// `rows · x` for sorted CSR rows.
pub fn mul(rows: &Rows, x: &[f64]) -> Vec<f64> {
    (0..rows.indptr.len() - 1)
        .map(|r| {
            let (s, e) = rows.row_range(r);
            rows.cols[s..e].iter().zip(&rows.vals[s..e]).map(|(&c, &v)| v * x[c as usize]).sum()
        })
        .collect()
}
