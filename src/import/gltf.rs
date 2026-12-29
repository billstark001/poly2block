//! Static glTF and GLB scenes. Texture coordinates already use a top-left origin.
use std::path::Path;

use ::gltf::{
    Mesh, Node,
    buffer::Data,
    image::{Data as Pixels, Format},
    material::AlphaMode,
    mesh::Mode,
};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec2, Vec3, Vec4};
use image::{Rgba, RgbaImage};

use crate::{Material, Scene, Triangle};

pub fn load(path: &Path) -> Result<Scene> {
    let (document, buffers, images) =
        ::gltf::import(path).with_context(|| format!("reading glTF {}", path.display()))?;
    let mut scene = Scene::default();
    for material in document.materials() {
        let pbr = material.pbr_metallic_roughness();
        let opaque = ignores_alpha(&material);
        let mut color = Vec4::from_array(pbr.base_color_factor());
        if opaque {
            color.w = 1.;
        } else if material.alpha_mode() == AlphaMode::Mask {
            // Match the glTF mask threshold to the common sampler cutoff.
            color.w *= 0.5 / material.alpha_cutoff().unwrap_or(0.5);
        }
        let texture = pbr.base_color_texture().map(|info| {
            let pixels = &images[info.texture().source().index()];
            rgba(pixels, opaque)
        });
        scene.materials.push(Material {
            name: material.name().unwrap_or("material").to_owned(),
            color,
            texture,
        });
    }
    // Primitives may omit the material even in a document with other materials.
    scene.materials.push(Material {
        name: "default".into(),
        color: Vec4::ONE,
        texture: None,
    });
    let mut visiting = vec![false; document.nodes().len()];
    if let Some(active) = document
        .default_scene()
        .or_else(|| document.scenes().next())
    {
        for root in active.nodes() {
            visit(root, Mat4::IDENTITY, &mut visiting, &buffers, &mut scene, 0)?;
        }
    } else if visiting.is_empty() {
        for mesh in document.meshes() {
            append(mesh, Mat4::IDENTITY, &buffers, &mut scene)?;
        }
    } else {
        // Some mesh libraries omit the optional scenes array. Visit each root once.
        let mut roots = vec![true; visiting.len()];
        for node in document.nodes() {
            for child in node.children() {
                roots[child.index()] = false;
            }
        }
        for root in document.nodes().filter(|node| roots[node.index()]) {
            visit(root, Mat4::IDENTITY, &mut visiting, &buffers, &mut scene, 0)?;
        }
    }
    ensure!(!scene.triangles.is_empty(), "no triangles in glTF scene");
    Ok(scene)
}

fn ignores_alpha(mat: &::gltf::Material<'_>) -> bool {
    mat.alpha_mode() == AlphaMode::Opaque
        || (mat.alpha_mode() == AlphaMode::Mask && mat.alpha_cutoff() == Some(0.))
}

fn visit(
    node: Node<'_>,
    parent: Mat4,
    visiting: &mut [bool],
    buffers: &[Data],
    scene: &mut Scene,
    depth: usize,
) -> Result<()> {
    ensure!(depth < 256, "glTF hierarchy exceeds 256 levels");
    ensure!(!visiting[node.index()], "cycle in glTF hierarchy");
    visiting[node.index()] = true;
    let world = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
    if let Some(mesh) = node.mesh() {
        append(mesh, world, buffers, scene)?;
    }
    for child in node.children() {
        visit(child, world, visiting, buffers, scene, depth + 1)?;
    }
    visiting[node.index()] = false;
    Ok(())
}

fn append(mesh: Mesh<'_>, world: Mat4, buffers: &[Data], scene: &mut Scene) -> Result<()> {
    for primitive in mesh.primitives() {
        let mode = primitive.mode();
        if !matches!(
            mode,
            Mode::Triangles | Mode::TriangleStrip | Mode::TriangleFan
        ) {
            continue;
        }
        let material = primitive.material();
        let material_id = material.index().unwrap_or(scene.materials.len() - 1);
        let reader =
            primitive.reader(|buffer| buffers.get(buffer.index()).map(|data| data.0.as_slice()));
        let positions: Vec<_> = reader
            .read_positions()
            .context("missing or invalid glTF POSITION accessor")?
            .map(|p| world.transform_point3(Vec3::from(p)))
            .collect();
        let count = positions.len();
        let colors: Vec<_> = if let Some(colors) = reader.read_colors(0) {
            colors
                .into_rgba_f32()
                .map(|rgba| {
                    let mut color = Vec4::from_array(rgba);
                    if ignores_alpha(&material) {
                        color.w = 1.;
                    }
                    color
                })
                .collect()
        } else {
            vec![Vec4::ONE; count]
        };
        let info = material.pbr_metallic_roughness().base_color_texture();
        let transform = info.as_ref().and_then(|info| info.texture_transform());
        let set = transform
            .as_ref()
            .and_then(|t| t.tex_coord())
            .or_else(|| info.as_ref().map(|i| i.tex_coord()))
            .unwrap_or(0);
        let uv: Vec<_> = if let Some(coords) = reader.read_tex_coords(set) {
            coords
                .into_f32()
                .map(|xy| {
                    let v = Vec2::from(xy);
                    if let Some(t) = &transform {
                        Vec2::from(t.offset())
                            + Vec2::from_angle(t.rotation()).rotate(v * Vec2::from(t.scale()))
                    } else {
                        v
                    }
                })
                .collect()
        } else {
            ensure!(info.is_none(), "textured primitive missing TEXCOORD_{set}");
            vec![Vec2::ZERO; count]
        };
        ensure!(
            colors.len() == count && uv.len() == count,
            "glTF attribute count mismatch"
        );
        let indices: Vec<usize> = if let Some(indices) = reader.read_indices() {
            indices.into_u32().map(|i| i as usize).collect()
        } else {
            ensure!(primitive.indices().is_none(), "invalid glTF index accessor");
            (0..count).collect()
        };
        ensure!(
            indices.iter().all(|&i| i < count),
            "glTF index exceeds POSITION count"
        );
        let mut emit = |ids: [usize; 3]| {
            scene.triangles.push(Triangle {
                positions: ids.map(|i| positions[i]),
                colors: ids.map(|i| colors[i]),
                uv: ids.map(|i| uv[i]),
                material: material_id,
            });
        };
        match mode {
            Mode::Triangles => {
                ensure!(indices.len().is_multiple_of(3), "incomplete glTF triangle");
                for &face in indices.as_chunks::<3>().0 {
                    emit(face);
                }
            }
            Mode::TriangleStrip => {
                for (i, face) in indices.windows(3).enumerate() {
                    emit([face[i % 2], face[1 - i % 2], face[2]]);
                }
            }
            Mode::TriangleFan => {
                for i in 2..indices.len() {
                    emit([indices[0], indices[i - 1], indices[i]]);
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(())
}

// gltf-rs returns native-endian bytes. Keep RGB in sRGB for the common sampler.
fn rgba(data: &Pixels, opaque: bool) -> RgbaImage {
    use Format::*;
    let (channels, bytes) = match data.format {
        R8 => (1, 1),
        R8G8 => (2, 1),
        R8G8B8 => (3, 1),
        R8G8B8A8 => (4, 1),
        R16 => (1, 2),
        R16G16 => (2, 2),
        R16G16B16 => (3, 2),
        R16G16B16A16 => (4, 2),
        R32G32B32FLOAT => (3, 4),
        R32G32B32A32FLOAT => (4, 4),
    };
    let mut out = RgbaImage::new(data.width, data.height);
    for (p, raw) in out
        .pixels_mut()
        .zip(data.pixels.chunks_exact(channels * bytes))
    {
        let component = |i: usize| {
            let v = &raw[i * bytes..];
            match bytes {
                1 => v[0],
                2 => (u16::from_ne_bytes([v[0], v[1]]) >> 8) as u8,
                _ => (f32::from_ne_bytes([v[0], v[1], v[2], v[3]]) * 255.).round() as u8,
            }
        };
        let [r, g, b] = if channels <= 2 {
            [component(0); 3]
        } else {
            [component(0), component(1), component(2)]
        };
        let a = if !opaque && channels % 2 == 0 {
            component(channels - 1)
        } else {
            255
        };
        *p = Rgba([r, g, b, a]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba};
    use serde_json::json;
    use std::{fs, io::Cursor};

    fn positions() -> Vec<u8> {
        [0f32, 0., 0., 1., 0., 0., 0., 1., 0., 1., 1., 0.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect()
    }

    #[test]
    fn gltf_selects_scene_and_composes_transforms() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("verts.bin"), positions())?;
        let path = root.path().join("test.gltf");
        fs::write(
            &path,
            json!({
                "asset":{"version":"2.0"}, "scene":1,
                "scenes":[{"nodes":[0]},{"nodes":[1]}],
                "nodes":[{"mesh":0},{"translation":[2,0,3],"children":[2]},
                         {"mesh":0,"scale":[4,5,1]}],
                "buffers":[{"byteLength":48,"uri":"verts.bin"}],
                "bufferViews":[{"buffer":0,"byteLength":48}],
                "accessors":[{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3",
                               "min":[0,0,0],"max":[1,1,0]}],
                "meshes":[{"primitives":[{"attributes":{"POSITION":0},"mode":5}]}]
            })
            .to_string(),
        )?;
        let scene = load(&path)?;
        assert_eq!(scene.triangles.len(), 2);
        assert_eq!(
            scene.triangles[1].positions,
            [
                Vec3::new(2., 5., 3.),
                Vec3::new(6., 0., 3.),
                Vec3::new(6., 5., 3.)
            ]
        );
        assert_eq!(
            scene.materials[scene.triangles[0].material].color,
            Vec4::ONE
        );
        Ok(())
    }

    #[test]
    fn glb_loads_embedded_texture_indexed_uv_and_colors() -> Result<()> {
        let mut data = positions();
        data.extend(
            [0f32, 0., 1., 0., 0., 1., 1., 1.]
                .into_iter()
                .flat_map(f32::to_le_bytes),
        );
        data.extend([255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 255, 255, 255, 0]);
        data.extend([2, 0, 1, 0]);
        let mut png = Cursor::new(Vec::new());
        RgbaImage::from_pixel(1, 1, Rgba([30, 90, 165, 0])).write_to(&mut png, ImageFormat::Png)?;
        data.extend(png.get_ref());
        let mut json = serde_json::to_vec(&json!({
            "asset":{"version":"2.0"}, "extensionsUsed":["KHR_texture_transform"],
            "scenes":[{"nodes":[0]}], "nodes":[{"mesh":0}],
            "buffers":[{"byteLength":data.len()}],
            "bufferViews":[
                {"buffer":0,"byteLength":48},
                {"buffer":0,"byteOffset":48,"byteLength":32},
                {"buffer":0,"byteOffset":80,"byteLength":16},
                {"buffer":0,"byteOffset":96,"byteLength":3},
                {"buffer":0,"byteOffset":100,"byteLength":png.get_ref().len()}],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":4,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
                {"bufferView":1,"componentType":5126,"count":4,"type":"VEC2"},
                {"bufferView":2,"componentType":5121,"count":4,"type":"VEC4","normalized":true},
                {"bufferView":3,"componentType":5121,"count":3,"type":"SCALAR"}],
            "images":[{"bufferView":4,"mimeType":"image/png"}],
            "textures":[{"source":0}],
            "materials":[{"pbrMetallicRoughness":{
                "baseColorFactor":[0.25,1,1,0],
                "baseColorTexture":{"index":0,"extensions":{
                    "KHR_texture_transform":{"texCoord":1,"offset":[0.25,0],"scale":[1,0.75]}
                }}}}],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0,"TEXCOORD_1":1,"COLOR_0":2},"indices":3,"material":0
            }]}]
        }))?;
        json.resize(json.len().next_multiple_of(4), b' ');
        data.resize(data.len().next_multiple_of(4), 0);
        let mut glb = b"glTF".to_vec();
        glb.extend(2_u32.to_le_bytes());
        glb.extend(((28 + json.len() + data.len()) as u32).to_le_bytes());
        for (tag, chunk) in [(b"JSON", json), (b"BIN\0", data)] {
            glb.extend((chunk.len() as u32).to_le_bytes());
            glb.extend(tag);
            glb.extend(chunk);
        }
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("test.glb");
        fs::write(&path, glb)?;
        let scene = load(&path)?;
        let face = &scene.triangles[0];
        assert_eq!(face.positions[0], Vec3::Y);
        assert_eq!(face.uv[0], Vec2::new(0.25, 0.75));
        assert_eq!(face.colors[0], Vec4::new(0., 0., 1., 1.));
        let mat = &scene.materials[face.material];
        assert_eq!(mat.color, Vec4::new(0.25, 1., 1., 1.));
        assert_eq!(
            mat.texture.as_ref().unwrap()[(0, 0)],
            Rgba([30, 90, 165, 255])
        );
        Ok(())
    }
}
