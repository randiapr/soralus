use ara2_bridge::core::{
    ApiGeneration, AraBool, AudioModificationProperties, AudioSourceProperties,
    ContentUpdateScopes, DocumentProperties, MusicalContextProperties, Notes,
    PlaybackRegionProperties, PlaybackTransformationFlags, RegionSequenceProperties, RestoreFilter,
};
use ara2_bridge::host::DocumentSession;
use ara2_bridge::testkit::TestHost;
use soralus_ara::{ara_factory_ptr, bind_instance, build_soralus_factory};
use soralus_core::{NoteBlobEdit, SoralusSharedState};
use std::sync::Arc;
use std::sync::atomic::AtomicU8;

static ARCHIVE_WRITER: AtomicU8 = AtomicU8::new(0);
static ARCHIVE_READER: AtomicU8 = AtomicU8::new(0);

#[test]
fn ara_factory_pointer_is_non_null_and_stable() {
    let p1 = ara_factory_ptr();
    let p2 = ara_factory_ptr();
    assert!(!p1.is_null(), "ARAFactory pointer must be non-null");
    assert_eq!(p1, p2, "ARAFactory pointer must be process-lifetime stable");
}

#[test]
#[allow(clippy::too_many_lines)]
fn ara2_host_syncs_timeline_tempo_audio_and_archives_without_realtime_transfer() {
    let shared = Arc::new(SoralusSharedState::new());
    let factory = build_soralus_factory(Some(Arc::clone(&shared))).expect("build factory");

    let host = TestHost::new(ApiGeneration::V23Final).expect("create test host");
    let loaded = host.load_factory(&factory).expect("load factory");
    let mut session = DocumentSession::new(
        &loaded,
        host.services(),
        DocumentProperties::new(Some("DAW Session")).unwrap(),
    )
    .expect("create document session");

    let sr = 48_000.0;
    let num_samples = 24_000usize; // 0.5 seconds pulled non-realtime via HostAudioReader

    let source_handle = {
        let mut edit = session.edit().expect("begin edit");

        let mc = edit
            .create_musical_context(MusicalContextProperties::new(Some("Main"), 0, None).unwrap())
            .expect("create musical context");
        edit.update_musical_context_content(mc, None, ContentUpdateScopes::empty())
            .expect("sync musical context tempo/meter");

        let mc_ref = edit.musical_context_ref(mc).expect("mc ref");
        let seq = edit
            .create_region_sequence(
                RegionSequenceProperties::new(Some("Vocal Track"), 0, mc_ref, None).unwrap(),
            )
            .expect("create sequence");

        let src = edit
            .create_audio_source(
                AudioSourceProperties::new(
                    Some("Lead Vox Take 1"),
                    "src-lead-vox-1",
                    num_samples as i64,
                    sr,
                    2,
                    AraBool::new(false),
                )
                .unwrap(),
            )
            .expect("create audio source");
        edit.set_audio_source_samples_access(src, true)
            .expect("grant non-realtime random-access samples");

        let modification = edit
            .create_audio_modification(
                src,
                AudioModificationProperties::new(Some("Mod 1"), "mod-1").unwrap(),
            )
            .expect("create modification");

        let seq_ref = edit.region_sequence_ref(seq).expect("seq ref");
        let _region = edit
            .create_playback_region(
                modification,
                PlaybackRegionProperties::for_ara2(
                    PlaybackTransformationFlags::TIMESTRETCH.bits() as i32,
                    0.0,
                    0.5,
                    2.0,
                    0.5,
                    seq_ref,
                    Some("Region 1"),
                    None,
                )
                .unwrap(),
            )
            .expect("create playback region");

        edit.finish().expect("end edit");
        src
    };

    // 1. Verify document name, tempo map, and non-realtime pulled audio samples.
    shared.read_document(|doc| {
        assert_eq!(doc.name, "DAW Session");
        assert!(doc.tempo_map.bpm_at_seconds(0.0) >= 20.0);
        assert_eq!(doc.sources.len(), 1);
        let src = doc.sources.values().next().unwrap();
        assert_eq!(src.num_channels(), 2);
        assert_eq!(src.num_samples(), num_samples);
        assert_eq!(doc.regions.len(), 1);
        let reg = doc.regions.values().next().unwrap();
        assert!((reg.start_in_playback_seconds - 2.0).abs() < 1e-6);
        assert!((reg.duration_in_playback_seconds - 0.5).abs() < 1e-6);
    });

    // 2. Verify host audio reader was actually invoked off-thread (zero real-time transfer).
    assert!(
        host.trace().count("read_audio_samples") > 0,
        "expected HostAudioReader::read to pull audio directly from host"
    );

    // 3. Verify Notes content capability is advertised to host.
    assert!(
        session
            .audio_source_content_available::<Notes>(source_handle)
            .expect("notes available")
    );
    let reader = session
        .audio_source_content_reader::<Notes>(source_handle, None)
        .expect("create notes reader");
    assert!(reader.is_some());
    drop(reader);

    // 4. Verify extension binding attaches a plugin instance to the live ARA document.
    let plugin_shared = Arc::new(SoralusSharedState::new());
    let ext_ptr = bind_instance(Some(Arc::clone(&plugin_shared)), std::ptr::null_mut(), 7, 7);
    assert!(ext_ptr.is_some());
    assert!(plugin_shared.ara_status().connected);
    assert!(plugin_shared.ara_status().roles.playback_renderer);
    assert!(plugin_shared.ara_status().roles.editor_renderer);
    assert!(plugin_shared.ara_status().roles.editor_view);

    // 5. Verify ARA 2 partial archive save/restore round-trip of user blob edits.
    let mod_id = *shared
        .read_document(|doc| doc.modifications.keys().copied().collect::<Vec<_>>())
        .first()
        .unwrap();
    shared.upsert_blob_edit(
        mod_id,
        NoteBlobEdit {
            blob_id: 1,
            pitch_offset_semitones: 3.0,
            fine_cents: -12.0,
            formant_shift_semitones: 2.5,
            time_offset_samples: 120,
            end_offset_samples: 0,
            gain_db: 2.5,
            muted: false,
        },
    );
    let store_filter = session
        .store_filter_builder()
        .document_data(true)
        .build()
        .expect("build store filter");
    session
        .store_objects_to_archive(&ARCHIVE_WRITER, Some(&store_filter))
        .expect("store ARA 2 archive");
    shared.reset_all_edits();
    assert!(shared.read_document(|doc| doc.modifications[&mod_id].edits.is_empty()));
    let saved = host.written_archive().expect("written archive bytes");
    host.set_archive_id(soralus_ara::ARA_ARCHIVE_ID);
    host.seed_archive(saved);
    let restore_filter = RestoreFilter::builder()
        .document_data(true)
        .build()
        .expect("build restore filter");
    {
        let mut edit = session.edit().expect("begin restore edit");
        edit.restore_objects_from_archive(&ARCHIVE_READER, Some(&restore_filter))
            .expect("restore ARA 2 archive");
        edit.finish().expect("finish restore edit");
    }
    shared.read_document(|doc| {
        let edit = doc.modifications[&mod_id]
            .edits
            .get(&1)
            .expect("restored blob edit");
        assert!((edit.pitch_offset_semitones - 3.0).abs() < 1e-6);
        assert!((edit.fine_cents - (-12.0)).abs() < 1e-6);
        assert!((edit.formant_shift_semitones - 2.5).abs() < 1e-6);
        assert!(!edit.muted);
        assert_eq!(edit.time_offset_samples, 120);
    });

    session.close().expect("close document session");
}

#[test]
fn ara_extension_binding_respects_partial_host_role_assignments() {
    let shared_pb = Arc::new(SoralusSharedState::new());
    // Known = all (7), assigned = PlaybackRenderer only (1).
    let ext_pb = bind_instance(Some(Arc::clone(&shared_pb)), std::ptr::null_mut(), 7, 1);
    assert!(ext_pb.is_some());
    let status_pb = shared_pb.ara_status();
    assert!(status_pb.connected);
    assert!(status_pb.roles.playback_renderer);
    assert!(!status_pb.roles.editor_renderer);
    assert!(!status_pb.roles.editor_view);

    let shared_view = Arc::new(SoralusSharedState::new());
    // Known = all (7), assigned = EditorView only (4).
    let ext_view = bind_instance(Some(Arc::clone(&shared_view)), std::ptr::null_mut(), 7, 4);
    assert!(ext_view.is_some());
    let status_view = shared_view.ara_status();
    assert!(status_view.connected);
    assert!(!status_view.roles.playback_renderer);
    assert!(status_view.roles.editor_view);
}

#[test]
fn ara_cloned_modification_preserves_and_isolates_edits() {
    let shared = Arc::new(SoralusSharedState::new());
    let factory = build_soralus_factory(Some(Arc::clone(&shared))).expect("build factory");
    let host = TestHost::new(ApiGeneration::V23Final).expect("test host");
    let loaded = host.load_factory(&factory).expect("load factory");
    let mut session = DocumentSession::new(
        &loaded,
        host.services(),
        DocumentProperties::new(Some("Clone Session")).unwrap(),
    )
    .expect("session");

    let mod_a = {
        let mut edit = session.edit().expect("begin edit");
        let src = edit
            .create_audio_source(
                AudioSourceProperties::new(
                    Some("Take A"),
                    "src-clone-1",
                    4800,
                    48_000.0,
                    1,
                    AraBool::new(false),
                )
                .unwrap(),
            )
            .expect("source");
        let m = edit
            .create_audio_modification(
                src,
                AudioModificationProperties::new(Some("Orig"), "mod-orig").unwrap(),
            )
            .expect("mod");
        edit.finish().expect("finish");
        m
    };

    let orig_id = shared.read_document(|d| *d.modifications.keys().next().unwrap());
    shared.upsert_blob_edit(
        orig_id,
        NoteBlobEdit {
            blob_id: 1,
            pitch_offset_semitones: 4.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
        },
    );

    {
        let mut edit = session.edit().expect("begin clone edit");
        let _cloned = edit
            .clone_audio_modification(
                mod_a,
                AudioModificationProperties::new(Some("Harmony Clone"), "mod-clone").unwrap(),
            )
            .expect("clone modification");
        edit.finish().expect("finish clone");
    }

    let mod_ids = shared.read_document(|d| d.modifications.keys().copied().collect::<Vec<_>>());
    assert_eq!(mod_ids.len(), 2);
    let clone_id = mod_ids.into_iter().find(|&id| id != orig_id).unwrap();

    // Clone inherits original edit, and modifying clone does not mutate original.
    shared.read_document(|d| {
        assert!((d.modifications[&clone_id].edits[&1].pitch_offset_semitones - 4.0).abs() < 1e-6);
    });
    shared.upsert_blob_edit(
        clone_id,
        NoteBlobEdit {
            blob_id: 1,
            pitch_offset_semitones: 7.0,
            fine_cents: 0.0,
            formant_shift_semitones: -3.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: true,
        },
    );
    shared.read_document(|d| {
        assert!((d.modifications[&orig_id].edits[&1].pitch_offset_semitones - 4.0).abs() < 1e-6);
        assert!((d.modifications[&clone_id].edits[&1].pitch_offset_semitones - 7.0).abs() < 1e-6);
    });

    session.close().expect("close");
}
