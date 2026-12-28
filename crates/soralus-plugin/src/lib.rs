//! Soralus multi-format audio plugin (Standalone, AU v2, VST3, AAX, CLAP) with ARA 2.3 & `egui`.

use soralus_core::{
    PitchCorrectionSettings, RenderEngine, SoralusSharedState, TRANSFER_CHUNK_FRAMES, TransferChunk,
};
use soralus_ui::{
    DEFAULT_EDITOR_SIZE, MAX_EDITOR_SIZE, MIN_EDITOR_SIZE, SoralusEditorUi, SoralusParamsBridge,
};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use truce::prelude::*;

static DESKTOP_APP_HOST: AtomicBool = AtomicBool::new(false);

/// Mark this process as running inside the Soralus desktop app (`truce-standalone`).
///
/// `truce-standalone` intercepts `Space` and toggles `context.transport.playing`,
/// but its transport clock has no seekable timeline. When enabled, edges on
/// `context.transport.playing` toggle Soralus's own seekable transport instead of
/// overriding the playhead with the unseekable host clock.
pub fn set_desktop_app_host(enabled: bool) {
    DESKTOP_APP_HOST.store(enabled, Ordering::Release);
}

#[must_use]
fn is_desktop_app_host() -> bool {
    DESKTOP_APP_HOST.load(Ordering::Acquire)
}
use truce_egui::{EditorUi, EguiEditor};
use truce_font::JETBRAINS_MONO;

use SoralusParamsParamId as P;

/// Host-automatable parameters + `#[skip]` shared ARA/document/editor state.
#[derive(Params)]
pub struct SoralusParams {
    #[param(
        name = "Output Gain",
        range = "linear(-60, 12)",
        default = 0.0,
        unit = "dB",
        smooth = "exp(5)"
    )]
    pub output_gain: FloatParam,

    #[param(
        name = "Pitch Center",
        range = "linear(0, 1)",
        default = 0.0,
        unit = "%",
        smooth = "exp(10)"
    )]
    pub pitch_correction: FloatParam,

    #[param(
        name = "Retune Speed",
        range = "linear(0, 400)",
        default = 40.0,
        unit = "ms",
        smooth = "exp(10)"
    )]
    pub retune_speed: FloatParam,

    #[param(
        name = "Humanize",
        range = "linear(0, 1)",
        default = 0.35,
        unit = "%",
        smooth = "exp(10)"
    )]
    pub humanize: FloatParam,

    #[param(
        name = "Flex-Tune",
        range = "linear(0, 1)",
        default = 0.25,
        unit = "%",
        smooth = "exp(10)"
    )]
    pub flex_tune: FloatParam,

    #[param(
        name = "Formant Shift",
        range = "linear(-12, 12)",
        default = 0.0,
        unit = "st",
        smooth = "exp(10)"
    )]
    pub formant_shift: FloatParam,

    #[param(name = "Bypass", default = false, flags = "bypass")]
    pub bypass: BoolParam,

    #[meter]
    pub meter_l: MeterSlot,

    #[meter]
    pub meter_r: MeterSlot,

    /// Shared document model, ARA 2 sync hub, and lock-free UI <-> audio queues.
    #[skip]
    pub shared: Arc<SoralusSharedState>,
}

impl SoralusParamsBridge for SoralusParams {
    fn shared_state(&self) -> &Arc<SoralusSharedState> {
        &self.shared
    }

    fn output_gain_param_id() -> u32 {
        u32::from(P::OutputGain)
    }

    fn pitch_correction_param_id() -> u32 {
        u32::from(P::PitchCorrection)
    }

    fn retune_speed_param_id() -> u32 {
        u32::from(P::RetuneSpeed)
    }

    fn humanize_param_id() -> u32 {
        u32::from(P::Humanize)
    }

    fn flex_tune_param_id() -> u32 {
        u32::from(P::FlexTune)
    }

    fn formant_shift_param_id() -> u32 {
        u32::from(P::FormantShift)
    }

    fn bypass_param_id() -> u32 {
        u32::from(P::Bypass)
    }

    fn meter_left_id() -> u32 {
        u32::from(P::MeterL)
    }

    fn meter_right_id() -> u32 {
        u32::from(P::MeterR)
    }
}

/// Real-time audio-thread DSP state (exclusive to the audio thread, zero allocations in `process`).
#[derive(Default)]
pub struct SoralusDspState {
    engine: RenderEngine,
    sample_rate: f64,
    transfer_chunk: TransferChunk,
    prev_host_transport_playing: bool,
}

/// Plugin descriptor implementing `truce`'s `PluginLogic`.
pub struct SoralusPlugin;

impl PluginLogic for SoralusPlugin {
    type Params = SoralusParams;
    type DspState = SoralusDspState;

    fn init(params: &SoralusParams, _cx: &InitContext) -> SoralusDspState {
        // Register this instance's shared hub so thin ARA format proxies (VST3/AU/AAX)
        // can attach it when the DAW calls `bindToDocumentControllerWithRoles`.
        soralus_ara::register_latest_shared_instance(Arc::clone(&params.shared));
        SoralusDspState {
            engine: RenderEngine::new(44_100.0),
            sample_rate: 44_100.0,
            transfer_chunk: TransferChunk::default(),
            prev_host_transport_playing: false,
        }
    }

    fn reset(state: &mut SoralusDspState, params: &SoralusParams, config: &AudioConfig) {
        state.sample_rate = config.sample_rate;
        state.engine.set_sample_rate(config.sample_rate);
        params.shared.set_transport_telemetry(
            state.engine.standalone_position_samples(),
            state.sample_rate,
            state.engine.standalone_playing(),
            false,
        );
    }

    fn process(
        state: &mut SoralusDspState,
        params: &SoralusParams,
        buffer: &mut AudioBuffer,
        _events: &EventList,
        context: &mut ProcessContext,
    ) -> ProcessStatus {
        // Drain lock-free RenderPlan updates & UI transport/audition commands (wait-free).
        if let Some(plan) = params.shared.take_pending_plan() {
            state.engine.set_plan(plan);
        }
        while let Some(cmd) = params.shared.pop_audio_command() {
            state.engine.apply_command(cmd);
        }

        let bypassed = params.bypass.value();
        let num_frames = buffer.num_samples();
        let num_channels = buffer.channels();

        if bypassed {
            for ch in 0..num_channels {
                let (inp, out) = buffer.io(ch);
                out[..num_frames].copy_from_slice(&inp[..num_frames]);
            }
            return ProcessStatus::Normal;
        }

        let transport = context.transport;
        let desktop_host = is_desktop_app_host();
        if desktop_host && transport.playing != state.prev_host_transport_playing {
            state.prev_host_transport_playing = transport.playing;
            let cmd = if state.engine.standalone_playing() {
                soralus_core::AudioCommand::StandaloneStop
            } else {
                soralus_core::AudioCommand::StandalonePlay
            };
            state.engine.apply_command(cmd);
        }
        let daw_playing = !desktop_host && transport.playing;
        let daw_pos = transport.position_samples;
        let transfer_armed = params.shared.is_transfer_armed();

        // Capture incoming audio lock-free when Transfer is armed (FL Studio / non-ARA insert mode).
        if transfer_armed && num_channels > 0 && num_frames > 0 {
            let mut offset = 0usize;
            while offset < num_frames {
                let take = (num_frames - offset).min(TRANSFER_CHUNK_FRAMES);
                state.transfer_chunk.num_channels = num_channels.min(2) as u8;
                state.transfer_chunk.frames = take as u16;
                state.transfer_chunk.daw_sample_pos = daw_pos + offset as i64;
                {
                    let (inp_l, _) = buffer.io(0);
                    state.transfer_chunk.left[..take]
                        .copy_from_slice(&inp_l[offset..offset + take]);
                }
                if num_channels >= 2 {
                    let (inp_r, _) = buffer.io(1);
                    state.transfer_chunk.right[..take]
                        .copy_from_slice(&inp_r[offset..offset + take]);
                } else {
                    state.transfer_chunk.right[..take]
                        .copy_from_slice(&state.transfer_chunk.left[..take]);
                }
                params.shared.push_transfer_chunk(state.transfer_chunk);
                offset += take;
            }
        }

        for i in 0..num_frames {
            let gain = db_to_linear(params.output_gain.read());
            let settings = PitchCorrectionSettings {
                pitch_center: params.pitch_correction.read().clamp(0.0, 1.0),
                retune_speed_ms: params.retune_speed.read().clamp(0.0, 400.0),
                humanize: params.humanize.read().clamp(0.0, 1.0),
                flex_tune: params.flex_tune.read().clamp(0.0, 1.0),
                formant_shift_semitones: params.formant_shift.read().clamp(-12.0, 12.0),
            };
            for ch in 0..num_channels {
                let (inp, out) = buffer.io(ch);
                let is_last = ch + 1 == num_channels;
                out[i] = state.engine.render_sample(
                    daw_playing && !transfer_armed,
                    daw_pos,
                    i,
                    ch,
                    is_last,
                    inp[i],
                    settings,
                    gain,
                );
            }
        }

        let playhead = if daw_playing {
            daw_pos + num_frames as i64
        } else {
            state.engine.standalone_position_samples()
        };
        params.shared.set_transport_telemetry(
            playhead,
            state.sample_rate,
            state.engine.standalone_playing(),
            daw_playing,
        );

        if buffer.num_output_channels() >= 1 {
            context.set_meter(P::MeterL, buffer.output_peak(0));
        }
        if buffer.num_output_channels() >= 2 {
            context.set_meter(P::MeterR, buffer.output_peak(1));
        }

        ProcessStatus::Normal
    }

    fn editor(params: Arc<SoralusParams>) -> Box<dyn Editor> {
        let mut editor_ui = SoralusEditorUi::new();
        EguiEditor::new(params, DEFAULT_EDITOR_SIZE, move |ui, state| {
            editor_ui.ui(ui, state);
        })
        .with_visuals(truce_egui::theme::dark())
        .with_font(JETBRAINS_MONO)
        .resizable(true)
        .maximizable(true)
        .min_size(MIN_EDITOR_SIZE)
        .max_size(MAX_EDITOR_SIZE)
        .into_editor()
    }
}

// ---------------------------------------------------------------------------
// Plugin runtime wrapper (`pub type Plugin`) + format exports with ARA 2 proxies
// ---------------------------------------------------------------------------

truce::__reexport::export_plugin!(SoralusPlugin, SoralusParams);

mod __soralus_runtime {
    #[allow(clippy::wildcard_imports)]
    use super::*;

    truce::__reexport::__truce_meta_root!(SoralusParams);

    truce::__reexport::export_static! {
        params: SoralusParams,
        info: truce::prelude::plugin_info!(),
        logic: SoralusPlugin,
    }
}

/// Unified plugin export type consumed by `truce-standalone`, `truce-test`,
/// and all DAW format wrappers.
pub type Plugin = __soralus_runtime::__HotShellWrapper;

/// Screenshot FFI export compatible with `cargo truce screenshot`.
///
/// # Safety
/// Pointer/length pairs must satisfy the `cargo-truce` screenshot FFI contract.
#[doc(hidden)]
#[unsafe(no_mangle)]
#[allow(unsafe_code)]
pub unsafe extern "C" fn __truce_screenshot(
    state_ptr: *const u8,
    state_len: usize,
    out_path_ptr: *const u8,
    out_path_len: usize,
    scale: f64,
) -> u32 {
    let state: Option<&[u8]> = if state_len == 0 {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(state_ptr, state_len) })
    };
    let path_bytes = unsafe { std::slice::from_raw_parts(out_path_ptr, out_path_len) };
    let Ok(path_str) = std::str::from_utf8(path_bytes) else {
        return 1;
    };
    let path = std::path::Path::new(path_str);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let resolved_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        truce::core::screenshot::DEFAULT_SCREENSHOT_SCALE
    };
    truce::core::wrapper::run_extern_callback_with::<Plugin, u32>("screenshot", "render", 2, || {
        let (pixels, w, h) =
            truce::core::screenshot::render_with_state_at_scale::<Plugin>(state, resolved_scale);
        truce::core::screenshot::save_png(path, &pixels, w, h);
        0
    })
}

// ---------------------------------------------------------------------------
// Shared C ABI ARA 2 bridge callbacks invoked by the VST3 / AU / AAX proxies
// ---------------------------------------------------------------------------

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn soralus_ara_get_factory() -> *const c_void {
    soralus_ara::ara_factory_ptr()
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn soralus_ara_bind_document_controller(
    document_controller_ref: *mut c_void,
    known_roles: u32,
    assigned_roles: u32,
) -> *const c_void {
    soralus_ara::bind_instance(None, document_controller_ref, known_roles, assigned_roles)
        .unwrap_or(std::ptr::null())
}

// --- CLAP format export (via published truce-clap 7.0.2) ---
#[cfg(feature = "clap")]
mod _clap_export {
    use super::Plugin;
    truce_clap::export_clap!(Plugin);
}

// --- VST3 + ARA 2 format export (wraps published truce-vst3 7.0.2 factory) ---
#[cfg(feature = "vst3")]
#[allow(unsafe_code)]
mod _vst3_ara_export {
    use super::Plugin;
    use std::ffi::c_void;

    unsafe extern "C" {
        fn soralus_vst3_wrap_factory(inner_factory: *mut c_void) -> *mut c_void;
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn truce_vst3_init() {
        truce_vst3::register_vst3::<Plugin>();
    }

    /// VST3 module entry point returning the ARA 2-enabled `IPluginFactory3`.
    ///
    /// # Safety
    /// Called by VST3 hosts per the Steinberg VST3 module ABI.
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub unsafe extern "C" fn GetPluginFactory() -> *mut c_void {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            truce_vst3_init();
        });
        let inner = unsafe { truce_vst3::ffi::truce_vst3_get_factory() };
        unsafe { soralus_vst3_wrap_factory(inner) }
    }

    #[cfg(target_os = "macos")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn BundleEntry(_: *mut c_void) -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    #[unsafe(no_mangle)]
    pub extern "system" fn bundleEntry(_: *mut c_void) -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn BundleExit() -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    #[unsafe(no_mangle)]
    pub extern "system" fn bundleExit() -> bool {
        true
    }

    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn ModuleEntry(_: *mut c_void) -> bool {
        true
    }

    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn ModuleExit() -> bool {
        true
    }

    #[cfg(target_os = "windows")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn InitDll() -> bool {
        true
    }

    #[cfg(target_os = "windows")]
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub extern "system" fn ExitDll() -> bool {
        true
    }
}

// --- AU v2 + ARA 2 format export (wraps published truce-au 7.0.2 factory) ---
#[cfg(all(feature = "au", target_os = "macos"))]
#[allow(unsafe_code)]
mod _au_ara_export {
    use super::Plugin;
    use std::ffi::c_void;

    unsafe extern "C" {
        fn truce_au_v2_factory_bridge(desc: *const c_void) -> *mut c_void;
        fn soralus_au_wrap_component_interface(raw_iface: *mut c_void) -> *mut c_void;
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn truce_au_init() {
        truce_au::register_au::<Plugin>();
    }

    /// Audio Unit v2 factory entry point returning the ARA 2-enabled component interface.
    ///
    /// # Safety
    /// Called by macOS `CoreAudio` / `AudioComponentManager`.
    #[unsafe(no_mangle)]
    #[allow(non_snake_case)]
    pub unsafe extern "C" fn TruceAUFactory(desc: *const c_void) -> *mut c_void {
        let iface = unsafe { truce_au_v2_factory_bridge(desc) };
        unsafe { soralus_au_wrap_component_interface(iface) }
    }
}

// --- AAX + ARA 2 format export (via published truce-aax 7.0.2 + ARA exports) ---
#[cfg(feature = "aax")]
#[allow(unsafe_code)]
mod _aax_ara_export {
    use super::Plugin;
    use std::ffi::c_void;

    truce_aax::export_aax!(Plugin);

    #[unsafe(no_mangle)]
    pub extern "C" fn soralus_aax_ara_get_factory() -> *const c_void {
        soralus_ara::ara_factory_ptr()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn soralus_aax_ara_bind(
        document_controller_ref: *mut c_void,
        known_roles: u32,
        assigned_roles: u32,
    ) -> *const c_void {
        soralus_ara::bind_instance(None, document_controller_ref, known_roles, assigned_roles)
            .unwrap_or(std::ptr::null())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use truce_test::{InputSource, assertions, driver};

    #[test]
    fn info_is_valid() {
        truce_test::assert_valid_info::<Plugin>();
    }

    #[test]
    fn has_editor() {
        truce_test::assert_has_editor::<Plugin>();
    }

    #[test]
    fn state_round_trips() {
        truce_test::assert_state_round_trip::<Plugin>();
    }

    #[test]
    fn renders_passthrough_without_nans() {
        let result = driver!(Plugin)
            .duration(Duration::from_millis(20))
            .input(InputSource::Constant(0.4))
            .run();
        assertions::assert_nonzero(&result);
        assertions::assert_no_nans(&result);
    }

    #[test]
    fn ara_factory_export_is_valid() {
        let ptr = soralus_ara_get_factory();
        assert!(!ptr.is_null());
    }

    #[cfg(feature = "vst3")]
    #[test]
    #[allow(unsafe_code, clippy::too_many_lines)]
    fn vst3_factory_exposes_ara_main_factory_and_entry_point2() {
        #[repr(C)]
        struct PClassInfo {
            cid: [u8; 16],
            cardinality: i32,
            category: [u8; 32],
            name: [u8; 64],
        }
        #[repr(C)]
        struct IPluginFactoryVtbl {
            query_interface: unsafe extern "C" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32,
            add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
            release: unsafe extern "C" fn(*mut c_void) -> u32,
            get_factory_info: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
            count_classes: unsafe extern "C" fn(*mut c_void) -> i32,
            get_class_info: unsafe extern "C" fn(*mut c_void, i32, *mut PClassInfo) -> i32,
            create_instance:
                unsafe extern "C" fn(*mut c_void, *const u8, *const u8, *mut *mut c_void) -> i32,
        }
        #[repr(C)]
        struct IAraMainFactoryVtbl {
            query_interface: unsafe extern "C" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32,
            add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
            release: unsafe extern "C" fn(*mut c_void) -> u32,
            get_factory: unsafe extern "C" fn(*mut c_void) -> *const c_void,
        }
        #[repr(C)]
        struct IAraEntry2Vtbl {
            query_interface: unsafe extern "C" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32,
            add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
            release: unsafe extern "C" fn(*mut c_void) -> u32,
            get_factory: unsafe extern "C" fn(*mut c_void) -> *const c_void,
            bind_with_roles:
                unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32) -> *const c_void,
        }

        const fn make_iid(l1: u32, l2: u32, l3: u32, l4: u32) -> [u8; 16] {
            #[cfg(target_os = "windows")]
            {
                [
                    (l1 & 0xFF) as u8,
                    ((l1 >> 8) & 0xFF) as u8,
                    ((l1 >> 16) & 0xFF) as u8,
                    ((l1 >> 24) & 0xFF) as u8,
                    ((l2 >> 16) & 0xFF) as u8,
                    ((l2 >> 24) & 0xFF) as u8,
                    (l2 & 0xFF) as u8,
                    ((l2 >> 8) & 0xFF) as u8,
                    ((l3 >> 24) & 0xFF) as u8,
                    ((l3 >> 16) & 0xFF) as u8,
                    ((l3 >> 8) & 0xFF) as u8,
                    (l3 & 0xFF) as u8,
                    ((l4 >> 24) & 0xFF) as u8,
                    ((l4 >> 16) & 0xFF) as u8,
                    ((l4 >> 8) & 0xFF) as u8,
                    (l4 & 0xFF) as u8,
                ]
            }
            #[cfg(not(target_os = "windows"))]
            {
                [
                    ((l1 >> 24) & 0xFF) as u8,
                    ((l1 >> 16) & 0xFF) as u8,
                    ((l1 >> 8) & 0xFF) as u8,
                    (l1 & 0xFF) as u8,
                    ((l2 >> 24) & 0xFF) as u8,
                    ((l2 >> 16) & 0xFF) as u8,
                    ((l2 >> 8) & 0xFF) as u8,
                    (l2 & 0xFF) as u8,
                    ((l3 >> 24) & 0xFF) as u8,
                    ((l3 >> 16) & 0xFF) as u8,
                    ((l3 >> 8) & 0xFF) as u8,
                    (l3 & 0xFF) as u8,
                    ((l4 >> 24) & 0xFF) as u8,
                    ((l4 >> 16) & 0xFF) as u8,
                    ((l4 >> 8) & 0xFF) as u8,
                    (l4 & 0xFF) as u8,
                ]
            }
        }

        // Platform-correct COM IIDs (mixed-endian on Windows, big-endian on macOS/Linux)
        // matching `MAKE_IID` in `vst3_ara_proxy.cpp`.
        let icomp_iid = make_iid(0xE831_FF31, 0xF2D5_4301, 0x928E_BBEE, 0x2569_7802);
        let ara_mf_iid = make_iid(0xDB2A_1669, 0xFAFD_42A5, 0xA82F_864F, 0x7B68_72EA);
        let ara_ep2_iid = make_iid(0xCD9A_5913, 0xC9EB_46D7, 0x96CA_53AD, 0xD1DB_89F5);

        unsafe {
            let factory = _vst3_ara_export::GetPluginFactory();
            assert!(!factory.is_null());
            let vtbl = &*(*(factory as *const *const IPluginFactoryVtbl));
            assert_eq!((vtbl.count_classes)(factory), 2);

            let mut cls0 = std::mem::zeroed::<PClassInfo>();
            let mut cls1 = std::mem::zeroed::<PClassInfo>();
            assert_eq!((vtbl.get_class_info)(factory, 0, &raw mut cls0), 0);
            assert_eq!((vtbl.get_class_info)(factory, 1, &raw mut cls1), 0);
            let cat1 = std::ffi::CStr::from_ptr(cls1.category.as_ptr().cast())
                .to_str()
                .unwrap();
            assert_eq!(cat1, "ARA Main Factory Class");

            // Instantiate ARA::IMainFactory
            let mut mf: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (vtbl.create_instance)(
                    factory,
                    cls1.cid.as_ptr(),
                    ara_mf_iid.as_ptr(),
                    &raw mut mf
                ),
                0
            );
            assert!(!mf.is_null());
            let mf_vtbl = &*(*(mf as *const *const IAraMainFactoryVtbl));
            assert_eq!((mf_vtbl.get_factory)(mf), soralus_ara_get_factory());
            (mf_vtbl.release)(mf);

            // Instantiate IComponent and QI ARA::IPlugInEntryPoint2
            let mut comp: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (vtbl.create_instance)(
                    factory,
                    cls0.cid.as_ptr(),
                    icomp_iid.as_ptr(),
                    &raw mut comp
                ),
                0
            );
            assert!(!comp.is_null());
            let comp_vtbl = &*(*(comp as *const *const IPluginFactoryVtbl));
            let mut ep2: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (comp_vtbl.query_interface)(comp, ara_ep2_iid.as_ptr(), &raw mut ep2),
                0
            );
            assert!(!ep2.is_null());
            let ep2_vtbl = &*(*(ep2 as *const *const IAraEntry2Vtbl));
            assert_eq!((ep2_vtbl.get_factory)(ep2), soralus_ara_get_factory());
            let ext = (ep2_vtbl.bind_with_roles)(ep2, std::ptr::null_mut(), 7, 7);
            assert!(!ext.is_null());
            (ep2_vtbl.release)(ep2);
            (comp_vtbl.release)(comp);
        }
    }

    #[cfg(all(feature = "au", target_os = "macos"))]
    #[test]
    #[allow(unsafe_code)]
    fn au_v2_factory_exposes_ara_properties() {
        #[repr(C)]
        struct AudioComponentPlugInInterface {
            open: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
            close: unsafe extern "C" fn(*mut c_void) -> i32,
            lookup: unsafe extern "C" fn(i16) -> *const c_void,
            reserved: *mut c_void,
        }
        #[repr(C)]
        struct AraAuFactory {
            magic: u32,
            pad: u32,
            out_factory: *const c_void,
        }
        #[repr(C)]
        struct AraAuBinding {
            magic: u32,
            pad: u32,
            doc_controller_ref: *mut c_void,
            out_extension: *const c_void,
            known_roles: u32,
            assigned_roles: u32,
        }

        type GetPropInfoFn =
            unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut u32, *mut u8) -> i32;
        type GetPropFn =
            unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut c_void, *mut u32) -> i32;

        unsafe {
            _au_ara_export::truce_au_init();
            let iface = _au_ara_export::TruceAUFactory(std::ptr::null())
                .cast::<AudioComponentPlugInInterface>();
            assert!(!iface.is_null());
            let lookup = (*iface).lookup;
            let get_info: GetPropInfoFn = std::mem::transmute(lookup(0x0003));
            let get_prop: GetPropFn = std::mem::transmute(lookup(0x0004));

            // kAudioUnitProperty_ARAFactory ('AraF')
            let mut size = 0u32;
            let mut writable = 1u8;
            assert_eq!(
                get_info(
                    iface.cast(),
                    0x4172_6146,
                    0,
                    0,
                    &raw mut size,
                    &raw mut writable
                ),
                0
            );
            assert_eq!(size as usize, std::mem::size_of::<AraAuFactory>());
            assert_eq!(writable, 0);

            let mut fac = AraAuFactory {
                magic: 0x4172_6121,
                pad: 0,
                out_factory: std::ptr::null(),
            };
            assert_eq!(
                get_prop(
                    iface.cast(),
                    0x4172_6146,
                    0,
                    0,
                    std::ptr::from_mut(&mut fac).cast(),
                    &raw mut size
                ),
                0
            );
            assert_eq!(fac.out_factory, soralus_ara_get_factory());

            // kAudioUnitProperty_ARAPlugInExtensionBindingWithRoles ('AraE')
            let mut bsize = std::mem::size_of::<AraAuBinding>() as u32;
            let mut bind = AraAuBinding {
                magic: 0x4172_6121,
                pad: 0,
                doc_controller_ref: std::ptr::null_mut(),
                out_extension: std::ptr::null(),
                known_roles: 7,
                assigned_roles: 7,
            };
            assert_eq!(
                get_prop(
                    iface.cast(),
                    0x4172_6145,
                    0,
                    0,
                    std::ptr::from_mut(&mut bind).cast(),
                    &raw mut bsize
                ),
                0
            );
            assert!(!bind.out_extension.is_null());
        }
    }

    #[test]
    fn desktop_app_host_honors_seek_and_stop_when_shell_transport_is_playing() {
        let params = SoralusParams::new();
        params.shared.load_demo_melody();

        let mut state = SoralusPlugin::init(&params, &InitContext::new(None));
        let sr = 48_000.0;
        SoralusPlugin::reset(&mut state, &params, &AudioConfig::new(sr, 256));

        set_desktop_app_host(true);

        let in_l = [0.0_f32; 128];
        let in_r = [0.0_f32; 128];
        let mut out_l = [0.0_f32; 128];
        let mut out_r = [0.0_f32; 128];
        let events = EventList::with_capacity(0);
        let mut out_events = EventList::with_capacity(0);

        // 1. Simulate truce-standalone Space press flipping host transport.playing = true.
        {
            let inputs: [&[f32]; 2] = [&in_l, &in_r];
            let mut outputs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            let mut buf = AudioBuffer::from_slices_checked(&inputs, &mut outputs, 128);
            let transport = TransportInfo {
                playing: true,
                position_samples: 0,
                ..TransportInfo::default()
            };
            let mut ctx = ProcessContext::new(&transport, sr, 128, &mut out_events);
            SoralusPlugin::process(&mut state, &params, &mut buf, &events, &mut ctx);
        }
        assert!(params.shared.is_standalone_playing());
        assert!(!params.shared.is_daw_playing());

        // 2. Seek playhead marker to 1.0s while shell transport.playing is STILL true at pos 128.
        let target_pos = 48_000_i64;
        params.shared.seek_playhead(target_pos);
        {
            let inputs: [&[f32]; 2] = [&in_l, &in_r];
            let mut outputs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            let mut buf = AudioBuffer::from_slices_checked(&inputs, &mut outputs, 128);
            let transport = TransportInfo {
                playing: true,
                position_samples: 128,
                ..TransportInfo::default()
            };
            let mut ctx = ProcessContext::new(&transport, sr, 128, &mut out_events);
            SoralusPlugin::process(&mut state, &params, &mut buf, &events, &mut ctx);
        }
        assert_eq!(
            params.shared.playhead_samples(),
            target_pos + 128,
            "playhead must follow seek target, not unseekable truce-standalone daw_pos"
        );

        // 3. Clicking Stop in UI must stop audio even while shell transport.playing remains true.
        params
            .shared
            .send_audio_command(soralus_core::AudioCommand::StandaloneStop);
        {
            let inputs: [&[f32]; 2] = [&in_l, &in_r];
            let mut outputs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            let mut buf = AudioBuffer::from_slices_checked(&inputs, &mut outputs, 128);
            let transport = TransportInfo {
                playing: true,
                position_samples: 256,
                ..TransportInfo::default()
            };
            let mut ctx = ProcessContext::new(&transport, sr, 128, &mut out_events);
            SoralusPlugin::process(&mut state, &params, &mut buf, &events, &mut ctx);
        }
        assert!(!params.shared.is_standalone_playing());
        assert!(
            out_l.iter().all(|&s| s.abs() < 1e-6),
            "stopped playback must emit silence"
        );

        set_desktop_app_host(false);
    }
}
