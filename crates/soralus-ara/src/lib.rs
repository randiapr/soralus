//! Pure-Rust ARA 2.3 authoring layer for Soralus built on `ara2-bridge`.
//!
//! Exposes a process-lifetime `ARAFactory`, a complete `ARADocumentController`
//! implementation (`SoralusAraModel`) that pulls host tempo/meter maps and
//! random-access audio sample data without real-time audio transfer, and
//! per-instance `ExtensionBinding` support for VST3, AU v2, AAX, and CLAP.

pub mod controller;
pub mod factory;

pub use controller::{SoralusAraModel, build_soralus_ara_plugin};
pub use factory::{
    ARA_ARCHIVE_ID, ARA_FACTORY_ID, ara_factory_ptr, bind_instance, build_soralus_factory,
    register_latest_shared_instance,
};
