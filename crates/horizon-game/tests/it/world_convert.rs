//! End-to-end test of the real `horizon-client convert` subcommand on a small synthetic world
//! with synthetic prepared resources (no Mojang files required).
use horizon_client::{
    assets::Assets,
    biome::Biomes,
    chunk::{Chunk, LevelShape, SavedProto},
    containers::BlockEntity,
    save::{self, CONVERT_JOURNAL, Level, NATIVE_LEVEL, NATIVE_STORE, SaveTables},
};
use horizon_core::{
    nbt::{Limits, NamedTag, Tag},
    position::{BlockPos, ChunkPos},
    ticks::{SavedTick, TickPriority, TickTypeId},
    version::DATA_VERSION,
};
use horizon_world::{
    compression::Compression,
    region::{ChunkRecord, RegionFile, RegionWriter},
    registry::BlockRegistry,
};
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
    sync::Arc,
};

const FULL_POS: (i32, i32) = (-2, 3);
const PROTO_POS: (i32, i32) = (4, 4);
const ENTITY_POS: (i32, i32) = (33, 4);
const POI_POS: (i32, i32) = (-33, 4);

const FULL_FILE: &str = "region/r.-1.0.mca";
const PROTO_FILE: &str = "region/r.0.0.mca";
const ENTITY_FILE: &str = "entities/r.1.0.mca";
const POI_FILE: &str = "poi/r.-2.0.mca";

const SYNTHETIC_BLOCKS: [&str; 8] = [
    "minecraft:air",
    "minecraft:bedrock",
    "minecraft:dirt",
    "minecraft:stone",
    "minecraft:sand",
    "minecraft:oak_planks",
    "minecraft:bricks",
    "minecraft:chest",
];

fn write_synthetic_resources(root: &Path) -> (&'static BlockRegistry, Biomes, SaveTables) {
    fs::create_dir_all(root.join("data/minecraft/worldgen/biome")).unwrap();
    fs::create_dir_all(root.join("data/minecraft/tags/item")).unwrap();

    fs::write(
        root.join("horizon-resources.json"),
        serde_json::json!({
            "version": horizon_core::VANILLA_VERSION,
            "data_version": DATA_VERSION,
        })
        .to_string(),
    )
    .unwrap();

    let states: Vec<serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .map(|name| {
            let air = *name == "minecraft:air";
            serde_json::json!([name, air, false, "", { "id": name }])
        })
        .collect();
    let defaults: serde_json::Map<String, serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .enumerate()
        .map(|(i, name)| ((*name).to_owned(), serde_json::json!(i)))
        .collect();
    let facts_json = serde_json::json!({ "states": states, "defaults": defaults }).to_string();
    fs::write(root.join("facts.json"), &facts_json).unwrap();

    let solid_list: Vec<&str> = SYNTHETIC_BLOCKS[1..].to_vec();
    let motion_tag = serde_json::json!({ "values": solid_list }).to_string();
    fs::write(
        root.join("block-tags.json"),
        serde_json::json!({
            "minecraft:blocks_motion_in_heightmap": motion_tag,
            "minecraft:blocks_motion_in_heightmap_no_leaves": motion_tag,
            "minecraft:blocks_fluid_flow": motion_tag,
        })
        .to_string(),
    )
    .unwrap();

    let behaviour_blocks: Vec<serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .map(|name| serde_json::json!({ "name": name, "class": ["Block"] }))
        .collect();
    let behaviour_states: Vec<serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .map(|_| serde_json::json!([0, 0]))
        .collect();
    fs::write(
        root.join("block-behaviours.json"),
        serde_json::json!({
            "blocks": behaviour_blocks,
            "fluids": [],
            "states": behaviour_states,
        })
        .to_string(),
    )
    .unwrap();

    let registry_entries: serde_json::Map<String, serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .enumerate()
        .map(|(i, name)| ((*name).to_owned(), serde_json::json!({ "protocol_id": i })))
        .collect();
    fs::write(
        root.join("registries.json"),
        serde_json::json!({
            "minecraft:item": { "entries": registry_entries },
            "minecraft:block": { "entries": registry_entries },
            "minecraft:block_entity_type": {
                "entries": { "minecraft:chest": { "protocol_id": 0 } }
            },
        })
        .to_string(),
    )
    .unwrap();

    let gameplay_states: Vec<serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            serde_json::json!({
                "id": i,
                "item": name,
                "block_entity": *name == "minecraft:chest",
            })
        })
        .collect();
    fs::write(
        root.join("gameplay-facts.json"),
        serde_json::json!({ "states": gameplay_states }).to_string(),
    )
    .unwrap();

    let items: serde_json::Map<String, serde_json::Value> = SYNTHETIC_BLOCKS
        .iter()
        .map(|name| ((*name).to_owned(), serde_json::json!({})))
        .collect();
    fs::write(
        root.join("items.json"),
        serde_json::Value::Object(items).to_string(),
    )
    .unwrap();

    fs::write(root.join("data/minecraft/worldgen/biome/plains.json"), "{}").unwrap();
    fs::write(
        root.join("data/minecraft/tags/item/planks.json"),
        serde_json::json!({ "values": ["minecraft:oak_planks"] }).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("command-registries.json"),
        serde_json::json!({
            "minecraft:item": { "entries": SYNTHETIC_BLOCKS }
        })
        .to_string(),
    )
    .unwrap();

    let assets = Assets::load(root).unwrap();
    let registry = assets.registry;
    let tables = SaveTables::new(&assets);
    let biomes = Biomes::load_for_server(
        &horizon_client::resource_source::ResourceRoot::directory(root.to_path_buf()),
    )
    .unwrap();
    (registry, biomes, tables)
}

fn write_record(dir: &Path, file: &str, pos: (i32, i32), tag: &NamedTag) {
    let mut writer = RegionWriter::create(dir.join(file)).unwrap();
    let record = ChunkRecord::from_nbt(tag, Compression::Zlib, 0, Limits::saved()).unwrap();
    writer.write(ChunkPos::new(pos.0, pos.1), &record).unwrap();
    writer.finish().unwrap();
}

fn read_record(dir: &Path, file: &str, pos: (i32, i32)) -> NamedTag {
    RegionFile::open(dir.join(file))
        .unwrap()
        .read_nbt(ChunkPos::new(pos.0, pos.1))
        .unwrap()
        .unwrap()
}

fn populate_dimension(
    dir: &Path,
    shape: LevelShape,
    registry: &'static BlockRegistry,
    biomes: &Biomes,
    tables: &SaveTables,
    marker: i64,
) -> [NamedTag; 4] {
    let mut full = Chunk::with_layout(FULL_POS.0, FULL_POS.1, shape.column());
    let y = shape.min_y;
    let pos = (FULL_POS.0 * 16, y, FULL_POS.1 * 16);
    full.set(0, y, 0, 7); // minecraft:chest
    full.set(1, y, 0, 3); // minecraft:stone
    full.set_revised_block_entities(vec![(pos, BlockEntity::Chest(vec![None; 27]))], [None]);
    let extras = Arc::make_mut(full.saved.get_or_insert_with(Default::default));
    extras.last_update = marker;
    extras.block_ticks.push(SavedTick {
        kind: TickTypeId(3),
        pos: BlockPos::new(pos.0, pos.1, pos.2),
        delay: 5,
        priority: TickPriority::Normal,
    });
    let full_tag = save::encode_with(&full, registry, biomes, Some(tables), shape);

    let mut proto_col = Chunk::with_layout(PROTO_POS.0, PROTO_POS.1, shape.column());
    proto_col.set(2, y, 2, 3);
    let proto_tag = save::encode_proto(
        &SavedProto {
            column: proto_col,
            decorated: true,
            block_entities: Vec::new(),
            entities: Vec::new(),
        },
        registry,
        biomes,
        Some(tables),
        shape,
    );

    let entity_tag = NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            ("Position", Tag::IntArray(vec![ENTITY_POS.0, ENTITY_POS.1])),
            (
                "Entities",
                Tag::List(vec![Tag::compound([(
                    "id",
                    Tag::String("minecraft:pig".into()),
                )])]),
            ),
        ]),
    };

    let poi_tag = NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            (
                "Sections",
                Tag::compound([("0", Tag::compound([("Valid", Tag::Byte(1))]))]),
            ),
        ]),
    };

    write_record(dir, FULL_FILE, FULL_POS, &full_tag);
    write_record(dir, PROTO_FILE, PROTO_POS, &proto_tag);
    write_record(dir, ENTITY_FILE, ENTITY_POS, &entity_tag);
    write_record(dir, POI_FILE, POI_POS, &poi_tag);
    [full_tag, proto_tag, entity_tag, poi_tag]
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_horizon-client"))
        .args(args)
        .current_dir(cwd)
        .env("HORIZON_HOME", cwd.join("home"))
        .env("HORIZON_LAUNCHER_HOME", cwd.join("launcher"))
        .env("HORIZON_LAUNCHER_NO_SELF_UPDATE", "1")
        .env("XDG_DATA_HOME", cwd.join("xdg-data"))
        .env("XDG_CONFIG_HOME", cwd.join("xdg-config"))
        .env("HORIZON_NO_AUDIO", "1")
        .env_remove("HORIZON_SESSION_FILE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn convert_command_round_trips_synthetic_world_and_refuses_invalid_worlds() {
    let scratch = tempfile::tempdir().unwrap();
    let cwd = scratch.path();
    let resources = cwd.join("resources");
    let (registry, biomes, tables) = write_synthetic_resources(&resources);

    let world = cwd.join("world");
    let mut level = Level {
        name: "CLI Convert Test".into(),
        seed: 1337,
        ..Default::default()
    };
    level.write(&world).unwrap();
    level.write(&world).unwrap();
    assert!(world.join("level.dat_old").is_file());
    let original_level_bytes = fs::read(world.join("level.dat")).unwrap();

    let dims = [
        ("minecraft:overworld", LevelShape::OVERWORLD),
        ("minecraft:the_nether", LevelShape::NETHER),
        ("mod:realm/deep", LevelShape::OVERWORLD),
    ];
    let expected: Vec<_> = dims
        .iter()
        .enumerate()
        .map(|(i, &(id, shape))| {
            let dir = save::dimension_dir(&world, id);
            let records = populate_dimension(&dir, shape, registry, &biomes, &tables, i as i64 + 1);
            (id, records)
        })
        .collect();

    let res_str = resources.to_str().unwrap();
    let world_str = world.to_str().unwrap();

    // 1. Anvil -> native via the real executable.
    let to_native = run_cli(
        cwd,
        &[
            "--resources",
            res_str,
            "convert",
            world_str,
            "--into",
            "native",
            "--verify",
        ],
    );
    assert!(
        to_native.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&to_native.stdout),
        String::from_utf8_lossy(&to_native.stderr),
    );
    let stdout = String::from_utf8_lossy(&to_native.stdout);
    assert!(
        stdout.contains("Converted 3 dimension(s) to native"),
        "{stdout}"
    );
    assert!(
        stdout.contains("verified 12 records, 0 differences"),
        "{stdout}"
    );
    assert!(!world.join(CONVERT_JOURNAL).exists());
    assert!(!world.join("level.dat_old").exists());
    assert!(save::validate_native_guard(&world).is_ok());
    assert_eq!(
        fs::read(world.join(NATIVE_LEVEL)).unwrap(),
        original_level_bytes
    );
    assert_eq!(
        fs::read(world.join("level.dat.anvil.backup")).unwrap(),
        original_level_bytes
    );
    for (id, _) in &expected {
        let dir = save::dimension_dir(&world, id);
        assert!(dir.join(NATIVE_STORE).is_dir());
        assert!(dir.join("chunks.anvil.backup").is_dir());
    }

    // 2. Refusal when already in target format exits non-zero and writes no crash report.
    let already_native = run_cli(
        cwd,
        &[
            "--resources",
            res_str,
            "convert",
            world_str,
            "--into",
            "native",
        ],
    );
    assert!(!already_native.status.success());
    assert!(
        String::from_utf8_lossy(&already_native.stderr).contains("already in native format"),
        "{}",
        String::from_utf8_lossy(&already_native.stderr)
    );
    assert!(!cwd.join("home/crash-reports").exists());

    // 3. Native -> Anvil via the real executable.
    let to_anvil = run_cli(
        cwd,
        &[
            "--resources",
            res_str,
            "convert",
            world_str,
            "--into",
            "anvil",
            "--verify",
        ],
    );
    assert!(
        to_anvil.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&to_anvil.stdout),
        String::from_utf8_lossy(&to_anvil.stderr),
    );
    let stdout = String::from_utf8_lossy(&to_anvil.stdout);
    assert!(
        stdout.contains("Converted 3 dimension(s) to anvil"),
        "{stdout}"
    );
    assert!(
        stdout.contains("verified 12 records, 0 differences"),
        "{stdout}"
    );
    assert!(!world.join(CONVERT_JOURNAL).exists());
    assert!(!world.join(NATIVE_LEVEL).exists());
    assert_eq!(
        fs::read(world.join("level.dat")).unwrap(),
        original_level_bytes
    );
    assert_eq!(
        fs::read(world.join("level.horizon.dat.backup")).unwrap(),
        original_level_bytes
    );
    for (id, [full, proto, entity, poi]) in &expected {
        let dir = save::dimension_dir(&world, id);
        assert!(!dir.join(NATIVE_STORE).exists());
        assert!(dir.join("chunks.horizon.backup").is_dir());
        assert!(dir.join("chunks.anvil.backup").is_dir());
        assert_eq!(&read_record(&dir, FULL_FILE, FULL_POS), full, "{id} full");
        assert_eq!(
            &read_record(&dir, PROTO_FILE, PROTO_POS),
            proto,
            "{id} proto"
        );
        assert_eq!(
            &read_record(&dir, ENTITY_FILE, ENTITY_POS),
            entity,
            "{id} entity"
        );
        assert_eq!(&read_record(&dir, POI_FILE, POI_POS), poi, "{id} poi");
    }

    // 4. Refusal on a world with an older DataVersion exits non-zero.
    let old_world = cwd.join("old-world");
    let mut old_level = Level::default();
    old_level.write(&old_world).unwrap();
    let mut root = save::read_dat(&old_world.join("level.dat")).unwrap();
    if let Some(Tag::Compound(data)) = root.get_mut("Data") {
        data.insert("DataVersion".into(), Tag::Int(DATA_VERSION - 1));
    }
    save::write_level_dat(&old_world, root).unwrap();
    fs::create_dir_all(save::dimension_dir(&old_world, "minecraft:overworld").join("region"))
        .unwrap();
    let old_res = run_cli(
        cwd,
        &[
            "--resources",
            res_str,
            "convert",
            old_world.to_str().unwrap(),
            "--into",
            "native",
        ],
    );
    assert!(!old_res.status.success());
    assert!(
        String::from_utf8_lossy(&old_res.stderr).contains("open the world in Horizon first"),
        "{}",
        String::from_utf8_lossy(&old_res.stderr)
    );
}
