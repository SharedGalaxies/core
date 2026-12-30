use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::Parser;
use sg_collision::{
    classic_cantina_collision, compile_pob_flr_from_dir, CompileOptions, SceneMetadata, SpawnPoint,
    Vec3,
};

#[derive(Debug, Parser)]
#[command(
    name = "sg-collision-compile",
    about = "Compile SWG interior .pob/.flr geometry (or built-in fixtures) into versioned .sgcol collision artifacts"
)]
struct Cli {
    /// Built-in deterministic fixture name to compile (e.g. `classic-cantina`).
    #[arg(long, conflicts_with_all = ["pob", "flr"])]
    fixture: Option<String>,

    /// Path to input SWG `.pob` file.
    #[arg(long, requires = "flr")]
    pob: Option<PathBuf>,

    /// Directory containing `.flr` cell floor mesh files referenced by `--pob`.
    #[arg(long, requires = "pob")]
    flr: Option<PathBuf>,

    /// Output path for the compiled `.sgcol` binary artifact.
    #[arg(long)]
    out: PathBuf,

    /// Optional scene identifier override stored in `.sgcol` metadata.
    #[arg(long)]
    scene_id: Option<String>,

    /// Where visitors arrive, as `CELL,X,Y,Z,YAW` in the cell's coordinates and radians. It must be
    /// on the floor of a cell inside the building, so never in cell 0, and off the edges that block
    /// movement across that floor. Without it, visitors arrive on the first floor triangle inside
    /// whose middle they can walk away from.
    #[arg(long, value_parser = parse_spawn, allow_hyphen_values = true, requires = "pob")]
    spawn: Option<SpawnPoint>,

    /// Optional path to also write a pretty-printed JSON debug dump of the compiled world.
    #[arg(long)]
    dump_json: Option<PathBuf>,
}

fn parse_spawn(text: &str) -> Result<SpawnPoint> {
    let (cell, place) = text.split_once(',').context("expected CELL,X,Y,Z,YAW")?;
    let place: Vec<f32> = place
        .split(',')
        .map(|number| number.trim().parse())
        .collect::<Result<_, _>>()?;
    match place[..] {
        [x, y, z, yaw] if place.iter().all(|number| number.is_finite()) => {
            let cell_id = cell.trim().parse()?;
            if cell_id == 0 {
                bail!("cell 0 is the ground around the building, where visitors cannot arrive");
            }
            Ok(SpawnPoint {
                name: "default".to_owned(),
                cell_id,
                pos: Vec3::new(x, y, z),
                yaw,
            })
        }
        _ => bail!("expected CELL,X,Y,Z,YAW"),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    let mut world = match (&cli.fixture, &cli.pob, &cli.flr) {
        (Some(name), None, None) => match name.as_str() {
            "classic-cantina" => classic_cantina_collision(),
            other => bail!("unknown fixture '{other}' (supported: classic-cantina)"),
        },
        (None, Some(pob_path), Some(flr_dir)) => {
            let default_scene_id = pob_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unnamed")
                .to_string();
            let options = CompileOptions {
                metadata: SceneMetadata {
                    scene_id: cli.scene_id.clone().unwrap_or(default_scene_id),
                    ..SceneMetadata::default()
                },
                spawns: cli.spawn.clone().into_iter().collect(),
            };
            compile_pob_flr_from_dir(pob_path, flr_dir, options)
                .with_context(|| format!("failed to compile {}", pob_path.display()))?
        }
        _ => bail!("provide either --fixture <name> or both --pob <file> and --flr <dir>"),
    };

    if let Some(scene_id) = cli.scene_id {
        world.metadata.scene_id = scene_id;
    }

    world
        .save_to_file(&cli.out)
        .with_context(|| format!("failed to write {}", cli.out.display()))?;

    if let Some(json_path) = &cli.dump_json {
        let json = world.to_json_pretty()?;
        if let Some(parent) = json_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(json_path, json)
            .with_context(|| format!("failed to write {}", json_path.display()))?;
    }

    Ok(())
}
