//! Offline world storage conversion command (`horizon-client convert <WORLD> --into native|anvil`).
//! Runs inside the game binary after mod registration and reuses the world-open mod-content,
//! load-condition, datapack-stack, pack-overlay, and `SaveTables` paths so every block, biome,
//! item component, item tag, trial spawner config and dimension shape matches opening the world.
use super::{
    Options, functions, launch_options::ConvertOptions, mods, pack_finders, world_entry,
    world_loading,
};
use horizon_client::{
    Result,
    assets::Assets,
    biome::Biomes,
    blocks::BlockFacts,
    chunk::set_block_states,
    items,
    mobs::trial_spawner,
    save::{self, ConvertProgress, Level, SaveTables, WorldConvertRequest, WorldStorageFormat},
};
use std::{path::Path, sync::Arc, time::Instant};

struct ConvertHost;
impl mod_api::Host for ConvertHost {}
mod_api::impl_host_areas!(ConvertHost);
impl mod_api::ServerHost for ConvertHost {}
mod_api::impl_server_host_areas!(ConvertHost);

fn collect_native_data_pack_files() -> Result<Vec<(String, Vec<u8>)>> {
    let mut contributed = Vec::new();
    if mod_api::__private::listened(mod_api::HookId::DataPackFiles) {
        let phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
        let _reload = phase.reloading()?;
        let mut host = ConvertHost;
        mod_api::dispatch_data_pack_files(&mut host, &mut contributed);
    }
    Ok(contributed)
}

fn load_world_item_tags(
    mods: &mods::ModsState,
    stack: &functions::PackStack,
    root: &Path,
) -> Result<Vec<String>> {
    let contributed = collect_native_data_pack_files()?;
    let overlay_data = world_entry::build_pack_overlay(mods, stack, root, contributed)?;
    let item_tags_map = items::load_tags(root, "item", &overlay_data.as_overlay())?;
    overlay_data.conditions.check_errors()?;
    Ok(functions::sorted_tag_ids(&item_tags_map))
}

pub(super) fn run(vanilla_root: &Path, options: &Options, convert: &ConvertOptions) -> Result<()> {
    let started = Instant::now();
    let mut mods = options.mods.clone();
    let mut content_root = mods::content_root(vanilla_root, &mods)?;
    horizon_client::mod_content::check_jars(
        content_root.prepared(),
        &horizon_client::logging::game_home().join("jars"),
        mods.jar_side,
    )?;

    let enabled_features = Level::read(&convert.world)
        .map(|level| level.enabled_features)
        .unwrap_or_default();
    if let Some(staged) =
        mods.stage_condition_inventory(content_root.prepared(), vanilla_root, &enabled_features)?
    {
        content_root = staged;
    }
    let root = content_root.prepared();
    let additional_data = pack_finders::data_packs(&mods);
    let stack = functions::pack_stack(
        &convert.world,
        root,
        content_root.data(),
        content_root.data_changes(),
        false,
        &enabled_features,
        &additional_data,
    );

    let assets = Assets::load(root)?;
    set_block_states(assets.registry.len());
    let facts = BlockFacts::load(root, assets.registry)?;
    trial_spawner::load_registry(root);

    let base_biomes = Arc::new(Biomes::load_for_server(&content_root)?);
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
    let tables = world_loading::build_save_tables(&assets, root, &item_data, false)
        .unwrap_or_else(|| SaveTables::new(&assets))
        .with_block_entities(&facts);
    let item_tags = load_world_item_tags(&mods, &stack, root)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use mod_api::{
        ConditionError, DataPackFilesEvent, Hooks, Identifier, LoadCondition, ModEntry,
        RegisterLoadConditionsEvent, RegistrationContext, ServerHost,
    };
    use serde_json::{Value, json};
    use std::fs;

    struct FlagCondition;
    impl LoadCondition for FlagCondition {
        fn test(&self, args: &Value) -> std::result::Result<bool, ConditionError> {
            args["allow"].as_bool().ok_or_else(|| ConditionError {
                message: "allow must be a boolean".into(),
            })
        }
    }

    struct TagMod;
    #[mod_api::__subscriptions]
    impl Hooks for TagMod {
        fn register_load_conditions(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterLoadConditionsEvent<'_>,
        ) {
            event
                .conditions
                .register(Identifier::parse("testmod:flag").unwrap(), FlagCondition)
                .unwrap();
        }

        fn data_pack_files(&self, _: &mut dyn ServerHost, event: &mut DataPackFilesEvent<'_>) {
            event.files.push((
                "tags/testmod:item/native_keys".into(),
                serde_json::to_vec(&json!({
                    "values": ["minecraft:stone"]
                }))
                .unwrap(),
            ));
        }
    }

    #[test]
    fn world_convert_item_tags_use_features_mod_conditions_and_native_data_pack_files() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("resources");
        fs::create_dir_all(root.join("data/minecraft/tags/item")).unwrap();
        fs::write(
            root.join("data/minecraft/tags/item/planks.json"),
            r#"{"values":["minecraft:oak_planks"]}"#,
        )
        .unwrap();

        let world = scratch.path().join("world");
        let pack = world.join("datapacks/test_pack");
        fs::create_dir_all(pack.join("data/pack_test/tags/item")).unwrap();
        fs::write(
            pack.join("pack.mcmeta"),
            json!({
                "pack": {
                    "description": "test",
                    "min_format": [
                        horizon_core::version::DATA_PACK_FORMAT.0,
                        horizon_core::version::DATA_PACK_FORMAT.1
                    ],
                    "max_format": [
                        horizon_core::version::DATA_PACK_FORMAT.0,
                        horizon_core::version::DATA_PACK_FORMAT.1
                    ]
                },
                "features": {
                    "enabled": ["minecraft:redstone_experiments"]
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            pack.join("data/pack_test/tags/item/feature_keys.json"),
            json!({
                "values": ["minecraft:stone"]
            })
            .to_string(),
        )
        .unwrap();

        let features = vec![
            "minecraft:vanilla".to_owned(),
            "minecraft:redstone_experiments".to_owned(),
        ];
        let mut level = Level {
            enabled_features: features.clone().into(),
            data_packs: Some((vec!["vanilla".into(), "file/test_pack".into()], Vec::new())),
            ..Default::default()
        };
        level.write(&world).unwrap();

        mod_platform::testing::with_mods(
            vec![ModEntry::new("testmod", Box::new(TagMod))].into(),
            || {
                let mods = mods::ModsState::default();
                let content_root =
                    horizon_assets::resource_source::ResourceRoot::directory(root.clone());
                let stack = functions::pack_stack(
                    &world,
                    &root,
                    content_root.data(),
                    content_root.data_changes(),
                    false,
                    &features,
                    &[],
                );
                let overlay =
                    world_entry::build_pack_overlay(&mods, &stack, &root, Vec::new()).unwrap();
                assert!(overlay.conditions.allows_file(
                    &json!({"neoforge:conditions": [{"type": "testmod:flag", "allow": true}]}),
                    "testmod:allowed"
                ));
                assert!(!overlay.conditions.allows_file(
                    &json!({"neoforge:conditions": [{"type": "testmod:flag", "allow": false}]}),
                    "testmod:denied"
                ));
                assert!(overlay.conditions.allows_file(
                    &json!({"neoforge:conditions": [{
                        "type": "neoforge:feature_flags_enabled",
                        "flags": ["minecraft:redstone_experiments"]
                    }]}),
                    "testmod:feature_on"
                ));
                overlay.conditions.check_errors().unwrap();

                let tags = load_world_item_tags(&mods, &stack, &root).unwrap();
                assert!(tags.contains(&"minecraft:planks".to_owned()), "{tags:?}");
                assert!(
                    tags.contains(&"pack_test:feature_keys".to_owned()),
                    "{tags:?}"
                );
                assert!(tags.contains(&"testmod:native_keys".to_owned()), "{tags:?}");

                // Without the feature flag enabled, the feature-gated datapack and its tag are
                // excluded and feature-flag load conditions evaluate false.
                let vanilla_only = vec!["minecraft:vanilla".to_owned()];
                let stack_no_feat = functions::pack_stack(
                    &world,
                    &root,
                    content_root.data(),
                    content_root.data_changes(),
                    false,
                    &vanilla_only,
                    &[],
                );
                let overlay_no_feat =
                    world_entry::build_pack_overlay(&mods, &stack_no_feat, &root, Vec::new())
                        .unwrap();
                assert!(!overlay_no_feat.conditions.allows_file(
                    &json!({"neoforge:conditions": [{
                        "type": "neoforge:feature_flags_enabled",
                        "flags": ["minecraft:redstone_experiments"]
                    }]}),
                    "testmod:feature_off"
                ));
                let tags_no_feat = load_world_item_tags(&mods, &stack_no_feat, &root).unwrap();
                assert!(
                    !tags_no_feat.contains(&"pack_test:feature_keys".to_owned()),
                    "{tags_no_feat:?}"
                );
                assert!(
                    tags_no_feat.contains(&"testmod:native_keys".to_owned()),
                    "{tags_no_feat:?}"
                );
            },
        );
    }
}
