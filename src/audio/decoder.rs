use std::fs::File;
use std::path::Path;
use std::sync::OnceLock;

use symphonia::core::audio::sample::Sample;
use symphonia::core::codecs::audio::{AudioDecoder as SymphAudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

use crate::audio::dsd::DsdDecoder;

/// Shared Symphonia codec registry augmented with pure-Rust `symphonia_opus::OpusDecoder`.
pub(crate) fn codec_registry() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut reg = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut reg);
        reg.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
        reg
    })
}

pub enum AudioSource {
    Symphonia(SymphoniaSource),
    Dsd(DsdDecoder),
}

impl AudioSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "dsf" || ext == "dff" {
            Ok(Self::Dsd(DsdDecoder::open(path)?))
        } else {
            Ok(Self::Symphonia(SymphoniaSource::open(path)?))
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Symphonia(s) => s.sample_rate,
            Self::Dsd(d) => d.sample_rate(),
        }
    }

    pub fn is_dsd(&self) -> bool {
        matches!(self, Self::Dsd(_))
    }

    pub fn dsd_info(&self) -> Option<(u32, &'static str)> {
        match self {
            Self::Dsd(d) => Some((d.dsd_rate(), d.dsd_tier_label())),
            Self::Symphonia(_) => None,
        }
    }

    pub fn as_dsd_mut(&mut self) -> Option<&mut DsdDecoder> {
        match self {
            Self::Dsd(d) => Some(d),
            Self::Symphonia(_) => None,
        }
    }

    pub fn channels(&self) -> usize {
        match self {
            Self::Symphonia(s) => s.channels,
            Self::Dsd(d) => d.channels(),
        }
    }

    pub fn duration_secs(&self) -> f64 {
        match self {
            Self::Symphonia(s) => s.duration_secs,
            Self::Dsd(d) => d.duration_secs(),
        }
    }

    pub fn position_secs(&self) -> f64 {
        match self {
            Self::Symphonia(s) => s.position_secs(),
            Self::Dsd(d) => d.position_secs(),
        }
    }

    pub fn seek(&mut self, secs: f64) {
        match self {
            Self::Symphonia(s) => s.seek(secs),
            Self::Dsd(d) => d.seek(secs),
        }
    }

    /// Reads interleaved f32 samples into `out` (returns number of frames read; 0 = EOF).
    pub fn read_frames(&mut self, out_interleaved: &mut [f32]) -> usize {
        match self {
            Self::Symphonia(s) => s.read_frames(out_interleaved),
            Self::Dsd(d) => d.read_frames(out_interleaved),
        }
    }
}

pub struct SymphoniaSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn SymphAudioDecoder>,
    track_id: u32,
    sample_rate: u32,
    channels: usize,
    duration_secs: f64,
    time_base: Option<TimeBase>,
    frames_decoded: u64,
    pending: Vec<f32>,
    pending_pos: usize,
    scratch: Vec<f32>,
}

impl SymphoniaSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("unsupported format: {e}"))?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| "no audio track found".to_string())?;

        let audio_params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| "missing audio codec parameters".to_string())?
            .clone();

        let track_id = track.id;
        let sample_rate = audio_params
            .sample_rate
            .filter(|&r| r > 0)
            .unwrap_or(44_100);
        let channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);
        let time_base = track.time_base;
        // Symphonia 0.6: `track.duration` is in `time_base` units; `track.num_frames` is in audio frames.
        let duration_secs = match (track.duration, time_base, track.num_frames) {
            (Some(d), Some(tb), _) if d.get() > 0 => {
                (d.get() as f64) * (tb.numer.get() as f64) / (tb.denom.get() as f64)
            }
            (_, _, Some(n)) if n > 0 => n as f64 / sample_rate as f64,
            _ => 0.0,
        };

        let decoder = codec_registry()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| format!("decoder init failed: {e}"))?;

        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            duration_secs,
            time_base,
            frames_decoded: 0,
            pending: Vec::new(),
            pending_pos: 0,
            scratch: Vec::new(),
        })
    }

    pub fn position_secs(&self) -> f64 {
        self.frames_decoded as f64 / self.sample_rate.max(1) as f64
    }

    pub fn seek(&mut self, secs: f64) {
        let mut secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        if self.duration_secs > 0.0 {
            secs = secs.min((self.duration_secs - 0.005).max(0.0));
        }
        let Some(target) = Time::try_from_secs_f64(secs) else {
            return;
        };
        if let Ok(seeked) = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: target,
                track_id: Some(self.track_id),
            },
        ) {
            self.decoder.reset();
            self.pending.clear();
            self.pending_pos = 0;
            let actual_s = if let Some(tb) = self.time_base {
                (seeked.actual_ts.get().max(0) as f64) * (tb.numer.get() as f64)
                    / (tb.denom.get() as f64)
            } else {
                secs
            };
            self.frames_decoded = (actual_s * self.sample_rate as f64) as u64;

            // Trim intra-packet lead-in frames when `seek()` landed on an earlier packet boundary
            // (eliminates ~50–104 ms stutter on CUE-to-CUE transitions & keeps waveform/LUFS aligned).
            let delta_s = (secs - actual_s).max(0.0);
            if delta_s > 0.0005 && delta_s < 10.0 {
                let mut to_skip = (delta_s * self.sample_rate as f64).round() as usize;
                let ch = self.channels.max(1);
                let mut discard = vec![0.0_f32; to_skip.min(2048) * ch];
                while to_skip > 0 {
                    let chunk = to_skip.min(discard.len() / ch);
                    let got = self.read_frames(&mut discard[..chunk * ch]);
                    if got == 0 {
                        break;
                    }
                    to_skip = to_skip.saturating_sub(got);
                }
            }
        }
    }

    pub fn read_frames(&mut self, out_interleaved: &mut [f32]) -> usize {
        let ch = self.channels;
        let max_frames = out_interleaved.len() / ch;
        let mut produced = 0;

        while produced < max_frames {
            let avail_samples = self.pending.len().saturating_sub(self.pending_pos);
            let avail_frames = avail_samples / ch;
            if avail_frames > 0 {
                let take = avail_frames.min(max_frames - produced);
                let take_samples = take * ch;
                let dst_start = produced * ch;
                out_interleaved[dst_start..dst_start + take_samples]
                    .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + take_samples]);
                self.pending_pos += take_samples;
                self.frames_decoded += take as u64;
                produced += take;
                if self.pending_pos >= self.pending.len() {
                    self.pending.clear();
                    self.pending_pos = 0;
                }
                continue;
            }

            // Decode next packet
            match self.format.next_packet() {
                Ok(Some(packet)) => {
                    if packet.track_id != self.track_id {
                        continue;
                    }
                    match self.decoder.decode(&packet) {
                        Ok(audio_buf) => {
                            let n_interleaved = audio_buf.samples_interleaved();
                            if n_interleaved == 0 {
                                continue;
                            }
                            self.scratch.resize(n_interleaved, f32::MID);
                            audio_buf.copy_to_slice_interleaved(&mut self.scratch);
                            for s in &mut self.scratch {
                                if !s.is_finite() {
                                    *s = 0.0;
                                }
                            }
                            let buf_ch = audio_buf.spec().channels().count().max(1);
                            self.pending_pos = 0;
                            if buf_ch == ch {
                                std::mem::swap(&mut self.pending, &mut self.scratch);
                                self.scratch.clear();
                            } else {
                                // Channel count changed or mismatch: map cleanly to `ch`
                                self.pending.clear();
                                let n_frames = n_interleaved / buf_ch;
                                self.pending.reserve(n_frames * ch);
                                for f in 0..n_frames {
                                    for c in 0..ch {
                                        let src_c = c.min(buf_ch - 1);
                                        self.pending.push(self.scratch[f * buf_ch + src_c]);
                                    }
                                }
                            }
                        }
                        Err(Error::DecodeError(_)) => continue,
                        Err(_) => break,
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }

        produced
    }
}

#[cfg(test)]
mod tests {
    use super::codec_registry;
    use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
    use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
    use symphonia::core::packet::PacketRef;
    use symphonia::core::units::{Duration, Timestamp};

    #[test]
    fn codec_registry_decodes_opus_packet_in_pure_rust() {
        let opus_head: [u8; 19] = [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 2, 0x38, 0x01, 0x80, 0xBB, 0x00,
            0x00, 0x00, 0x00, 0,
        ];
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_OPUS)
            .with_extra_data(Box::new(opus_head));
        let mut dec = codec_registry()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .expect("OpusDecoder must be registered");
        let pkt_bytes = [0xFC, 0xFF, 0xFE];
        let pkt = PacketRef::new(0, Timestamp::from(0u32), Duration::from(960u64), &pkt_bytes);
        let decoded = dec.decode_ref(&pkt).expect("decode Opus frame");
        assert_eq!(decoded.frames(), 960);
    }
}
