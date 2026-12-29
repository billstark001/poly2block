use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use glam::Vec3;
use poly2block::{
    export::Model,
    import,
    palette::{self, Palette, Rules},
    voxel,
};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Convert a static mesh (.obj, .gltf, .glb, .dae) to .schem, .vox or .p2b
    Convert {
        input: PathBuf,
        output: PathBuf,
        /// Blocks per scene unit, after COLLADA unit conversion
        #[arg(long, default_value_t = 1.)]
        scale: f32,
        /// Degrees about +Y. Positive 90 maps +X to -Z.
        #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
        yaw: f32,
        /// Translation in blocks, applied last
        #[arg(long,num_args=3,allow_negative_numbers=true,value_names=["X","Y","Z"])]
        offset: Option<Vec<f32>>,
        /// JSON block colours, allow-list and rectangular overrides
        #[arg(long)]
        rules: Option<PathBuf>,
        /// Java save data version embedded in a Sponge v2 schematic
        #[arg(long, default_value_t = 5141)]
        data_version: i32,
    },
    /// Export a JSON rules file, optionally resampling a client JAR or resource ZIP
    Palette {
        output: PathBuf,
        #[arg(long)]
        pack: Option<PathBuf>,
    },
}

fn ext(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Palette { output, pack } => {
            ensure!(ext(&output) == "json", "use a .json output file");
            let colors = if let Some(p) = pack {
                palette::from_pack(&p)?
            } else {
                palette::vanilla()
            };
            fs::write(
                output,
                serde_json::to_string_pretty(&serde_json::json!({"colors":colors}))?,
            )?;
        }
        Command::Convert {
            input,
            output,
            rules,
            scale,
            yaw,
            offset,
            data_version,
        } => {
            let format = ext(&output);
            ensure!(
                matches!(format.as_str(), "p2b" | "schem" | "vox"),
                "invalid output extension"
            );
            let rules: Rules = match rules {
                Some(p) => serde_json::from_reader(
                    File::open(&p).with_context(|| p.display().to_string())?,
                )?,
                None => Rules::default(),
            };
            let palette = Palette::new(rules)?;
            let scene = match ext(&input).as_str() {
                "dae" => import::dae::load(&input),
                "obj" => import::obj::load(&input),
                "gltf" | "glb" => import::gltf::load(&input),
                _ => bail!("expected .obj, .gltf, .glb or .dae"),
            }
            .with_context(|| input.display().to_string())?;
            eprintln!(
                "{} triangles, {} materials",
                scene.triangles.len(),
                scene.materials.len()
            );
            let offset = offset.map_or(Vec3::ZERO, |v| Vec3::from_slice(&v));
            let samples = voxel::sample(&scene, scale, yaw, offset)?;
            drop(scene);
            let model = Model::new(&samples, &palette)?;
            eprintln!(
                "{} blocks, min {}, size {}",
                samples.len(),
                model.min,
                model.size
            );
            let mut out = BufWriter::new(
                File::create(&output).with_context(|| output.display().to_string())?,
            );
            model.write(&format, &mut out, data_version)?;
            out.flush()?;
        }
    }
    Ok(())
}
