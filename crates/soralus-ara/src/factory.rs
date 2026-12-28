use crate::controller::build_soralus_ara_plugin;
use ara2_bridge::core::{ApiGeneration, AraError, PlaybackTransformationFlags};
use ara2_bridge::plugin::{
    ExtensionBinding, ExtensionControllerLease, ExtensionRoles, Factory, FactoryBuilder,
    FactoryCapabilities,
};
use ara2_bridge::sys::{
    kARAContentTypeBarSignatures, kARAContentTypeNotes, kARAContentTypeTempoEntries,
};
use soralus_core::{AraRoleSummary, SoralusSharedState};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

/// Reverse-DNS ARA 2 Factory ID for Soralus.
pub const ARA_FACTORY_ID: &str = "com.apraware.soralus.ara";
/// Reverse-DNS ARA 2 Document Archive ID for Soralus.
pub const ARA_ARCHIVE_ID: &str = "com.apraware.soralus.archive.v1";

/// Process-lifetime pinned extension binding kept alive for host calls.
#[allow(unsafe_code)]
struct PinnedBinding {
    _binding: ExtensionBinding,
    _lease: ExtensionControllerLease,
}

// SAFETY: `ExtensionBinding` and `ExtensionControllerLease` are only mutated
// on the host model/main thread under `AraRuntimeRegistry`'s mutex.
#[allow(unsafe_code)]
unsafe impl Send for PinnedBinding {}

/// Retain live extension bindings & controller-backed shared states for bound instances.
struct AraRuntimeRegistry {
    /// Most recently created controller shared state (paired on `bind_instance`).
    active_controller_state: Option<Arc<SoralusSharedState>>,
    /// Per-document-controller shared states keyed by raw `ARADocumentControllerRef` address.
    by_controller_ref: HashMap<usize, Arc<SoralusSharedState>>,
    /// Live extension bindings kept pinned until host destroys the companion plugin.
    bindings: Vec<PinnedBinding>,
    /// Most recently created standalone/plugin instance shared state (for proxy adapters
    /// that bind without an explicit per-instance context).
    latest_instance_state: Option<Arc<SoralusSharedState>>,
}

impl AraRuntimeRegistry {
    fn new() -> Self {
        Self {
            active_controller_state: None,
            by_controller_ref: HashMap::new(),
            bindings: Vec::new(),
            latest_instance_state: None,
        }
    }
}

fn registry() -> &'static Mutex<AraRuntimeRegistry> {
    static REG: OnceLock<Mutex<AraRuntimeRegistry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(AraRuntimeRegistry::new()))
}

/// Record the most recently instantiated plugin's [`SoralusSharedState`] so thin
/// format proxy shims (VST3 / AU v2 / AAX) can attach it to an ARA controller.
pub fn register_latest_shared_instance(shared: Arc<SoralusSharedState>) {
    let mut reg = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.latest_instance_state = Some(shared);
}

/// Build an ARA 2.3 [`Factory`] for Soralus wired to a dedicated [`SoralusSharedState`].
///
/// # Errors
/// Returns [`AraError`] if factory construction fails.
pub fn build_soralus_factory(
    shared_override: Option<Arc<SoralusSharedState>>,
) -> Result<Factory, AraError> {
    let min_gen = if cfg!(target_arch = "aarch64") {
        ApiGeneration::V2Final
    } else {
        ApiGeneration::V2Draft
    };
    FactoryBuilder::new(ARA_FACTORY_ID, ARA_ARCHIVE_ID)
        .display(
            "Soralus",
            "Soralus Audio",
            "https://github.com/randiapr/soralus",
            env!("CARGO_PKG_VERSION"),
        )
        .generations(min_gen, ApiGeneration::V23Final)
        .capabilities(
            FactoryCapabilities::default()
                .with_analyzable_content_types([
                    kARAContentTypeTempoEntries as i32,
                    kARAContentTypeBarSignatures as i32,
                    kARAContentTypeNotes as i32,
                ])
                .with_playback_transformations(
                    PlaybackTransformationFlags::TIMESTRETCH
                        | PlaybackTransformationFlags::REFLECT_TEMPO,
                ),
        )
        .document_controller(move || {
            let shared = shared_override
                .clone()
                .unwrap_or_else(|| Arc::new(SoralusSharedState::new()));
            let mut reg = registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.active_controller_state = Some(Arc::clone(&shared));
            drop(reg);
            build_soralus_ara_plugin(shared)
        })
        .build()
}

/// Return the process-lifetime `*const ARAFactory` pointer for Soralus.
///
/// Exposed to DAW hosts through VST3 (`IMainFactory` / `IPlugInEntryPoint2`),
/// AU v2 (`kAudioUnitProperty_ARAFactory`), AAX (`soralus_aax_ara_get_factory`),
/// and CLAP (`CLAP_EXT_ARA_FACTORY`).
#[must_use]
pub fn ara_factory_ptr() -> *const c_void {
    static FACTORY_ADDR: OnceLock<usize> = OnceLock::new();
    let addr = *FACTORY_ADDR.get_or_init(|| match build_soralus_factory(None) {
        Ok(f) => {
            // ARA 2 requires the published `ARAFactory` to remain immutable for dynamic-library
            // lifetime; leaking the boxed factory guarantees a stable ABI pointer.
            let leaked: &'static Factory = Box::leak(Box::new(f));
            leaked.as_raw() as usize
        }
        Err(err) => {
            log::error!("soralus-ara: failed to build ARAFactory: {err}");
            0
        }
    });
    addr as *const c_void
}

/// Bind a plugin instance to an ARA 2 `ARADocumentControllerRef` with the host's
/// `known_roles` and `assigned_roles` bitmasks.
///
/// Returns a stable `*const ARAPlugInExtensionInstance` pointer for the DAW host.
#[must_use]
pub fn bind_instance(
    plugin_shared: Option<Arc<SoralusSharedState>>,
    document_controller_ref: *mut c_void,
    known_roles: u32,
    assigned_roles: u32,
) -> Option<*const c_void> {
    let supported = ExtensionRoles::PLAYBACK_RENDERER
        | ExtensionRoles::EDITOR_RENDERER
        | ExtensionRoles::EDITOR_VIEW;
    let known = ExtensionRoles::from_bits_truncate(known_roles as i32);
    let assigned = ExtensionRoles::from_bits_truncate(assigned_roles as i32);
    let (binding, lease) =
        ExtensionBinding::new(ApiGeneration::V23Final, known, assigned, supported).ok()?;
    let enabled = binding.enabled_roles();
    let raw_ptr = binding.as_raw().cast::<c_void>();

    let mut reg = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = document_controller_ref as usize;
    let controller_state = reg
        .by_controller_ref
        .get(&key)
        .cloned()
        .or_else(|| reg.active_controller_state.clone())
        .unwrap_or_else(|| Arc::new(SoralusSharedState::new()));
    if key != 0 {
        reg.by_controller_ref
            .insert(key, Arc::clone(&controller_state));
    }

    let mut status = controller_state.ara_status();
    status.connected = true;
    status.roles = AraRoleSummary {
        playback_renderer: enabled.contains(ExtensionRoles::PLAYBACK_RENDERER),
        editor_renderer: enabled.contains(ExtensionRoles::EDITOR_RENDERER),
        editor_view: enabled.contains(ExtensionRoles::EDITOR_VIEW),
    };
    controller_state.set_ara_status(status);

    let target_plugin = plugin_shared.or_else(|| reg.latest_instance_state.clone());
    if let Some(plugin_state) = target_plugin {
        plugin_state.attach_to_controller(&controller_state);
    }

    reg.bindings.push(PinnedBinding {
        _binding: binding,
        _lease: lease,
    });
    Some(raw_ptr)
}
