use super::*;

// Parent 0 and the output corner are from revolve-relation/repro.rs. Manifold's
// barycentrics reconstruct this skinny cap corner about 4e-12 mm away, while
// the corner itself projects onto the long parent edge at floating precision.
const CAP: [[f64; 3]; 3] = [
    [-35.55723190307617, -17.578777313232422, 3.0],
    [-35.55739974975586, -17.578466415405273, 3.0],
    [-24.837522506713867, 27.65880012512207, 3.0],
];
const CORNER: [f64; 3] = [-35.370714980398304, -16.79166887388734, 3.0];
const BACKEND_WEIGHTS: [f64; 3] = [0.9826005616588646, 0.0, 0.01739943834113543];

// UV and colour channels below are synthetic authored fixtures; the retained
// STL supplies only the real positions and facet normals. They test strict
// attribute checking, not successful repair of backend-interpolated UVs.
fn cap_source() -> Mesh {
    Mesh {
        id: "skinny-cap-parent".into(),
        positions: CAP.to_vec(),
        triangles: vec![[0, 1, 2]],
        corner_normals: Some(vec![[0.0, 0.0, -1.0]; 3]),
        corner_uv0: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]),
        corner_colours: Some(vec![
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
        ]),
        face_materials: vec![None],
    }
}

fn edge_fraction() -> f64 {
    let edge = [CAP[2][0] - CAP[0][0], CAP[2][1] - CAP[0][1]];
    let displacement = [CORNER[0] - CAP[0][0], CORNER[1] - CAP[0][1]];
    (displacement[0] * edge[0] + displacement[1] * edge[1])
        / (edge[0] * edge[0] + edge[1] * edge[1])
}

fn cap_output(layout: Layout) -> MeshGL64 {
    let t = edge_fraction();
    let rows = [
        (CAP[0], [1.0, 0.0, 0.0], [0.0, 0.0], [1.0, 0.0, 0.0, 1.0]),
        (CAP[1], [0.0, 1.0, 0.0], [1.0, 0.0], [0.0, 1.0, 0.0, 1.0]),
        (CORNER, BACKEND_WEIGHTS, [0.0, t], [1.0 - t, 0.0, t, 1.0]),
    ];
    let mut gl = MeshGL64 {
        num_prop: layout.np as u64,
        tri_verts: vec![0, 1, 2],
        ..Default::default()
    };
    for (point, weights, uv, colour) in rows {
        gl.vert_properties.extend(point);
        gl.vert_properties.extend(weights);
        gl.vert_properties.extend([0.0, 0.0, -1.0]);
        gl.vert_properties.extend(uv);
        gl.vert_properties.extend(colour);
    }
    assert_eq!(gl.vert_properties.len(), 3 * layout.np);
    gl
}

#[test]
fn actual_skinny_cap_corner_recovers_parent_edge_with_geometry_consistent_attributes() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    let gl = cap_output(layout);
    let raw_y = CAP[0][1]
        + BACKEND_WEIGHTS[1] * (CAP[1][1] - CAP[0][1])
        + BACKEND_WEIGHTS[2] * (CAP[2][1] - CAP[0][1]);
    assert!(!close(CORNER[1], raw_y, CAP[2][1].abs()));

    let weights = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap();
    let t = edge_fraction();
    assert!(!close(BACKEND_WEIGHTS[2], t, 1.0));
    assert!(close(weights[2][2], t, 1.0));
    assert!(close(weights[2][1], 0.0, 1.0));
    assert!(close(weights[2].iter().sum::<f64>(), 1.0, 1.0));
    let projected = std::array::from_fn::<_, 3, _>(|axis| {
        CAP[0][axis]
            + weights[2][1] * (CAP[1][axis] - CAP[0][axis])
            + weights[2][2] * (CAP[2][axis] - CAP[0][axis])
    });
    for axis in 0..3 {
        assert!(close(CORNER[axis], projected[axis], CAP[2][1].abs()));
    }
    // The original parent vertices still retain their exact correspondence.
    assert_eq!(weights[0], [1.0, 0.0, 0.0]);
    assert_eq!(weights[1], [0.0, 1.0, 0.0]);
}

#[test]
fn fallback_refuses_off_plane_corner() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    let mut gl = cap_output(layout);
    gl.vert_properties[2 * layout.np + 2] += 1.0e-11;
    let err = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap_err();
    assert_eq!(err.code, "edit_construct_relation");
    assert!(err.message.contains("does not lie"), "{}", err.message);
}

#[test]
fn fallback_refuses_point_beyond_parent_triangle() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    let mut gl = cap_output(layout);
    let past_end = 1.0 + 1.0e-5;
    for axis in 0..3 {
        gl.vert_properties[2 * layout.np + axis] =
            CAP[0][axis] + past_end * (CAP[2][axis] - CAP[0][axis]);
    }
    let err = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap_err();
    assert_eq!(err.code, "edit_construct_relation");
    assert!(err.message.contains("does not lie"), "{}", err.message);
}

#[test]
fn fallback_independently_checks_each_authored_property() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    for (name, offset) in [
        ("normal", layout.normal.unwrap()),
        ("UV", layout.uv.unwrap()),
        ("colour", layout.colour.unwrap()),
    ] {
        let mut gl = cap_output(layout);
        gl.vert_properties[2 * layout.np + offset] += 0.01;
        let err = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap_err();
        assert_eq!(err.code, "edit_construct_relation", "{name}");
        assert!(err.message.contains(name), "{name}: {}", err.message);
    }
}

#[test]
fn backend_interpolated_uv_still_refuses_when_it_disagrees_with_geometry() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    let mut gl = cap_output(layout);
    // The exact backend uses its own erroneous barycentrics for UV as well.
    // Recovering XYZ must not silently relabel those authored properties.
    gl.vert_properties[2 * layout.np + layout.uv.unwrap() + 1] = BACKEND_WEIGHTS[2];
    let err = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap_err();
    assert_eq!(err.code, "edit_construct_relation");
    assert!(err.message.contains("UV"), "{}", err.message);
}

#[test]
fn geometric_recovery_does_not_rescue_malformed_backend_weights() {
    let source = cap_source();
    let layout = Layout::for_source(&source);
    for invalid in [[0.5, 0.5, 0.5], [-1.0e-4, 1.0001, 0.0]] {
        let mut gl = cap_output(layout);
        gl.vert_properties[2 * layout.np + 3..2 * layout.np + 6].copy_from_slice(&invalid);
        let err = relation_weights(&gl, 0, 0, &source, layout, "source").unwrap_err();
        assert_eq!(err.code, "edit_construct_relation");
        assert!(
            err.message.contains("invalid parent barycentrics"),
            "{}",
            err.message
        );
    }
}
