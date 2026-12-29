pub mod import;
use glam::{Vec2, Vec3, Vec4};
#[derive(Default)]
pub struct Scene {
    pub materials: Vec<Material>,
    pub triangles: Vec<Triangle>,
}
pub struct Material {
    pub name: String,
    pub color: Vec4,
    pub texture: Option<image::RgbaImage>,
}
pub struct Triangle {
    pub positions: [Vec3; 3],
    pub uv: [Vec2; 3],
    pub colors: [Vec4; 3],
    pub material: usize,
}
pub mod export;
pub mod palette;
pub mod voxel;
