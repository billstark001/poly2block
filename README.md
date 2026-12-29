# poly2block

Convert a textured static mesh into a Minecraft structure with the Rust CLI or library. Build with stable Rust using `cargo build --release --locked`, or install with `cargo install --path . --locked`.

```sh
poly2block convert building.obj building.schem --scale 1.5 --yaw -12
poly2block convert campus.dae campus.p2b --offset 400 64 -120
poly2block convert hall.glb hall.vox --rules materials.json
poly2block palette materials.json --pack client.jar
```

## Geometry and colour

- OBJ reads MTL diffuse colour, opacity and `map_Kd` relative to the MTL. Use Y-up coordinates. glTF and GLB use the active scene, node transforms, base colour textures, UV transforms and vertex colours. COLLADA reads static `profile_COMMON` meshes, scene transforms, units and up axis.
- Bake skinning, animation, procedural materials and complex shaders before export. Use triangulated faces for holes. Supply local texture files with the model. Only open trusted files, since referenced assets can live outside the model directory.
- Transform order is scene transform, Y-axis rotation in degrees (+90 takes +X to −Z), uniform scale in blocks per unit, then XYZ offset. Block coordinates use floor, including at negative positions. The converter clips faces to unit cells and weights sampled fragments by area in linear light. UVs outside the unit square repeat. Alpha below 0.5 is discarded after material adjustments.
- Output is an open surface where the mesh is open. No interiors or hidden terrain are inferred. For large surveys, keep the sparse samples and build terrain with a separate site-specific pass.

## Block rules

The default palette contains 164 mostly solid, stable blocks measured from Java 26.4.1 textures. Each RGB triple is a linear-light average encoded back to sRGB. Matching uses Euclidean distance in OKLab. `palette` exports the table as JSON. Supplying a client JAR or resource ZIP overrides matching textures and retains defaults for missing ones.

All keys are optional. `colors` adds or updates block names, including explicit states. `allow` limits the global selection. A region replaces that list inside inclusive transformed bounds. Last matching region wins. Unknown names and empty lists are errors.

```json
{
  "colors": {"oak_log[axis=y]": [110, 86, 55]},
  "allow": ["stone", "smooth_stone", "white_concrete", "oak_log[axis=y]"],
  "regions": [
    {"min": [-40, 70, -10], "max": [40, 100, 30],
     "allow": ["bricks", "red_terracotta", "granite"]}
  ]
}
```

## Output

* `.schem` is gzip-compressed Sponge v2 with air at palette index 0 and the minimum XYZ as Offset. Dimensions are limited to 32767 and volume to 512 Mi cells. The default DataVersion is 5141. For older clients, also restrict the palette to available blocks when using `--data-version`.
* `.vox` is one MagicaVoxel model, up to 256 cells per axis and 255 colours.
* `.p2b` is a sparse interchange file. A UTF-8 JSON header ending in LF includes `format` (`p2b/1`), `count`, `min`, `size` and `blocks` (name and RGB). It is followed by `count` little-endian 18-byte records sorted by Y, Z, X. Each stores absolute XYZ (three i32), source RGB (three u8), absolute unit normal Y × 255 (u8) and one-based block index (u16). Absent cells are air.

The Rust rewrite replaces the earlier Go workspace, WASM wrapper and msgpack interface. See [CONTRIBUTING.md](CONTRIBUTING.md) for module boundaries and tests.

[MIT license](LICENSE)
