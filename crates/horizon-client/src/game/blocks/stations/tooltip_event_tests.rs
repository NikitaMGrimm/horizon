//! `item_tooltip` (`ItemTooltipEvent`) fires for every tooltip the stack shows, whatever
//! parts of it `minecraft:tooltip_display` hides (#21193: a stack hiding only
//! `minecraft:attribute_modifiers` lost the event to a shadowed `shown`).
use super::*;
use horizon_core::nbt::Tag;
use mod_api::{ClientHost, Hooks, ModEntry, Mods};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Count(Arc<AtomicUsize>);
#[mod_api::__subscriptions]
impl Hooks for Count {
    fn item_tooltip(&self, _: &dyn ClientHost, _: &mut mod_api::ItemTooltipEvent<'_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// How many times `item_tooltip` fires for `stack`'s tooltip with
/// `hidden` in its `tooltip_display.hidden_components`.
fn fired(item: &str, hidden: &str) -> usize {
    let count = Arc::new(AtomicUsize::new(0));
    let mods: Mods = vec![ModEntry::new(
        "count-tooltip",
        Box::new(Count(count.clone())),
    )]
    .into();
    crate::game::api_values::install_parts(&mods).unwrap();
    mod_platform::testing::with_mods(mods, || {
        crate::game::native_entity_refs::tests::with_game(|game| {
            let mut stack = ItemStack::new(item, 1);
            stack.data_mut().set_other(
                "minecraft:tooltip_display",
                Some(Tag::compound([(
                    "hidden_components",
                    Tag::List(vec![Tag::String(hidden.into())]),
                )])),
            );
            game.build_stack_tooltip_lines(&stack, false, false, false, true);
        })
    });
    count.load(Ordering::Relaxed)
}

#[test]
#[ignore = "daily"]
fn item_tooltip_fires_when_another_component_is_hidden() {
    assert_eq!(fired("minecraft:stick", "minecraft:unbreakable"), 1);
}

#[test]
#[ignore = "daily"]
fn item_tooltip_fires_when_attribute_modifiers_are_hidden() {
    assert_eq!(fired("minecraft:paper", "minecraft:attribute_modifiers"), 1);
}
