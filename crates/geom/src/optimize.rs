//! Reordering for the GPU: triangle order for the post-transform vertex
//! cache, and vertex order for memory locality.

use renew_mesh::MeshData;

use crate::ops::{indices_valid, per_run, rebuilt};

/// Simulated cache length the triangle ordering is tuned for.
const CACHE: usize = 32;

/// How much a vertex is worth adding next: recently used vertices score
/// high (they are still in the cache), and vertices with few triangles
/// left score a bonus so stragglers are finished off rather than left
/// stranded.
fn vertex_score(cache_position: Option<usize>, remaining: u32) -> f32 {
    if remaining == 0 {
        return -1.0;
    }
    let cache = match cache_position {
        None => 0.0,
        // The three vertices of the triangle just emitted score a fixed
        // amount, below the next few, so strips do not double back.
        Some(position) if position < 3 => 0.75,
        Some(position) => {
            let scale = 1.0 / (CACHE - 3) as f32;
            (1.0 - (position - 3) as f32 * scale).max(0.0).powf(1.5)
        }
    };
    cache + 2.0 / (remaining as f32).sqrt()
}

/// Orders one run's triangles greedily by the linear-speed vertex cache
/// heuristic: always emit the triangle whose vertices score highest.
fn order_run(indices: &[u32], vertex_count: usize, out: &mut Vec<u32>) {
    let tri_count = indices.len() / 3;
    if tri_count == 0 {
        return;
    }
    // Whole triangles only: a run may hand over a ragged tail.
    let indices = &indices[..tri_count * 3];
    // Triangles around each vertex, as one flat list.
    let mut start = vec![0_u32; vertex_count + 1];
    for &i in indices {
        start[i as usize + 1] += 1;
    }
    for v in 0..vertex_count {
        start[v + 1] += start[v];
    }
    let mut fill = start.clone();
    let mut around = vec![0_u32; indices.len()];
    for (corner, &i) in indices.iter().enumerate() {
        around[fill[i as usize] as usize] = (corner / 3) as u32;
        fill[i as usize] += 1;
    }
    let mut remaining: Vec<u32> = (0..vertex_count).map(|v| start[v + 1] - start[v]).collect();
    let mut score: Vec<f32> = remaining.iter().map(|&r| vertex_score(None, r)).collect();
    let mut tri_score: Vec<f32> = (0..tri_count)
        .map(|t| (0..3).map(|k| score[indices[t * 3 + k] as usize]).sum())
        .collect();
    let mut done = vec![false; tri_count];
    let mut cache: Vec<u32> = Vec::with_capacity(CACHE + 3);
    let mut scan = 0;
    let mut best: Option<usize> = None;
    for _ in 0..tri_count {
        let pick = match best {
            Some(t) if !done[t] => t,
            _ => {
                // Nothing promising near the cache: start again from the
                // first triangle not yet used. (`scan` only moves forward,
                // so all these restarts together cost one pass.)
                while scan + 1 < tri_count && done[scan] {
                    scan += 1;
                }
                scan
            }
        };
        done[pick] = true;
        let tri = [
            indices[pick * 3],
            indices[pick * 3 + 1],
            indices[pick * 3 + 2],
        ];
        out.extend_from_slice(&tri);
        for &v in &tri {
            remaining[v as usize] = remaining[v as usize].saturating_sub(1);
            if let Some(at) = cache.iter().position(|&c| c == v) {
                cache.remove(at);
            }
        }
        for &v in tri.iter().rev() {
            cache.insert(0, v);
        }
        // Rescore everything in the (over-long) cache, then trim it.
        best = None;
        let mut best_score = f32::MIN;
        for (position, &v) in cache.iter().enumerate() {
            let in_cache = if position < CACHE {
                Some(position)
            } else {
                None
            };
            let new = vertex_score(in_cache, remaining[v as usize]);
            let delta = new - score[v as usize];
            score[v as usize] = new;
            for &t in &around[start[v as usize] as usize..start[v as usize + 1] as usize] {
                let t = t as usize;
                if done[t] {
                    continue;
                }
                tri_score[t] += delta;
                if tri_score[t] > best_score {
                    best_score = tri_score[t];
                    best = Some(t);
                }
            }
        }
        cache.truncate(CACHE);
    }
}

/// Reorders triangles (within each material run) so consecutive ones
/// reuse recently shaded vertices. The surface is unchanged.
pub fn optimize_vertex_cache(mesh: &mut MeshData) {
    if !indices_valid(mesh) {
        return;
    }
    let vertex_count = mesh.positions.len();
    let (indices, runs) = per_run(mesh, |run, out| order_run(run, vertex_count, out));
    mesh.indices = indices;
    mesh.submeshes = runs;
}

/// Reorders vertices into the order the index list first uses them and
/// drops vertices no triangle uses. Run after
/// [`optimize_vertex_cache`].
pub fn optimize_vertex_fetch(mesh: &mut MeshData) {
    if !indices_valid(mesh) {
        return;
    }
    let mut remap = vec![u32::MAX; mesh.positions.len()];
    let mut order = Vec::with_capacity(mesh.positions.len());
    let indices: Vec<u32> = mesh
        .indices
        .iter()
        .map(|&i| {
            if remap[i as usize] == u32::MAX {
                remap[i as usize] = order.len() as u32;
                order.push(i);
            }
            remap[i as usize]
        })
        .collect();
    *mesh = rebuilt(mesh, &order, indices, mesh.submeshes.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;

    /// Average cache misses per triangle for a FIFO cache of 16.
    fn acmr(indices: &[u32]) -> f32 {
        let mut cache: Vec<u32> = Vec::new();
        let mut misses = 0;
        for &i in indices {
            if !cache.contains(&i) {
                misses += 1;
                cache.push(i);
                if cache.len() > 16 {
                    cache.remove(0);
                }
            }
        }
        misses as f32 / (indices.len() / 3) as f32
    }

    #[test]
    fn cache_ordering_keeps_the_triangles_and_lowers_the_miss_rate() {
        let mut mesh = primitives::uv_sphere(1.0, 48, 24);
        // Scramble: a deterministic shuffle of the triangle order.
        let tri_count = mesh.triangle_count();
        let mut scrambled = Vec::with_capacity(mesh.indices.len());
        for k in 0..tri_count {
            let t = (k * 7919) % tri_count;
            scrambled.extend_from_slice(&mesh.indices[t * 3..t * 3 + 3]);
        }
        mesh.indices = scrambled;
        let before = acmr(&mesh.indices);
        let mut sorted_before: Vec<[u32; 3]> = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        optimize_vertex_cache(&mut mesh);
        let mut sorted_after: Vec<[u32; 3]> = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        sorted_before.sort_unstable();
        sorted_after.sort_unstable();
        assert_eq!(sorted_before, sorted_after, "same triangles, new order");
        let after = acmr(&mesh.indices);
        assert!(
            after < 1.0 && after < before * 0.5,
            "ACMR {before} -> {after}"
        );
        optimize_vertex_fetch(&mut mesh);
        assert_eq!(mesh.validate(), Ok(()));
        assert_eq!(mesh.indices[0], 0);
    }
}
