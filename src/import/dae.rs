//! COLLADA static scenes. Resolve IDs in the active scene only: exporters often
//! include unused images or materials which are no longer available on disk.
mod mesh;

use crate::{Material, Scene};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Vec3, Vec4};
use percent_encoding::percent_decode_str;
use roxmltree::{Document, Node};
use std::{collections::HashMap, fs, path::Path};

type Xml<'a> = Node<'a, 'a>;

fn child<'a>(node: Xml<'a>, tag: &str) -> Option<Xml<'a>> {
    node.children().find(|n| n.has_tag_name(tag))
}

fn value<'a>(node: Xml<'a>) -> Result<&'a str> {
    node.text().map(str::trim).context("expected XML text")
}

fn attr<'a>(node: Xml<'a>, key: &str) -> Result<&'a str> {
    node.attribute(key)
        .with_context(|| format!("missing {key} on <{}>", node.tag_name().name()))
}

fn floats<const N: usize>(node: Xml<'_>) -> Result<[f32; N]> {
    let mut iter = value(node)?.split_ascii_whitespace();
    let mut out = [0.; N];
    for f in &mut out {
        *f = iter.next().context("incomplete vector")?.parse::<f32>()?;
        ensure!(f.is_finite(), "non-finite COLLADA value");
    }
    ensure!(iter.next().is_none(), "expected {N} scalar values");
    Ok(out)
}

fn transform(node: Xml<'_>) -> Result<Mat4> {
    let mut matrix = Mat4::IDENTITY;
    for x in node.children().filter(Node::is_element) {
        matrix *= match x.tag_name().name() {
            // COLLADA matrices are serialized by row, glam stores columns.
            "matrix" => Mat4::from_cols_array(&floats(x)?).transpose(),
            "translate" => Mat4::from_translation(Vec3::from_array(floats(x)?)),
            "scale" => Mat4::from_scale(Vec3::from_array(floats(x)?)),
            "rotate" => {
                let [a, b, c, angle] = floats(x)?;
                let axis = Vec3::new(a, b, c)
                    .try_normalize()
                    .context("invalid rotation axis")?;
                Mat4::from_axis_angle(axis, angle.to_radians())
            }
            "lookat" | "skew" => bail!("unsupported COLLADA transform {}", x.tag_name().name()),
            _ => continue,
        };
    }
    Ok(matrix)
}

fn coordinates(root: Xml<'_>) -> Result<Mat4> {
    let asset = child(root, "asset");
    let unit = asset
        .and_then(|n| child(n, "unit"))
        .and_then(|u| u.attribute("meter"))
        .unwrap_or("1")
        .parse::<f32>()?;
    ensure!(unit.is_finite() && unit > 0., "invalid COLLADA unit");
    let up = asset
        .and_then(|n| child(n, "up_axis"))
        .map(value)
        .transpose()?
        .unwrap_or("Y_UP");
    let axes = match up {
        "Z_UP" => [Vec4::X, -Vec4::Z, Vec4::Y],
        "Y_UP" => [Vec4::X, Vec4::Y, Vec4::Z],
        "X_UP" => [Vec4::Y, -Vec4::X, Vec4::Z],
        _ => bail!("unknown COLLADA up axis {up}"),
    };
    Ok(Mat4::from_cols(
        axes[0] * unit,
        axes[1] * unit,
        axes[2] * unit,
        Vec4::W,
    ))
}

struct Loader<'a> {
    root: &'a Path,
    ids: HashMap<&'a str, Xml<'a>>,
    materials: HashMap<&'a str, (usize, Option<&'a str>)>,
    scene: Scene,
}

impl<'a> Loader<'a> {
    fn get(&self, url: &str, tag: &str) -> Result<Xml<'a>> {
        self.ids
            .get(url.trim_start_matches('#'))
            .copied()
            .filter(|n| n.has_tag_name(tag))
            .with_context(|| format!("missing <{tag}> reference {url}"))
    }

    fn texture(&self, profile: Xml<'a>, name: &str) -> Result<image::RgbaImage> {
        let param = |key: &str| {
            profile
                .children()
                .find(|p| p.has_tag_name("newparam") && p.attribute("sid") == Some(key))
        };
        // COMMON links texture -> sampler2D -> surface -> image. Older exporters
        // sometimes point the texture directly at the image.
        let id = if let Some(sampler) = param(name) {
            let source = child(sampler, "sampler2D").context("expected sampler2D")?;
            if let Some(instance) = child(source, "instance_image") {
                attr(instance, "url")?
            } else {
                let source = value(child(source, "source").context("missing sampler source")?)?;
                let init = param(source)
                    .and_then(|p| child(p, "surface"))
                    .and_then(|s| child(s, "init_from"))
                    .context("missing texture surface")?;
                value(init)?
            }
        } else {
            name
        };
        let init = child(self.get(id, "image")?, "init_from").context("missing image init_from")?;
        let uri = value(child(init, "ref").unwrap_or(init))?;
        let path = percent_decode_str(uri.strip_prefix("file://").unwrap_or(uri)).decode_utf8()?;
        let mut path = path.as_ref();
        if cfg!(windows) && path.starts_with('/') && path.as_bytes().get(2) == Some(&b':') {
            path = &path[1..];
        }
        let path = self.root.join(path);
        Ok(image::open(&path)
            .with_context(|| format!("loading {}", path.display()))?
            .into_rgba8())
    }

    fn material(&mut self, target: &'a str) -> Result<(usize, Option<&'a str>)> {
        if let Some(&entry) = self.materials.get(target) {
            return Ok(entry);
        }
        let mut material = Material {
            name: "default".into(),
            color: Vec4::ONE,
            texture: None,
        };
        let mut uv = None;
        if !target.is_empty() {
            let node = self.get(target, "material")?;
            material.name = node
                .attribute("name")
                .unwrap_or(target.trim_start_matches('#'))
                .into();
            let instance = child(node, "instance_effect").context("missing instance_effect")?;
            let effect = self.get(attr(instance, "url")?, "effect")?;
            let profile =
                child(effect, "profile_COMMON").context("expected a profile_COMMON material")?;
            let model = child(profile, "technique")
                .and_then(|t| {
                    t.children().find(|n| {
                        matches!(
                            n.tag_name().name(),
                            "phong" | "lambert" | "blinn" | "constant"
                        )
                    })
                })
                .context("unsupported shading technique")?;
            if let Some(diffuse) = child(model, "diffuse").or_else(|| child(model, "emission")) {
                if let Some(tex) = child(diffuse, "texture") {
                    material.texture = Some(self.texture(profile, attr(tex, "texture")?)?);
                    uv = tex.attribute("texcoord");
                } else if let Some(color) = child(diffuse, "color") {
                    material.color = Vec4::from_array(floats(color)?);
                } else {
                    bail!("unsupported diffuse input for {target}");
                }
            }
        }
        let entry = (self.scene.materials.len(), uv);
        self.scene.materials.push(material);
        self.materials.insert(target, entry);
        Ok(entry)
    }

    fn visit(&mut self, node: Xml<'a>, parent: Mat4, depth: usize) -> Result<()> {
        ensure!(depth < 128, "cyclic or excessively nested COLLADA nodes");
        let world = parent * transform(node)?;
        for n in node.children().filter(Node::is_element) {
            match n.tag_name().name() {
                "node" => self.visit(n, world, depth + 1)?,
                "instance_node" => {
                    self.visit(self.get(attr(n, "url")?, "node")?, world, depth + 1)?
                }
                "instance_geometry" => {
                    let url = attr(n, "url")?;
                    self.mesh(self.get(url, "geometry")?, Some(n), world)
                        .with_context(|| format!("loading geometry {url}"))?;
                }
                "instance_controller" => {
                    bail!("skin/morph controllers are unsupported, bake the mesh before export")
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn parse(xml: &str, root: &Path) -> Result<Scene> {
    let doc = Document::parse(xml)?;
    let collada = doc.root_element();
    ensure!(collada.has_tag_name("COLLADA"), "expected COLLADA document");
    let transform = coordinates(collada)?;
    let mut loader = Loader {
        root,
        ids: doc
            .descendants()
            .filter_map(|n| n.attribute("id").map(|id| (id, n)))
            .collect(),
        materials: HashMap::new(),
        scene: Scene::default(),
    };
    let visual = child(collada, "scene").and_then(|s| child(s, "instance_visual_scene"));
    if let Some(instance) = visual {
        loader.visit(
            loader.get(attr(instance, "url")?, "visual_scene")?,
            transform,
            0,
        )?;
    } else if let Some(node) = doc.descendants().find(|n| n.has_tag_name("visual_scene")) {
        loader.visit(node, transform, 0)?;
    } else {
        for geom in doc.descendants().filter(|n| n.has_tag_name("geometry")) {
            loader.mesh(geom, None, transform)?;
        }
    }
    ensure!(
        !loader.scene.triangles.is_empty(),
        "no mesh triangles found in COLLADA scene"
    );
    Ok(loader.scene)
}

pub fn load(path: &Path) -> Result<Scene> {
    let xml = fs::read_to_string(path)?;
    parse(&xml, path.parent().unwrap_or(Path::new(".")))
        .with_context(|| format!("importing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;

    const MODEL: &str = r##"<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema">
    <asset><unit meter="0.5"/><up_axis>Z_UP</up_axis></asset>
    <library_images><image id="i"><init_from>test%20tile.png</init_from></image></library_images>
    <library_effects><effect id="e"><profile_COMMON>
        <newparam sid="surface"><surface><init_from>i</init_from></surface></newparam>
        <newparam sid="sampler"><sampler2D><source>surface</source></sampler2D></newparam>
        <technique><lambert><diffuse><texture texture="sampler" texcoord="UV"/></diffuse></lambert></technique>
    </profile_COMMON></effect></library_effects>
    <library_materials><material id="m" name="stone"><instance_effect url="#e"/></material></library_materials>
    <library_geometries><geometry id="g"><mesh>
        <source id="xyz"><float_array count="12">0 0 0  1 0 0  1 1 0  0 1 0</float_array>
            <technique_common><accessor count="4" stride="3"/></technique_common></source>
        <source id="uv"><float_array count="7">99 0 1  1 0  0.5 0.25</float_array>
            <technique_common><accessor offset="1" count="3" stride="2"/></technique_common></source>
        <vertices id="v"><input semantic="POSITION" source="#xyz"/></vertices>
        <triangles count="1" material="wall">
            <input semantic="VERTEX" source="#v" offset="0"/>
            <input semantic="TEXCOORD" source="#uv" offset="2" set="1"/>
            <p>0 99 2  1 99 0  2 99 1</p>
        </triangles>
        <polylist count="1"><input semantic="VERTEX" source="#v" offset="0"/>
            <vcount>4</vcount><p>0 1 2 3</p></polylist>
    </mesh></geometry></library_geometries>
    <library_visual_scenes>
        <visual_scene id="unused"><node><instance_geometry url="#missing"/></node></visual_scene>
        <visual_scene id="active"><node><translate>2 4 6</translate><node>
            <matrix>2 0 0 8  0 2 0 0  0 0 2 0  0 0 0 1</matrix>
            <instance_geometry url="#g"><bind_material><technique_common>
                <instance_material symbol="wall" target="#m">
                    <bind_vertex_input semantic="UV" input_semantic="TEXCOORD" input_set="1"/>
                </instance_material>
            </technique_common></bind_material></instance_geometry>
        </node></node></visual_scene>
    </library_visual_scenes>
    <scene><instance_visual_scene url="#active"/></scene>
    </COLLADA>"##;

    #[test]
    fn resolves_scene_transforms_materials_and_split_indices() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let color = image::Rgba([153u8, 12, 34, 255]);
        image::RgbaImage::from_pixel(1, 1, color).save(tmp.path().join("test tile.png"))?;
        let scene = parse(MODEL, tmp.path())?;
        assert_eq!(scene.triangles.len(), 3);
        let face = &scene.triangles[0];
        assert_eq!(
            face.positions,
            [[5., 3., -2.], [6., 3., -2.], [6., 3., -3.]].map(Vec3::from_array)
        );
        assert_eq!(face.uv, [Vec2::new(0.5, 0.75), Vec2::ZERO, Vec2::ONE]);
        let mat = &scene.materials[face.material];
        assert_eq!(mat.name, "stone");
        assert_eq!(*mat.texture.as_ref().unwrap().get_pixel(0, 0), color);
        Ok(())
    }

    #[test]
    fn rejects_invalid_indices_and_unresolved_textures() {
        let root = tempfile::tempdir().unwrap();
        let plain = MODEL.replace(
            r#"<texture texture="sampler" texcoord="UV"/>"#,
            "<color>0.2 0.4 0.6 1</color>",
        );
        let scene = parse(&plain, root.path()).unwrap();
        assert_eq!(scene.materials[0].color, Vec4::new(0.2, 0.4, 0.6, 1.));
        assert!(parse(&plain.replace("2 99 1", "4 99 1"), root.path()).is_err());
        assert!(parse(&plain.replace("2 99 1", "2 99 3"), root.path()).is_err());
        assert!(parse(MODEL, root.path()).is_err());
    }
}
