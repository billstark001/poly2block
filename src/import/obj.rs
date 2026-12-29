//! Wavefront OBJ with MTL diffuse colour, texture transforms and vertex colours.
use super::triangulate;
use crate::{Material, Scene, Triangle};
use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3, Vec4};
use std::{cell::RefCell, fs::File, io::BufReader, path::Path};

pub fn load(path: &Path) -> Result<Scene> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = BufReader::new(File::open(path).with_context(|| path.display().to_string())?);
    let options = tobj::LoadOptions {
        single_index: true,
        ignore_points: true,
        ignore_lines: true,
        ..Default::default()
    };
    // Each map_Kd is relative to its own MTL. tobj combines the libraries.
    let sources = RefCell::new(Vec::new());
    let missing = RefCell::new(None);
    let (models, materials) = tobj::load_obj_buf(&mut file, &options, |name| {
        let mtl = dir.join(name);
        let result = tobj::load_mtl(&mtl);
        match &result {
            Ok((entries, _)) => {
                let base = mtl.parent().unwrap_or(dir).to_owned();
                sources
                    .borrow_mut()
                    .extend(std::iter::repeat_n(base, entries.len()));
            }
            Err(err) => *missing.borrow_mut() = Some((mtl, *err)),
        }
        result
    })
    .with_context(|| format!("reading OBJ {}", path.display()))?;
    if let Some((mtl, err)) = missing.into_inner() {
        return Err(err).with_context(|| format!("reading MTL {}", mtl.display()));
    }
    let mut scene = Scene::default();
    let mut maps = Vec::new();
    for (mtl, base) in materials?.into_iter().zip(sources.into_inner()) {
        let opacity = if let Some(d) = mtl.dissolve {
            d
        } else if let Some(tr) = mtl.unknown_param.get("Tr") {
            1. - tr.parse::<f32>().context("invalid MTL Tr")?
        } else {
            1.
        };
        let mut map = TextureTransform::default();
        let texture = if let Some(text) = mtl.diffuse_texture {
            let file = base.join(map.parse(&text)?.replace('\\', "/"));
            Some(
                image::open(&file)
                    .with_context(|| format!("reading map_Kd {}", file.display()))?
                    .into_rgba8(),
            )
        } else {
            None
        };
        maps.push(map);
        scene.materials.push(Material {
            name: mtl.name,
            color: Vec3::from(mtl.diffuse.unwrap_or([1.; 3])).extend(opacity),
            texture,
        });
    }
    let default = scene.materials.len();
    maps.push(TextureTransform::default());
    scene.materials.push(Material {
        name: "default".into(),
        color: Vec4::ONE,
        texture: None,
    });
    for model in models {
        let mesh = model.mesh;
        if mesh.indices.is_empty() {
            continue;
        }
        let material = mesh.material_id.unwrap_or(default);
        let map = &maps[material];
        let count = mesh.positions.len() / 3;
        ensure!(
            mesh.texcoords.len() == 2 * count
                || (mesh.texcoords.is_empty() && scene.materials[material].texture.is_none()),
            "missing or incomplete texture coordinates in OBJ group {}",
            model.name
        );
        let position = |i: usize| Vec3::from_slice(&mesh.positions[3 * i..]);
        let uv = |i: usize| {
            if mesh.texcoords.is_empty() {
                return Vec2::ZERO;
            }
            let t = Vec2::from_slice(&mesh.texcoords[2 * i..]) * map.scale + map.offset;
            Vec2::new(t.x, 1. - t.y)
        };
        let color = |i: usize| {
            if mesh.vertex_color.is_empty() {
                Vec4::ONE
            } else {
                Vec3::from_slice(&mesh.vertex_color[3 * i..]).extend(1.)
            }
        };
        let mut emit = |ids: [usize; 3]| {
            scene.triangles.push(Triangle {
                positions: ids.map(position),
                uv: ids.map(uv),
                colors: ids.map(color),
                material,
            })
        };
        if mesh.face_arities.is_empty() {
            for face in mesh.indices.as_chunks::<3>().0 {
                emit(face.map(|i| i as usize));
            }
        } else {
            let mut start = 0;
            for arity in mesh.face_arities {
                let face = &mesh.indices[start..start + arity as usize];
                start += face.len();
                let points: Vec<_> = face.iter().map(|&index| position(index as usize)).collect();
                for corners in triangulate(&points)? {
                    emit(corners.map(|i| face[i] as usize));
                }
            }
        }
    }
    ensure!(!scene.triangles.is_empty(), "no faces in OBJ");
    Ok(scene)
}

struct TextureTransform {
    scale: Vec2,
    offset: Vec2,
}
impl Default for TextureTransform {
    fn default() -> Self {
        Self {
            scale: Vec2::ONE,
            offset: Vec2::ZERO,
        }
    }
}
impl TextureTransform {
    fn parse<'a>(&mut self, mut text: &'a str) -> Result<&'a str> {
        // Keep spaces in texture paths. Scale and offset may include an unused
        // third component. The shared sampler uses repeat addressing.
        while text.starts_with('-') {
            let (option, rest) = text
                .split_once(char::is_whitespace)
                .context("invalid map_Kd option")?;
            text = rest.trim_start();
            match option {
                "-s" | "-o" => {
                    let values = if option == "-s" {
                        &mut self.scale
                    } else {
                        &mut self.offset
                    };
                    for i in 0..3 {
                        let Some((value, rest)) = text.split_once(char::is_whitespace) else {
                            break;
                        };
                        let Ok(n) = value.parse::<f32>() else { break };
                        if i < 2 {
                            values[i] = n;
                        }
                        text = rest.trim_start();
                    }
                }
                "-clamp" | "-blendu" | "-blendv" | "-imfchan" | "-texres" | "-colorspace" => {
                    text = text
                        .split_once(char::is_whitespace)
                        .context("missing map_Kd filename")?
                        .1
                        .trim_start();
                }
                _ => anyhow::bail!("unsupported map_Kd option {option}"),
            }
        }
        ensure!(!text.is_empty(), "missing map_Kd filename");
        Ok(text.trim_matches('"'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn nested_mtl_uv_vertex_colors_and_relative_indices() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join("mats"))?;
        let pixel = image::Rgba([35, 82, 159, 255]);
        image::RgbaImage::from_pixel(1, 1, pixel).save(root.join("mats/sky blue.png"))?;
        fs::write(
            root.join("mats/palette.mtl"),
            "newmtl blue\nKd 0.5 1 1\nd 0.8\nmap_Kd -s 2 2 1 -o 0.25 0 0 sky blue.png\nnewmtl red\nKd 1 0 0\n",
        )?;
        let path = root.join("test.obj");
        fs::write(
            &path,
            "mtllib mats/palette.mtl
v 0 0 0 1 0 0
v 1 0 0 0 1 0
v 1 1 0 0 0 1
v 0 1 0 1 1 1
vt 0 0.25
vt 0.5 0.25
vt 0.5 0.5
vt 0 0.5
usemtl blue
f -4/1 -3/2 -2/3 -1/4
usemtl red
f 1 2 3
",
        )?;
        let scene = load(&path)?;
        assert_eq!(scene.triangles.len(), 3);
        let mat = &scene.materials[scene.triangles[0].material];
        assert_eq!(mat.color, Vec4::new(0.5, 1., 1., 0.8));
        assert_eq!(mat.texture.as_ref().unwrap()[(0, 0)], pixel);
        let (t, i) = scene.triangles[..2]
            .iter()
            .find_map(|t| {
                t.positions
                    .iter()
                    .position(|&p| p == Vec3::ZERO)
                    .map(|i| (t, i))
            })
            .unwrap();
        assert_eq!(t.uv[i], Vec2::new(0.25, 0.5));
        assert_eq!(t.colors[i], Vec4::new(1., 0., 0., 1.));
        assert_eq!(scene.materials[scene.triangles[2].material].name, "red");
        Ok(())
    }

    #[test]
    fn missing_mtl_is_reported() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("test.obj");
        fs::write(
            &path,
            "mtllib absent.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )?;
        assert!(
            load(&path)
                .err()
                .unwrap()
                .to_string()
                .contains("absent.mtl")
        );
        Ok(())
    }
}
