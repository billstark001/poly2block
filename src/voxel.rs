//! Clip each triangle into grid cells. A fragment carries interpolated attributes,
//! so even a long thin face contributes only to cells it actually intersects.
use crate::{Material, Scene};
use anyhow::{Result, ensure};
use glam::{IVec3, Mat3, Vec2, Vec3, Vec4};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub pos: IVec3,
    pub rgb: [u8; 3],
    pub normal: Vec3,
}

pub fn linear(rgb: [u8; 3]) -> Vec3 {
    Vec3::from_array(rgb.map(|b| {
        let s = b as f32 / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }))
}

pub fn srgb(rgb: Vec3) -> [u8; 3] {
    rgb.to_array().map(|f| {
        let s = if f <= 0.0031308 {
            12.92 * f
        } else {
            1.055 * f.powf(1. / 2.4) - 0.055
        };
        (255. * s).round() as u8
    })
}

fn texel(mat: &Material, uv: Vec2) -> Vec4 {
    let Some(tex) = &mat.texture else {
        return mat.color;
    };
    let at = |u: f32, n: u32| {
        let t = if (0.0..=1.0).contains(&u) {
            u
        } else {
            u.rem_euclid(1.0)
        };
        ((t * n as f32) as u32).min(n - 1)
    };
    let [r, g, b, a] = tex
        .get_pixel(at(uv.x, tex.width()), at(uv.y, tex.height()))
        .0;
    mat.color * linear([r, g, b]).extend(a as f32 / 255.)
}

#[derive(Default, Clone, Copy)]
struct Vertex {
    p: Vec3,
    uv: Vec2,
    c: Vec4,
}
impl Vertex {
    fn cut(self, b: Self, axis: usize, bound: f32) -> Self {
        let t = (bound - self.p[axis]) / (b.p[axis] - self.p[axis]);
        let mut p = self.p.lerp(b.p, t);
        p[axis] = bound;
        Self {
            p,
            uv: self.uv.lerp(b.uv, t),
            c: self.c.lerp(b.c, t),
        }
    }
}

// A triangle clipped by six planes has at most nine corners.
#[derive(Default)]
struct Poly {
    v: [Vertex; 10],
    len: usize,
}
impl Poly {
    fn push(&mut self, v: Vertex) {
        self.v[self.len] = v;
        self.len += 1;
    }
    fn split(&self, axis: usize, bound: f32) -> (Self, Self) {
        let (mut left, mut right) = (Self::default(), Self::default());
        let mut a = self.v[self.len - 1];
        for &b in &self.v[..self.len] {
            if (a.p[axis] < bound && b.p[axis] > bound) || (a.p[axis] > bound && b.p[axis] < bound)
            {
                let v = a.cut(b, axis, bound);
                left.push(v);
                right.push(v);
            }
            if b.p[axis] <= bound {
                left.push(b);
            }
            if b.p[axis] >= bound {
                right.push(b);
            }
            a = b;
        }
        (left, right)
    }
}

#[derive(Default)]
struct Accum {
    sum: Vec3,
    weight: f32,
    normal: Vec3,
}

fn slice(
    mut poly: Poly,
    axis: usize,
    mut pos: IVec3,
    mat: &Material,
    out: &mut HashMap<IVec3, Accum>,
) {
    if poly.len < 3 {
        return;
    }
    if axis == 3 {
        let a = poly.v[0];
        for e in poly.v[1..poly.len].windows(2) {
            let (b, c) = (e[0], e[1]);
            let n = (b.p - a.p).cross(c.p - a.p);
            let area = n.length();
            if area <= 1e-12 {
                continue;
            }
            let color = texel(mat, (a.uv + b.uv + c.uv) / 3.) * ((a.c + b.c + c.c) / 3.);
            if color.w < 0.5 {
                continue;
            }
            let entry = out.entry(pos).or_default();
            entry.sum += color.truncate() * area;
            entry.weight += area;
            entry.normal += n;
        }
        return;
    }
    let mut lo = i32::MAX;
    let mut hi = i32::MIN;
    for v in &poly.v[..poly.len] {
        let t = v.p[axis].floor() as i32;
        lo = lo.min(t);
        hi = hi.max(t);
    }
    for i in lo..hi {
        let (chunk, rest) = poly.split(axis, (i + 1) as f32);
        pos[axis] = i;
        slice(chunk, axis + 1, pos, mat, out);
        if rest.len < 3 {
            return;
        }
        poly = rest;
    }
    pos[axis] = hi;
    slice(poly, axis + 1, pos, mat, out);
}

pub fn sample(scene: &Scene, scale: f32, yaw: f32, offset: Vec3) -> Result<Vec<Sample>> {
    ensure!(
        scale.is_finite() && scale > 0. && yaw.is_finite() && offset.is_finite(),
        "invalid transform"
    );
    let mut rotation = Mat3::from_rotation_y(yaw.to_radians());
    if yaw % 90. == 0. {
        rotation = Mat3::from_cols_array(&rotation.to_cols_array().map(f32::round));
    }
    let mut out = HashMap::new();
    for t in &scene.triangles {
        let mut face = Poly::default();
        let mat = scene
            .materials
            .get(t.material)
            .ok_or_else(|| anyhow::anyhow!("invalid material {}", t.material))?;
        for i in 0..3 {
            let p = (rotation * t.positions[i]) * scale + offset;
            ensure!(
                p.is_finite()
                    && p.abs().max_element() < 8_000_000.
                    && t.uv[i].is_finite()
                    && t.colors[i].is_finite(),
                "non-finite or out-of-range mesh"
            );
            face.push(Vertex {
                p,
                uv: t.uv[i],
                c: t.colors[i],
            });
        }
        let [a, b, c] = [face.v[0].p, face.v[1].p, face.v[2].p];
        let n = (b - a).cross(c - a);
        if n.length_squared() < 1e-22 {
            continue;
        }
        ensure!(
            n.abs().max_element() <= 100_000_000.,
            "face too large, reduce scale"
        );
        slice(face, 0, IVec3::ZERO, mat, &mut out);
    }
    ensure!(!out.is_empty(), "no opaque non-degenerate surface");
    let mut points: Vec<_> = out
        .into_iter()
        .map(|(pos, a)| Sample {
            pos,
            rgb: srgb(a.sum / a.weight),
            normal: a.normal.normalize_or_zero(),
        })
        .collect();
    points.sort_unstable_by_key(|s| (s.pos.y, s.pos.z, s.pos.x));
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Triangle;
    fn plane() -> Scene {
        Scene {
            materials: vec![Material {
                name: "blue".into(),
                color: Vec4::new(0., 0., 1., 1.),
                texture: None,
            }],
            triangles: vec![Triangle {
                positions: [Vec3::ZERO, Vec3::X * 3., Vec3::Z * 3.],
                uv: [Vec2::ZERO; 3],
                colors: [Vec4::ONE; 3],
                material: 0,
            }],
        }
    }
    #[test]
    fn exact_boundaries() {
        let p = sample(&plane(), 1., 0., -Vec3::ONE).unwrap();
        assert_eq!(p.len(), 6);
        assert!(
            p.iter()
                .all(|s| s.pos.y == -1 && s.rgb == [0, 0, 255] && s.pos.x + s.pos.z <= 0)
        );
        assert_eq!(sample(&plane(), 1., 90., Vec3::ZERO).unwrap().len(), 6);
    }
    #[test]
    fn alpha_and_uv() {
        let mut s = plane();
        s.materials[0].color = Vec4::ONE;
        s.materials[0].texture =
            Some(image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 0, 42, 95, 200, 255]).unwrap());
        assert!(sample(&s, 1., 0., Vec3::ZERO).is_err());
        s.triangles[0].uv = [Vec2::ONE; 3];
        assert_eq!(
            sample(&s, 1., 0., Vec3::ZERO).unwrap()[0].rgb,
            [42, 95, 200]
        );
    }
}
