use crate::{invalid, native::put_varint};
use horizon_client_lib::biome::Biomes;
use horizon_world::{
    fluid::{FluidKind, mod_fluids},
    registry::{BlockRegistry, BlockStateId},
};
use std::{collections::HashMap, io, sync::Weak};
use xxhash_rust::xxh3::xxh3_64;

type CountedHash = (usize, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TableHashes {
    pub blocks: CountedHash,
    pub biomes: CountedHash,
    pub fluids: CountedHash,
}

#[derive(Default)]
pub(crate) struct TableCache {
    blocks: Option<(Weak<dyn Send + Sync>, CountedHash)>,
    biome_names: Vec<String>,
    biome_hash: u64,
    fluid_names: Vec<&'static str>,
    fluid_hash: u64,
}

impl TableCache {
    pub(crate) fn get(
        &mut self,
        registry: &BlockRegistry,
        biomes: &Biomes,
    ) -> io::Result<TableHashes> {
        let identity = registry.state_table_identity();
        let blocks = match &self.blocks {
            Some((previous, hash)) if Weak::ptr_eq(previous, &identity) => *hash,
            _ => {
                let hash = blocks(registry);
                self.blocks = Some((identity, hash));
                hash
            }
        };
        if self.biome_names.is_empty()
            || self.biome_names.len() != biomes.list.len()
            || biomes
                .list
                .iter()
                .zip(&self.biome_names)
                .enumerate()
                .any(|(id, (biome, name))| {
                    &biome.name != name || usize::from(biomes.id(name)) != id
                })
        {
            let names = biome_names(biomes)?;
            self.biome_hash = hash_names(&names);
            self.biome_names = names.into_iter().map(str::to_owned).collect();
        }
        let names = fluid_names();
        if self.fluid_names != names {
            self.fluid_hash = hash_names(&names);
            self.fluid_names = names;
        }
        Ok(TableHashes {
            blocks,
            biomes: (self.biome_names.len(), self.biome_hash),
            fluids: (self.fluid_names.len(), self.fluid_hash),
        })
    }
}

/// Unseeded XXH3-64 of the prototype RegistryMap body. First come the state
/// count and interned string count, then the strings (UTF-8 byte length and
/// bytes), then one row per numeric state ID: interned block name, property
/// count and interned key/value pairs. All integers are unsigned LEB128.
/// Properties sort lexicographically by key then value; strings are interned
/// on first use visiting each row's name, then each key and value in order.
/// SaveTables derives block tick IDs from the same rows, counting consecutive
/// runs of a block name in state ID order.
pub(crate) fn blocks(registry: &BlockRegistry) -> (usize, u64) {
    let mut strings = Vec::new();
    let mut index = HashMap::new();
    let mut string_count = 0;
    let mut intern = |text: &str| {
        *index.entry(text.to_owned()).or_insert_with(|| {
            let id = string_count;
            string_count += 1;
            put_varint(&mut strings, text.len() as u32);
            strings.extend_from_slice(text.as_bytes());
            id
        })
    };
    let mut rows = Vec::new();
    let mut previous = None;
    let mut block_count = 0;
    for id in 0..registry.len() as u32 {
        let state = registry.state(BlockStateId(id)).expect("registry state");
        let name = state.name.as_str();
        if previous != Some(name) {
            previous = Some(name);
            block_count += 1;
        }
        put_varint(&mut rows, intern(name));
        let mut props: Vec<_> = state.properties.iter().collect();
        props.sort_unstable();
        put_varint(&mut rows, props.len() as u32);
        for (key, value) in props {
            put_varint(&mut rows, intern(key));
            put_varint(&mut rows, intern(value));
        }
    }
    let mut body = Vec::new();
    put_varint(&mut body, registry.len() as u32);
    put_varint(&mut body, string_count);
    body.extend(strings);
    body.extend(rows);
    (block_count, xxh3_64(&body))
}

fn biome_names(biomes: &Biomes) -> io::Result<Vec<&str>> {
    let mut names = biomes.registry_order();
    names.sort_unstable_by_key(|name| biomes.id(name));
    if names.is_empty()
        || names
            .iter()
            .enumerate()
            .any(|(id, name)| usize::from(biomes.id(name)) != id)
    {
        return Err(invalid("invalid biome ID table"));
    }
    Ok(names)
}

fn fluid_names() -> Vec<&'static str> {
    FluidKind::ALL
        .into_iter()
        .map(FluidKind::name)
        .chain(
            mod_fluids()
                .into_iter()
                .flat_map(|(_, fluid)| [fluid.id.as_str(), fluid.flowing_id.as_str()]),
        )
        .collect()
}

fn hash_names(names: &[&str]) -> u64 {
    let mut body = Vec::new();
    put_varint(&mut body, names.len() as u32);
    for name in names {
        put_varint(&mut body, name.len() as u32);
        body.extend_from_slice(name.as_bytes());
    }
    xxh3_64(&body)
}
