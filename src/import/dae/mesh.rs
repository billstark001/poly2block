use super::{Loader, Xml, attr, child, value};
use crate::{Triangle, import::triangulate};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Vec2, Vec3, Vec4};
use std::collections::HashMap;

fn number(n: Xml<'_>, key: &str, default: usize) -> Result<usize> {
    Ok(n.attribute(key)
        .map(str::parse)
        .transpose()?
        .unwrap_or(default))
}

struct Source {
    data: Vec<f32>,
    stride: usize,
    offset: usize,
    count: usize,
}

impl Source {
    fn read(node: Xml<'_>) -> Result<Self> {
        let array = child(node, "float_array").context("expected float_array source")?;
        let accessor = child(node, "technique_common")
            .and_then(|t| child(t, "accessor"))
            .context("missing source accessor")?;
        let stride = number(accessor, "stride", 1)?;
        let offset = number(accessor, "offset", 0)?;
        let count = attr(accessor, "count")?.parse()?;
        ensure!(stride > 0, "invalid accessor stride");
        let data = value(array)?
            .split_ascii_whitespace()
            .map(str::parse)
            .collect::<Result<Vec<f32>, _>>()?;
        ensure!(
            number(array, "count", data.len())? == data.len(),
            "incorrect float_array count"
        );
        ensure!(
            data.iter().all(|f| f.is_finite()),
            "non-finite vertex attribute"
        );
        Ok(Self {
            data,
            stride,
            offset,
            count,
        })
    }
}

#[derive(Clone, Copy)]
struct Input<'a> {
    source: &'a Source,
    offset: usize,
}

impl Input<'_> {
    fn get<const N: usize>(&self, indices: &[usize]) -> Result<[f32; N]> {
        let s = self.source;
        let index = indices[self.offset];
        ensure!(
            index < s.count && s.stride >= N,
            "invalid index {index} or source stride {}",
            s.stride
        );
        let start = index
            .checked_mul(s.stride)
            .and_then(|p| p.checked_add(s.offset))
            .context("accessor overflow")?;
        let data = s
            .data
            .get(start..)
            .and_then(|d| d.get(..N))
            .context("accessor exceeds source length")?;
        Ok(data.try_into().unwrap())
    }
}

struct Primitive<'a> {
    position: Input<'a>,
    uv: Option<Input<'a>>,
    color: Option<Input<'a>>,
    material: usize,
    stride: usize,
    world: Mat4,
}

#[derive(Clone, Copy)]
struct Vertex {
    position: Vec3,
    uv: Vec2,
    color: Vec4,
}

impl Primitive<'_> {
    fn vertex(&self, indices: &[usize]) -> Result<Vertex> {
        let position = self
            .world
            .transform_point3(Vec3::from_array(self.position.get(indices)?));
        ensure!(position.is_finite(), "non-finite transformed position");
        let uv = if let Some(input) = &self.uv {
            let [u, v] = input.get(indices)?;
            Vec2::new(u, 1. - v)
        } else {
            Vec2::ZERO
        };
        let color = match &self.color {
            Some(input) if input.source.stride == 3 => {
                Vec3::from_array(input.get(indices)?).extend(1.)
            }
            Some(input) => Vec4::from_array(input.get(indices)?),
            None => Vec4::ONE,
        };
        Ok(Vertex {
            position,
            uv,
            color,
        })
    }

    fn triangle(&self, vertices: [Vertex; 3]) -> Triangle {
        Triangle {
            positions: vertices.map(|v| v.position),
            uv: vertices.map(|v| v.uv),
            colors: vertices.map(|v| v.color),
            material: self.material,
        }
    }

    fn polygon(&self, out: &mut Vec<Triangle>, indices: &[usize]) -> Result<()> {
        ensure!(
            indices.len().is_multiple_of(self.stride) && indices.len() / self.stride >= 3,
            "incomplete polygon indices"
        );
        let mut corners = indices.chunks_exact(self.stride);
        if corners.len() == 3 {
            let mut next = || self.vertex(corners.next().unwrap());
            out.push(self.triangle([next()?, next()?, next()?]));
        } else {
            let vertices = corners
                .map(|c| self.vertex(c))
                .collect::<Result<Vec<_>>>()?;
            let points = vertices.iter().map(|v| v.position).collect::<Vec<_>>();
            for tri in triangulate(&points)? {
                out.push(self.triangle(tri.map(|i| vertices[i])));
            }
        }
        Ok(())
    }

    fn append(&self, node: Xml<'_>, out: &mut Vec<Triangle>) -> Result<()> {
        let parse = |n| -> Result<Vec<usize>> {
            Ok(value(n)?
                .split_ascii_whitespace()
                .map(str::parse)
                .collect::<Result<_, _>>()?)
        };
        let mut count = 0;
        for p in node.children().filter(|n| n.has_tag_name("p")) {
            let indices = parse(p)?;
            match node.tag_name().name() {
                "triangles" => {
                    let size = self
                        .stride
                        .checked_mul(3)
                        .context("index stride overflow")?;
                    ensure!(
                        indices.len().is_multiple_of(size),
                        "incomplete triangle indices"
                    );
                    count += indices.len() / size;
                    for tri in indices.chunks_exact(size) {
                        self.polygon(out, tri)?;
                    }
                }
                "polylist" => {
                    let mut rest = indices.as_slice();
                    for n in parse(child(node, "vcount").context("missing vcount")?)? {
                        let size = n.checked_mul(self.stride).context("face size overflow")?;
                        let (face, tail) = rest
                            .split_at_checked(size)
                            .context("polylist missing indices")?;
                        self.polygon(out, face)?;
                        count += 1;
                        rest = tail;
                    }
                    ensure!(rest.is_empty(), "extra polylist indices");
                }
                _ => {
                    self.polygon(out, &indices)?;
                    count += 1;
                }
            }
        }
        ensure!(
            number(node, "count", count)? == count,
            "incorrect primitive count"
        );
        Ok(())
    }
}

impl<'a> Loader<'a> {
    pub(super) fn mesh(
        &mut self,
        geometry: Xml<'a>,
        instance: Option<Xml<'a>>,
        world: Mat4,
    ) -> Result<()> {
        let mesh = child(geometry, "mesh").context("expected COLLADA mesh")?;
        let bindings = instance
            .into_iter()
            .flat_map(|i| i.descendants())
            .filter(|n| n.has_tag_name("instance_material"))
            .map(|n| Ok((attr(n, "symbol")?, n)))
            .collect::<Result<HashMap<_, _>>>()?;

        // Normals may be larger than positions. Decode only the streams that
        // participate in sampling, and share their data across material groups.
        let mut sources = HashMap::new();
        for input in mesh.descendants().filter(|n| n.has_tag_name("input")) {
            if matches!(
                input.attribute("semantic"),
                Some("POSITION" | "TEXCOORD" | "COLOR")
            ) {
                let id = attr(input, "source")?;
                if let std::collections::hash_map::Entry::Vacant(e) = sources.entry(id) {
                    e.insert(Source::read(self.get(id, "source")?)?);
                }
            }
        }
        for prim in mesh.children().filter(|n| n.is_element()) {
            match prim.tag_name().name() {
                "triangles" | "polylist" | "polygons" => {}
                "trifans" | "tristrips" => bail!("triangulate strips/fans before COLLADA export"),
                _ => continue,
            }
            ensure!(
                child(prim, "ph").is_none(),
                "polygons with holes are unsupported"
            );
            let symbol = prim.attribute("material").unwrap_or_default();
            let binding = bindings.get(symbol);
            let target = binding
                .map(|&b| attr(b, "target"))
                .transpose()?
                .unwrap_or(symbol);
            let (material, texcoord) = self.material(target)?;
            let uv_set = binding
                .and_then(|b| {
                    b.children().find(|i| {
                        i.has_tag_name("bind_vertex_input")
                            && i.attribute("input_semantic") == Some("TEXCOORD")
                            && i.attribute("semantic") == texcoord
                    })
                })
                .map(|n| number(n, "input_set", 0))
                .transpose()?;

            let mut stride = 0;
            let (mut position, mut uv, mut color) = (None, None, None);
            for input in prim.children().filter(|n| n.has_tag_name("input")) {
                let offset = number(input, "offset", 0)?;
                stride = stride.max(offset.checked_add(1).context("offset overflow")?);
                let mut link = |i| -> Result<()> {
                    let Some(source) = sources.get(attr(i, "source")?) else {
                        return Ok(());
                    };
                    let slot = Some(Input { source, offset });
                    match attr(i, "semantic")? {
                        "POSITION" => position = slot,
                        "TEXCOORD" => {
                            let set = number(i, "set", 0)?;
                            if uv_set.map_or(uv.is_none() || set == 0, |wanted| set == wanted) {
                                uv = slot;
                            }
                        }
                        "COLOR" if color.is_none() => color = slot,
                        _ => {}
                    }
                    Ok(())
                };
                if input.attribute("semantic") == Some("VERTEX") {
                    let vertices = self.get(attr(input, "source")?, "vertices")?;
                    for v in vertices.children().filter(|n| n.has_tag_name("input")) {
                        link(v)?;
                    }
                } else {
                    link(input)?;
                }
            }
            ensure!(
                self.scene.materials[material].texture.is_none() || uv.is_some(),
                "textured material {target} has no matching TEXCOORD"
            );
            Primitive {
                position: position.context("missing POSITION input")?,
                uv,
                color,
                material,
                stride,
                world,
            }
            .append(prim, &mut self.scene.triangles)?;
        }
        Ok(())
    }
}
