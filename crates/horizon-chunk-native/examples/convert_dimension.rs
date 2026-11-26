//! Run only on a copy of a closed world.
use horizon_assets::resource_source::ResourceRoot;
use horizon_chunk_native::convert::{Format, Options, Outcome, convert_dimension};
use horizon_client_lib::{
    Result,
    assets::Assets,
    biome::Biomes,
    chunk::{LevelShape, set_block_states},
    save::{BackendContext, SaveTables},
};
use std::{path::PathBuf, time::Instant};

fn main() -> Result<()> {
    let usage = "usage (on a copy): convert_dimension --resources DIR --dimension DIR --into native|anvil [--keep-staging]";
    let mut resources = None;
    let mut dimension = None;
    let mut into = None;
    let mut options = Options::default();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--resources") if resources.is_none() => {
                resources = Some(PathBuf::from(args.next().ok_or(usage)?));
            }
            Some("--dimension") if dimension.is_none() => {
                dimension = Some(PathBuf::from(args.next().ok_or(usage)?));
            }
            Some("--into") if into.is_none() => {
                into = Some(match args.next().as_deref().and_then(|arg| arg.to_str()) {
                    Some("native") => Format::Native,
                    Some("anvil") => Format::Anvil,
                    _ => return Err(usage.into()),
                });
            }
            Some("--keep-staging") if !options.keep_staging => options.keep_staging = true,
            _ => return Err(usage.into()),
        }
    }
    let resources = resources.ok_or(usage)?;
    let dimension = dimension.ok_or(usage)?;
    let into = into.ok_or(usage)?;
    let shape = match dimension.file_name().and_then(|name| name.to_str()) {
        Some("the_nether" | "DIM-1") => LevelShape::NETHER,
        Some("the_end" | "DIM1") => LevelShape::END,
        _ => LevelShape::OVERWORLD,
    };
    let assets = Assets::load(&resources)?;
    let registry = assets.registry;
    set_block_states(registry.len());
    let biomes = Biomes::load_for_server(&ResourceRoot::directory(resources))?;
    let tables = SaveTables::new(&assets);
    let context = BackendContext {
        registry,
        biomes: &biomes,
        tables: Some(&tables),
        shape,
    };
    let start = Instant::now();
    let mut next_update = 0;
    let outcome = convert_dimension(&dimension, into, &context, options, |progress| {
        if progress.done == 0 || progress.done == progress.total || progress.done >= next_update {
            eprintln!("{:?}: {}/{}", progress.phase, progress.done, progress.total);
            next_update = progress.done + 1024;
        }
    })?;
    match outcome {
        Outcome::Converted(report) => {
            println!(
                "{} native chunks, {} NBT chunks, {} entities, {} POI",
                report.native_chunks, report.nbt_chunks, report.entities, report.poi
            );
            println!(
                "{} -> {} bytes in {:.2} s",
                report.bytes_before,
                report.bytes_after,
                start.elapsed().as_secs_f64()
            );
            println!("verified {} records, 0 differences", report.verified());
        }
        Outcome::Recovered => println!("Published the previous run's verified output."),
    }
    Ok(())
}
