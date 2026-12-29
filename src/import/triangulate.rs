//! Triangulate a planar, simple polygon without replacing its UV/colour indices.
use anyhow::{Result, ensure};
use glam::{DVec3, Vec3};

pub(super) fn triangulate(positions: &[Vec3]) -> Result<Vec<[usize; 3]>> {
    ensure!(positions.len() >= 3, "face with fewer than three vertices");
    if positions.len() == 3 {
        return Ok(vec![[0, 1, 2]]);
    }

    // Project onto the plane of greatest area, even for vertical walls. Use
    // coordinates relative to the first corner for large georeferenced models.
    let origin = positions[0].as_dvec3();
    let relative = |p: Vec3| p.as_dvec3() - origin;
    let normal: DVec3 = positions
        .windows(2)
        .map(|p| relative(p[0]).cross(relative(p[1])))
        .sum();
    ensure!(normal.is_finite(), "non-finite polygon");
    if normal == DVec3::ZERO {
        return Ok(Vec::new());
    }
    let axis = normal.abs().max_position();
    let flat: Vec<_> = positions
        .iter()
        .flat_map(|&p| {
            let d = relative(p);
            [d[(axis + 1) % 3], d[(axis + 2) % 3]]
        })
        .collect();

    let indices = earcutr::earcut(&flat, &[], 2)?;
    Ok(indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            // earcut normalizes winding, so restore the original face orientation.
            if normal[axis] < 0. {
                [t[0], t[2], t[1]]
            } else {
                [t[0], t[1], t[2]]
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concave_vertical_face_preserves_winding() {
        let mut wall =
            [[0., 0.], [2., 0.], [2., 2.], [1., 1.], [0., 2.]].map(|[y, z]| Vec3::new(50., y, z));
        for direction in [1., -1.] {
            let faces = triangulate(&wall).unwrap();
            let mut area = 0.;
            for face in faces {
                let [a, b, c] = face.map(|i| wall[i]);
                let signed = (b - a).cross(c - a).x * 0.5;
                assert!(signed * direction > 0.);
                area += signed;
            }
            assert_eq!(area, 3. * direction);
            wall.reverse();
        }
    }
}
