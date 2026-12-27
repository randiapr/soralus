use crate::model::{AudioSourceData, AudioSourceId};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::Channels;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use thiserror::Error;

/// Errors returned while decoding a standalone audio file.
#[derive(Debug, Error)]
pub enum AudioLoadError {
    #[error("failed to open audio file: {0}")]
    Io(#[from] std::io::Error),
    #[error("audio decoding failed: {0}")]
    Decode(#[from] SymphoniaError),
    #[error("file contains no playable audio tracks")]
    NoAudioTrack,
    #[error("audio track contains no samples")]
    EmptyAudio,
}

/// Decode a local WAV, FLAC, MP3, OGG, or AIFF file into planar `f32` [`AudioSourceData`].
///
/// # Errors
/// Returns [`AudioLoadError`] if the file cannot be opened, probed, or decoded.
pub fn load_audio_file(path: &Path, id: AudioSourceId) -> Result<AudioSourceData, AudioLoadError> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or(AudioLoadError::NoAudioTrack)?
        .clone();
    let track_id = track.id;
    let audio_params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(AudioLoadError::NoAudioTrack)?;
    let sample_rate = f64::from(audio_params.sample_rate.unwrap_or(44_100));
    let num_channels = audio_params
        .channels
        .as_ref()
        .map_or(2, Channels::count)
        .clamp(1, 8);

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_params, &AudioDecoderOptions::default())?;
    let mut channels: Vec<Vec<f32>> = vec![Vec::new(); num_channels];
    let mut interleaved: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(AudioLoadError::Decode(err)),
        };

        if packet.track_id != track_id {
            continue;
        }

        let audio_buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(err) => return Err(AudioLoadError::Decode(err)),
        };

        let ch_count = audio_buf.spec().channels().count().max(1);
        if channels.len() != ch_count {
            channels.resize_with(ch_count, Vec::new);
        }

        interleaved.resize(audio_buf.samples_interleaved(), 0.0_f32);
        audio_buf.copy_to_slice_interleaved(&mut interleaved);
        let frames = interleaved.len() / ch_count;
        for f in 0..frames {
            for (ch, dst) in channels.iter_mut().enumerate() {
                dst.push(interleaved[f * ch_count + ch]);
            }
        }
    }

    if channels.first().is_none_or(Vec::is_empty) {
        return Err(AudioLoadError::EmptyAudio);
    }

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Untitled")
        .to_string();

    Ok(AudioSourceData::new(id, name, sample_rate, channels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_generated_wav_file() {
        let dir = std::env::temp_dir();
        let wav_path = dir.join("soralus_core_test_tone.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav_path, spec).expect("create wav");
        for i in 0..4410 {
            let s = (std::f32::consts::TAU * 440.0 * i as f32 / 44_100.0).sin();
            writer.write_sample((s * 16_000.0) as i16).expect("write");
        }
        writer.finalize().expect("finalize");

        let source = load_audio_file(&wav_path, 7).expect("decode wav");
        let _ = std::fs::remove_file(&wav_path);

        assert_eq!(source.id, 7);
        assert_eq!(source.num_channels(), 1);
        assert_eq!(source.num_samples(), 4410);
        assert!((source.sample_rate - 44_100.0).abs() < 1e-6);
    }
}
