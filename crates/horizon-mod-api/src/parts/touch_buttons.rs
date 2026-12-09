//! Concrete authoring extracted verbatim from the vocabulary layer.
use super::*;

/// Fixtures that tests of other crates use to install Parts.
#[cfg(any(test, feature = "testing"))]
pub mod tests {
    #[cfg(test)]
    use crate::*;

    #[test]
    pub(crate) fn touch_buttons_are_owned_and_bad_or_unknown_ones_are_refused() {
        let mut registrar = super::PartRegistrar::new("first");
        registrar.register_key_mapping(KeyRegistration::new("zoom", "key.keyboard.z"));
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new("zoom", "zoom", "Zoom")),
            Ok(())
        );
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new("zoom", "zoom", "Zoom")),
            Err(TouchButtonError::Duplicate("zoom".into()))
        );
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new("other", "other", "Other")),
            Err(TouchButtonError::UnknownKey("other".into()))
        );
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new("zoom", "", "Zoom")),
            Err(TouchButtonError::EmptyKey)
        );
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new(
                "jump",
                "key.keyboard.space",
                "Jump"
            )),
            Ok(())
        );
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new(
                "use",
                "action:key.use",
                "Use"
            )),
            Ok(())
        );
        let owners: Vec<_> = registrar
            .parts
            .touch_buttons
            .iter()
            .map(|(owner, spec)| (*owner, spec.id.as_str()))
            .collect();
        assert_eq!(
            owners,
            [("first", "zoom"), ("first", "jump"), ("first", "use")]
        );
        assert!(
            registrar.refused.is_empty(),
            "a refused button is the mod's error, not startup's"
        );

        // A second mod firing the same key refuses startup, and its button is
        // not installed.
        registrar.mod_id = "second";
        registrar.register_key_mapping(KeyRegistration::new("zoom", "key.keyboard.z"));
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new("zoom", "zoom", "Zoom")),
            Ok(())
        );
        assert_eq!(registrar.refused.len(), 1);
        assert_eq!(
            registrar
                .parts
                .touch_buttons
                .iter()
                .map(|(owner, _)| *owner)
                .collect::<Vec<_>>(),
            ["first", "first", "first"]
        );

        // An unassigned button fires nothing, so it never conflicts.
        assert_eq!(
            registrar.register_touch_button(TouchButtonSpec::new(
                "spare",
                TOUCH_BUTTON_UNASSIGNED,
                "Spare"
            )),
            Ok(())
        );
        assert_eq!(registrar.refused.len(), 1);
    }
}

/// The token a button fires, if the touch layer can take it: a `key.*` or
/// `action:*` token as given, or a bare id resolved to the owning mod's key
/// mapping default. None when a bare id names no mapping of that mod.
fn token_of(
    button: &crate::TouchButtonSpec,
    owner: &str,
    mappings: &[(&'static str, crate::KeyRegistration)],
) -> Option<String> {
    if button.key_is_token() {
        Some(button.key.clone())
    } else {
        mappings
            .iter()
            .find(|(mapping_owner, mapping)| *mapping_owner == owner && mapping.id == button.key)
            .map(|(_, mapping)| mapping.key.clone())
    }
}

impl TouchButtonsRegistrar for PartRegistrar {
    fn register_touch_button(
        &mut self,
        button: crate::TouchButtonSpec,
    ) -> Result<(), crate::TouchButtonError> {
        button.check()?;
        if self
            .parts
            .touch_buttons
            .iter()
            .any(|(owner, prior)| *owner == self.mod_id && prior.id == button.id)
        {
            return Err(crate::TouchButtonError::Duplicate(button.id));
        }
        let Some(token) = token_of(&button, self.mod_id, &self.parts.key_mappings) else {
            return Err(crate::TouchButtonError::UnknownKey(button.key));
        };
        // Two buttons firing one key would fight over it; the later one refuses
        // startup, as a conflicting key mapping does. An unassigned button fires
        // nothing, so it never conflicts.
        if token != crate::TOUCH_BUTTON_UNASSIGNED
            && self.parts.touch_buttons.iter().any(|(owner, prior)| {
                token_of(prior, owner, &self.parts.key_mappings).as_deref()
                    == Some(token.as_str())
            })
        {
            self.refused.push(format!(
                "mod {}: touch button {:?} fires {token:?}, already used by another button",
                self.mod_id, button.id
            ));
            return Ok(());
        }
        self.parts.touch_buttons.push((self.mod_id, button));
        Ok(())
    }
}
