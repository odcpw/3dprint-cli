//! Binary little-endian PLY view of deposited beads, colored by risk.

use crate::simulation::{AUX_CODE, SimFailure, SimView};
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

#[derive(Clone, Copy)]
struct Node {
    bead: usize,
    x: f64,
    y: f64,
}

fn selected(sim: &SimView) -> Vec<usize> {
    (0..sim.len())
        .filter(|&k| sim.in_region(k) && sim.cls[k] != AUX_CODE)
        .collect()
}

fn tubes(sim: &SimView, chosen: &[usize]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    for &k in chosen {
        if let Some(&previous) = current.last() {
            let gap = (sim.x0[k] - sim.x1[previous]).abs() + (sim.y0[k] - sim.y1[previous]).abs();
            if sim.chains[k] != sim.chains[previous] || k != previous + 1 || gap > 1e-4 {
                out.push(std::mem::take(&mut current));
            }
        }
        current.push(k);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn essential(sim: &SimView, nodes: &[Node]) -> Vec<Node> {
    if nodes.len() <= 2 {
        return nodes.to_vec();
    }
    let mut kept = vec![nodes[0]];
    for n in 1..nodes.len() - 1 {
        let current = nodes[n];
        let last = *kept.last().unwrap();
        let next = nodes[n + 1];
        let (ax, ay) = (current.x - last.x, current.y - last.y);
        let (bx, by) = (next.x - current.x, next.y - current.y);
        let turn = (ax * by - ay * bx).abs() > 0.0175 * ax.hypot(ay) * bx.hypot(by);
        let k = current.bead;
        let p = last.bead;
        let drop_k = sim.sag[k] + sim.droop[k];
        let drop_p = sim.sag[p] + sim.droop[p];
        if turn
            || sim.risk_colour(k) != sim.risk_colour(p)
            || (sim.width[k] - sim.width[p]).abs() > 0.01
            || (sim.height[k] - sim.height[p]).abs() > 0.01
            || (drop_k - drop_p).abs() > 0.005
            || sim.sag[k] > 0.005
        {
            kept.push(current);
        }
    }
    kept.push(*nodes.last().unwrap());
    kept
}

fn append_vertex(buffer: &mut Vec<u8>, xyz: [f64; 3], rgb: [u8; 3]) {
    for value in xyz {
        buffer.extend_from_slice(&(value as f32).to_le_bytes());
    }
    buffer.extend_from_slice(&rgb);
}

fn append_face(buffer: &mut Vec<u8>, indices: [i32; 3]) {
    buffer.push(3);
    for index in indices {
        buffer.extend_from_slice(&index.to_le_bytes());
    }
}

fn io_failure(error: io::Error) -> SimFailure {
    SimFailure::new("ply_write_failed", error.to_string(), 4)
}

/// Writes the optional `risk` PLY with support beads and eight-sided tubes.
pub fn write_ply(sim: &SimView, path: &Path) -> Result<Value, SimFailure> {
    let chosen = selected(sim);
    let tubes = tubes(sim, &chosen);
    let sides = 8;
    let rings: Vec<_> = (0..sides)
        .map(|q| {
            let angle = 2.0 * PI * q as f64 / sides as f64;
            (angle.cos(), angle.sin())
        })
        .collect();
    let (mut vertices, mut faces) = (Vec::new(), Vec::new());
    let (mut count_v, mut count_f) = (0_usize, 0_usize);
    for tube in &tubes {
        let mut nodes = vec![Node {
            bead: tube[0],
            x: sim.x0[tube[0]],
            y: sim.y0[tube[0]],
        }];
        nodes.extend(tube.iter().map(|&k| Node {
            bead: k,
            x: sim.x1[k],
            y: sim.y1[k],
        }));
        let nodes = essential(sim, &nodes);
        let base = count_v;
        for (n, node) in nodes.iter().enumerate() {
            let previous = nodes.get(n.wrapping_sub(1)).unwrap_or(node);
            let following = nodes.get(n + 1).unwrap_or(node);
            let (tx, ty) = (following.x - previous.x, following.y - previous.y);
            let norm = tx.hypot(ty);
            let (sx, sy) = if norm > 1e-9 {
                (-ty / norm, tx / norm)
            } else {
                (1.0, 0.0)
            };
            let k = node.bead;
            let (width, thickness) = (sim.width[k], sim.height[k]);
            let mut drop = sim.sag[k] + sim.droop[k];
            if n > 0 && n + 1 < nodes.len() {
                let next = nodes[n + 1].bead;
                drop = (drop + sim.sag[next] + sim.droop[next]) / 2.0;
            }
            let centre_z = sim.z[k] - thickness / 2.0 - drop;
            let rgb = sim.risk_colour(k);
            for &(cosine, sine) in &rings {
                append_vertex(
                    &mut vertices,
                    [
                        node.x + sx * cosine * width / 2.0,
                        node.y + sy * cosine * width / 2.0,
                        centre_z + sine * thickness / 2.0,
                    ],
                    rgb,
                );
            }
            count_v += sides;
        }
        for n in 0..nodes.len() - 1 {
            let (a0, a1) = (base + n * sides, base + (n + 1) * sides);
            for q in 0..sides {
                let q1 = (q + 1) % sides;
                append_face(
                    &mut faces,
                    [(a0 + q) as i32, (a0 + q1) as i32, (a1 + q1) as i32],
                );
                append_face(
                    &mut faces,
                    [(a0 + q) as i32, (a1 + q1) as i32, (a1 + q) as i32],
                );
                count_f += 2;
            }
        }
        for (ring, flip) in [(base, false), (base + (nodes.len() - 1) * sides, true)] {
            for q in 1..sides - 1 {
                let triangle = if flip {
                    [ring as i32, (ring + q) as i32, (ring + q + 1) as i32]
                } else {
                    [ring as i32, (ring + q + 1) as i32, (ring + q) as i32]
                };
                append_face(&mut faces, triangle);
                count_f += 1;
            }
        }
    }
    let header = format!(
        "ply\nformat binary_little_endian 1.0\ncomment 3dp simulate as-printed beads, field risk\n\
         element vertex {count_v}\nproperty float x\nproperty float y\nproperty float z\n\
         property uchar red\nproperty uchar green\nproperty uchar blue\n\
         element face {count_f}\nproperty list uchar int vertex_indices\nend_header\n"
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                SimFailure::new("output_exists", error.to_string(), 5)
            } else {
                io_failure(error)
            }
        })?;
    file.write_all(header.as_bytes())
        .and_then(|_| file.write_all(&vertices))
        .and_then(|_| file.write_all(&faces))
        .map_err(io_failure)?;
    Ok(
        json!({"vertices":count_v,"faces":count_f,"tubes":tubes.len(),"elements":chosen.len(),"field":"risk"}),
    )
}
