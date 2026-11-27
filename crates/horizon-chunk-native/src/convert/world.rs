//! Offline, crash-safe, verified conversion of a whole world between Anvil and native storage.

use super::{
    ANVIL_DIRS, Format, LockMode, Options, Outcome, Phase, Progress, Report, check_lock_file,
    convert_dimension_with_lock, switch,
};
use crate::{STORE_DIR, factory};
use horizon_client_lib::{
    Result,
    biome::Biomes,
    chunk::LevelShapes,
    save::{
        self, BackendContext, CONVERT_JOURNAL, ConvertPhase, ConvertProgress, NATIVE_LEVEL,
        SaveTables, SessionLock, WorldConvertRequest, WorldConvertTotals, WorldConverter,
        WorldStorageFormat,
    },
};
use horizon_core::{nbt::Tag, version::DATA_VERSION};
use horizon_world::registry::BlockRegistry;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};
use switch::{exists_dir, require_absent, sync_dir};

pub const LEVEL_ANVIL_BACKUP: &str = "level.dat.anvil.backup";
pub const LEVEL_NATIVE_BACKUP: &str = "level.horizon.dat.backup";

const LEGACY_ENTRIES: [&str; 6] = ["region", "entities", "poi", "DIM-1", "DIM1", STORE_DIR];

pub struct WorldContext<'a> {
    pub registry: &'static BlockRegistry,
    pub biomes: &'a Biomes,
    pub tables: &'a SaveTables,
    pub shapes: &'a LevelShapes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DimensionOutcome {
    Converted(Report),
    /// A previous run verified this dimension's output and recovery finished publishing it.
    Recovered,
    /// A previous run already finished converting this dimension before crashing on a later step.
    AlreadyConverted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionReport {
    pub id: String,
    pub outcome: DimensionOutcome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldReport {
    pub dimensions: Vec<DimensionReport>,
}

impl WorldReport {
    pub fn totals(&self) -> Report {
        let mut total = Report::default();
        for dimension in &self.dimensions {
            if let DimensionOutcome::Converted(report) = dimension.outcome {
                total.native_chunks += report.native_chunks;
                total.nbt_chunks += report.nbt_chunks;
                total.entities += report.entities;
                total.poi += report.poi;
                total.bytes_before += report.bytes_before;
                total.bytes_after += report.bytes_after;
            }
        }
        total
    }

    pub fn verified(&self) -> usize {
        self.totals().verified()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldProgress<'a> {
    pub dimension: &'a str,
    pub progress: Progress,
}

/// Convert every dimension and the world metadata of a closed world in place.
///
/// Holds the world's `session.lock` for the entire run, keeps per-dimension backups
/// (`chunks.anvil.backup` / `chunks.horizon.backup`) and a metadata backup
/// (`level.dat.anvil.backup` / `level.horizon.dat.backup`), and records progress in
/// `.chunk-convert-world` so a crash at any boundary leaves a world that vanilla refuses whenever
/// any dimension is native, this Horizon refuses until re-run, and a re-run finishes cleanly.
pub fn convert_world(
    world_root: &Path,
    into: Format,
    context: &WorldContext<'_>,
    options: Options,
    progress: impl FnMut(WorldProgress<'_>),
) -> Result<WorldReport> {
    convert_world_inner(world_root, into, context, options, progress, || {}, || {})
}

pub(crate) fn world_converter() -> WorldConverter {
    Box::new(|request: &mut WorldConvertRequest<'_>| {
        let into = match request.into {
            WorldStorageFormat::Native => Format::Native,
            WorldStorageFormat::Anvil => Format::Anvil,
        };
        let context = WorldContext {
            registry: request.registry,
            biomes: request.biomes,
            tables: request.tables,
            shapes: request.shapes,
        };
        let options = Options {
            keep_staging: request.keep_staging,
        };
        let progress = &mut request.progress;
        let report = convert_world(request.world, into, &context, options, |entry| {
            progress(ConvertProgress {
                dimension: entry.dimension,
                phase: match entry.progress.phase {
                    Phase::Write => ConvertPhase::Write,
                    Phase::Verify => ConvertPhase::Verify,
                },
                done: entry.progress.done,
                total: entry.progress.total,
            });
        })?;
        let mut totals = WorldConvertTotals::default();
        for dim in &report.dimensions {
            match dim.outcome {
                DimensionOutcome::Converted(r) => {
                    totals.dimensions_converted += 1;
                    totals.native_chunks += r.native_chunks;
                    totals.nbt_chunks += r.nbt_chunks;
                    totals.entities += r.entities;
                    totals.poi += r.poi;
                    totals.bytes_before += r.bytes_before;
                    totals.bytes_after += r.bytes_after;
                }
                DimensionOutcome::Recovered => totals.dimensions_recovered += 1,
                DimensionOutcome::AlreadyConverted => totals.dimensions_already_converted += 1,
            }
        }
        Ok(totals)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DimensionAction {
    Convert,
    Recover,
    AlreadyConverted,
}

struct DiscoveredDimension {
    id: String,
    path: PathBuf,
    has_native_store: bool,
    has_anvil_dir: bool,
    dim_journal: Option<Format>,
}

struct PlannedDimension {
    id: String,
    path: PathBuf,
    action: DimensionAction,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_world_inner(
    world_root: &Path,
    into: Format,
    context: &WorldContext<'_>,
    options: Options,
    mut progress: impl FnMut(WorldProgress<'_>),
    mut world_step: impl FnMut(),
    mut dim_switch_step: impl FnMut(),
) -> Result<WorldReport> {
    let absolute = std::path::absolute(world_root)?;
    if absolute
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err("world path must not contain '..'".into());
    }
    if !exists_dir(&absolute)? {
        return Err(format!("world directory does not exist: {}", world_root.display()).into());
    }
    let world = absolute.canonicalize()?;

    let _lease = factory::reserve_world_conversion(&world)?;
    check_lock_file(&world)?;
    if !world.join("session.lock").exists()
        && !entry_exists(&world.join("level.dat"))?
        && !entry_exists(&world.join(NATIVE_LEVEL))?
        && !entry_exists(&world.join(CONVERT_JOURNAL))?
    {
        return Err(format!(
            "{} is not a world directory (missing level.dat)",
            world.display()
        )
        .into());
    }
    let _session = SessionLock::acquire(&world)?;

    check_no_legacy_layout(&world)?;
    check_root_file_types(&world)?;

    let journal = match save::conversion_journal_target(&world)? {
        Some(target) if target == "native" => Some(Format::Native),
        Some(target) if target == "anvil" => Some(Format::Anvil),
        Some(_) => unreachable!("conversion_journal_target validates target"),
        None => None,
    };
    if let Some(target) = journal
        && target != into
    {
        return Err(format!(
            "{}: world has an unfinished conversion to {}; re-run with --into {} to finish it",
            world.display(),
            target.as_str(),
            target.as_str()
        )
        .into());
    }
    let resuming = journal == Some(into);

    context.biomes.ensure_saveable()?;

    let discovered = discover_dimensions(&world)?;
    if discovered.is_empty() {
        return Err(format!(
            "{}: world has no dimensions with chunk storage to convert",
            world.display()
        )
        .into());
    }

    let level_dat_path = world.join("level.dat");
    let native_level_path = world.join(NATIVE_LEVEL);
    let level_old_path = world.join("level.dat_old");
    let has_level_dat = entry_exists(&level_dat_path)?;
    let has_native_level = entry_exists(&native_level_path)?;
    let level_dat_tag = has_level_dat
        .then(|| save::read_dat(&level_dat_path))
        .flatten();
    let level_dat_is_guard = level_dat_tag.as_ref().is_some_and(save::is_native_guard);

    let (real_level_bytes, plan) = match (into, resuming) {
        (Format::Native, false) => {
            if has_native_level {
                let all_native = discovered
                    .iter()
                    .all(|d| d.has_native_store && !d.has_anvil_dir && d.dim_journal.is_none());
                if all_native && save::validate_native_guard(&world).is_ok() {
                    return Err(
                        format!("{}: world is already in native format", world.display()).into(),
                    );
                }
                return Err(
                    format!("{}: mixed or incomplete native world", world.display()).into(),
                );
            }
            if !has_level_dat {
                return Err(format!("{}: world has no level.dat", world.display()).into());
            }
            if level_dat_is_guard {
                return Err(format!(
                    "{}: orphaned native level.dat guard without {NATIVE_LEVEL}",
                    world.display()
                )
                .into());
            }
            let bytes = validate_real_metadata(&level_dat_path)?;
            require_absent(&world.join(LEVEL_ANVIL_BACKUP))?;
            let plan = plan_fresh_dimensions(&world, &discovered, Format::Native)?;
            (bytes, plan)
        }
        (Format::Anvil, false) => {
            if !has_native_level {
                let all_anvil = discovered
                    .iter()
                    .all(|d| !d.has_native_store && d.has_anvil_dir && d.dim_journal.is_none());
                if has_level_dat && !level_dat_is_guard && all_anvil {
                    return Err(
                        format!("{}: world is already in Anvil format", world.display()).into(),
                    );
                }
                return Err(format!("{}: mixed or incomplete Anvil world", world.display()).into());
            }
            save::validate_native_guard(&world)?;
            let bytes = validate_real_metadata(&native_level_path)?;
            require_absent(&world.join(LEVEL_NATIVE_BACKUP))?;
            let plan = plan_fresh_dimensions(&world, &discovered, Format::Anvil)?;
            (bytes, plan)
        }
        (Format::Native, true) => {
            let bytes = if has_native_level {
                validate_real_metadata(&native_level_path)?
            } else {
                if !has_level_dat || level_dat_is_guard {
                    return Err(format!(
                        "{}: cannot resume native conversion without readable world metadata",
                        world.display()
                    )
                    .into());
                }
                validate_real_metadata(&level_dat_path)?
            };
            let plan = plan_resumed_dimensions(&discovered, Format::Native)?;
            let any_native = plan.iter().any(|d| d.action != DimensionAction::Convert);
            if any_native {
                if !has_native_level {
                    return Err(format!(
                        "{}: native dimension present without {NATIVE_LEVEL}",
                        world.display()
                    )
                    .into());
                }
                save::validate_native_guard(&world)?;
            }
            (bytes, plan)
        }
        (Format::Anvil, true) => {
            let bytes = if has_native_level {
                validate_real_metadata(&native_level_path)?
            } else {
                if !has_level_dat || level_dat_is_guard {
                    return Err(format!(
                        "{}: cannot resume Anvil conversion without readable world metadata",
                        world.display()
                    )
                    .into());
                }
                validate_real_metadata(&level_dat_path)?
            };
            let plan = plan_resumed_dimensions(&discovered, Format::Anvil)?;
            let all_anvil = plan
                .iter()
                .all(|d| d.action == DimensionAction::AlreadyConverted);
            if !all_anvil {
                if !has_native_level {
                    return Err(format!(
                        "{}: native metadata missing while native dimensions remain",
                        world.display()
                    )
                    .into());
                }
                save::validate_native_guard(&world)?;
            }
            (bytes, plan)
        }
    };

    let journal_path = world.join(CONVERT_JOURNAL);
    if !resuming {
        save::write_durable_io(&journal_path, format!("{}\n", into.as_str()).as_bytes())?;
        world_step();
    }

    let mut report = WorldReport::default();
    match into {
        Format::Native => {
            let backup_path = world.join(LEVEL_ANVIL_BACKUP);
            if !entry_exists(&backup_path)? {
                save::write_durable_io(&backup_path, &real_level_bytes)?;
                world_step();
            }
            if !entry_exists(&native_level_path)? {
                save::write_durable_io(&native_level_path, &real_level_bytes)?;
                world_step();
            }
            if entry_exists(&level_old_path)? {
                fs::remove_file(&level_old_path)?;
                world_step();
                sync_dir(&world)?;
                world_step();
            }
            if !save::read_dat(&level_dat_path)
                .as_ref()
                .is_some_and(save::is_native_guard)
            {
                save::write_native_guard(&world)?;
                world_step();
            }
            for dim in plan {
                let outcome = run_dimension_action(
                    &world,
                    &dim,
                    Format::Native,
                    context,
                    options,
                    &mut progress,
                    &mut dim_switch_step,
                )?;
                report.dimensions.push(DimensionReport {
                    id: dim.id,
                    outcome,
                });
                world_step();
            }
            fs::remove_file(&journal_path)?;
            world_step();
            sync_dir(&world)?;
            world_step();
        }
        Format::Anvil => {
            for dim in plan {
                let outcome = run_dimension_action(
                    &world,
                    &dim,
                    Format::Anvil,
                    context,
                    options,
                    &mut progress,
                    &mut dim_switch_step,
                )?;
                report.dimensions.push(DimensionReport {
                    id: dim.id,
                    outcome,
                });
                world_step();
            }
            let backup_path = world.join(LEVEL_NATIVE_BACKUP);
            if !entry_exists(&backup_path)? && entry_exists(&native_level_path)? {
                save::write_durable_io(&backup_path, &real_level_bytes)?;
                world_step();
            }
            // level.dat is replaced atomically, so any readable non-guard level.dat means the
            // restore already happened (and vanilla or older Horizon may have saved newer data
            // before level.horizon.dat was removed).
            let needs_restore = save::read_dat(&level_dat_path)
                .as_ref()
                .is_none_or(save::is_native_guard);
            if needs_restore {
                save::write_durable_io(&level_dat_path, &real_level_bytes)?;
                world_step();
            }
            if entry_exists(&native_level_path)? {
                fs::remove_file(&native_level_path)?;
                world_step();
                sync_dir(&world)?;
                world_step();
            }
            fs::remove_file(&journal_path)?;
            world_step();
            sync_dir(&world)?;
            world_step();
        }
    }

    Ok(report)
}

fn run_dimension_action(
    world: &Path,
    dim: &PlannedDimension,
    into: Format,
    context: &WorldContext<'_>,
    options: Options,
    progress: &mut impl FnMut(WorldProgress<'_>),
    dim_switch_step: &mut impl FnMut(),
) -> Result<DimensionOutcome> {
    if dim.action == DimensionAction::AlreadyConverted {
        return Ok(DimensionOutcome::AlreadyConverted);
    }
    let shape = context.shapes.get(&dim.id);
    let dim_context = BackendContext {
        registry: context.registry,
        biomes: context.biomes,
        tables: Some(context.tables),
        shape,
    };
    let id = dim.id.as_str();
    let outcome = convert_dimension_with_lock(
        &dim.path,
        into,
        &dim_context,
        options,
        LockMode::WorldLocked { world },
        |entry| {
            progress(WorldProgress {
                dimension: id,
                progress: entry,
            });
        },
        |_| Ok(()),
        dim_switch_step,
    )?;
    Ok(match outcome {
        Outcome::Converted(report) => DimensionOutcome::Converted(report),
        Outcome::Recovered => DimensionOutcome::Recovered,
    })
}

fn plan_fresh_dimensions(
    world: &Path,
    discovered: &[DiscoveredDimension],
    into: Format,
) -> Result<Vec<PlannedDimension>> {
    let mut plan = Vec::with_capacity(discovered.len());
    for dim in discovered {
        if let Some(journal) = dim.dim_journal {
            return Err(format!(
                "{}: dimension {} has an unfinished dimension conversion journal ({})",
                world.display(),
                dim.id,
                journal.as_str()
            )
            .into());
        }
        match into {
            Format::Native => {
                if dim.has_native_store {
                    return Err(format!(
                        "{}: mixed world: Anvil world contains native storage in dimension {}",
                        world.display(),
                        dim.id
                    )
                    .into());
                }
                if !dim.has_anvil_dir {
                    return Err(format!(
                        "{}: dimension {} has no Anvil region directories",
                        world.display(),
                        dim.id
                    )
                    .into());
                }
            }
            Format::Anvil => {
                if dim.has_anvil_dir || !dim.has_native_store {
                    return Err(format!(
                        "{}: mixed world: native world contains Anvil storage in dimension {}",
                        world.display(),
                        dim.id
                    )
                    .into());
                }
            }
        }
        require_absent(&dim.path.join(into.backup()))?;
        plan.push(PlannedDimension {
            id: dim.id.clone(),
            path: dim.path.clone(),
            action: DimensionAction::Convert,
        });
    }
    Ok(plan)
}

fn plan_resumed_dimensions(
    discovered: &[DiscoveredDimension],
    into: Format,
) -> Result<Vec<PlannedDimension>> {
    let mut plan = Vec::with_capacity(discovered.len());
    for dim in discovered {
        if let Some(journal) = dim.dim_journal {
            if journal != into {
                return Err(format!(
                    "dimension {} has conflicting conversion journal ({})",
                    dim.id,
                    journal.as_str()
                )
                .into());
            }
            plan.push(PlannedDimension {
                id: dim.id.clone(),
                path: dim.path.clone(),
                action: DimensionAction::Recover,
            });
            continue;
        }
        let action = match (into, dim.has_native_store, dim.has_anvil_dir) {
            (Format::Native, true, false) | (Format::Anvil, false, true) => {
                DimensionAction::AlreadyConverted
            }
            (Format::Native, false, true) | (Format::Anvil, true, false) => {
                require_absent(&dim.path.join(into.backup()))?;
                DimensionAction::Convert
            }
            _ => {
                return Err(format!(
                    "dimension {} contains both native and Anvil storage",
                    dim.id
                )
                .into());
            }
        };
        plan.push(PlannedDimension {
            id: dim.id.clone(),
            path: dim.path.clone(),
            action,
        });
    }
    Ok(plan)
}

fn check_no_legacy_layout(world: &Path) -> Result<()> {
    for name in LEGACY_ENTRIES {
        if entry_exists(&world.join(name))? {
            return Err(format!(
                "{}: legacy world layout ({name} at world root); open the world in Horizon first to migrate its layout before converting",
                world.display()
            )
            .into());
        }
    }
    Ok(())
}

fn check_root_file_types(world: &Path) -> io::Result<()> {
    for name in [
        "level.dat",
        NATIVE_LEVEL,
        "level.dat_old",
        CONVERT_JOURNAL,
        LEVEL_ANVIL_BACKUP,
        LEVEL_NATIVE_BACKUP,
    ] {
        let path = world.join(name);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "not a regular file: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn validate_real_metadata(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    let root = save::read_dat(path)
        .ok_or_else(|| format!("{}: unreadable level metadata", path.display()))?;
    if save::is_native_guard(&root) {
        return Err(format!(
            "{}: expected real world metadata, found native guard placeholder",
            path.display()
        )
        .into());
    }
    let data = root
        .get("Data")
        .ok_or_else(|| format!("{}: missing Data compound", path.display()))?;
    if let Some(version) = data.get("Version") {
        if let Some(series) = save::text(version.get("Series"))
            && series != "main"
        {
            return Err(format!(
                "{}: incompatible world version series ({series})",
                path.display()
            )
            .into());
        }
        if save::number(version.get("Id")).is_some_and(|id| id > i64::from(DATA_VERSION)) {
            return Err(format!(
                "{}: world Version.Id is newer than Horizon DataVersion {DATA_VERSION}",
                path.display()
            )
            .into());
        }
    }
    match data.get("DataVersion") {
        Some(Tag::Int(DATA_VERSION)) => Ok(bytes),
        Some(Tag::Int(version)) if *version < DATA_VERSION => Err(format!(
            "{}: world DataVersion {version} is older than current DataVersion {DATA_VERSION}; open the world in Horizon first to upgrade it before converting",
            path.display()
        )
        .into()),
        Some(Tag::Int(version)) => Err(format!(
            "{}: world DataVersion {version} is newer than current DataVersion {DATA_VERSION}",
            path.display()
        )
        .into()),
        _ => Err(format!(
            "{}: missing DataVersion; open the world in Horizon first before converting",
            path.display()
        )
        .into()),
    }
}

fn discover_dimensions(world: &Path) -> Result<Vec<DiscoveredDimension>> {
    let dimensions_root = world.join("dimensions");
    match fs::symlink_metadata(&dimensions_root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(format!(
                "{} is not a real dimensions directory",
                dimensions_root.display()
            )
            .into());
        }
        Ok(_) => {}
    }
    let mut found = BTreeMap::new();
    walk_dimensions(world, &dimensions_root, &dimensions_root, 0, &mut found)?;
    Ok(found.into_values().collect())
}

fn walk_dimensions(
    world: &Path,
    dimensions_root: &Path,
    current: &Path,
    depth: usize,
    found: &mut BTreeMap<String, DiscoveredDimension>,
) -> Result<()> {
    let mut subdirs = Vec::new();
    let mut has_native_store = false;
    let mut has_anvil_dir = false;
    let dim_journal = if depth >= 2 {
        switch::journal_format(current)?
    } else {
        None
    };

    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(format!("symlink below the world root: {}", path.display()).into());
        }
        let name = entry.file_name();
        let name_str = name.to_str();
        if depth < 2 {
            if matches!(
                name_str,
                Some(
                    "region"
                        | "entities"
                        | "poi"
                        | STORE_DIR
                        | ".chunk-convert-to-native"
                        | ".chunk-convert-to-anvil"
                )
            ) {
                return Err(format!(
                    "misplaced chunk storage under dimensions/: {}",
                    path.display()
                )
                .into());
            }
            if file_type.is_dir() {
                subdirs.push(path);
            }
            continue;
        }
        match name_str {
            Some(STORE_DIR) => {
                if !file_type.is_dir() {
                    return Err(
                        format!("{} is not a native store directory", path.display()).into(),
                    );
                }
                has_native_store = true;
            }
            Some(folder) if ANVIL_DIRS.contains(&folder) => {
                if !file_type.is_dir() {
                    return Err(format!("{} is not a directory", path.display()).into());
                }
                has_anvil_dir = true;
            }
            Some("chunks.anvil.backup" | "chunks.horizon.backup" | "data") => {}
            Some(name) if name.starts_with(".chunk-convert-") => {}
            _ if file_type.is_dir() => subdirs.push(path),
            _ => {}
        }
    }

    if depth >= 2 && (has_native_store || has_anvil_dir || dim_journal.is_some()) {
        let relative = current.strip_prefix(dimensions_root)?;
        let namespace = relative
            .iter()
            .next()
            .and_then(|part| part.to_str())
            .ok_or_else(|| format!("invalid dimension namespace: {}", current.display()))?;
        let rel_path = relative
            .strip_prefix(namespace)?
            .to_str()
            .ok_or_else(|| format!("invalid dimension path: {}", current.display()))?;
        let id = format!(
            "{namespace}:{}",
            rel_path.replace(std::path::MAIN_SEPARATOR, "/")
        );
        if save::dimension_dir(world, &id) != current {
            return Err(format!(
                "invalid dimension directory name under dimensions/: {}",
                current.display()
            )
            .into());
        }
        found.insert(
            id.clone(),
            DiscoveredDimension {
                id,
                path: current.to_path_buf(),
                has_native_store,
                has_anvil_dir,
                dim_journal,
            },
        );
    }

    for subdir in subdirs {
        walk_dimensions(world, dimensions_root, &subdir, depth + 1, found)?;
    }
    Ok(())
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
