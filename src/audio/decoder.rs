use std::fs::File;
use std::path::Path;

use symphonia::core::audio::sample::Sample;
use symphonia::core::codecs::audio::{AudioDecoder as SymphAudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

use crate::audio::dsd::DsdDecoder;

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
        let sample_rate = audio_params.sample_rate.unwrap_or(44_100);
        let channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);
        let time_base = track.time_base;
        let duration_secs = match (track.num_frames, time_base) {
            (Some(n), Some(tb)) => (n as f64) * (tb.numer.get() as f64) / (tb.denom.get() as f64),
            (Some(n), None) => n as f64 / sample_rate.max(1) as f64,
            _ => 0.0,
        };

        let decoder = symphonia::default::get_codecs()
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
        let secs = secs.max(0.0);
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
            if let Some(tb) = self.time_base {
                let actual_s = (seeked.actual_ts.get().max(0) as f64) * (tb.numer.get() as f64)
                    / (tb.denom.get() as f64);
                self.frames_decoded = (actual_s * self.sample_rate as f64) as u64;
            } else {
                self.frames_decoded = (secs * self.sample_rate as f64) as u64;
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
                            let buf_ch = audio_buf.spec().channels().count().max(1);
                            self.pending.clear();
                            self.pending_pos = 0;
                            if buf_ch == ch {
                                self.pending.extend_from_slice(&self.scratch);
                            } else {
                                // Channel count changed or mismatch: map cleanly to `ch`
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
