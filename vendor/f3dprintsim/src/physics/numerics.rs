//! Bounded deterministic linear algebra for measured physical fits.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumericFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

pub fn finite(value: f64, name: &str, positive: bool) -> Result<f64, NumericFailure> {
    if !value.is_finite() || (positive && value <= 0.0) {
        return Err(NumericFailure {
            code: "invalid_argument",
            message: format!(
                "{name} must be a finite {}number.",
                if positive { "positive " } else { "" }
            ),
            exit_code: 2,
        });
    }
    Ok(value)
}

pub fn solve(
    matrix: &[Vec<f64>],
    vector: &[f64],
    tolerance: f64,
) -> Result<Vec<f64>, NumericFailure> {
    let n = vector.len();
    if matrix.len() != n || matrix.iter().any(|row| row.len() != n) {
        return Err(NumericFailure {
            code: "invalid_argument",
            message: "Linear system must be square and match the observation vector.".to_owned(),
            exit_code: 2,
        });
    }
    let scale = matrix
        .iter()
        .flatten()
        .copied()
        .map(f64::abs)
        .fold(0.0, f64::max);
    let mut rows: Vec<Vec<f64>> = matrix
        .iter()
        .zip(vector)
        .map(|(row, &y)| row.iter().copied().chain(std::iter::once(y)).collect())
        .collect();
    if !scale.is_finite() || vector.iter().any(|value| !value.is_finite()) {
        return Err(NumericFailure {
            code: "invalid_argument",
            message: "Linear system contains a nonfinite value.".to_owned(),
            exit_code: 2,
        });
    }
    for i in 0..n {
        let pivot = (i..n)
            .max_by(|&a, &b| rows[a][i].abs().total_cmp(&rows[b][i].abs()))
            .unwrap();
        if rows[pivot][i].abs() <= tolerance * scale.max(1e-30) {
            return Err(NumericFailure {
                code: "unidentifiable_parameters",
                message: "Measurements do not independently determine the requested parameters."
                    .to_owned(),
                exit_code: 1,
            });
        }
        rows.swap(i, pivot);
        let value = rows[i][i];
        for cell in &mut rows[i] {
            *cell /= value;
        }
        let pivot_row = rows[i].clone();
        for (j, row) in rows.iter_mut().enumerate() {
            if j == i {
                continue;
            }
            let factor = row[i];
            for k in 0..=n {
                row[k] -= factor * pivot_row[k];
            }
        }
    }
    Ok(rows.iter().map(|row| row[n]).collect())
}

pub fn inverse(matrix: &[Vec<f64>]) -> Result<Vec<Vec<f64>>, NumericFailure> {
    let n = matrix.len();
    let columns = (0..n)
        .map(|j| {
            solve(
                matrix,
                &(0..n).map(|i| f64::from(i == j)).collect::<Vec<_>>(),
                1e-10,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((0..n)
        .map(|i| (0..n).map(|j| columns[j][i]).collect())
        .collect())
}
