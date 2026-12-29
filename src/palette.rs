//! Block colours are stored as sRGB. Average textures in linear light, then
//! compare in OKLab. The spatial constraints refer to transformed voxel indices.
use crate::voxel::{Sample, linear, srgb};
use anyhow::{Context, Result, ensure};
use glam::{IVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

pub type Colors = BTreeMap<String, [u8; 3]>;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rules {
    pub colors: Colors,
    pub allow: Option<Vec<String>>,
    pub regions: Vec<Region>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Region {
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub allow: Vec<String>,
}

#[derive(Serialize)]
pub struct Block {
    pub name: String,
    pub rgb: [u8; 3],
    #[serde(skip)]
    lab: Vec3,
}

pub fn vanilla() -> Colors {
    serde_json::from_str(include_str!("vanilla.json")).expect("embedded palette")
}

fn lab(rgb: [u8; 3]) -> Vec3 {
    let c = linear(rgb);
    let dot = |v: [f32; 3]| c.dot(Vec3::from(v)).cbrt();
    let l = dot([0.41222146, 0.53633255, 0.051445995]);
    let m = dot([0.2119035, 0.6806995, 0.10739696]);
    let s = dot([0.08830246, 0.28171885, 0.6299787]);
    Vec3::new(
        0.21045426 * l + 0.7936178 * m - 0.004072047 * s,
        1.9779985 * l - 2.4285922 * m + 0.4505937 * s,
        0.025904037 * l + 0.78277177 * m - 0.80867577 * s,
    )
}

pub struct Palette {
    pub blocks: Vec<Block>,
    default: Vec<usize>,
    regions: Vec<(IVec3, IVec3, Vec<usize>)>,
}

impl Palette {
    pub fn new(rules: Rules) -> Result<Self> {
        let mut map = vanilla();
        map.extend(rules.colors);
        let blocks: Vec<_> = map
            .into_iter()
            .map(|(name, rgb)| Block {
                name,
                rgb,
                lab: lab(rgb),
            })
            .collect();
        ensure!(blocks.len() < u16::MAX as usize, "palette too large");
        for b in &blocks {
            ensure!(
                !b.name.is_empty()
                    && b.name.len() < 32768
                    && b.name.is_ascii()
                    && !b.name.chars().any(|c| c.is_whitespace() || c.is_control())
                    && !matches!(b.name.as_str(), "air" | "minecraft:air"),
                "invalid block name: {}",
                b.name
            );
        }
        let resolve = |names: Vec<String>| -> Result<Vec<usize>> {
            ensure!(!names.is_empty(), "empty block allow-list");
            names
                .iter()
                .map(|name| {
                    blocks
                        .iter()
                        .position(|b| b.name == *name)
                        .with_context(|| format!("unknown block {name}"))
                })
                .collect()
        };
        let default = if let Some(names) = rules.allow {
            resolve(names)?
        } else {
            (0..blocks.len()).collect()
        };
        let mut regions = vec![];
        for r in rules.regions {
            let (lo, hi) = (IVec3::from(r.min), IVec3::from(r.max));
            ensure!(lo.cmple(hi).all(), "invalid region bounds");
            regions.push((lo, hi, resolve(r.allow)?));
        }
        Ok(Self {
            blocks,
            default,
            regions,
        })
    }
    pub fn nearest(&self, s: &Sample) -> usize {
        let candidates = self
            .regions
            .iter()
            .rev()
            .find(|(lo, hi, _)| lo.cmple(s.pos).all() && hi.cmpge(s.pos).all())
            .map_or(&self.default, |r| &r.2);
        let target = lab(s.rgb);
        let mut d = f32::INFINITY;
        let mut best = candidates[0];
        for &idx in candidates {
            let dist = self.blocks[idx].lab.distance_squared(target);
            if dist < d {
                best = idx;
                d = dist;
            }
        }
        best
    }
}

/// Read only matching PNG entries. For a partial pack, keep the built-in
/// colours for blocks without a replacement texture.
pub fn from_pack(path: &Path) -> Result<Colors> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut colors = vanilla();
    let mut matched = 0;
    for (name, rgb) in &mut colors {
        let tex = match name.as_str() {
            "snow_block" => "snow",
            "quartz_block" => "quartz_block_side",
            "smooth_quartz" => "quartz_block_bottom",
            "smooth_sandstone" => "sandstone_top",
            "smooth_red_sandstone" => "red_sandstone_top",
            v => v.strip_prefix("waxed_").unwrap_or(v),
        };
        let key = format!("assets/minecraft/textures/block/{tex}.png");
        let Some(i) = zip.index_for_name(&key) else {
            continue;
        };
        let mut file = zip.by_index(i)?;
        ensure!(file.size() < 16 * 1024 * 1024, "texture too large: {key}");
        let mut data = vec![];
        file.read_to_end(&mut data)?;
        let image = image::load_from_memory(&data)?.into_rgba8();
        let (mut sum, mut weight) = (glam::DVec3::ZERO, 0f64);
        for p in image.pixels() {
            let [r, g, b, a] = p.0;
            sum += linear([r, g, b]).as_dvec3() * a as f64;
            weight += a as f64;
        }
        if weight > 0. {
            *rgb = srgb((sum / weight).as_vec3());
            matched += 1;
        }
    }
    ensure!(
        matched > 0,
        "archive contains no matching Minecraft block textures"
    );
    Ok(colors)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn region_overrides_are_inclusive_and_ordered() {
        let p = Palette::new(
            serde_json::from_str(
                r#"{"allow":["stone"],"regions":[
         {"min":[0,0,0],"max":[2,2,2],"allow":["bricks"]},
         {"min":[2,2,2],"max":[3,3,3],"allow":["gold_block"]}]}"#,
            )
            .unwrap(),
        )
        .unwrap();
        let name = |i| {
            &p.blocks[p.nearest(&Sample {
                pos: IVec3::splat(i),
                normal: Vec3::Y,
                rgb: [255; 3],
            })]
            .name
        };
        assert_eq!(name(-1), "stone");
        assert_eq!(name(1), "bricks");
        assert_eq!(name(2), "gold_block");
        assert!(
            Palette::new(Rules {
                allow: Some(vec![]),
                ..Rules::default()
            })
            .is_err()
        );
    }
}
