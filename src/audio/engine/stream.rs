use std::cell::Cell;
use std::collections::VecDeque;
use std::time::Instant;

use wasapi::{AudioClient, AudioRenderClient, Handle};

use crate::audio::decoder::AudioSource;
use crate::audio::dsd::{DsdMode, DsdWire, pack_dsd_silence};
use crate::audio::fft::FftAnalyzer;
use crate::audio::loudness::ProvisionalLoudnessGuard;
use crate::audio::resampler::SincResampler;
use crate::tags::format_rate_khz;

use super::wasapi_io::{DitherRng, downmix_to_stereo, pack_pcm_samples};
use super::{LOOKAHEAD_SECS, PendingGapless, PreloadedTrack, SignalPathInfo, VISUAL_LEAD_SECS};

/// Returns `true` when Track B can seamlessly chain onto an active PCM / DSD→PCM WASAPI stream
/// without reopening the audio endpoint.
#[allow(clippy::too_many_arguments)]
pub(super) fn can_chain_pcm_gapless(
    cur_is_dsd: bool,
    cur_rate: u32,
    cur_dsd_rate: Option<u32>,
    cur_ch: usize,
    next_is_dsd: bool,
    next_rate: u32,
    next_dsd_rate: Option<u32>,
    next_ch: usize,
    exclusive: bool,
    stream_is_exclusive: bool,
    dsd_mode: DsdMode,
) -> bool {
    if next_ch != cur_ch {
        return false;
    }
    if !exclusive {
        // Shared mode outputs to the Windows Audio Engine mix rate via `SincResampler`, so
        // PCM↔PCM, DSD↔DSD, and DSD↔PCM transitions are all sample-accurate and click-free.
        return true;
    }
    if !stream_is_exclusive || next_rate != cur_rate {
        return false;
    }
    match (cur_is_dsd, next_is_dsd) {
        (false, false) => true,
        (true, true) => dsd_mode == DsdMode::Pcm || cur_dsd_rate == next_dsd_rate,
        // Never chain across PCM ↔ DSD in Exclusive mode so DSD can probe DoP/Native cleanly
        // and PCM can probe its exact native sample rate cleanly.
        _ => false,
    }
}

/// Returns `true` when Track B can seamlessly chain onto an active Bit-Perfect DSD (DoP / Native
/// DSD) WASAPI Exclusive stream with continuous bitstream & DoP marker phase (zero DAC unlock).
pub(super) fn can_chain_dsd_bitperfect(
    cur_dsd: Option<(u32, &'static str)>,
    cur_ch: usize,
    cur_tap_rate: u32,
    next_dsd: Option<(u32, &'static str)>,
    next_ch: usize,
    next_tap_rate: u32,
) -> bool {
    matches!((cur_dsd, next_dsd), (Some((r1, _)), Some((r2, _))) if r1 == r2)
        && next_ch == cur_ch
        && next_tap_rate == cur_tap_rate
}

/// Formats the compact PCM / DSD→PCM signal path summary shown in the player status bar.
pub(super) fn format_pcm_chain_label(
    is_exclusive: bool,
    is_dsd_pcm: bool,
    src_rate: u32,
    out_rate: u32,
    dev_name: &str,
) -> String {
    let rate_str = format_rate_khz(out_rate);
    if is_exclusive {
        if is_dsd_pcm {
            format!("EXCL · DSD→PCM {rate_str} · {dev_name}")
        } else if out_rate == src_rate {
            format!("EXCL · NATIVE · {rate_str} · {dev_name}")
        } else {
            format!("EXCL · SINC {rate_str} · {dev_name}")
        }
    } else if is_dsd_pcm {
        format!("SHARED · DSD→PCM {rate_str} · {dev_name}")
    } else if out_rate == src_rate {
        format!("SHARED · FULL SPEC · {dev_name}")
    } else {
        format!("SHARED · SINC {rate_str} · {dev_name}")
    }
}

pub(super) struct ActiveStream {
    pub(super) audio_client: AudioClient,
    pub(super) render_client: AudioRenderClient,
    pub(super) event: Option<Handle>,
    pub(super) is_exclusive_events: bool,
    pub(super) buffer_frames: usize,
    pub(super) last_write_t: Option<Instant>,
    pub(super) needs_prefill: bool,
    shared_pad_base: Cell<usize>,
    shared_pad_t: Cell<Option<Instant>>,
    pub(super) out_rate: u32,
    pub(super) fft_rate: u32,
    pub(super) out_channels: usize,
    pub(super) out_bits: u16,
    pub(super) out_valid_bits: u16,
    pub(super) out_float: bool,
    pub(super) block_align: usize,
    pub(super) chain_label: String,
    pub(super) device_id_actual: String,
    pub(super) device_name: String,
    pub(super) wasapi_mode: &'static str,
    // Bit-perfect DSD passthrough state (`None` for PCM output)
    pub(super) dsd_wire: Option<DsdWire>,
    pub(super) dop_marker_phase: bool,
    pub(super) preamble_frames: usize,
    // Lookahead queues for zero-phase audio-visual FFT sync (pre-decoded future samples)
    pub(super) pcm_lookahead: VecDeque<f32>,
    pub(super) dsd_lookahead: VecDeque<u8>,
    pub(super) source_eof: bool,
    pub(super) eof_drain_rem: Option<usize>,
    // Polyphase Kaiser-windowed Sinc resampler + reusable zero-alloc scratch buffers
    pub(super) resampler: Option<SincResampler>,
    pub(super) raw_scratch: Vec<f32>,
    pub(super) downmix_scratch: Vec<f32>,
    pub(super) tmp_wire: Vec<u8>,
    pub(super) dither_rng: DitherRng,
    /// Real-time 115 ms lookahead loudness guard active only while `NormSource::Scanning`.
    pub(super) active_scan_guard: Option<ProvisionalLoudnessGuard>,
}

impl ActiveStream {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn make_base(
        audio_client: AudioClient,
        render_client: AudioRenderClient,
        event: Option<Handle>,
        is_exclusive_events: bool,
        out_rate: u32,
        fft_rate: u32,
        out_channels: usize,
        out_bits: u16,
        out_valid_bits: u16,
        out_float: bool,
        block_align: usize,
        chain_label: String,
        device_id_actual: String,
        device_name: String,
        wasapi_mode: &'static str,
        dsd_wire: Option<DsdWire>,
        preamble_frames: usize,
    ) -> Self {
        let buffer_frames = audio_client.get_buffer_size().unwrap_or(0) as usize;
        let lookahead_cap = (((out_rate as f64) * (LOOKAHEAD_SECS + 0.06)) as usize).max(4096);
        Self {
            audio_client,
            render_client,
            event,
            is_exclusive_events,
            buffer_frames,
            last_write_t: None,
            needs_prefill: true,
            shared_pad_base: Cell::new(0),
            shared_pad_t: Cell::new(None),
            out_rate,
            fft_rate,
            out_channels,
            out_bits,
            out_valid_bits,
            out_float,
            block_align,
            chain_label,
            device_id_actual,
            device_name,
            wasapi_mode,
            dsd_wire,
            dop_marker_phase: false,
            preamble_frames,
            pcm_lookahead: VecDeque::with_capacity(if dsd_wire.is_none() {
                lookahead_cap * out_channels
            } else {
                0
            }),
            dsd_lookahead: VecDeque::with_capacity(if dsd_wire.is_some() {
                lookahead_cap * block_align
            } else {
                0
            }),
            source_eof: false,
            eof_drain_rem: None,
            resampler: None,
            raw_scratch: Vec::with_capacity(8192 * out_channels.max(2)),
            downmix_scratch: Vec::with_capacity(2048),
            tmp_wire: Vec::with_capacity(if dsd_wire.is_some() {
                4096 * block_align
            } else {
                0
            }),
            dither_rng: DitherRng::new(),
            active_scan_guard: None,
        }
    }

    pub(super) fn signal_path_info(
        &self,
        src: &AudioSource,
        fallback_note: &Option<String>,
    ) -> SignalPathInfo {
        let output_format = match self.dsd_wire {
            Some(DsdWire::Dop24In32) => {
                format!("DoP 1.1 ({}/{}-bit PCM)", self.out_valid_bits, self.out_bits)
            }
            Some(DsdWire::Dop24) => "DoP 1.1 (24-bit Packed)".to_string(),
            Some(DsdWire::Native32) => "Native DSD (U32_LE)".to_string(),
            Some(DsdWire::Native16) => "Native DSD (U16_LE)".to_string(),
            None if self.out_float => format!("{}-bit IEEE Float", self.out_bits),
            None if self.out_valid_bits != self.out_bits => {
                format!("{}/{}-bit Int PCM", self.out_valid_bits, self.out_bits)
            }
            None => format!("{}-bit Int PCM", self.out_bits),
        };
        let period_ms = if self.out_rate > 0 && self.buffer_frames > 0 {
            (self.buffer_frames as f64 * 1000.0 / self.out_rate as f64) as f32
        } else {
            0.0
        };
        let dsd_info = src.dsd_info();
        let src_rate = dsd_info.map(|(r, _)| r).unwrap_or_else(|| src.sample_rate());
        let resampler_active = self.dsd_wire.is_none() && src.sample_rate() != self.out_rate;
        SignalPathInfo {
            source_rate: src_rate,
            source_channels: src.channels(),
            source_is_dsd: src.is_dsd(),
            source_dsd_tier: dsd_info.map(|(_, t)| t.to_string()),
            wasapi_mode: self.wasapi_mode.to_string(),
            output_rate: self.out_rate,
            output_format,
            buffer_frames: self.buffer_frames,
            period_ms,
            device_name: self.device_name.clone(),
            resampler_active,
            bit_perfect_dsd: self.dsd_wire.is_some(),
            fallback_note: fallback_note.clone(),
        }
    }

    /// Recomputes `chain_label` after a gapless source swap on the same PCM stream (e.g.
    /// `DSD→PCM` -> native PCM, or `SINC` <-> `FULL SPEC` across sample-rate changes in Shared mode).
    pub(super) fn refresh_chain_label(&mut self, src: &AudioSource) {
        if self.dsd_wire.is_some() {
            return;
        }
        let is_excl = self.wasapi_mode.contains("Exclusive");
        self.chain_label = format_pcm_chain_label(
            is_excl,
            src.is_dsd(),
            src.sample_rate(),
            self.out_rate,
            &self.device_name,
        );
    }

    pub(super) fn arm_preamble(&mut self) {
        if self.dsd_wire.is_some() {
            self.preamble_frames = ((self.out_rate as f64) * 0.025).round() as usize;
        }
    }

    pub(super) fn arm_scan_guard(&mut self, active: bool) {
        if active && self.dsd_wire.is_none() {
            if self.active_scan_guard.is_none() {
                self.active_scan_guard = Some(ProvisionalLoudnessGuard::new(
                    self.out_rate,
                    self.out_channels,
                ));
            }
        } else {
            self.active_scan_guard = None;
        }
    }

    pub(super) fn reset_resampler(&mut self) {
        if let Some(ref mut rs) = self.resampler {
            rs.reset();
        }
        // Preserve DoP 1.1 alternating marker parity at the WASAPI wire edge when discarding
        // pre-encoded lookahead frames on seek/pause so the DAC never loses DoP lock.
        if matches!(self.dsd_wire, Some(DsdWire::Dop24 | DsdWire::Dop24In32))
            && (self.dsd_lookahead_frames() & 1 != 0)
        {
            self.dop_marker_phase = !self.dop_marker_phase;
        }
        self.pcm_lookahead.clear();
        self.dsd_lookahead.clear();
        self.source_eof = false;
        self.eof_drain_rem = None;
        self.shared_pad_t.set(None);
        if let Some(ref mut g) = self.active_scan_guard {
            g.reset_filters();
        }
    }

    #[inline]
    fn pcm_lookahead_frames(&self) -> usize {
        self.pcm_lookahead.len() / self.out_channels.max(1)
    }

    #[inline]
    fn dsd_lookahead_frames(&self) -> usize {
        self.dsd_lookahead.len() / self.block_align.max(1)
    }

    #[inline]
    fn lookahead_target_frames(&self) -> usize {
        ((self.out_rate as f64) * LOOKAHEAD_SECS).ceil() as usize
    }

    /// Seconds of decoded audio currently sitting in lookahead + resampler buffers (not yet in WASAPI).
    pub(super) fn queued_lookahead_secs(&self, src_rate: u32) -> f64 {
        let q = if self.dsd_wire.is_some() {
            self.dsd_lookahead_frames()
        } else {
            self.pcm_lookahead_frames()
        };
        let rs_secs = self
            .resampler
            .as_ref()
            .map(|r| r.buffered_src_frames() / src_rate.max(1) as f64)
            .unwrap_or(0.0);
        q as f64 / self.out_rate.max(1) as f64 + rs_secs
    }

    /// Estimated unplayed frames currently buffered inside the WASAPI endpoint.
    ///
    /// - In `EventsExclusive`, `IAudioClient::GetCurrentPadding()` does not reflect smooth sub-period
    ///   progress on many drivers (`usbaudio2.sys`), so we interpolate across the active period.
    /// - In Shared mode, the Windows audio mixer drains in 10 ms quanta; interpolating sub-period
    ///   elapsed time (clamped to `<= 11 ms`) eliminates 100 Hz stairstepping on 120/144/240 Hz displays.
    pub(super) fn estimated_hw_padding_frames(&self) -> usize {
        if self.is_exclusive_events {
            match self.last_write_t {
                Some(t) => {
                    let elapsed = (t.elapsed().as_secs_f64() * self.out_rate.max(1) as f64)
                        .round() as usize;
                    self.buffer_frames.saturating_sub(elapsed)
                }
                None => 0,
            }
        } else {
            let raw = self.audio_client.get_current_padding().unwrap_or(0) as usize;
            let prev = self.shared_pad_base.get();
            let now = Instant::now();
            if raw != prev || self.shared_pad_t.get().is_none() {
                self.shared_pad_base.set(raw);
                self.shared_pad_t.set(Some(now));
                raw
            } else if let Some(t0) = self.shared_pad_t.get() {
                let dt_frames =
                    (t0.elapsed().as_secs_f64() * self.out_rate.max(1) as f64).round() as usize;
                let max_step = ((self.out_rate as f64) * 0.011).round() as usize;
                raw.saturating_sub(dt_frames.min(max_step))
            } else {
                raw
            }
        }
    }

    /// Total seconds between decoded source cursor and the audio currently emerging from the DAC.
    pub(super) fn total_unplayed_secs(&self, src_rate: u32) -> f64 {
        let pad = self.estimated_hw_padding_frames();
        let q = if self.dsd_wire.is_some() {
            self.dsd_lookahead_frames()
        } else {
            self.pcm_lookahead_frames()
        };
        let rs_secs = self
            .resampler
            .as_ref()
            .map(|r| r.buffered_src_frames() / src_rate.max(1) as f64)
            .unwrap_or(0.0);
        (q + pad) as f64 / self.out_rate.max(1) as f64 + rs_secs
    }

    /// Exact lag (in `fft_rate` samples) from newest FFT ring sample back to the frame currently
    /// emerging from the DAC, adjusted for `VISUAL_LEAD_SECS` and user `av_sync_offset_ms`
    /// (positive offset compensates Bluetooth/wireless headphone latency).
    pub(super) fn fft_lag_samples(&self, av_sync_offset_ms: i32) -> isize {
        let pad = self.estimated_hw_padding_frames();
        let lead = ((self.fft_rate as f64) * VISUAL_LEAD_SECS).round() as isize;
        let extra = ((self.fft_rate as f64) * (av_sync_offset_ms as f64 / 1000.0)).round() as isize;
        if self.dsd_wire.is_some() {
            let total_wire = self.dsd_lookahead_frames() + pad;
            let lag_fft = ((total_wire as f64) * (self.fft_rate as f64)
                / (self.out_rate.max(1) as f64))
                .round() as isize;
            lag_fft - lead + extra
        } else {
            (self.pcm_lookahead_frames() + pad) as isize - lead + extra
        }
    }

    /// Reads raw frames from `source`, respecting optional CUE `end_secs` boundary.
    /// Zero heap allocations (reuses `self.raw_scratch`).
    fn read_source_clamped(
        raw_scratch: &mut Vec<f32>,
        source: &mut AudioSource,
        max_frames: usize,
        end_secs: Option<f64>,
    ) -> (usize, bool) {
        let src_ch = source.channels().max(1);
        let src_rate = source.sample_rate().max(1) as f64;
        let mut limit = max_frames;
        let mut hit_end = false;
        if let Some(end) = end_secs {
            let rem_secs = end - source.position_secs();
            if rem_secs <= 0.0 {
                return (0, true);
            }
            let rem_frames = (rem_secs * src_rate).ceil() as usize;
            if rem_frames <= limit {
                limit = rem_frames;
                hit_end = true;
            }
        }
        if limit == 0 {
            return (0, true);
        }
        let need_samples = limit * src_ch;
        if raw_scratch.len() < need_samples {
            raw_scratch.resize(need_samples, 0.0);
        }
        let got = source.read_frames(&mut raw_scratch[..need_samples]);
        let eof = got < limit || (hit_end && got == limit);
        (got, eof)
    }

    /// Decodes/resamples `req_frames` of pre-volume interleaved f32 audio into `dst`.
    /// Returns `(frames_produced, hit_source_eof)`. Zero heap allocations in steady state.
    fn pull_pcm_chunk(
        &mut self,
        source: &mut AudioSource,
        end_secs: Option<f64>,
        req_frames: usize,
        dst: &mut Vec<f32>,
    ) -> (usize, bool) {
        let src_rate = source.sample_rate().max(1);
        let src_ch = source.channels().max(1);
        let out_ch = self.out_channels;
        dst.resize(req_frames * out_ch, 0.0);

        if src_rate == self.out_rate {
            self.resampler = None;
            let (got, hit_eof) =
                Self::read_source_clamped(&mut self.raw_scratch, source, req_frames, end_secs);
            if src_ch == out_ch {
                dst[..got * out_ch].copy_from_slice(&self.raw_scratch[..got * out_ch]);
            } else if out_ch == 2 {
                downmix_to_stereo(&self.raw_scratch, src_ch, dst, got);
            } else if out_ch == 1 {
                let inv = 1.0 / src_ch as f32;
                for f in 0..got {
                    let mut sum = 0.0_f32;
                    for c in 0..src_ch {
                        sum += self.raw_scratch[f * src_ch + c];
                    }
                    dst[f] = sum * inv;
                }
            } else {
                for f in 0..got {
                    for c in 0..out_ch {
                        let sc = c.min(src_ch - 1);
                        dst[f * out_ch + c] = self.raw_scratch[f * src_ch + sc];
                    }
                }
            }
            (got, hit_eof)
        } else {
            let fold_to_stereo = src_ch > 2 && out_ch == 2;
            let fold_to_mono = src_ch > 1 && out_ch == 1;
            let rs_ch = if fold_to_stereo {
                2
            } else if fold_to_mono {
                1
            } else {
                src_ch
            };
            let need_new = self
                .resampler
                .as_ref()
                .map(|r| !r.matches(src_rate, self.out_rate, rs_ch))
                .unwrap_or(true);
            if need_new {
                self.resampler = Some(SincResampler::new(src_rate, self.out_rate, rs_ch));
            }
            let rs = self.resampler.as_mut().unwrap();

            let mut total_written = 0_usize;
            let mut hit_eof = false;

            while total_written < req_frames {
                let got_out = rs.produce(
                    &mut dst[total_written * out_ch..],
                    req_frames - total_written,
                    out_ch,
                );
                total_written += got_out;
                if total_written >= req_frames {
                    break;
                }
                let (got_in, src_eof) =
                    Self::read_source_clamped(&mut self.raw_scratch, source, 1024, end_secs);
                if got_in > 0 {
                    if fold_to_stereo {
                        let need_dm = got_in * 2;
                        if self.downmix_scratch.len() < need_dm {
                            self.downmix_scratch.resize(need_dm, 0.0);
                        }
                        downmix_to_stereo(
                            &self.raw_scratch,
                            src_ch,
                            &mut self.downmix_scratch,
                            got_in,
                        );
                        rs.push_input(&self.downmix_scratch, got_in);
                    } else if fold_to_mono {
                        if self.downmix_scratch.len() < got_in {
                            self.downmix_scratch.resize(got_in, 0.0);
                        }
                        let inv = 1.0 / src_ch as f32;
                        for f in 0..got_in {
                            let mut sum = 0.0_f32;
                            for c in 0..src_ch {
                                sum += self.raw_scratch[f * src_ch + c];
                            }
                            self.downmix_scratch[f] = sum * inv;
                        }
                        rs.push_input(&self.downmix_scratch, got_in);
                    } else {
                        rs.push_input(&self.raw_scratch, got_in);
                    }
                }
                if src_eof {
                    rs.mark_eof();
                    let flushed = rs.produce(
                        &mut dst[total_written * out_ch..],
                        req_frames - total_written,
                        out_ch,
                    );
                    total_written += flushed;
                    hit_eof = true;
                    break;
                }
            }
            (total_written, hit_eof)
        }
    }

    /// Tops up the PCM lookahead queue to at least `min_frames`, feeding newly decoded samples to FFT.
    /// When `source` hits EOF and a compatible `preloaded` next track is ready, seamlessly swaps into
    /// Track B without stopping WASAPI or emitting a single silent sample (true gapless playback!).
    #[allow(clippy::too_many_arguments)]
    fn top_up_pcm(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        exclusive: bool,
        dsd_mode: DsdMode,
        norm_on: bool,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        min_frames: usize,
        tmp_f32: &mut Vec<f32>,
        fft: &mut FftAnalyzer,
    ) {
        let out_ch = self.out_channels;
        while !self.source_eof && self.pcm_lookahead_frames() < min_frames {
            let need = (min_frames - self.pcm_lookahead_frames()).max(512);
            let (got, hit_eof) = self.pull_pcm_chunk(source, *cur_end_secs, need, tmp_f32);
            if got > 0 {
                let slice = &tmp_f32[..got * out_ch];
                fft.push_interleaved(slice, out_ch);
                self.pcm_lookahead.extend(slice.iter().copied());
                if let Some(ref mut pg) = *pending_gapless {
                    if let Some(ref mut guard) = pg.scan_guard {
                        guard.process_interleaved(slice, got);
                    }
                } else if let Some(ref mut guard) = self.active_scan_guard {
                    guard.process_interleaved(slice, got);
                }
            }
            if hit_eof {
                // Attempt sample-accurate gapless handoff into preloaded next track (supports
                // both native PCM and DSD→PCM / same-spec DSD albums).
                let stream_is_excl = self.wasapi_mode.contains("Exclusive");
                let can_chain = pending_gapless.is_none()
                    && preloaded.as_ref().is_some_and(|next| {
                        can_chain_pcm_gapless(
                            source.is_dsd(),
                            source.sample_rate(),
                            source.dsd_info().map(|(r, _)| r),
                            source.channels(),
                            next.source.is_dsd(),
                            next.source.sample_rate(),
                            next.source.dsd_info().map(|(r, _)| r),
                            next.source.channels(),
                            exclusive,
                            stream_is_excl,
                            dsd_mode,
                        )
                    });

                if can_chain {
                    if let Some(next) = preloaded.take() {
                        let boundary_frames = self.pcm_lookahead_frames();
                        let prev_end_secs = *cur_end_secs;
                        let rate_changed = next.source.sample_rate() != source.sample_rate();
                        *source = next.source;
                        *cur_end_secs = next.end_secs;
                        if rate_changed {
                            self.resampler = None;
                        } else if let Some(ref mut rs) = self.resampler {
                            rs.reset();
                        }
                        let scan_guard = if norm_on
                            && self.dsd_wire.is_none()
                            && next.rg_gain_db.is_none()
                            && next.scanned_lufs.is_none()
                        {
                            Some(ProvisionalLoudnessGuard::new(
                                self.out_rate,
                                self.out_channels,
                            ))
                        } else {
                            None
                        };
                        *pending_gapless = Some(PendingGapless {
                            boundary_frames,
                            prev_dur_secs: cur_dur_secs,
                            prev_end_secs,
                            track_seq: next.track_seq,
                            path: next.path,
                            rg_gain_db: next.rg_gain_db,
                            rg_peak: next.rg_peak,
                            scanned_lufs: next.scanned_lufs,
                            scan_guard,
                            start_secs: next.start_secs,
                            end_secs: next.end_secs,
                        });
                        // Keep topping up lookahead straight into Track B with 0 silent samples!
                        continue;
                    }
                }
                self.source_eof = true;
                break;
            }
            if got == 0 {
                self.source_eof = true;
                break;
            }
        }
    }

    /// Tops up the bit-perfect DSD wire lookahead queue and feeds its 44.1 kHz CIC3 monitor tap to FFT,
    /// respecting optional CUE `end_secs`. When Track A reaches EOF and a same-rate, same-channel
    /// preloaded DSD track is ready, seamlessly chains Track B onto the active DoP / Native DSD wire
    /// with uninterrupted DoP marker phase and zero DAC unlock! Zero heap allocations in steady state.
    #[allow(clippy::too_many_arguments)]
    fn top_up_dsd(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        wire: DsdWire,
        min_frames: usize,
        tap_f32: &mut Vec<f32>,
        fft: &mut FftAnalyzer,
    ) {
        let out_ch = self.out_channels;
        let frame_bytes = self.block_align;
        while !self.source_eof && self.dsd_lookahead_frames() < min_frames {
            let mut need = (min_frames - self.dsd_lookahead_frames()).max(512);
            let mut hit_end = false;
            let (got, tap_ch) = {
                let Some(dsd) = source.as_dsd_mut() else {
                    self.source_eof = true;
                    break;
                };
                let tap_ch = dsd.channels().clamp(1, 2);
                if let Some(end) = *cur_end_secs {
                    let rem_secs = end - dsd.position_secs();
                    if rem_secs <= 0.0 {
                        (0, tap_ch)
                    } else {
                        let rem_frames = (rem_secs * self.out_rate.max(1) as f64).ceil() as usize;
                        if rem_frames <= need {
                            need = rem_frames;
                            hit_end = true;
                        }
                        if need == 0 {
                            (0, tap_ch)
                        } else {
                            let need_bytes = need * frame_bytes;
                            if self.tmp_wire.len() < need_bytes {
                                self.tmp_wire.resize(need_bytes, 0);
                            }
                            let got = dsd.read_bitstream_and_tap(
                                wire,
                                need,
                                out_ch,
                                &mut self.tmp_wire[..need_bytes],
                                &mut self.dop_marker_phase,
                                tap_f32,
                            );
                            (got, tap_ch)
                        }
                    }
                } else {
                    let need_bytes = need * frame_bytes;
                    if self.tmp_wire.len() < need_bytes {
                        self.tmp_wire.resize(need_bytes, 0);
                    }
                    let got = dsd.read_bitstream_and_tap(
                        wire,
                        need,
                        out_ch,
                        &mut self.tmp_wire[..need_bytes],
                        &mut self.dop_marker_phase,
                        tap_f32,
                    );
                    (got, tap_ch)
                }
            };
            if got > 0 {
                self.dsd_lookahead
                    .extend(self.tmp_wire[..got * frame_bytes].iter().copied());
                if !tap_f32.is_empty() {
                    fft.push_interleaved(tap_f32, tap_ch);
                }
            }
            if got < need || (hit_end && got == need) {
                let can_chain = pending_gapless.is_none()
                    && preloaded.as_ref().is_some_and(|next| {
                        can_chain_dsd_bitperfect(
                            source.dsd_info(),
                            source.channels(),
                            source.sample_rate(),
                            next.source.dsd_info(),
                            next.source.channels(),
                            next.source.sample_rate(),
                        )
                    });
                if can_chain {
                    if let Some(next) = preloaded.take() {
                        let boundary_frames = self.dsd_lookahead_frames();
                        let prev_end_secs = *cur_end_secs;
                        *source = next.source;
                        *cur_end_secs = next.end_secs;
                        *pending_gapless = Some(PendingGapless {
                            boundary_frames,
                            prev_dur_secs: cur_dur_secs,
                            prev_end_secs,
                            track_seq: next.track_seq,
                            path: next.path,
                            rg_gain_db: next.rg_gain_db,
                            rg_peak: next.rg_peak,
                            scanned_lufs: next.scanned_lufs,
                            scan_guard: None,
                            start_secs: next.start_secs,
                            end_secs: next.end_secs,
                        });
                        continue;
                    }
                }
                self.source_eof = true;
                break;
            }
        }
    }

    /// Pulls `n_out_frames` through the zero-phase lookahead queue and writes to WASAPI.
    /// Returns `Ok((eof_drained, gapless_crossed))` or `Err(...)` if the audio device disconnected.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_and_write(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        exclusive: bool,
        dsd_mode: DsdMode,
        norm_on: bool,
        norm_target_lufs: f64,
        snap_norm_immediate: bool,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        n_out_frames: usize,
        volume_cur: &mut f32,
        volume_target: f32,
        norm_gain_cur: &mut f32,
        norm_gain_target: f32,
        fade_in_rem: &mut usize,
        fade_in_total: usize,
        fade_out_rem: &mut usize,
        fade_out_total: usize,
        out_f32: &mut Vec<f32>,
        out_bytes: &mut Vec<u8>,
        fft: &mut FftAnalyzer,
    ) -> Result<(bool, bool), String> {
        if n_out_frames == 0 {
            return Ok((false, false));
        }

        let lookahead_target = self.lookahead_target_frames();

        // ── Bit-Perfect DSD Bitstream Path (DoP 1.1 / Native DSD U32/U16, gapless-capable) ──
        if let Some(wire) = self.dsd_wire {
            if source.is_dsd() {
                let out_ch = self.out_channels;
                let frame_bytes = self.block_align;
                out_bytes.resize(n_out_frames * frame_bytes, 0);

                if let Some(drain_rem) = self.eof_drain_rem {
                    pack_dsd_silence(
                        wire,
                        n_out_frames,
                        out_ch,
                        out_bytes,
                        &mut self.dop_marker_phase,
                    );
                    self.render_client
                        .write_to_device(out_bytes, None)
                        .map_err(|e| format!("WASAPI write failed: {e}"))?;
                    self.shared_pad_t.set(None);
                    let next_rem = drain_rem.saturating_sub(n_out_frames);
                    self.eof_drain_rem = Some(next_rem);
                    return Ok((next_rem == 0, false));
                }

                let mut off_frames = 0_usize;
                if self.preamble_frames > 0 {
                    let pre = self.preamble_frames.min(n_out_frames);
                    pack_dsd_silence(
                        wire,
                        pre,
                        out_ch,
                        &mut out_bytes[..pre * frame_bytes],
                        &mut self.dop_marker_phase,
                    );
                    self.preamble_frames -= pre;
                    off_frames += pre;
                }

                let mut gapless_crossed = false;
                let rem_frames = n_out_frames - off_frames;
                if self.preamble_frames == 0 && rem_frames > 0 {
                    self.top_up_dsd(
                        source,
                        cur_end_secs,
                        cur_dur_secs,
                        preloaded,
                        pending_gapless,
                        wire,
                        rem_frames + lookahead_target,
                        out_f32,
                        fft,
                    );
                    let pop_frames = rem_frames.min(self.dsd_lookahead_frames());
                    let pop_bytes = pop_frames * frame_bytes;
                    let dst_off = off_frames * frame_bytes;
                    for b in &mut out_bytes[dst_off..dst_off + pop_bytes] {
                        *b = self.dsd_lookahead.pop_front().unwrap_or(0);
                    }
                    if let Some(pg) = pending_gapless.as_mut() {
                        if pop_frames >= pg.boundary_frames {
                            pg.boundary_frames = 0;
                            gapless_crossed = true;
                        } else {
                            pg.boundary_frames -= pop_frames;
                        }
                    }
                    if pop_frames < rem_frames {
                        let tail = rem_frames - pop_frames;
                        pack_dsd_silence(
                            wire,
                            tail,
                            out_ch,
                            &mut out_bytes[(off_frames + pop_frames) * frame_bytes..],
                            &mut self.dop_marker_phase,
                        );
                    }
                    if self.source_eof && self.dsd_lookahead.is_empty() {
                        // Drain queued WASAPI buffer + tail silence before stopping the endpoint
                        self.eof_drain_rem = Some(self.buffer_frames.max(n_out_frames));
                    }
                }

                self.render_client
                    .write_to_device(out_bytes, None)
                    .map_err(|e| format!("WASAPI write failed: {e}"))?;
                self.shared_pad_t.set(None);
                return Ok((false, gapless_crossed));
            }
        }

        // ── PCM Path (Shared & Exclusive, native & Sinc-resampled, gapless-capable) ──
        let out_ch = self.out_channels;
        let fading_out = fade_out_total > 0;

        // Once click-free pause/stop fade-out reached zero, flush pure digital silence without
        // consuming any more frames from the lookahead buffer or advancing gapless state.
        if fading_out && *fade_out_rem == 0 {
            out_bytes.resize(n_out_frames * self.block_align, 0);
            out_bytes.fill(0);
            self.render_client
                .write_to_device(out_bytes, None)
                .map_err(|e| format!("WASAPI write failed: {e}"))?;
            self.shared_pad_t.set(None);
            return Ok((false, false));
        }

        // Draining final WASAPI hardware buffer at natural EOF so last 10–40 ms never gets clipped
        if !fading_out {
            if let Some(drain_rem) = self.eof_drain_rem {
                out_bytes.resize(n_out_frames * self.block_align, 0);
                out_bytes.fill(0);
                self.render_client
                    .write_to_device(out_bytes, None)
                    .map_err(|e| format!("WASAPI write failed: {e}"))?;
                self.shared_pad_t.set(None);
                let next_rem = drain_rem.saturating_sub(n_out_frames);
                self.eof_drain_rem = Some(next_rem);
                return Ok((next_rem == 0, false));
            }
        }

        let mut no_preload = None;
        let preload_slot = if fading_out {
            &mut no_preload
        } else {
            preloaded
        };
        let need_pull = if fading_out {
            (*fade_out_rem).min(n_out_frames)
        } else {
            n_out_frames
        };

        self.top_up_pcm(
            source,
            cur_end_secs,
            cur_dur_secs,
            exclusive,
            dsd_mode,
            norm_on,
            preload_slot,
            pending_gapless,
            need_pull + lookahead_target,
            out_f32,
            fft,
        );

        let pop_frames = need_pull.min(self.pcm_lookahead_frames());
        out_f32.resize(n_out_frames * out_ch, 0.0);
        for s in &mut out_f32[..pop_frames * out_ch] {
            *s = self.pcm_lookahead.pop_front().unwrap_or(0.0);
        }
        if pop_frames < n_out_frames {
            out_f32[pop_frames * out_ch..].fill(0.0);
        }

        // Compute effective normalization targets AFTER `top_up_pcm` (so 115 ms lookahead guards
        // already reflect upcoming transients) and BEFORE decrementing `pg.boundary_frames` so
        // the sample loop switches gain on the exact Track A -> Track B boundary sample!
        let cur_norm_target = if norm_on && self.dsd_wire.is_none() {
            if let Some(ref guard) = self.active_scan_guard {
                norm_gain_target.min(guard.provisional_gain_lin(norm_target_lufs))
            } else {
                norm_gain_target
            }
        } else {
            norm_gain_target
        };

        let boundary_norm = if !fading_out {
            pending_gapless.as_ref().map(|pg| {
                let next_lin = pg.effective_norm_gain_lin(
                    norm_on,
                    self.dsd_wire.is_some(),
                    norm_target_lufs,
                );
                (pg.boundary_frames, next_lin)
            })
        } else {
            None
        };

        let mut gapless_crossed = false;
        if !fading_out {
            if let Some(pg) = pending_gapless.as_mut() {
                if pop_frames >= pg.boundary_frames {
                    pg.boundary_frames = 0;
                    gapless_crossed = true;
                } else {
                    pg.boundary_frames -= pop_frames;
                }
            }
        }

        if !fading_out && self.source_eof && self.pcm_lookahead.is_empty() {
            // Queue hardware drain so the final audio frames play out of the DAC before `stop_stream()`
            self.eof_drain_rem = Some(self.buffer_frames.max(n_out_frames));
        }

        // Check whether integer TPDF dithering is needed BEFORE the gain loop:
        // bypassed cleanly when output is IEEE float OR 1:1 native-rate unity-gain bit-exact!
        let next_norm_differs = boundary_norm.is_some_and(|(_, nt)| (nt - 1.0).abs() > 1e-6);
        let dither_needed = !self.out_float
            && (self.resampler.is_some()
                || (*volume_cur - 1.0).abs() > 1e-6
                || (volume_target - 1.0).abs() > 1e-6
                || (*norm_gain_cur - 1.0).abs() > 1e-6
                || (cur_norm_target - 1.0).abs() > 1e-6
                || next_norm_differs
                || *fade_in_rem > 0
                || fading_out);

        let out_clipped = apply_pcm_gain_and_boundary(
            out_f32,
            n_out_frames,
            out_ch,
            self.out_rate,
            volume_cur,
            volume_target,
            norm_gain_cur,
            cur_norm_target,
            boundary_norm,
            snap_norm_immediate,
            fade_in_rem,
            fade_in_total,
            fade_out_rem,
            fade_out_total,
        );
        if out_clipped {
            fft.mark_output_clip();
        }

        // Pack into target WASAPI byte format (smart TPDF dither when DSP is active, bit-exact otherwise)
        out_bytes.resize(n_out_frames * self.block_align, 0);
        let dither = if dither_needed {
            Some(&mut self.dither_rng)
        } else {
            None
        };
        pack_pcm_samples(
            out_f32,
            out_bytes,
            self.out_bits,
            self.out_valid_bits,
            self.out_float,
            dither,
        );

        self.render_client
            .write_to_device(out_bytes, None)
            .map_err(|e| format!("WASAPI write failed: {e}"))?;
        self.shared_pad_t.set(None);
        Ok((false, gapless_crossed))
    }

    /// Pre-fills the initial endpoint buffer if needed, drains any stale event signal, and starts
    /// the WASAPI stream. On resume from a non-reset pause (`needs_prefill == false`), starts the
    /// stream directly without calling `GetBuffer()` on an already-filled Exclusive buffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prefill_and_start(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        exclusive: bool,
        dsd_mode: DsdMode,
        norm_on: bool,
        norm_target_lufs: f64,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        volume_cur: &mut f32,
        volume_target: f32,
        norm_gain_cur: &mut f32,
        norm_gain_target: f32,
        fade_in_rem: &mut usize,
        fade_in_total: usize,
        out_f32: &mut Vec<f32>,
        out_bytes: &mut Vec<u8>,
        fft: &mut FftAnalyzer,
    ) -> Result<bool, String> {
        let mut gapless_crossed = false;
        if self.needs_prefill {
            if let Some(ref ev) = self.event {
                let _ = ev.wait_for_event(0);
            }
            let avail = self
                .audio_client
                .get_available_space_in_frames()
                .map_err(|e| format!("WASAPI get_available_space: {e}"))?
                as usize;
            if avail > 0 {
                let mut zero_fade_out = 0_usize;
                let (_, crossed) = self.fill_and_write(
                    source,
                    cur_end_secs,
                    cur_dur_secs,
                    exclusive,
                    dsd_mode,
                    norm_on,
                    norm_target_lufs,
                    true,
                    preloaded,
                    pending_gapless,
                    avail,
                    volume_cur,
                    volume_target,
                    norm_gain_cur,
                    norm_gain_target,
                    fade_in_rem,
                    fade_in_total,
                    &mut zero_fade_out,
                    0,
                    out_f32,
                    out_bytes,
                    fft,
                )?;
                gapless_crossed = crossed;
            }
        }
        self.audio_client
            .start_stream()
            .map_err(|e| format!("WASAPI start_stream: {e}"))?;
        self.needs_prefill = false;
        self.last_write_t = Some(Instant::now());
        Ok(gapless_crossed)
    }
}

/// Applies smooth 6 ms slewed volume, sample-accurate gapless normalization gain switching,
/// and anti-click fade-in/out onto `out_f32`.
///
/// When `boundary_norm = Some((rem_before, next_target))` is active:
/// - If Track B requires **lower** gain (attenuating a louder track), ramps smoothly down over the
///   final 3 ms of Track A so **sample 0 of Track B** lands strictly at `next_target` (zero blast).
/// - If Track B requires **higher** gain (boosting a quieter track), holds Track A's gain until
///   `f == rem_before` and slews smoothly up across Track B's start (zero clipping on Track A).
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_pcm_gain_and_boundary(
    out_f32: &mut [f32],
    n_out_frames: usize,
    out_ch: usize,
    out_rate: u32,
    volume_cur: &mut f32,
    volume_target: f32,
    norm_gain_cur: &mut f32,
    cur_norm_target: f32,
    boundary_norm: Option<(usize, f32)>,
    snap_norm_immediate: bool,
    fade_in_rem: &mut usize,
    fade_in_total: usize,
    fade_out_rem: &mut usize,
    fade_out_total: usize,
) -> bool {
    let fading_out = fade_out_total > 0;
    let vol_slew_step = 1.0 / ((out_rate as f32 * 0.006).max(1.0));
    let norm_slew_step = 1.0 / ((out_rate as f32 * 0.005).max(1.0));
    let ramp_frames = ((out_rate as f32 * 0.003).round() as usize).max(1);

    if snap_norm_immediate {
        *norm_gain_cur = cur_norm_target;
    }

    let mut out_clipped = false;
    for f in 0..n_out_frames {
        let vdiff = volume_target - *volume_cur;
        if vdiff.abs() <= vol_slew_step {
            *volume_cur = volume_target;
        } else {
            *volume_cur += vdiff.signum() * vol_slew_step;
        }

        match boundary_norm {
            Some((rem_before, next_target)) if !fading_out => {
                if f < rem_before {
                    let frames_left = rem_before - f;
                    if next_target < *norm_gain_cur && frames_left <= ramp_frames {
                        *norm_gain_cur += (next_target - *norm_gain_cur) / (frames_left as f32);
                    } else {
                        let ndiff = cur_norm_target - *norm_gain_cur;
                        if ndiff.abs() <= norm_slew_step {
                            *norm_gain_cur = cur_norm_target;
                        } else {
                            *norm_gain_cur += ndiff.signum() * norm_slew_step;
                        }
                    }
                } else {
                    if f == rem_before && next_target < *norm_gain_cur {
                        *norm_gain_cur = next_target;
                    }
                    let ndiff = next_target - *norm_gain_cur;
                    if ndiff.abs() <= norm_slew_step {
                        *norm_gain_cur = next_target;
                    } else {
                        *norm_gain_cur += ndiff.signum() * norm_slew_step;
                    }
                }
            }
            _ => {
                let ndiff = cur_norm_target - *norm_gain_cur;
                if ndiff.abs() <= norm_slew_step {
                    *norm_gain_cur = cur_norm_target;
                } else {
                    *norm_gain_cur += ndiff.signum() * norm_slew_step;
                }
            }
        }

        let fade_in = if *fade_in_rem > 0 {
            let denom = fade_in_total.max(*fade_in_rem).max(1) as f32;
            let g = 1.0 - (*fade_in_rem as f32 / denom);
            *fade_in_rem -= 1;
            g.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let fade_out = if fading_out {
            if *fade_out_rem > 0 {
                let g = (*fade_out_rem as f32 / fade_out_total as f32).clamp(0.0, 1.0);
                *fade_out_rem -= 1;
                g
            } else {
                0.0
            }
        } else {
            1.0
        };
        let g = *volume_cur * *norm_gain_cur * fade_in * fade_out;
        for c in 0..out_ch {
            let raw = out_f32[f * out_ch + c];
            let scaled = if raw.is_finite() { raw * g } else { 0.0 };
            if !fading_out && scaled.abs() > 1.0001 {
                out_clipped = true;
            }
            out_f32[f * out_ch + c] = if scaled.is_finite() {
                scaled.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
    }
    out_clipped
}
