//! Component layout and nested-registry changes between 26.3 and 26.4-pre-1.
//! `consumable.sound`, `equippable` sounds and `tooltip_display.split_lines`
//! gained optional/defaulted fields, and item, entity, block and sound ids moved.
//! Values are normalised to the pinned layout while an older server is read,
//! and back while an older client is written. The layouts follow
//! `DataComponents`, `Consumable.STREAM_CODEC`, `Equippable.STREAM_CODEC`,
//! `TooltipDisplay.STREAM_CODEC`, `TypedEntityData.streamCodec` and
//! `ByteBufCodecs.holderSet` in vanilla 26.4-pre-1.
use super::{Component, Nested, component};
use crate::{
    Error, Result,
    adapter::ids,
    buf::{Reader, Writer},
};

pub(super) fn read(kind: i32, r: &mut Reader) -> Result<Option<Vec<u8>>> {
    if !ids::reading_older() {
        return Ok(None);
    }
    let quirks = ids::quirks();
    let mut w = Writer::new();
    match kind {
        component::CONSUMABLE if !quirks.components_before_1_21_2 => {
            consumable(r, &mut w, true)?;
        }
        component::EQUIPPABLE if !quirks.components_before_1_21_6 => {
            equippable(r, &mut w, true)?;
        }
        component::INSTRUMENT
            if !quirks.either_holders_and_tag_resistance && !quirks.components_before_1_21_5 =>
        {
            instrument(r, &mut w, true)?;
        }
        component::JUKEBOX_PLAYABLE
            if !quirks.either_holders_and_tag_resistance && !quirks.components_before_1_21_5 =>
        {
            jukebox(r, &mut w, true)?;
        }
        component::BREAK_SOUND => sound(r, &mut w)?,
        component::REPAIRABLE => item_set(r, &mut w)?,
        component::MOB_VISIBILITY => {
            entity_set(r, &mut w)?;
            w.f32(r.f32()?);
        }
        component::ENTITY_DATA | component::BLOCK_ENTITY_DATA => typed_data(kind, r, &mut w)?,
        component::BEES => bees(r, &mut w)?,
        component::DEATH_PROTECTION => effects(r, &mut w)?,
        component::PIERCING_WEAPON => piercing(r, &mut w)?,
        component::KINETIC_WEAPON => kinetic(r, &mut w)?,
        component::BLOCKS_ATTACKS => blocks_attacks(r, &mut w)?,
        component::TOOL if !quirks.components_before_1_21_5 => tool(r, &mut w)?,
        component::CAN_PLACE_ON | component::CAN_BREAK if !quirks.components_before_1_21_5 => {
            block_predicates(r, &mut w)?;
        }
        _ => return Ok(None),
    }
    Ok(Some(w.data))
}

pub(super) fn write(kind: i32, bytes: &[u8]) -> Option<Vec<u8>> {
    if !matches!(ids::active(), Some((_, ids::Way::Down))) {
        return None;
    }
    let quirks = ids::quirks_written();
    let mut r = Reader::new(bytes);
    let mut w = Writer::new();
    let result = match kind {
        component::CONSUMABLE if !quirks.components_before_1_21_2 => {
            consumable(&mut r, &mut w, false)
        }
        component::EQUIPPABLE if !quirks.components_before_1_21_6 => {
            equippable(&mut r, &mut w, false)
        }
        component::INSTRUMENT
            if !quirks.either_holders_and_tag_resistance && !quirks.components_before_1_21_5 =>
        {
            instrument(&mut r, &mut w, false)
        }
        component::JUKEBOX_PLAYABLE
            if !quirks.either_holders_and_tag_resistance && !quirks.components_before_1_21_5 =>
        {
            jukebox(&mut r, &mut w, false)
        }
        component::BREAK_SOUND => sound(&mut r, &mut w),
        component::REPAIRABLE => item_set(&mut r, &mut w),
        component::MOB_VISIBILITY => {
            entity_set(&mut r, &mut w).ok()?;
            w.f32(r.f32().ok()?);
            Ok(())
        }
        component::ENTITY_DATA | component::BLOCK_ENTITY_DATA => typed_data(kind, &mut r, &mut w),
        component::BEES => bees(&mut r, &mut w),
        component::DEATH_PROTECTION => effects(&mut r, &mut w),
        component::PIERCING_WEAPON => piercing(&mut r, &mut w),
        component::KINETIC_WEAPON => kinetic(&mut r, &mut w),
        component::BLOCKS_ATTACKS => blocks_attacks(&mut r, &mut w),
        component::TOOL if !quirks.components_before_1_21_5 => tool(&mut r, &mut w),
        component::CAN_PLACE_ON | component::CAN_BREAK if !quirks.components_before_1_21_5 => {
            block_predicates(&mut r, &mut w)
        }
        _ => return None,
    };
    result.ok().filter(|_| r.remaining() == 0).map(|_| w.data)
}

fn consumable(r: &mut Reader, w: &mut Writer, up: bool) -> Result<()> {
    w.f32(r.f32()?);
    w.varint(r.varint()?);
    if up {
        w.bool(true);
        sound(r, w)?;
    } else if r.bool()? {
        sound(r, w)?;
    } else {
        direct_sound(w, "minecraft:entity.generic.eat");
    }
    w.bool(r.bool()?);
    let n = r.count(r.remaining())?;
    w.varint(n as i32);
    for _ in 0..n {
        consume_effect(r, w)?;
    }
    Ok(())
}

fn equippable(r: &mut Reader, w: &mut Writer, up: bool) -> Result<()> {
    w.varint(r.varint()?);
    if up {
        w.bool(true);
        sound(r, w)?;
    } else if r.bool()? {
        sound(r, w)?;
    } else {
        direct_sound(w, "minecraft:item.armor.equip_generic");
    }
    optional_ident(r, w)?;
    optional_ident(r, w)?;
    if r.bool()? {
        w.bool(true);
        entity_set(r, w)?;
    } else {
        w.bool(false);
    }
    for _ in 0..5 {
        w.bool(r.bool()?);
    }
    if up {
        w.bool(true);
        sound(r, w)?;
    } else if r.bool()? {
        sound(r, w)?;
    } else {
        direct_sound(w, "minecraft:item.shears.snip");
    }
    Ok(())
}

fn instrument(r: &mut Reader, w: &mut Writer, up: bool) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            sound(r, w)?;
            w.f32(r.f32()?);
            w.f32(r.f32()?);
            w.varint(r.varint()?);
            w.nbt(&r.nbt()?);
        }
        id => {
            let mapped = if up {
                ids::synced_up("minecraft:instrument", id - 1)
            } else {
                ids::synced_down("minecraft:instrument", id - 1).unwrap_or(-1)
            };
            if mapped < 0 {
                return Err(Error::new(
                    "instrument absent from the other side's registry",
                ));
            }
            w.varint(mapped + 1);
        }
    }
    Ok(())
}

fn jukebox(r: &mut Reader, w: &mut Writer, up: bool) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            sound(r, w)?;
            w.nbt(&r.nbt()?);
            w.f32(r.f32()?);
            w.varint(r.varint()?);
        }
        id => {
            let mapped = if up {
                ids::synced_up("minecraft:jukebox_song", id - 1)
            } else {
                ids::synced_down("minecraft:jukebox_song", id - 1).unwrap_or(-1)
            };
            if mapped < 0 {
                return Err(Error::new(
                    "jukebox song absent from the other side's registry",
                ));
            }
            w.varint(mapped + 1);
        }
    }
    Ok(())
}

fn item_set(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
        }
        n => {
            let count =
                usize::try_from(n - 1).map_err(|_| Error::new("negative holder set size"))?;
            if count > r.remaining() {
                return Err(Error::new("holder set past the end"));
            }
            let mut kept = Vec::with_capacity(count);
            for _ in 0..count {
                let id = ids::item(r.varint()?);
                if id >= 0 {
                    kept.push(id);
                }
            }
            w.varint(kept.len() as i32 + 1);
            for id in kept {
                w.varint(id);
            }
        }
    }
    Ok(())
}

fn typed_data(kind: i32, r: &mut Reader, w: &mut Writer) -> Result<()> {
    let raw = r.varint()?;
    let id = if kind == component::ENTITY_DATA {
        ids::entity_type(raw)
    } else {
        match ids::active() {
            Some((ids, ids::Way::Up)) => ids.block_entity_type.up(raw).unwrap_or(-1),
            Some((ids, ids::Way::Down)) => ids.block_entity_type.down(raw).unwrap_or(-1),
            None => raw,
        }
    };
    if id < 0 {
        return Err(Error::new(
            "entity type absent from the other side's registry",
        ));
    }
    w.varint(id);
    w.nbt(&r.nbt()?);
    Ok(())
}

fn bees(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let n = r.count(r.remaining())?;
    let mut occupants = Vec::with_capacity(n);
    for _ in 0..n {
        let mut occupant = Writer::new();
        typed_data(component::ENTITY_DATA, r, &mut occupant)?;
        occupant.varint(r.varint()?);
        occupant.varint(r.varint()?);
        occupants.push(occupant.data);
    }
    w.varint(occupants.len() as i32);
    for occupant in occupants {
        w.bytes(&occupant);
    }
    Ok(())
}

fn effects(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let n = r.count(r.remaining())?;
    w.varint(n as i32);
    for _ in 0..n {
        consume_effect(r, w)?;
    }
    Ok(())
}

fn piercing(r: &mut Reader, w: &mut Writer) -> Result<()> {
    w.bool(r.bool()?);
    w.bool(r.bool()?);
    optional_sound(r, w)?;
    optional_sound(r, w)
}

fn kinetic(r: &mut Reader, w: &mut Writer) -> Result<()> {
    w.varint(r.varint()?);
    w.varint(r.varint()?);
    for _ in 0..3 {
        if r.bool()? {
            w.bool(true);
            w.varint(r.varint()?);
            w.f32(r.f32()?);
            w.f32(r.f32()?);
        } else {
            w.bool(false);
        }
    }
    w.f32(r.f32()?);
    w.f32(r.f32()?);
    optional_sound(r, w)?;
    optional_sound(r, w)
}

fn blocks_attacks(r: &mut Reader, w: &mut Writer) -> Result<()> {
    w.f32(r.f32()?);
    w.f32(r.f32()?);
    let n = r.count(r.remaining())?;
    w.varint(n as i32);
    for _ in 0..n {
        w.f32(r.f32()?);
        if r.bool()? {
            w.bool(true);
            damage_set(r, w)?;
        } else {
            w.bool(false);
        }
        w.f32(r.f32()?);
        w.f32(r.f32()?);
    }
    w.f32(r.f32()?);
    w.f32(r.f32()?);
    w.f32(r.f32()?);
    if r.bool()? {
        w.bool(true);
        damage_set(r, w)?;
    } else {
        w.bool(false);
    }
    optional_sound(r, w)?;
    optional_sound(r, w)
}

fn damage_set(r: &mut Reader, w: &mut Writer) -> Result<()> {
    // Damage type ids are unchanged between 26.3 and 26.4.
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
        }
        n => {
            let count =
                usize::try_from(n - 1).map_err(|_| Error::new("negative holder set size"))?;
            if count > r.remaining() {
                return Err(Error::new("holder set past the end"));
            }
            w.varint(n);
            for _ in 0..count {
                w.varint(r.varint()?);
            }
        }
    }
    Ok(())
}

fn optional_sound(r: &mut Reader, w: &mut Writer) -> Result<()> {
    if r.bool()? {
        w.bool(true);
        sound(r, w)
    } else {
        w.bool(false);
        Ok(())
    }
}

fn tool(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let n = r.count(r.remaining())?;
    w.varint(n as i32);
    for _ in 0..n {
        block_set(r, w)?;
        if r.bool()? {
            w.bool(true);
            w.f32(r.f32()?);
        } else {
            w.bool(false);
        }
        if r.bool()? {
            w.bool(true);
            w.bool(r.bool()?);
        } else {
            w.bool(false);
        }
    }
    w.f32(r.f32()?);
    w.varint(r.varint()?);
    w.bool(r.bool()?);
    Ok(())
}

fn block_set(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
        }
        n => {
            let count =
                usize::try_from(n - 1).map_err(|_| Error::new("negative holder set size"))?;
            if count > r.remaining() {
                return Err(Error::new("holder set past the end"));
            }
            let mut kept = Vec::with_capacity(count);
            for _ in 0..count {
                let id = match ids::active() {
                    Some((ids, ids::Way::Up)) => ids.block.up(r.varint()?).unwrap_or(-1),
                    Some((ids, ids::Way::Down)) => ids.block.down(r.varint()?).unwrap_or(-1),
                    None => r.varint()?,
                };
                if id >= 0 {
                    kept.push(id);
                }
            }
            w.varint(kept.len() as i32 + 1);
            for id in kept {
                w.varint(id);
            }
        }
    }
    Ok(())
}

fn block_predicates(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let n = r.count(r.remaining())?;
    let mut predicates = Vec::with_capacity(n);
    for _ in 0..n {
        let mut predicate = Writer::new();
        if r.bool()? {
            predicate.bool(true);
            block_set(r, &mut predicate)?;
        } else {
            predicate.bool(false);
        }
        block_properties_and_nbt(r, &mut predicate)?;
        let exact_count = r.count(r.remaining())?;
        let mut exact = Vec::with_capacity(exact_count);
        let up = ids::reading_older();
        for _ in 0..exact_count {
            if up {
                if let Some((kind, _, value)) = super::read_added(r.varint()?, r)? {
                    let mut component = Writer::new();
                    component.varint(kind);
                    component.bytes(&value);
                    exact.push(component.data);
                }
            } else {
                let raw = r.varint()?;
                let component_value = {
                    let _pinned = ids::pinned();
                    Component::read(raw, r)?
                };
                let old = ids::component(raw);
                if old >= 0 {
                    let mut component = Writer::new();
                    component.varint(old);
                    super::write_value(raw, &component_value, &mut component);
                    exact.push(component.data);
                }
            }
        }
        predicate.varint(exact.len() as i32);
        for component in exact {
            predicate.bytes(&component);
        }
        let partial_count = r.count(r.remaining())?;
        predicate.varint(partial_count as i32);
        for _ in 0..partial_count {
            let predicate_type = r.bool()?;
            predicate.bool(predicate_type);
            let raw = r.varint()?;
            predicate.varint(if predicate_type {
                raw
            } else {
                ids::component(raw)
            });
            predicate.nbt(&r.nbt()?);
        }
        predicates.push(predicate.data);
    }
    w.varint(predicates.len() as i32);
    for predicate in predicates {
        w.bytes(&predicate);
    }
    Ok(())
}

fn block_properties_and_nbt(r: &mut Reader, w: &mut Writer) -> Result<()> {
    if r.bool()? {
        w.bool(true);
        let n = r.count(r.remaining())?;
        w.varint(n as i32);
        for _ in 0..n {
            w.string(&r.string(32767)?);
            if r.bool()? {
                w.bool(true);
                w.string(&r.string(32767)?);
            } else {
                w.bool(false);
                if r.bool()? {
                    w.bool(true);
                    w.string(&r.string(32767)?);
                } else {
                    w.bool(false);
                }
                if r.bool()? {
                    w.bool(true);
                    w.string(&r.string(32767)?);
                } else {
                    w.bool(false);
                }
            }
        }
    } else {
        w.bool(false);
    }
    if r.bool()? {
        w.bool(true);
        w.nbt(&r.nbt()?);
    } else {
        w.bool(false);
    }
    Ok(())
}

fn optional_ident(r: &mut Reader, w: &mut Writer) -> Result<()> {
    if r.bool()? {
        w.bool(true);
        w.string(&r.string(32767)?);
    } else {
        w.bool(false);
    }
    Ok(())
}

fn direct_sound(w: &mut Writer, id: &str) {
    w.varint(0);
    w.string(id);
    w.bool(false);
}

fn sound(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
            if r.bool()? {
                w.bool(true);
                w.f32(r.f32()?);
            } else {
                w.bool(false);
            }
        }
        id => {
            let mapped = ids::sound_event(id - 1);
            if mapped < 0 {
                return Err(Error::new("sound absent from the other side's registry"));
            }
            w.varint(mapped + 1);
        }
    }
    Ok(())
}

fn entity_set(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
        }
        n => {
            let count =
                usize::try_from(n - 1).map_err(|_| Error::new("negative holder set size"))?;
            if count > r.remaining() {
                return Err(Error::new("holder set past the end"));
            }
            let mut kept = Vec::with_capacity(count);
            for _ in 0..count {
                let id = ids::entity_type(r.varint()?);
                if id >= 0 {
                    kept.push(id);
                }
            }
            w.varint(kept.len() as i32 + 1);
            for id in kept {
                w.varint(id);
            }
        }
    }
    Ok(())
}

fn consume_effect(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            let n = r.count(r.remaining())?;
            let mut effects = Vec::with_capacity(n);
            for _ in 0..n {
                let mut effect = Writer::new();
                mob_effect(r, &mut effect)?;
                if !effect.data.is_empty() {
                    effects.push(effect.data);
                }
            }
            w.varint(effects.len() as i32);
            for effect in effects {
                w.bytes(&effect);
            }
            w.f32(r.f32()?);
        }
        1 => {
            w.varint(1);
            effect_set(r, w)?;
        }
        2 => w.varint(2),
        3 => {
            w.varint(3);
            w.f32(r.f32()?);
            w.bool(r.bool()?);
        }
        4 => {
            w.varint(4);
            sound(r, w)?;
        }
        other => return Err(Error::new(format!("unknown consume effect type {other}"))),
    }
    Ok(())
}

fn mob_effect(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let id = map_effect(r.varint()?)?;
    if id >= 0 {
        w.varint(id);
        effect_details(r, w)?;
    } else {
        effect_details(r, &mut Writer::new())?;
    }
    Ok(())
}

fn effect_details(r: &mut Reader, w: &mut Writer) -> Result<()> {
    let _nested = Nested::enter()?;
    w.varint(r.varint()?);
    w.varint(r.varint()?);
    w.bool(r.bool()?);
    w.bool(r.bool()?);
    w.bool(r.bool()?);
    if r.bool()? {
        w.bool(true);
        effect_details(r, w)?;
    } else {
        w.bool(false);
    }
    Ok(())
}

fn effect_set(r: &mut Reader, w: &mut Writer) -> Result<()> {
    match r.varint()? {
        0 => {
            w.varint(0);
            w.string(&r.string(32767)?);
        }
        n => {
            let count =
                usize::try_from(n - 1).map_err(|_| Error::new("negative holder set size"))?;
            if count > r.remaining() {
                return Err(Error::new("holder set past the end"));
            }
            let mut kept = Vec::with_capacity(count);
            for _ in 0..count {
                let id = map_effect(r.varint()?)?;
                if id >= 0 {
                    kept.push(id);
                }
            }
            w.varint(kept.len() as i32 + 1);
            for id in kept {
                w.varint(id);
            }
        }
    }
    Ok(())
}

fn map_effect(id: i32) -> Result<i32> {
    let Some((ids, way)) = ids::active() else {
        return Ok(id);
    };
    Ok(match way {
        ids::Way::Up => ids.mob_effect.up(id).unwrap_or(-1),
        ids::Way::Down => ids.mob_effect.down(id).unwrap_or(-1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::ServerVersion;
    use crate::item::read_added;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn normalise(kind: i32, old: &[u8]) -> (i32, Vec<u8>) {
        let mut r = Reader::new(old);
        let _up = ids::renumbering(ServerVersion::V26_3.ids().unwrap(), ids::Way::Up);
        let (kind, _, value) = read_added(kind, &mut r).unwrap().unwrap();
        assert_eq!(r.remaining(), 0);
        (kind, value.into_owned())
    }

    #[test]
    fn optional_sounds_are_normalised_and_written_back_as_26_3_requires() {
        for (kind, old, pinned) in [
            (
                component::CONSUMABLE,
                "3fcccccd01bf050100",
                "3fcccccd0101f5030100",
            ),
            (
                component::EQUIPPABLE,
                "00470000000101010000a80b",
                "000133000000010101000001e807",
            ),
        ] {
            let old = bytes(old);
            let (kind, value) = normalise(kind, &old);
            assert_eq!(value, bytes(pinned));
            let mut w = Writer::new();
            {
                let _down = ids::renumbering(ServerVersion::V26_3.ids().unwrap(), ids::Way::Down);
                crate::item::write_value(kind, &Component::Raw(value), &mut w);
            }
            assert_eq!(w.data, old);
        }
    }

    #[test]
    fn nested_registry_ids_are_normalised_before_hashing_or_saving() {
        let mut entity = Writer::new();
        entity.varint(101); // 26.3 pig
        entity.nbt(&horizon_core::nbt::Tag::compound([(
            "NoAI",
            horizon_core::nbt::Tag::Byte(1),
        )]));
        let mut bees = Writer::new();
        bees.varint(1);
        bees.bytes(&entity.data);
        bees.varint(3);
        bees.varint(5);
        let mut instrument = Writer::new();
        instrument.varint(0); // direct holder
        instrument.varint(703); // 26.3 entity.generic.eat, as a sound holder
        instrument.f32(1.0);
        instrument.f32(64.0);
        instrument.varint(3);
        instrument.nbt(&horizon_core::nbt::Tag::compound([(
            "text",
            horizon_core::nbt::Tag::String("Horn".into()),
        )]));
        for (kind, old) in [
            (component::REPAIRABLE, bytes("02fa07")),
            (60, entity.data),                         // entity_data
            (79, bees.data),                           // bees
            (63, instrument.data),                     // instrument
            (76, bytes("01f60801000000000101020000")), // pot_decorations
        ] {
            let (kind, value) = normalise(kind, &old);
            let mut w = Writer::new();
            {
                let _down = ids::renumbering(ServerVersion::V26_3.ids().unwrap(), ids::Way::Down);
                crate::item::write_value(kind, &Component::Raw(value), &mut w);
            }
            assert_eq!(w.data, old, "component {kind}");
        }
    }
}
