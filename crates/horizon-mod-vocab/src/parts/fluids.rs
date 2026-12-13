use super::*;
/// The world fluids the mods declared in code, once they have all registered.
pub fn declared_world_fluids() -> InstalledRef<[(String, crate::WorldFluid)]> {
    installed().map_or(InstalledRef::static_ref(&[]), |handle| {
        handle.ref_of(|installed| &installed.world_fluids)
    })
}

impl HookParts {
    pub(crate) fn fluid<S: AsRef<str>>(
        &self,
        id: impl FnOnce() -> Option<S>,
    ) -> &[Attached<dyn FluidPart>] {
        attached(&self.fluids, id)
    }
}

impl dyn Registrar + '_ {
    /// Attach `part` to the world fluid `fluid`, a mod's, by the id it was declared with.
    pub fn fluid_part<P: FluidPart>(&mut self, fluid: &str, part: P) {
        self.attach_fluid_part(fluid, type_name::<P>(), Arc::new(part));
    }
}

pub(crate) fn resolved_fluids() -> InstalledRef<OnceLock<horizon_mod_runtime::registry_keys::Names>>
{
    static EMPTY: OnceLock<horizon_mod_runtime::registry_keys::Names> = OnceLock::new();
    installed().map_or(InstalledRef::static_ref(&EMPTY), |handle| {
        handle.ref_of(|installed| &installed.fluids)
    })
}

/// Registrar operations for fluids.
pub trait FluidsRegistrar {
    /// Request a fluid by canonical registry id, checked when the registry loads.
    fn fluid_key(&mut self, id: &str) -> crate::FluidKey;

    /// Declare a tank-only fluid in a namespace owned by this mod's manifest and return its key.
    fn declare_fluid(&mut self, path: &str) -> crate::FluidKey;

    /// Declare a fluid in a namespace owned by this mod's manifest that exists in the world (NeoForge's
    /// `RegisterEvent` for a `FluidType`), with its block and, as `fluid` says, its bucket. Its
    /// `data/<mod id>/horizon/fluid/<path>.json`, if any, says how it looks.
    fn declare_world_fluid(&mut self, path: &str, fluid: crate::WorldFluid) -> crate::FluidKey;

    /// Attach `part`, of kind `kind`, to the world fluid `fluid`.
    fn attach_fluid_part(&mut self, fluid: &str, kind: &'static str, part: Arc<dyn FluidPart>);
}
