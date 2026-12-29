# Development

Use the stable toolchain in rust-toolchain.toml. Windows supports the MSVC toolchain with Visual Studio C++ Build Tools or the GNU toolchain with MinGW-w64.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Keep format-specific coordinate systems, paths, indexing and UV conventions in src/import. All importers produce Y-up triangles in scene coordinates, top-left UVs and linear RGBA factors. Textures retain their original sRGB bytes.

The voxel module owns geometry clipping and source sampling. The palette module owns spatial rules and block selection. Exporters consume a shared model with deterministic order and compact IDs. A new format should include a small generated fixture or a round-trip test. Avoid checking in game assets or personal captures.
