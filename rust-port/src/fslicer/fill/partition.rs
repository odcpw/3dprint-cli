//! Verify the executed integer domains after all shell Boolean operations.
//! A construction argument alone cannot establish preservation after snapping.
use super::*;

pub(super) fn audit(
    residual: &PolygonSet,
    roles: [&PolygonSet; 4],
    accuracy: &AccuracyPolicy,
    records: &mut Vec<StageTopology>,
    budget: &mut WorkBudget,
) -> p::Result<()> {
    let names = [
        (0, 1, "partition_top_bottom"),
        (0, 2, "partition_top_internal"),
        (0, 3, "partition_top_sparse"),
        (1, 2, "partition_bottom_internal"),
        (1, 3, "partition_bottom_sparse"),
        (2, 3, "partition_internal_sparse"),
    ];
    for (left, right, name) in names {
        let overlap = boolean(
            roles[left],
            roles[right],
            BooleanOp::Intersection,
            name,
            accuracy,
            records,
            budget,
        )?;
        if !overlap.regions.is_empty() {
            return Err(p::error("surface_partition_overlap", name));
        }
    }
    let mut joined = empty(accuracy);
    for (role, name) in roles.into_iter().zip([
        "partition_join_top",
        "partition_join_bottom",
        "partition_join_internal",
        "partition_join_sparse",
    ]) {
        joined = boolean(
            &joined,
            role,
            BooleanOp::Union,
            name,
            accuracy,
            records,
            budget,
        )?;
    }
    for (left, right, name, code) in [
        (
            residual,
            &joined,
            "partition_missing_residual",
            "surface_partition_missing",
        ),
        (
            &joined,
            residual,
            "partition_outside_residual",
            "surface_partition_excess",
        ),
    ] {
        let difference = boolean(
            left,
            right,
            BooleanOp::Difference,
            name,
            accuracy,
            records,
            budget,
        )?;
        if !difference.regions.is_empty() {
            return Err(p::error(code, name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 64 * 1024 * 1024,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    fn rectangle(x0: i64, x1: i64) -> PolygonSet {
        PolygonSet::from_rings(
            vec![p::Ring {
                points: vec![
                    p::Point { x: x0, y: 0 },
                    p::Point { x: x1, y: 0 },
                    p::Point { x: x1, y: 100_000 },
                    p::Point { x: x0, y: 100_000 },
                ],
            }],
            &AccuracyPolicy::default(),
            &mut budget(),
        )
        .unwrap()
    }
    #[test]
    fn exact_role_partition_rejects_single_tick_loss_duplicate_and_outside_material() {
        let a = AccuracyPolicy::default();
        let residual = rectangle(0, 400_000);
        let roles = [
            rectangle(0, 100_000),
            rectangle(100_000, 200_000),
            rectangle(200_000, 300_000),
            rectangle(300_000, 400_000),
        ];
        let mut records = Vec::new();
        audit(
            &residual,
            [&roles[0], &roles[1], &roles[2], &roles[3]],
            &a,
            &mut records,
            &mut budget(),
        )
        .unwrap();
        assert_eq!(records.len(), 12);
        for (replacement, expected) in [
            (rectangle(300_001, 400_000), "surface_partition_missing"),
            (rectangle(299_999, 400_000), "surface_partition_overlap"),
            (rectangle(300_000, 400_001), "surface_partition_excess"),
        ] {
            assert_eq!(
                audit(
                    &residual,
                    [&roles[0], &roles[1], &roles[2], &replacement],
                    &a,
                    &mut Vec::new(),
                    &mut budget()
                )
                .unwrap_err()
                .code,
                expected
            );
        }
    }
}
