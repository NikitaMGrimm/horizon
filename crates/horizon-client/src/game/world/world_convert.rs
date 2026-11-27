//! Offline world storage conversion command (`horizon-client convert <WORLD> --into native|anvil`).
//! Runs inside the game binary after mod registration so every block, biome, item component,
//! item tag, trial spawner config and dimension shape matches what opening the world loads.
use super::{Options, chat, launch_options::ConvertOptions, mods, pack_finders, world_loading};
use horizon_client::{
    Result,
    assets::Assets,
    biome::Biomes,
    blocks::BlockFacts,
    chunk::set_block_states,
    datapack, items,
    mobs::trial_spawner,
    save::{self, ConvertProgress, Level, SaveTables, WorldConvertRequest, WorldStorageFormat},
};
use std::{path::Path, sync::Arc, time::Instant};

pub(super) fn run(vanilla_root: &Path, options: &Options, convert: &ConvertOptions) -> Result<()> {
    let started = Instant::now();
    let content_root = mods::content_root(vanilla_root, &options.mods)?;
    let root = content_root.prepared();
    let additional_data = pack_finders::data_packs(&options.mods);

    let assets = Assets::load(root)?;
    set_block_states(assets.registry.len());
    let facts = BlockFacts::load(root, assets.registry)?;
    trial_spawner::load_registry(root);

    let base_biomes = Arc::new(Biomes::load_for_server(&content_root)?);
    let enabled_features = Level::read(&convert.world)
        .map(|level| level.enabled_features)
        .unwrap_or_default();
    let biomes = world_loading::packed_biomes(
        &convert.world,
        root,
        &base_biomes,
        &enabled_features,
        &additional_data,
    );
    let shapes = world_loading::level_shapes(&convert.world, root, &biomes, &additional_data);

    let item_data = mods::load_item_data(
        root,
        options.execution_role,
        mods::LoadRole::startup(options.execution_role).owning,
    )?;
    let mut tables = SaveTables::new(&assets).with_block_entities(&facts);
    if let Some(registry) = chat::command_export(root, false) {
        let pack_items = item_data.defaults().entries().keys().cloned();
        tables = tables.with_component_registry(registry, pack_items);
    }

    let packs = pack_finders::data_repository(&convert.world, root, &additional_data);
    let enabled_ids = datapack::enabled_ids(&convert.world, &packs, &enabled_features);
    let enabled: Vec<_> = enabled_ids
        .iter()
        .filter_map(|id| packs.iter().find(|pack| &pack.id == id))
        .collect();
    let files: Vec<(String, Vec<Vec<u8>>)> = datapack::DataStore::load(&enabled)
        .files
        .into_iter()
        .collect();
    let inventory = horizon_mod_package::enabled::EnabledMods::read(root)?;
    let conditions = horizon_world::conditions::LoadConditions::new(inventory.server_ids());
    let overlay = horizon_world::loot::PackOverlay {
        conditions: &conditions,
        files: &files,
    };
    let item_tags_map = items::load_tags(root, "item", &overlay)?;
    let mut item_tags: Vec<String> = item_tags_map
        .keys()
        .map(|key| horizon_client::command::args::normalize(key))
        .collect();
    item_tags.sort();
    tables.install_component_item_tags(&item_tags);

    let mut current_dimension = String::new();
    let mut next_update = 0usize;
    let mut on_progress = |entry: ConvertProgress<'_>| {
        if entry.dimension != current_dimension || entry.done == 0 {
            current_dimension.clear();
            current_dimension.push_str(entry.dimension);
            next_update = 0;
        }
        if entry.done == 0 || entry.done == entry.total || entry.done >= next_update {
            eprintln!(
                "[{}] {:?}: {}/{}",
                entry.dimension, entry.phase, entry.done, entry.total
            );
            next_update = entry.done + 1024;
        }
    };

    let mut request = WorldConvertRequest {
        world: &convert.world,
        into: convert.into,
        registry: assets.registry,
        biomes: &biomes,
        tables: &tables,
        shapes: &shapes,
        keep_staging: convert.keep_staging,
        progress: &mut on_progress,
    };
    let totals = save::convert_world_with_installed(&mut request)?;

    let (chunk_backup, level_backup) = match convert.into {
        WorldStorageFormat::Native => ("chunks.anvil.backup", "level.dat.anvil.backup"),
        WorldStorageFormat::Anvil => ("chunks.horizon.backup", "level.horizon.dat.backup"),
    };
    println!(
        "Converted {} dimension(s) to {} ({} recovered, {} already converted)",
        totals.dimensions_converted,
        convert.into.as_str(),
        totals.dimensions_recovered,
        totals.dimensions_already_converted
    );
    println!(
        "{} native chunks, {} NBT chunks, {} entities, {} POI",
        totals.native_chunks, totals.nbt_chunks, totals.entities, totals.poi
    );
    println!(
        "{} -> {} bytes in {:.2} s",
        totals.bytes_before,
        totals.bytes_after,
        started.elapsed().as_secs_f64()
    );
    println!("verified {} records, 0 differences", totals.verified());
    println!("Backups kept in {level_backup} and per-dimension {chunk_backup} folders.");
    Ok(())
}
