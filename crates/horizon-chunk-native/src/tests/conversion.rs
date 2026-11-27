use super::{SHAPE, TARGET, change, chunk, context, part, proto};
use crate::convert::{self, Format, Options, Outcome, Phase, Progress, convert_dimension};
use crate::{NativeBackend, STORE_DIR, factory};
use horizon_chunk_store::vfs::{RealVfs, SyncMode};
use horizon_client_lib::{
    assets::{Assets, Properties},
    biome::Biomes,
    containers::BlockEntity,
    save::{self, Backend, BackendContext, BackendRecord, SaveTables, SessionLock},
};
use horizon_core::{
    nbt::{Limits, NamedTag, Tag},
    position::{BlockPos, ChunkPos},
    ticks::{SavedTick, TickPriority, TickTypeId},
    version::DATA_VERSION,
};
use horizon_world::{
    compression::Compression,
    fluid::{ModFluidRules, ModFluidType, register_mod_fluid},
    region::{ChunkRecord, RegionFile, RegionWriter},
    registry::{BlockRegistry, BlockStateId},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

pub(super) const FULL_FILE: &str = "region/r.-1.0.mca";
pub(super) const PROTO_FILE: &str = "region/r.0.0.mca";
pub(super) const ENTITY_FILE: &str = "entities/r.1.0.mca";
pub(super) const POI_FILE: &str = "poi/r.-2.0.mca";
const EMPTY_FILE: &str = "region/r.10.10.mca";
pub(super) const PROTO: (i32, i32) = (4, 4);
pub(super) const ENTITY: (i32, i32) = (33, 4);
pub(super) const POI: (i32, i32) = (-33, 4);

pub(super) fn tables() -> BackendContext<'static> {
    static TABLES: OnceLock<SaveTables> = OnceLock::new();
    let mut context = context();
    context.tables = Some(TABLES.get_or_init(|| save_tables(context.registry)));
    context
}

fn save_tables(registry: &'static BlockRegistry) -> SaveTables {
    SaveTables::new(&Assets {
        registry,
        properties: Properties::for_tests(&[
            (true, false, false, false),
            (false, false, true, true),
            (false, false, true, true),
            (false, false, true, true),
            (false, false, true, true),
        ]),
        material_states: [BlockStateId(0); 6],
        blocks_fluid_flow: Default::default(),
    })
}

pub(super) fn write(root: &Path, name: &str, pos: (i32, i32), tag: &NamedTag) {
    let mut writer = RegionWriter::create(root.join(name)).unwrap();
    writer
        .write(ChunkPos::new(pos.0, pos.1), &compressed(tag))
        .unwrap();
    writer.finish().unwrap();
}

fn compressed(tag: &NamedTag) -> ChunkRecord {
    ChunkRecord::from_nbt(tag, Compression::Zlib, 0, Limits::saved()).unwrap()
}

pub(super) fn read(root: &Path, name: &str, pos: (i32, i32)) -> NamedTag {
    read_at(root, name, pos).unwrap()
}

fn read_at(root: &Path, name: &str, pos: (i32, i32)) -> Option<NamedTag> {
    RegionFile::open(root.join(name))
        .unwrap()
        .read_nbt(ChunkPos::new(pos.0, pos.1))
        .unwrap()
}

pub(super) fn tag(fields: impl IntoIterator<Item = (&'static str, Tag)>) -> NamedTag {
    NamedTag {
        name: "".into(),
        tag: Tag::compound(fields),
    }
}

fn fixture(root: &Path) -> [NamedTag; 4] {
    let context = tables();
    let mut full = chunk(TARGET, 1);
    let y = full.min_y();
    let pos = (TARGET.0 * 16, y, TARGET.1 * 16);
    full.set(0, y, 0, 2);
    full.set_revised_block_entities(vec![(pos, BlockEntity::Chest(vec![None; 27]))], [None]);
    let extras = Arc::make_mut(full.saved.get_or_insert_with(Default::default));
    extras.block_ticks.push(SavedTick {
        kind: TickTypeId(1),
        pos: BlockPos::new(pos.0, pos.1, pos.2),
        delay: 8,
        priority: TickPriority::Normal,
    });
    extras.fluid_ticks.push(SavedTick {
        kind: TickTypeId(1),
        pos: BlockPos::new(pos.0, pos.1, pos.2),
        delay: 3,
        priority: TickPriority::Normal,
    });
    let mut full = save::encode_with(
        &full,
        context.registry,
        context.biomes,
        context.tables,
        SHAPE,
    );
    let Some(Tag::List(entities)) = full.tag.get_mut("block_entities") else {
        panic!("expected block entities");
    };
    let Tag::Compound(fields) = &mut entities[0] else {
        panic!("expected block entity compound");
    };
    fields.insert(
        "horizon:attachments".into(),
        Tag::compound([("test", Tag::compound([("marker", Tag::Int(7))]))]),
    );
    let proto = proto(chunk(PROTO, 2));
    let entity = tag([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        ("Position", Tag::IntArray(vec![ENTITY.0, ENTITY.1])),
        (
            "Entities",
            Tag::List(vec![Tag::compound([(
                "id",
                Tag::String("minecraft:pig".into()),
            )])]),
        ),
    ]);
    let poi = tag([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        (
            "Sections",
            Tag::compound([("0", Tag::compound([("Valid", Tag::Byte(1))]))]),
        ),
    ]);
    for (file, pos, tag) in [
        (FULL_FILE, TARGET, &full),
        (PROTO_FILE, PROTO, &proto),
        (ENTITY_FILE, ENTITY, &entity),
        (POI_FILE, POI, &poi),
    ] {
        write(root, file, pos, tag);
    }
    fs::File::create(root.join(EMPTY_FILE)).unwrap();
    [full, proto, entity, poi]
}

fn run(root: &Path, into: Format) -> Outcome {
    convert_dimension(root, into, &tables(), Options::default(), |_| {}).unwrap()
}

#[test]
fn round_trip_preserves_full_proto_entities_and_poi() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let [full, proto, entity, poi] = fixture(root);
    for field in ["block_entities", "block_ticks", "fluid_ticks"] {
        assert!(
            matches!(full.tag.get(field), Some(Tag::List(items)) if !items.is_empty()),
            "missing fixture {field}"
        );
    }
    assert!(full.tag.get("Heightmaps").is_some());
    let mut progress = Vec::new();
    let outcome = convert_dimension(
        root,
        Format::Native,
        &tables(),
        Options::default(),
        |entry| progress.push(entry),
    )
    .unwrap();
    let Outcome::Converted(report) = outcome else {
        panic!("conversion did not run")
    };
    assert_eq!(
        (
            report.native_chunks,
            report.nbt_chunks,
            report.entities,
            report.poi
        ),
        (1, 1, 1, 1)
    );
    assert!(report.bytes_before > 0 && report.bytes_after > 0);
    assert_eq!(
        progress.first(),
        Some(&Progress {
            phase: Phase::Write,
            done: 0,
            total: 4
        })
    );
    assert_eq!(
        progress.last(),
        Some(&Progress {
            phase: Phase::Verify,
            done: 4,
            total: 4
        })
    );
    let recovered_from_native = run(root, Format::Anvil);
    let Outcome::Converted(reverse) = recovered_from_native else {
        panic!("reverse conversion did not run")
    };
    assert_eq!(
        (
            reverse.native_chunks,
            reverse.nbt_chunks,
            reverse.entities,
            reverse.poi
        ),
        (1, 1, 1, 1)
    );
    assert!(root.join("chunks.anvil.backup").join(EMPTY_FILE).is_file());
    assert!(root.join("chunks.horizon.backup").join(STORE_DIR).is_dir());
    assert_eq!(read(root, FULL_FILE, TARGET), full);
    assert_eq!(read(root, PROTO_FILE, PROTO), proto);
    assert_eq!(read(root, ENTITY_FILE, ENTITY), entity);
    assert_eq!(read(root, POI_FILE, POI), poi);
}

#[test]
fn empty_anvil_export_stays_anvil_even_with_native_default() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join("region")).unwrap();
    fs::File::create(root.join(EMPTY_FILE)).unwrap();
    run(root, Format::Native);
    let Outcome::Converted(report) = run(root, Format::Anvil) else {
        panic!("expected new conversion");
    };
    assert_eq!(report.verified(), 0);
    assert!(factory()(root, root, SHAPE).unwrap().is_none());
    assert!(root.join("chunks.anvil.backup").join(EMPTY_FILE).is_file());
}

#[test]
fn upgrades_117_chunk_and_proto_with_the_saved_version() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    fs::File::create(world.join("level.dat")).unwrap();
    fs::File::create(world.join("session.lock")).unwrap();
    let dimension = world.join("dimensions/minecraft/overworld");
    let root = dimension.as_path();
    write(
        root,
        FULL_FILE,
        TARGET,
        &legacy_chunk(TARGET, "full", Some(vec![0; 256])),
    );
    write(
        root,
        PROTO_FILE,
        PROTO,
        &legacy_chunk(PROTO, "carvers", None),
    );
    let Outcome::Converted(report) = run(root, Format::Native) else {
        panic!("expected new conversion")
    };
    assert_eq!((report.native_chunks, report.nbt_chunks), (1, 1));
    run(root, Format::Anvil);
    for (file, pos) in [(FULL_FILE, TARGET), (PROTO_FILE, PROTO)] {
        let output = read(root, file, pos);
        assert_eq!(output.tag.get("DataVersion"), Some(&Tag::Int(DATA_VERSION)));
        assert!(output.tag.get("Level").is_none());
    }
    let full = save::decode_saved_full(&read(root, FULL_FILE, TARGET), &tables()).unwrap();
    assert_eq!(full.block(0, 0, 0), BlockStateId(1));
}

fn legacy_chunk(pos: (i32, i32), status: &str, words: Option<Vec<i64>>) -> NamedTag {
    let mut section = vec![
        ("Y", Tag::Byte(0)),
        (
            "Palette",
            Tag::List(vec![Tag::compound([(
                "Name",
                Tag::String("minecraft:stone".into()),
            )])]),
        ),
    ];
    if let Some(words) = words {
        section.push(("BlockStates", Tag::LongArray(words)));
    }
    tag([
        ("DataVersion", Tag::Int(2730)),
        (
            "Level",
            Tag::compound([
                ("xPos", Tag::Int(pos.0)),
                ("zPos", Tag::Int(pos.1)),
                ("Status", Tag::String(status.into())),
                (
                    "Sections",
                    Tag::List(if status == "full" {
                        vec![Tag::compound(section)]
                    } else {
                        Vec::new()
                    }),
                ),
            ]),
        ),
    ])
}

#[test]
fn rejects_invalid_legacy_block_data_before_the_fixer_can_replace_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(root, FULL_FILE, TARGET, &legacy_chunk(TARGET, "full", None));
    let before = fs::read(root.join(FULL_FILE)).unwrap();
    failure(root, Format::Native, "invalid legacy packed block data");
    assert_eq!(fs::read(root.join(FULL_FILE)).unwrap(), before);
    assert!(!root.join(STORE_DIR).exists());
}

#[test]
fn validates_117_biomes_before_the_fixer_can_replace_them() {
    for (biomes, valid) in [
        (Tag::IntArray(vec![1; 1024]), true),
        (Tag::ByteArray(vec![1; 1024]), true),
        (Tag::IntArray(vec![1; 256]), false),
        (Tag::String("not a biome array".into()), false),
        (Tag::IntArray(vec![176; 1024]), false),
        (Tag::IntArray(vec![257; 1024]), false),
        (Tag::IntArray(vec![-255; 1024]), false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mut chunk = legacy_chunk(TARGET, "full", Some(vec![0; 256]));
        let Some(Tag::Compound(level)) = chunk.tag.get_mut("Level") else {
            panic!("expected a legacy Level")
        };
        level.insert("Biomes".into(), biomes);
        write(root, FULL_FILE, TARGET, &chunk);
        if valid {
            run(root, Format::Native);
        } else {
            let before = fs::read(root.join(FULL_FILE)).unwrap();
            failure(root, Format::Native, "invalid legacy Biomes array");
            assert_eq!(fs::read(root.join(FULL_FILE)).unwrap(), before);
            assert!(!root.join(STORE_DIR).exists());
        }
    }
}

#[test]
fn refuses_legacy_layout_without_touching_the_source() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    fs::File::create(world.join("level.dat")).unwrap();
    fs::File::create(world.join("session.lock")).unwrap();
    for root in [world.to_owned(), world.join("DIM-1"), world.join("DIM1")] {
        fixture(&root);
        let before = fs::read(root.join(FULL_FILE)).unwrap();
        failure(&root, Format::Native, "open the world in Horizon once");
        assert_eq!(fs::read(root.join(FULL_FILE)).unwrap(), before);
        assert!(!root.join(STORE_DIR).exists());
        assert!(!root.join("chunks.anvil.backup").exists());
    }
}

fn first_section(root: &mut Tag) -> &mut Tag {
    let Tag::List(sections) = root.get_mut("sections").unwrap() else {
        panic!("expected sections");
    };
    &mut sections[0]
}

fn palette<'a>(section: &'a mut Tag, container: &str) -> &'a mut Vec<Tag> {
    let Some(Tag::List(palette)) = section
        .get_mut(container)
        .and_then(|tag| tag.get_mut("palette"))
    else {
        panic!("expected {container} palette");
    };
    palette
}

#[test]
fn rejects_lossy_full_anvil_decodes() {
    type Corruption = (&'static str, fn(&mut Tag));
    let cases: [Corruption; 11] = [
        ("unknown block state test:missing", |root| {
            palette(first_section(root), "block_states")[0] = Tag::String("test:missing".into());
        }),
        ("unresolved properties", |root| {
            palette(first_section(root), "block_states")[0] = Tag::compound([
                ("id", Tag::String("minecraft:stone".into())),
                (
                    "properties",
                    Tag::compound([("missing", Tag::String("true".into()))]),
                ),
            ]);
        }),
        ("unknown biome test:missing", |root| {
            palette(first_section(root), "biomes")[0] = Tag::String("test:missing".into());
        }),
        ("block_states: invalid packed data", |root| {
            let Tag::LongArray(data) = first_section(root)
                .get_mut("block_states")
                .unwrap()
                .get_mut("data")
                .unwrap()
            else {
                panic!("expected packed block data");
            };
            data[0] |= 15;
        }),
        ("biomes: invalid packed data", |root| {
            palette(first_section(root), "biomes").push(Tag::String("minecraft:plains".into()));
        }),
        ("duplicate section Y", |root| {
            let Tag::List(sections) = root.get_mut("sections").unwrap() else {
                panic!("expected sections");
            };
            sections.push(sections[0].clone());
        }),
        ("outside the dimension height", |root| {
            *first_section(root).get_mut("Y").unwrap() = Tag::Byte(100);
        }),
        ("tick outside its chunk", |root| {
            let Tag::List(ticks) = root.get_mut("block_ticks").unwrap() else {
                panic!("expected ticks");
            };
            *ticks[0].get_mut("x").unwrap() = Tag::Int(0);
        }),
        ("unknown tick id test:missing", |root| {
            let Tag::List(ticks) = root.get_mut("fluid_ticks").unwrap() else {
                panic!("expected ticks");
            };
            *ticks[0].get_mut("i").unwrap() = Tag::String("test:missing".into());
        }),
        ("block entity test:missing", |root| {
            let Tag::List(entities) = root.get_mut("block_entities").unwrap() else {
                panic!("expected block entities");
            };
            let mut duplicate = entities[0].clone();
            *duplicate.get_mut("id").unwrap() = Tag::String("test:missing".into());
            entities.push(duplicate);
        }),
        ("invalid structure reference", |root| {
            *root
                .get_mut("structures")
                .unwrap()
                .get_mut("References")
                .unwrap() = Tag::compound([
                ("test:kept", Tag::LongArray(vec![0])),
                ("test:dropped", Tag::Int(1)),
            ]);
        }),
    ];
    for (reason, corrupt) in cases {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let [mut full, ..] = fixture(root);
        corrupt(&mut full.tag);
        let context = tables();
        assert!(
            save::decode_saved_full(&full, &context).is_some(),
            "tolerant load: {reason}"
        );
        let file = root.join(FULL_FILE);
        let mut writable = RegionFile::open_writable(&file, false).unwrap();
        writable
            .write(ChunkPos::new(TARGET.0, TARGET.1), &compressed(&full))
            .unwrap();
        writable.sync().unwrap();
        drop(writable);
        let before = fs::read(&file).unwrap();
        let error = convert_dimension(root, Format::Native, &context, Options::default(), |_| {})
            .expect_err(reason);
        assert!(error.to_string().starts_with("region (-2, 3): "), "{error}");
        assert!(
            error.to_string().contains(reason),
            "expected {reason}, got {error}"
        );
        assert_eq!(fs::read(&file).unwrap(), before);
        assert!(!root.join(STORE_DIR).exists());
        assert!(!root.join("chunks.anvil.backup").exists());
    }
}

#[test]
fn unknown_ids_that_stay_in_nbt_survive_conversion() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let [mut full, ..] = fixture(root);
    let Tag::List(entities) = full.tag.get_mut("block_entities").unwrap() else {
        panic!("expected block entities");
    };
    *entities[0].get_mut("id").unwrap() = Tag::String("test:missing".into());
    *full.tag.get_mut("structures").unwrap() = Tag::compound([
        (
            "References",
            Tag::compound([("test:unknown", Tag::LongArray(vec![0]))]),
        ),
        (
            "starts",
            Tag::compound([("test:unknown", Tag::compound([("custom", Tag::Int(7))]))]),
        ),
    ]);
    let mut file = RegionFile::open_writable(root.join(FULL_FILE), false).unwrap();
    file.write(ChunkPos::new(TARGET.0, TARGET.1), &compressed(&full))
        .unwrap();
    file.sync().unwrap();
    drop(file);
    run(root, Format::Native);
    run(root, Format::Anvil);
    let converted = read(root, FULL_FILE, TARGET);
    for key in ["block_entities", "structures"] {
        assert_eq!(converted.tag.get(key), full.tag.get(key));
    }
}

fn block_entity_at(
    id: &str,
    offset: i32,
    fields: impl IntoIterator<Item = (&'static str, Tag)>,
) -> Tag {
    Tag::compound(
        [
            ("id", Tag::String(id.into())),
            ("x", Tag::Int(TARGET.0 * 16 + offset)),
            ("y", Tag::Int(SHAPE.min_y)),
            ("z", Tag::Int(TARGET.1 * 16)),
            ("components", Tag::Compound(Default::default())),
            ("keepPacked", Tag::Byte(0)),
        ]
        .into_iter()
        .chain(fields),
    )
}

fn entity_chunk(root: &Path, blocks: &[&str], entities: Vec<Tag>, carving_mask: bool) {
    let context = tables();
    let mut column = chunk(TARGET, 1);
    for (offset, id) in blocks.iter().enumerate() {
        let state = context.registry.default_state(id).unwrap();
        column.set(offset as i32, SHAPE.min_y, 0, state.0);
    }
    let mut source = save::encode_with(
        &column,
        context.registry,
        context.biomes,
        context.tables,
        SHAPE,
    );
    let Tag::Compound(fields) = &mut source.tag else {
        panic!("expected a chunk compound");
    };
    fields.insert("block_entities".into(), Tag::List(entities));
    if carving_mask {
        fields.insert("CarvingMask".into(), Tag::LongArray(vec![15]));
    }
    write(root, FULL_FILE, TARGET, &source);
}

#[test]
fn comparator_and_unknown_raw_nbt_survive_decoded_entities_reordering() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let comparator = block_entity_at("minecraft:comparator", 0, [("OutputSignal", Tag::Int(0))]);
    let raw = block_entity_at("test:unregistered", 1, [("opaque", Tag::Int(41))]);
    let chest = block_entity_at("minecraft:chest", 2, [("Items", Tag::List(vec![]))]);
    entity_chunk(
        root,
        &["minecraft:comparator", "minecraft:chest", "minecraft:chest"],
        vec![comparator.clone(), raw.clone(), chest],
        false,
    );
    run(root, Format::Native);
    run(root, Format::Anvil);
    let output = read(root, FULL_FILE, TARGET);
    let Some(Tag::List(entities)) = output.tag.get("block_entities") else {
        panic!("expected block entities");
    };
    assert_eq!(entities.len(), 3);
    assert_eq!(
        save::text(entities[0].get("id")).as_deref(),
        Some("minecraft:chest")
    );
    assert_eq!(entities[1..], [comparator, raw]);
}

#[test]
fn trial_spawner_keeps_named_poison_skeleton_configs() {
    use horizon_client_lib::mobs::trial_spawner;

    let directory = tempfile::tempdir().unwrap();
    let resources = directory.path().join("resources");
    let configs =
        resources.join("data/minecraft/trial_spawner/trial_chamber/ranged/poison_skeleton");
    fs::create_dir_all(&configs).unwrap();
    fs::write(configs.join("normal.json"), "{}").unwrap();
    fs::write(configs.join("ominous.json"), r#"{"spawn_range":5}"#).unwrap();
    trial_spawner::load_registry(&resources);

    let root = directory.path().join("dimension");
    let spawner = block_entity_at(
        "minecraft:trial_spawner",
        0,
        [
            (
                "normal_config",
                Tag::String("minecraft:trial_chamber/ranged/poison_skeleton/normal".into()),
            ),
            (
                "ominous_config",
                Tag::String("minecraft:trial_chamber/ranged/poison_skeleton/ominous".into()),
            ),
        ],
    );
    entity_chunk(
        &root,
        &["minecraft:trial_spawner"],
        vec![spawner.clone()],
        false,
    );
    run(&root, Format::Native);
    run(&root, Format::Anvil);
    let output = read(&root, FULL_FILE, TARGET);
    assert_eq!(
        output.tag.get("block_entities"),
        Some(&Tag::List(vec![spawner]))
    );
}

fn refuses_unresolved_block_entity(id: &str, entity: Tag, context: &BackendContext<'_>) {
    let directory = tempfile::tempdir().unwrap();
    let anvil = directory.path().join("anvil");
    entity_chunk(&anvil, &[id], vec![entity.clone()], false);
    let native = directory.path().join("native");
    let backend = NativeBackend::open(
        Arc::new(RealVfs::new(SyncMode::Fsync)),
        &native.join(STORE_DIR),
        SHAPE,
        Arc::default(),
    )
    .unwrap();
    let mut full = chunk(TARGET, 1);
    let state = context.registry.default_state(id).unwrap();
    full.set(0, SHAPE.min_y, 0, state.0);
    Arc::make_mut(full.saved.as_mut().unwrap())
        .block_entities
        .push(entity.clone());
    backend
        .write(
            "region",
            &[(TARGET, BackendRecord::Chunk(&full, tables(), None))],
        )
        .unwrap();
    let raw = backend
        .read_tag("region", TARGET.0, TARGET.1)
        .unwrap()
        .unwrap();
    assert_eq!(
        raw.tag.get("block_entities"),
        Some(&Tag::List(vec![entity]))
    );
    drop(backend);

    for (root, into) in [(&anvil, Format::Native), (&native, Format::Anvil)] {
        let result = convert_dimension(root, into, context, Options::default(), |_| {});
        assert!(
            matches!(&result, Err(error) if error.to_string().contains(&format!("block entity {id}"))),
            "conversion to {into:?} should refuse {id}: {result:?}"
        );
    }
    assert!(anvil.join(FULL_FILE).is_file());
    assert!(native.join(STORE_DIR).is_dir());
    assert!(!anvil.join(STORE_DIR).exists());
    assert!(!native.join("region").exists());
}

#[test]
fn refuses_trial_spawner_with_missing_config_in_both_directions() {
    let id = "minecraft:trial_spawner";
    let entity = block_entity_at(
        id,
        0,
        [("normal_config", Tag::String("test:missing_config".into()))],
    );
    refuses_unresolved_block_entity(id, entity, &tables());
}

#[test]
fn refuses_chest_lock_with_missing_item_tag_in_both_directions() {
    let id = "minecraft:chest";
    let context = context();
    let save_tables = save_tables(context.registry);
    save_tables.install_component_item_tags(&["minecraft:logs".into()]);
    let context = BackendContext {
        tables: Some(&save_tables),
        ..context
    };
    let components = Tag::compound([(
        "minecraft:lock",
        Tag::compound([("items", Tag::String("#test:keys".into()))]),
    )]);
    let mut entity = block_entity_at(id, 0, [("Items", Tag::List(vec![]))]);
    *entity.get_mut("components").unwrap() = components;
    refuses_unresolved_block_entity(id, entity, &context);
}

#[test]
fn obsolete_full_chunk_carving_mask_does_not_block_conversion() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    entity_chunk(root, &[], vec![], true);
    run(root, Format::Native);
    run(root, Format::Anvil);
    assert!(
        read(root, FULL_FILE, TARGET)
            .tag
            .get("CarvingMask")
            .is_none()
    );
}

#[test]
fn damaged_anvil_record_is_not_skipped_or_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fixture(root);
    let path = root.join(FULL_FILE);
    let clean = fs::read(&path).unwrap();
    for (offset, replacement, error) in [
        (4 * 126, 255, "invalid Anvil sector"),
        (8192 + 4, 99, "unsupported region compression ID 99"),
    ] {
        let mut damaged = clean.clone();
        damaged[offset] = replacement;
        fs::write(&path, &damaged).unwrap();
        let fault = convert_dimension(root, Format::Native, &tables(), Options::default(), |_| {})
            .unwrap_err();
        assert!(fault.to_string().contains(error), "{fault}");
        assert_eq!(fs::read(&path).unwrap(), damaged);
        assert!(!root.join(STORE_DIR).exists());
        assert!(!root.join("chunks.anvil.backup").exists());
    }
}

fn failure(root: &Path, into: Format, expected: &str) {
    let error = convert_dimension(root, into, &tables(), Options::default(), |_| {}).unwrap_err();
    assert!(error.to_string().contains(expected), "{error}");
}

#[test]
fn refuses_a_world_session_lock_and_a_factory_lease() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let root = world.join("dimensions/minecraft/overworld");
    fixture(&root);
    fs::File::create(world.join("level.dat")).unwrap();
    let lock = SessionLock::acquire(world).unwrap();
    failure(&root, Format::Native, "already open");
    drop(lock);
    run(&root, Format::Native);
    fs::remove_file(world.join("level.dat")).unwrap();
    save::Level::default().write_new_native(world).unwrap();
    let backend = factory()(world, &root, SHAPE).unwrap().unwrap();
    failure(&root, Format::Anvil, "already open");
    drop(backend);
    run(&root, Format::Anvil);
}

#[test]
fn nested_dimension_uses_the_actual_world_lock() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let root = world.join("dimensions/mod/realm/dimensions/zone/deep");
    fixture(&root);
    fs::File::create(world.join("level.horizon.dat")).unwrap();
    let lock = SessionLock::acquire(world).unwrap();
    failure(&root, Format::Native, "already open");
    drop(lock);
    assert_eq!(
        convert::dimension_id(&root).unwrap().as_deref(),
        Some("mod:realm/dimensions/zone/deep")
    );
    assert!(!root.join("session.lock").exists());
    run(&root, Format::Native);
}

#[test]
fn world_lock_is_used_during_the_level_dat_rotation() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let root = world.join("dimensions/minecraft/overworld");
    fixture(&root);
    let _lock = SessionLock::acquire(world).unwrap();
    let old = world.join("level.dat_old");
    fs::File::create(&old).unwrap();
    failure(&root, Format::Native, "already open");
    fs::remove_file(&old).unwrap();
    failure(&root, Format::Native, "already open");
    assert!(!root.join("session.lock").exists());
    assert!(!root.join(STORE_DIR).exists());
}

#[test]
fn refuses_ambiguous_world_roots() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let nested = world.join("dimensions/mod/realm");
    let root = nested.join("dimensions/zone/deep");
    fixture(&root);
    fs::File::create(world.join("level.dat")).unwrap();
    fs::File::create(nested.join("level.horizon.dat")).unwrap();
    failure(&root, Format::Native, "ambiguous dimension path");
    #[cfg(unix)]
    {
        let aliases = tempfile::tempdir().unwrap();
        let alias = aliases.path().join("alias");
        std::os::unix::fs::symlink(nested, &alias).unwrap();
        failure(
            &alias.join("dimensions/zone/deep"),
            Format::Native,
            "ambiguous dimension path",
        );
    }
}

#[cfg(unix)]
#[test]
fn refuses_leaf_and_intermediate_symlinks_below_the_world_root() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let world = directory.path().join("world");
    let outside = directory.path().join("outside");
    let target = outside.join("realm");
    fixture(&target);
    let dimensions = world.join("dimensions");
    fs::create_dir_all(dimensions.join("mod")).unwrap();
    fs::File::create(world.join("level.dat")).unwrap();
    let _lock = SessionLock::acquire(&world).unwrap();
    symlink(&target, dimensions.join("mod/realm")).unwrap();
    symlink(&outside, dimensions.join("other")).unwrap();
    for root in [dimensions.join("mod/realm"), dimensions.join("other/realm")] {
        failure(&root, Format::Native, "symlink below the world root");
        assert!(!target.join("session.lock").exists());
        assert!(!target.join(STORE_DIR).exists());
    }
}

#[test]
fn refuses_mixed_storage_and_occupied_output() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fixture(root);
    fs::create_dir(root.join(STORE_DIR)).unwrap();
    failure(root, Format::Native, "both native and Anvil");
    failure(root, Format::Anvil, "both native and Anvil");
    fs::remove_dir(root.join(STORE_DIR)).unwrap();
    fs::create_dir(root.join("chunks.anvil.backup")).unwrap();
    failure(root, Format::Native, "output already exists");
    fs::remove_dir(root.join("chunks.anvil.backup")).unwrap();
    run(root, Format::Native);
    failure(root, Format::Native, "output already exists");
    fs::create_dir(root.join("poi")).unwrap();
    failure(root, Format::Anvil, "output already exists");
}

#[test]
#[ignore = "daily"]
fn refuses_a_native_store_written_with_a_different_registry() {
    if let Some(root) = std::env::var_os("HORIZON_CONVERT_FLUID_MISMATCH") {
        register_mod_fluid(ModFluidType {
            id: "test:oil".into(),
            flowing_id: "test:flowing_oil".into(),
            bucket: None,
            rules: ModFluidRules {
                tick_delay: 20,
                drop_off: 2,
                slope_find_distance: 2,
                converts_to_source: false,
            },
        })
        .unwrap();
        failure(Path::new(&root), Format::Anvil, "fluid table mismatch");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fixture(root);
    run(root, Format::Native);
    let (registry, _) = BlockRegistry::from_facts_json_bytes(
        br#"{"states":[
        ["minecraft:air",true,false,"",{"id":"minecraft:air"}],
        ["minecraft:chest",false,false,"",{"id":"minecraft:chest"}],
        ["minecraft:stone",false,false,"",{"id":"minecraft:stone"}]
    ],"defaults":{"minecraft:air":0,"minecraft:chest":1,"minecraft:stone":2}}"#,
    )
    .unwrap();
    let wrong = BackendContext {
        registry: &registry,
        ..tables()
    };
    let error =
        convert_dimension(root, Format::Anvil, &wrong, Options::default(), |_| {}).unwrap_err();
    assert!(
        error.to_string().contains("block state table mismatch"),
        "{error}"
    );
    assert!(root.join(STORE_DIR).is_dir());
    assert!(!root.join("region").exists());
    assert!(!root.join("chunks.horizon.backup").exists());

    let resources = tempfile::tempdir().unwrap();
    let biomes = resources.path().join("data/minecraft/worldgen/biome");
    fs::create_dir_all(&biomes).unwrap();
    fs::write(biomes.join("plains.json"), "{}").unwrap();
    fs::write(biomes.join("desert.json"), "{}").unwrap();
    let biomes = Biomes::load_for_server(
        &horizon_assets::resource_source::ResourceRoot::directory(resources.path().to_owned()),
    )
    .unwrap();
    let wrong = BackendContext {
        biomes: &biomes,
        ..tables()
    };
    let error =
        convert_dimension(root, Format::Anvil, &wrong, Options::default(), |_| {}).unwrap_err();
    assert!(
        error.to_string().contains("biome table mismatch"),
        "{error}"
    );

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--include-ignored",
            "--exact",
            "tests::conversion::refuses_a_native_store_written_with_a_different_registry",
        ])
        .env("HORIZON_CONVERT_FLUID_MISMATCH", root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!root.join("region").exists());
}

#[test]
fn exports_the_current_native_chunk_with_its_delta() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let backend = NativeBackend::open(
        Arc::new(RealVfs::new(SyncMode::Fsync)),
        &root.join(STORE_DIR),
        SHAPE,
        Arc::default(),
    )
    .unwrap();
    let mut full = chunk(TARGET, 1);
    backend
        .write(
            "region",
            &[(TARGET, BackendRecord::Chunk(&full, tables(), None))],
        )
        .unwrap();
    change(&mut full, 2);
    backend
        .write(
            "region",
            &[(TARGET, BackendRecord::Chunk(&full, tables(), None))],
        )
        .unwrap();
    assert!(backend.store.contains_key(part(TARGET)).unwrap());
    drop(backend);
    run(root, Format::Anvil);
    let context = tables();
    assert_eq!(
        read(root, FULL_FILE, TARGET),
        save::encode_with(
            &full,
            context.registry,
            context.biomes,
            context.tables,
            SHAPE
        )
    );
}

#[test]
fn anvil_verification_rejects_a_tick_that_save_dir_would_drop() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let backend = NativeBackend::open(
        Arc::new(RealVfs::new(SyncMode::Fsync)),
        &root.join(STORE_DIR),
        SHAPE,
        Arc::default(),
    )
    .unwrap();
    let mut full = chunk(TARGET, 1);
    Arc::make_mut(full.saved.as_mut().unwrap())
        .block_ticks
        .push(SavedTick {
            kind: TickTypeId(1),
            pos: BlockPos::new(0, 0, 0),
            delay: 8,
            priority: TickPriority::Normal,
        });
    backend
        .write(
            "region",
            &[(TARGET, BackendRecord::Chunk(&full, tables(), None))],
        )
        .unwrap();
    drop(backend);
    failure(
        root,
        Format::Anvil,
        "vanilla NBT differs after loading staged Anvil",
    );
    assert!(root.join(STORE_DIR).exists());
    assert!(!root.join("region").exists());
    assert!(!root.join("chunks.horizon.backup").exists());
}

#[test]
fn verification_refuses_changed_nbt_in_either_direction() {
    for into in [Format::Native, Format::Anvil] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fixture(root);
        if into == Format::Anvil {
            run(root, Format::Native);
        }
        let error = convert::convert_inner(
            root,
            into,
            &tables(),
            Options { keep_staging: true },
            |_| {},
            |stage| {
                let changed = tag([
                    ("DataVersion", Tag::Int(DATA_VERSION)),
                    ("Entities", Tag::List(Vec::new())),
                ]);
                match into {
                    Format::Native => {
                        let backend = NativeBackend::open(
                            Arc::new(RealVfs::new(SyncMode::Fsync)),
                            &stage.join(STORE_DIR),
                            SHAPE,
                            Arc::default(),
                        )?;
                        backend.write("entities", &[(ENTITY, BackendRecord::Tag(&changed))])?;
                    }
                    Format::Anvil => {
                        let mut file = RegionFile::open_writable(stage.join(ENTITY_FILE), false)?;
                        file.write(ChunkPos::new(ENTITY.0, ENTITY.1), &compressed(&changed))?;
                        file.sync()?;
                    }
                }
                Ok(())
            },
            || {},
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("verification failed: vanilla NBT differs"),
            "{error}"
        );
        assert!(error.to_string().contains("staging retained at"));
        if into == Format::Anvil {
            save::Level::default().write_new_native(root).unwrap();
        }
        assert_eq!(
            factory()(root, root, SHAPE).unwrap().is_some(),
            into == Format::Anvil
        );
    }
}

#[test]
fn crash_child() {
    let Some(root) = std::env::var_os("HORIZON_CONVERT_CRASH_ROOT").map(PathBuf::from) else {
        return;
    };
    let into = match std::env::var("HORIZON_CONVERT_CRASH_INTO")
        .unwrap()
        .as_str()
    {
        "Native" => Format::Native,
        "Anvil" => Format::Anvil,
        _ => unreachable!(),
    };
    let crash: usize = std::env::var("HORIZON_CONVERT_CRASH_AT")
        .unwrap()
        .parse()
        .unwrap();
    let mut step = 0;
    convert::convert_inner(
        &root,
        into,
        &tables(),
        Options::default(),
        |_| {},
        |_| {
            if crash == 0 {
                std::process::abort();
            }
            Ok(())
        },
        || {
            step += 1;
            if step == crash {
                std::process::abort();
            }
        },
    )
    .unwrap();
    assert_eq!(step, 20);
}

#[test]
#[ignore = "daily"]
#[cfg(unix)]
fn process_abort_at_every_switch_boundary_recovers_both_ways() {
    use std::{os::unix::process::ExitStatusExt, process::Command};
    for into in [Format::Native, Format::Anvil] {
        for crash in 0..=21 {
            let directory = tempfile::tempdir().unwrap();
            let world = directory.path();
            let root = world.join("dimensions/minecraft/overworld");
            let [full, ..] = fixture(&root);
            drop(SessionLock::acquire(world).unwrap());
            if into == Format::Anvil {
                run(&root, Format::Native);
            }
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--include-ignored",
                    "--exact",
                    "tests::conversion::crash_child",
                ])
                .env("HORIZON_CONVERT_CRASH_ROOT", &root)
                .env("HORIZON_CONVERT_CRASH_INTO", format!("{into:?}"))
                .env("HORIZON_CONVERT_CRASH_AT", crash.to_string())
                .output()
                .unwrap();
            if crash == 21 {
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stdout)
                );
            } else {
                assert_eq!(
                    output.status.signal(),
                    Some(6),
                    "{into:?} step {crash}: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            if (2..19).contains(&crash) && crash % 2 == 0 {
                assert_eq!(run(&root, into), Outcome::Recovered);
            }
            let open = factory();
            let initial = if crash < 2 {
                into == Format::Anvil
            } else {
                into == Format::Native
            };
            if initial {
                save::Level::default().write_new_native(world).unwrap();
            }
            assert_eq!(
                open(world, &root, SHAPE).unwrap().is_some(),
                initial,
                "{into:?} step {crash}"
            );
            if crash < 2 {
                assert!(matches!(run(&root, into), Outcome::Converted(_)));
            } else {
                failure(&root, into, "output already exists");
            }
            match into {
                Format::Native => {
                    if !initial {
                        save::Level::default().write_new_native(world).unwrap();
                    }
                    let backend = open(world, &root, SHAPE).unwrap().unwrap();
                    assert_eq!(backend.region_chunks(-1, 0).unwrap(), vec![TARGET]);
                    assert!(
                        backend
                            .read_tag("entities", ENTITY.0, ENTITY.1)
                            .unwrap()
                            .is_some()
                    );
                    assert!(backend.read_tag("poi", POI.0, POI.1).unwrap().is_some());
                }
                Format::Anvil => assert_eq!(read(&root, FULL_FILE, TARGET), full),
            }
        }
    }
}

#[test]
fn refuses_converting_any_dimension_of_an_open_or_latched_world() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let overworld = world.join("dimensions/minecraft/overworld");
    let extra = world.join("dimensions/pack/extra");
    fixture(&overworld);
    fixture(&extra);
    drop(SessionLock::acquire(world).unwrap());
    run(&overworld, Format::Native);
    run(&extra, Format::Native);
    save::Level::default().write_new_native(world).unwrap();

    let open = factory();
    let overworld_backend = open(world, &overworld, SHAPE).unwrap().unwrap();
    failure(&extra, Format::Anvil, "already open");

    overworld_backend.fail_read("region", TARGET.0, TARGET.1, &"injected read error");
    let disabled = open(world, &extra, SHAPE).unwrap().unwrap();
    assert!(disabled.storage_failure().is_some());
    drop(overworld_backend);

    failure(&overworld, Format::Anvil, "latched native storage failure");
    failure(&extra, Format::Anvil, "latched native storage failure");
    assert!(overworld.join(STORE_DIR).is_dir());
    assert!(extra.join(STORE_DIR).is_dir());
    assert!(!overworld.join("region").exists());
    assert!(!extra.join("region").exists());

    drop(disabled);
    run(&extra, Format::Anvil);
    assert!(extra.join(FULL_FILE).is_file());
}

#[test]
fn native_conversion_publishes_sr_without_pending_or_world_metadata_and_rejects_corrupt_regions() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let root = world.join("dimensions/minecraft/overworld");
    fixture(&root);
    drop(SessionLock::acquire(world).unwrap());

    run(&root, Format::Native);
    assert!(!world.join("level.dat").exists());
    assert!(!world.join(save::NATIVE_LEVEL).exists());
    assert!(!root.join("level.dat").exists());
    assert!(!root.join(save::NATIVE_LEVEL).exists());

    let mut sr_count = 0usize;
    for entry in fs::read_dir(root.join(STORE_DIR)).unwrap() {
        let path = entry.unwrap().path();
        assert_ne!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("pending"),
            "unexpected pending region file: {}",
            path.display()
        );
        if path.extension().and_then(|ext| ext.to_str()) == Some("sr") {
            sr_count += 1;
        }
    }
    assert!(sr_count > 0);

    let region = root.join(STORE_DIR).join("r.-1.0.sr");
    assert!(region.is_file());
    for bytes in [Vec::new(), vec![0u8; 4096]] {
        fs::write(&region, &bytes).unwrap();
        let error = convert_dimension(&root, Format::Anvil, &tables(), Options::default(), |_| {})
            .unwrap_err();
        assert!(
            error.to_string().contains("root")
                || error.to_string().contains("empty")
                || error.to_string().contains("corrupt")
                || error.to_string().contains("invalid"),
            "{error}"
        );
        assert!(root.join(STORE_DIR).is_dir());
        assert!(!root.join("region").exists());
        assert!(!root.join("chunks.horizon.backup").exists());
    }
}

#[test]
fn staging_corruption_and_latched_output_stop_native_conversion_without_publishing() {
    use horizon_chunk_store::sim::{FaultPlan, Op, SimVfs};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fixture(root);
    let error = convert::convert_inner(
        root,
        Format::Native,
        &tables(),
        Options::default(),
        |_| {},
        |stage| {
            fs::write(stage.join(STORE_DIR).join("r.-1.0.sr"), [])?;
            Ok(())
        },
        || {},
    )
    .unwrap_err();
    assert!(!error.to_string().is_empty());
    assert!(root.join(FULL_FILE).is_file());
    assert!(!root.join(STORE_DIR).exists());
    assert!(!root.join("chunks.anvil.backup").exists());

    let vfs = Arc::new(SimVfs::new());
    let backend = NativeBackend::open(
        vfs.clone(),
        Path::new("stage/chunks.horizon"),
        SHAPE,
        Arc::default(),
    )
    .unwrap();
    vfs.set_faults(FaultPlan {
        ops: Op::Sync.bit(),
        nth: 1,
        repeat: 1,
        ..FaultPlan::NONE
    });
    let full = chunk(TARGET, 1);
    assert!(
        backend
            .write(
                "region",
                &[(TARGET, BackendRecord::Chunk(&full, tables(), None))]
            )
            .is_err()
    );
    assert!(backend.storage_failure().is_some());
    assert!(backend.check_failure().is_err());
    vfs.set_faults(FaultPlan::NONE);
    assert!(
        backend
            .write(
                "region",
                &[(TARGET, BackendRecord::Chunk(&full, tables(), None))]
            )
            .is_err()
    );
}

fn leave_switch_journal(root: &Path, into: Format) {
    let mut step = 0usize;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = convert::convert_inner(
            root,
            into,
            &tables(),
            Options::default(),
            |_| {},
            |_| Ok(()),
            || {
                step += 1;
                if step == 2 {
                    panic!("stop after publishing switch journal");
                }
            },
        );
    }));
    assert!(result.is_err());
    let journal = match into {
        Format::Native => ".chunk-convert-to-native",
        Format::Anvil => ".chunk-convert-to-anvil",
    };
    assert!(root.join(journal).is_dir());
}

#[test]
fn latched_native_world_skips_switch_recovery_on_dimension_open() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let overworld = world.join("dimensions/minecraft/overworld");
    let extra = world.join("dimensions/pack/extra");
    let pending = world.join("dimensions/pack/pending");
    fixture(&overworld);
    fixture(&extra);
    fixture(&pending);
    drop(SessionLock::acquire(world).unwrap());
    run(&overworld, Format::Native);
    run(&extra, Format::Native);
    leave_switch_journal(&pending, Format::Native);
    save::Level::default().write_new_native(world).unwrap();

    let open = factory();
    let overworld_backend = open(world, &overworld, SHAPE).unwrap().unwrap();
    overworld_backend.fail_read("region", TARGET.0, TARGET.1, &"injected read error");

    let disabled_pending = open(world, &pending, SHAPE).unwrap().unwrap();
    assert!(disabled_pending.storage_failure().is_some());
    assert!(pending.join(".chunk-convert-to-native").is_dir());
    assert!(!pending.join(STORE_DIR).exists());

    // Keep the latch alive through a DisabledDimension after dropping the live backend.
    let disabled_extra = open(world, &extra, SHAPE).unwrap().unwrap();
    assert!(disabled_extra.storage_failure().is_some());
    drop(overworld_backend);
    drop(disabled_pending);

    let still_disabled = open(world, &pending, SHAPE).unwrap().unwrap();
    assert!(still_disabled.storage_failure().is_some());
    assert!(pending.join(".chunk-convert-to-native").is_dir());
    assert!(!pending.join(STORE_DIR).exists());

    drop(still_disabled);
    drop(disabled_extra);
    let recovered = open(world, &pending, SHAPE).unwrap().unwrap();
    assert!(recovered.storage_failure().is_none());
    assert!(!pending.join(".chunk-convert-to-native").exists());
    assert!(pending.join(STORE_DIR).is_dir());
}

#[cfg(unix)]
#[test]
fn anvil_factory_refuses_symlinked_journals_and_stores_without_mutating_targets() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let world = directory.path().join("anvil");
    let outside = directory.path().join("outside");
    let to_native = outside.join("to_native");
    let to_anvil = outside.join("to_anvil");
    let native_only = outside.join("native_only");
    let plain_anvil = outside.join("plain_anvil");
    fixture(&to_native);
    fixture(&to_anvil);
    fixture(&native_only);
    fixture(&plain_anvil);
    leave_switch_journal(&to_native, Format::Native);
    run(&to_anvil, Format::Native);
    leave_switch_journal(&to_anvil, Format::Anvil);
    run(&native_only, Format::Native);

    let dimensions = world.join("dimensions");
    fs::create_dir_all(dimensions.join("mod")).unwrap();
    symlink(&outside, dimensions.join("linked_parent")).unwrap();
    symlink(&to_native, dimensions.join("mod/to_native")).unwrap();
    symlink(&to_anvil, dimensions.join("mod/to_anvil")).unwrap();
    symlink(&native_only, dimensions.join("mod/native_only")).unwrap();
    symlink(&plain_anvil, dimensions.join("mod/plain_anvil")).unwrap();

    let open = factory();
    for path in [
        dimensions.join("mod/to_native"),
        dimensions.join("linked_parent/to_native"),
    ] {
        let error = open(&world, &path, SHAPE).err().expect("refused");
        assert!(error.to_string().contains("symlink"), "{error}");
        assert!(to_native.join(".chunk-convert-to-native").is_dir());
        assert!(!to_native.join(STORE_DIR).exists());
    }
    for path in [
        dimensions.join("mod/to_anvil"),
        dimensions.join("linked_parent/to_anvil"),
    ] {
        let error = open(&world, &path, SHAPE).err().expect("refused");
        assert!(error.to_string().contains("symlink"), "{error}");
        assert!(to_anvil.join(".chunk-convert-to-anvil").is_dir());
        assert!(to_anvil.join(STORE_DIR).is_dir());
        assert!(!to_anvil.join("region").exists());
    }
    for path in [
        dimensions.join("mod/native_only"),
        dimensions.join("linked_parent/native_only"),
    ] {
        let error = open(&world, &path, SHAPE).err().expect("refused");
        assert!(error.to_string().contains("symlink"), "{error}");
    }
    for path in [
        dimensions.join("mod/plain_anvil"),
        dimensions.join("linked_parent/plain_anvil"),
    ] {
        assert!(open(&world, &path, SHAPE).unwrap().is_none());
    }
}

#[test]
fn anvil_factory_refuses_recovery_for_open_latched_or_newly_converting_world() {
    let directory = tempfile::tempdir().unwrap();
    let world = directory.path();
    let overworld = world.join("dimensions/minecraft/overworld");
    let extra = world.join("dimensions/pack/extra");
    let pending = world.join("dimensions/pack/pending");
    fixture(&overworld);
    fixture(&extra);
    fixture(&pending);
    drop(SessionLock::acquire(world).unwrap());
    run(&overworld, Format::Native);
    run(&extra, Format::Native);
    leave_switch_journal(&pending, Format::Native);
    save::Level::default().write_new_native(world).unwrap();

    let open = factory();
    let overworld_backend = open(world, &overworld, SHAPE).unwrap().unwrap();
    let level_backup = world.join("level.horizon.dat.saved");
    fs::rename(world.join(save::NATIVE_LEVEL), &level_backup).unwrap();

    // Another dimension of the world is still open.
    let error = open(world, &pending, SHAPE).err().expect("refused");
    assert!(error.to_string().contains("open"), "{error}");
    assert!(pending.join(".chunk-convert-to-native").is_dir());
    assert!(!pending.join(STORE_DIR).exists());

    // Latch the world, keep only a DisabledDimension alive, and drop the live backend.
    fs::rename(&level_backup, world.join(save::NATIVE_LEVEL)).unwrap();
    overworld_backend.fail_read("region", TARGET.0, TARGET.1, &"injected read error");
    let disabled = open(world, &extra, SHAPE).unwrap().unwrap();
    assert!(disabled.storage_failure().is_some());
    drop(overworld_backend);
    fs::rename(world.join(save::NATIVE_LEVEL), &level_backup).unwrap();

    let error = open(world, &pending, SHAPE).err().expect("refused");
    assert!(error.to_string().contains("latched"), "{error}");
    assert!(pending.join(".chunk-convert-to-native").is_dir());
    assert!(!pending.join(STORE_DIR).exists());
    drop(disabled);

    // Waiting on a closing entry must re-check for a conversion started on the world meanwhile.
    let canonical_world = fs::canonicalize(world).unwrap();
    let canonical_pending = fs::canonicalize(&pending).unwrap();
    let canonical_extra = fs::canonicalize(&extra).unwrap();
    let before = factory::insert_closing_entry(&canonical_world, &canonical_pending);
    let world_path = world.to_path_buf();
    let pending_path = pending.clone();
    let waiter = std::thread::spawn(move || {
        factory()(&world_path, &pending_path, SHAPE)
            .map(|_| ())
            .map_err(|error| error.to_string())
    });
    factory::wait_for_close_waiter(before);
    let conversion = factory::finish_closing_and_start_conversion(
        &canonical_pending,
        &canonical_world,
        &canonical_extra,
    );
    let error = waiter.join().unwrap().unwrap_err();
    assert!(error.contains("being converted"), "{error}");
    assert!(pending.join(".chunk-convert-to-native").is_dir());
    assert!(!pending.join(STORE_DIR).exists());
    drop(conversion);

    // Once closed and not converting, the Anvil branch recovers and refuses the native store.
    let error = open(world, &pending, SHAPE).err().expect("refused");
    assert!(
        error.to_string().contains("no native world metadata"),
        "{error}"
    );
    assert!(!pending.join(".chunk-convert-to-native").exists());
    assert!(pending.join(STORE_DIR).is_dir());
}
