use super::*;
/// Owner-bound settings retained for the client's mod pages and typed reads.
pub fn settings() -> InstalledRef<[(&'static str, crate::SettingSpec)]> {
    installed().map_or(InstalledRef::static_ref(&[]), |handle| {
        handle.ref_of(|installed| &installed.keys.settings)
    })
}

/// The setting `key` mod `mod_id` registered, if any.
pub fn setting(mod_id: &str, key: &str) -> Option<InstalledRef<crate::SettingSpec>> {
    let settings = settings();
    settings
        .iter()
        .find(|(owner, spec)| *owner == mod_id && spec.key == key)
        .map(|(_, spec)| InstalledRef::owned(Arc::new(spec.clone())))
}

/// The category mod `mod_id` gave its setting `key`, if any.
pub fn setting_category(mod_id: &str, key: &str) -> Option<String> {
    installed().and_then(|installed| {
        installed
            .keys
            .setting_categories
            .iter()
            .find(|(owner, k, _)| *owner == mod_id && k.as_str() == key)
            .map(|(_, _, category)| category.clone())
    })
}

/// Registrar operations for settings.
pub trait SettingsRegistrar {
    /// Register a setting shown on the calling mod's page in Options > Mods (NeoForge's
    /// `ModConfigSpec` entries). Called from `Hooks::register`; client settings only. A setting
    /// [`SettingSpec::check`](crate::SettingSpec::check) refuses, or a key the mod registered
    /// already, is not registered and comes back as the error.
    fn register_setting(&mut self, setting: crate::SettingSpec) -> Result<(), crate::SettingError>;
    /// Give a setting the mod registered already a section on its page in Options > Mods:
    /// settings sharing a category are drawn under one heading, in registration order.
    /// Called from `Hooks::register`, after `register_setting` for the same key; a key
    /// the calling mod never registered, or an empty category, is refused.
    fn categorize_setting(
        &mut self,
        key: &str,
        category: &str,
    ) -> Result<(), crate::CategorizeSettingError>;
}
