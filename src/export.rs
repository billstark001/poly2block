//! All formats share one block assignment. Samples are sorted in Y,Z,X order.
use crate::{palette::Palette, voxel::Sample};
use anyhow::{Result, bail, ensure};
use flate2::{Compression, write::GzEncoder};
use glam::IVec3;
use std::{collections::BTreeMap, io::Write};
use valence_nbt::{Compound, Value, compound};

pub struct Model<'a> {
    pub points: &'a [Sample],
    pub palette: &'a Palette,
    pub min: IVec3,
    pub size: IVec3,
    ids: Vec<u16>,
    used: Vec<usize>,
}

impl<'a> Model<'a> {
    pub fn new(points: &'a [Sample], palette: &'a Palette) -> Result<Self> {
        ensure!(!points.is_empty(), "empty output");
        let mut lo = points[0].pos;
        let mut hi = lo;
        let mut used = vec![];
        let mut remap = BTreeMap::new();
        let mut ids = Vec::with_capacity(points.len());
        for p in points {
            lo = lo.min(p.pos);
            hi = hi.max(p.pos);
            let b = palette.nearest(p);
            ids.push(*remap.entry(b).or_insert_with(|| {
                used.push(b);
                used.len() as u16
            }));
        }
        Ok(Self {
            points,
            palette,
            min: lo,
            size: hi - lo + IVec3::ONE,
            ids,
            used,
        })
    }

    pub fn write(&self, format: &str, w: impl Write, version: i32) -> Result<()> {
        match format {
            "schem" => self.schematic(w, version),
            "p2b" => self.sparse(w),
            "vox" => self.vox(w),
            _ => bail!("output must end in .schem, .p2b or .vox"),
        }
    }

    fn sparse(&self, mut w: impl Write) -> Result<()> {
        let blocks: Vec<_> = self.used.iter().map(|&i| &self.palette.blocks[i]).collect();
        serde_json::to_writer(
            &mut w,
            &serde_json::json!({"format":"p2b/1","blocks":blocks,"count":self.ids.len(),"min":self.min.to_array(),"size":self.size.to_array()}),
        )?;
        w.write_all(b"\n")?;
        for (s, &id) in self.points.iter().zip(&self.ids) {
            for i in s.pos.to_array() {
                w.write_all(&i.to_le_bytes())?;
            }
            w.write_all(&s.rgb)?;
            w.write_all(&[(s.normal.y.abs() * 255.) as u8])?;
            w.write_all(&id.to_le_bytes())?;
        }
        Ok(())
    }

    fn schematic(&self, w: impl Write, version: i32) -> Result<()> {
        let [x, y, z] = self.size.to_array();
        ensure!(
            self.size.max_element() <= 32767,
            "Sponge dimensions exceed 32767"
        );
        let volume = i64::from(x) * i64::from(y) * i64::from(z);
        ensure!(
            volume <= 512 * 1024 * 1024,
            "schematic exceeds 512 Mi cells; use .p2b or reduce scale"
        );
        let mut names = Compound::new();
        names.insert("minecraft:air", 0);
        for (i, &b) in self.used.iter().enumerate() {
            let name = &self.palette.blocks[b].name;
            let id = if name.contains(':') {
                name.clone()
            } else {
                format!("minecraft:{name}")
            };
            ensure!(
                names.insert(id, i as i32 + 1).is_none(),
                "duplicate block state {name}"
            );
        }
        let mut data = Vec::<i8>::with_capacity(volume as usize);
        let mut cursor = 0;
        for (s, &id) in self.points.iter().zip(&self.ids) {
            let p = s.pos - self.min;
            let index = ((p.y * z + p.z) * x + p.x) as usize;
            ensure!(
                index >= cursor,
                "points must be distinct and sorted by Y,Z,X"
            );
            data.resize(data.len() + index - cursor, 0);
            let mut v = id;
            while v >= 128 {
                data.push((v | 128) as i8);
                v >>= 7;
            }
            data.push(v as i8);
            cursor = index + 1;
        }
        data.resize(data.len() + volume as usize - cursor, 0);
        let root = compound! {
            "Version"=>2,"DataVersion"=>version,"Width"=>x as i16,"Height"=>y as i16,"Length"=>z as i16,
            "Offset"=>Value::IntArray(self.min.to_array().to_vec()),"PaletteMax"=>names.len() as i32,
            "Palette"=>names,"BlockData"=>Value::ByteArray(data),
            "BlockEntities"=>valence_nbt::List::Compound(vec![]),
            "Entities"=>valence_nbt::List::Compound(vec![]),
        };
        let mut gz = GzEncoder::new(w, Compression::fast());
        valence_nbt::to_binary(&root, &mut gz, "Schematic")?;
        gz.finish()?;
        Ok(())
    }

    fn vox(&self, mut w: impl Write) -> Result<()> {
        ensure!(
            self.size.max_element() <= 256 && self.used.len() <= 255,
            "VOX requires at most 256 per axis and 255 colours"
        );
        let u32le = |x: usize| (x as u32).to_le_bytes();
        let n = self.ids.len();
        w.write_all(b"VOX \x96\0\0\0MAIN\0\0\0\0")?;
        w.write_all(&u32le(24 + 16 + 4 * n + 1036))?;
        w.write_all(b"SIZE\x0c\0\0\0\0\0\0\0")?;
        for t in [self.size.x, self.size.z, self.size.y] {
            w.write_all(&t.to_le_bytes())?;
        }
        w.write_all(b"XYZI")?;
        w.write_all(&u32le(4 + 4 * n))?;
        w.write_all(&[0; 4])?;
        w.write_all(&u32le(n))?;
        for (s, &id) in self.points.iter().zip(&self.ids) {
            let p = s.pos - self.min;
            w.write_all(&[
                p.x as u8,
                (self.size.z - 1 - p.z) as u8,
                p.y as u8,
                id as u8,
            ])?;
        }
        w.write_all(b"RGBA\0\x04\0\0\0\0\0\0")?;
        let mut rgba = [0; 1024];
        for (i, &b) in self.used.iter().enumerate() {
            rgba[i * 4..i * 4 + 3].copy_from_slice(&self.palette.blocks[b].rgb);
            rgba[i * 4 + 3] = 255;
        }
        w.write_all(&rgba)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use std::io::Read;
    #[test]
    fn round_trip() -> Result<()> {
        let palette = Palette::new(Default::default())?;
        let s = |x| Sample {
            pos: IVec3::new(x, 5, 2),
            rgb: [0, 0, 0],
            normal: Vec3::Y,
        };
        let pts = [s(-1), s(1)];
        let model = Model::new(&pts, &palette)?;
        let mut raw = vec![];
        model.write("schem", &mut raw, 5141)?;
        let mut nbt = vec![];
        flate2::read::GzDecoder::new(&raw[..]).read_to_end(&mut nbt)?;
        let (root, name): (Compound, String) = valence_nbt::from_binary(&mut nbt.as_slice())?;
        assert_eq!(name, "Schematic");
        assert_eq!(
            root.get("BlockData"),
            Some(&Value::ByteArray(vec![1, 0, 1]))
        );
        assert_eq!(root.get("Offset"), Some(&Value::IntArray(vec![-1, 5, 2])));
        let mut vox = vec![];
        model.write("vox", &mut vox, 5141)?;
        assert_eq!(
            u32::from_le_bytes(vox[16..20].try_into()?) as usize,
            vox.len() - 20
        );
        Ok(())
    }
}
