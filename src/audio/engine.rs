use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Lookahead decode buffer duration (115 ms) so the zero-phase symmetric 8192/16384 FFT window
/// has its entire future half-window available while playback starts instantaneously.
const LOOKAHEAD_SECS: f64 = 0.115;
/// Small visual presentation lead (12 ms) to cancel ~4 ms FFT hop + ~8 ms D3D11 display frame lag.
const VISUAL_LEAD_SECS: f64 = 0.012;

use wasapi::{
    AudioClient, AudioRenderClient, Device, DeviceEnumerator, Direction, Handle, SampleType,
    ShareMode, StreamMode, WaveFormat, initialize_mta,
};

use crate::audio::decoder::AudioSource;
use crate::audio::dsd::{DsdMode, DsdWire, pack_dsd_silence};
use crate::audio::fft::FftAnalyzer;
use crate::audio::loudness::{
    self, DEFAULT_TARGET_LUFS, LoudnessMeter, NormSource, normalize_gain_db,
    normalize_gain_db_from_tag,
};
use crate::audio::resampler::SincResampler;
use crate::spectrum::BAND_N;
use crate::waveform::{WAVE_BINS, WaveformData};

/// HRESULT `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` (`0x88890019`).
const AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_HR: i32 = 0x8889_0019_u32 as i32;

#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(task_name: *const u16, task_index: *mut u32) -> isize;
    fn AvRevertMmThreadCharacteristics(avrt_handle: isize) -> i32;
}

/// RAII guard registering the audio playback thread with Windows MMCSS ("Pro Audio")
/// so WASAPI Exclusive/Shared callbacks maintain deterministic low-jitter scheduling.
struct MmcssGuard(isize);

impl MmcssGuard {
    fn enter_pro_audio() -> Self {
        const TASK_NAME: [u16; 10] = [
            b'P' as u16,
            b'r' as u16,
            b'o' as u16,
            b' ' as u16,
            b'A' as u16,
            b'u' as u16,
            b'd' as u16,
            b'i' as u16,
            b'o' as u16,
            0,
        ];
        let mut task_idx: u32 = 0;
        let handle =
            unsafe { AvSetMmThreadCharacteristicsW(TASK_NAME.as_ptr(), &mut task_idx) };
        Self(handle)
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                AvRevertMmThreadCharacteristics(self.0);
            }
        }
    }
}

fn is_buffer_not_aligned(err: &wasapi::WasapiError) -> bool {
    matches!(err, wasapi::WasapiError::Windows(e) if e.code().0 == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_HR)
}

/// Packs normalized `[-1.0, 1.0]` interleaved f32 samples into the negotiated WASAPI PCM byte layout.
fn pack_pcm_samples(
    samples: &[f32],
    out_bytes: &mut [u8],
    out_bits: u16,
    out_valid_bits: u16,
    out_float: bool,
) {
    if out_float && out_bits == 32 {
        for (i, &s) in samples.iter().enumerate() {
            let b = s.to_le_bytes();
            let o = i * 4;
            if o + 4 <= out_bytes.len() {
                out_bytes[o..o + 4].copy_from_slice(&b);
            }
        }
    } else if !out_float && out_bits == 32 && out_valid_bits == 24 {
        // WAVEFORMATEXTENSIBLE 24-in-32: 24-bit signed sample MSB-aligned with zeroed LSB padding byte.
        for (i, &s) in samples.iter().enumerate() {
            let v24 = (s as f64 * 8_388_607.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            let b = (v24 << 8).to_le_bytes();
            let o = i * 4;
            if o + 4 <= out_bytes.len() {
                out_bytes[o..o + 4].copy_from_slice(&b);
            }
        }
    } else if !out_float && out_bits == 32 {
        for (i, &s) in samples.iter().enumerate() {
            let v = (s as f64 * 2_147_483_647.0)
                .round()
                .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
            let b = v.to_le_bytes();
            let o = i * 4;
            if o + 4 <= out_bytes.len() {
                out_bytes[o..o + 4].copy_from_slice(&b);
            }
        }
    } else if !out_float && out_bits == 24 {
        for (i, &s) in samples.iter().enumerate() {
            let v = (s as f64 * 8_388_607.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            let b = v.to_le_bytes();
            let o = i * 3;
            if o + 3 <= out_bytes.len() {
                out_bytes[o] = b[0];
                out_bytes[o + 1] = b[1];
                out_bytes[o + 2] = b[2];
            }
        }
    } else if !out_float && out_bits == 16 {
        for (i, &s) in samples.iter().enumerate() {
            let v = (s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
            let b = v.to_le_bytes();
            let o = i * 2;
            if o + 2 <= out_bytes.len() {
                out_bytes[o..o + 2].copy_from_slice(&b);
            }
        }
    }
}

/// Decides whether the audio loop may call `get_available_space_in_frames()` + `fill_and_write()`.
///
/// In WASAPI `EventsExclusive`, `wasapi::AudioClient::get_available_space_in_frames()` returns the
/// full `GetBufferSize()` unconditionally without subtracting padding, so writing on a short FFT
/// wait timeout (`event_signaled == false`) overwrites the active hardware period and accelerates
/// playback to 2x–4x speed. Only an actual hardware event signal may trigger a write.
#[inline]
const fn should_write_after_wait(is_exclusive_events: bool, event_signaled: bool) -> bool {
    !is_exclusive_events || event_signaled
}

/// Builds deduplicated exclusive-mode sample rate candidates with `src_rate` strictly first.
fn exclusive_rate_candidates(src_rate: u32) -> Vec<u32> {
    let fallbacks: &[u32] = if src_rate <= 48_000 {
        &[48_000, 44_100, 96_000, 88_200, 192_000, 176_400]
    } else {
        &[192_000, 176_400, 96_000, 88_200, 48_000, 44_100]
    };
    let mut rates = Vec::with_capacity(fallbacks.len() + 1);
    rates.push(src_rate);
    for &r in fallbacks {
        if r != src_rate {
            rates.push(r);
        }
    }
    rates
}

/// Vendor ksmedia WAVEFORMATEXTENSIBLE SubFormat GUIDs for WASAPI Exclusive Native DSD:
/// - `{00000013-0000-0010-8000-00aa00389b71}` = DSD_U32_LE (32 DSD bits/sample)
/// - `{00000012-0000-0010-8000-00aa00389b71}` = DSD_U16_LE (16 DSD bits/sample)
const GUID_DSD_U32_LE: [u8; 16] = [
    0x13, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
const GUID_DSD_U16_LE: [u8; 16] = [
    0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Builds a 40-byte `WAVEFORMATEXTENSIBLE` descriptor for WASAPI Exclusive Native DSD.
fn build_native_dsd_waveformat(
    carrier_rate: u32,
    bits_per_sample: u16,
    channels: u16,
    channel_mask: u32,
    subformat_guid: [u8; 16],
) -> Result<WaveFormat, String> {
    let block_align = channels * (bits_per_sample / 8);
    let avg_bytes_per_sec = carrier_rate.saturating_mul(block_align as u32);
    let mut blob = [0u8; 40];
    blob[0..2].copy_from_slice(&0xFFFE_u16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
    blob[2..4].copy_from_slice(&channels.to_le_bytes());
    blob[4..8].copy_from_slice(&carrier_rate.to_le_bytes());
    blob[8..12].copy_from_slice(&avg_bytes_per_sec.to_le_bytes());
    blob[12..14].copy_from_slice(&block_align.to_le_bytes());
    blob[14..16].copy_from_slice(&bits_per_sample.to_le_bytes());
    blob[16..18].copy_from_slice(&22_u16.to_le_bytes()); // cbSize = 22
    blob[18..20].copy_from_slice(&bits_per_sample.to_le_bytes()); // wValidBitsPerSample
    blob[20..24].copy_from_slice(&channel_mask.to_le_bytes());
    blob[24..40].copy_from_slice(&subformat_guid);
    WaveFormat::parse_from_blob_bytes(&blob).map_err(|e| format!("DSD WaveFormat parse: {e}"))
}

#[derive(Clone, Debug)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct SignalPathInfo {
    pub source_rate: u32,
    pub source_channels: usize,
    pub source_is_dsd: bool,
    pub source_dsd_tier: Option<String>,
    pub wasapi_mode: String,
    pub output_rate: u32,
    pub output_format: String,
    pub buffer_frames: usize,
    pub period_ms: f32,
    pub device_name: String,
    pub resampler_active: bool,
    pub bit_perfect_dsd: bool,
    pub fallback_note: Option<String>,
}

#[derive(Clone)]
pub struct AudioSnapshot {
    pub applied_gen: u64,
    pub is_playing: bool,
    pub is_loaded: bool,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub sample_rate: u32,
    pub rms: f32,
    pub clipped: bool,
    pub bands_db: [f32; BAND_N],
    pub chain_label: String,
    pub signal_path: Option<SignalPathInfo>,
    pub is_bit_perfect: bool,
    pub norm_gain_db: f32,
    pub norm_source: NormSource,
    pub error: Option<String>,
    pub device_lost: bool,
    pub track_ended_gen: u64,
    pub gapless_advanced_gen: u64,
    pub gapless_seq: Option<usize>,
    pub waveform: Arc<WaveformData>,
    pub waveform_version: u64,
    pub wave_scanning: bool,
}

impl Default for AudioSnapshot {
    fn default() -> Self {
        Self {
            applied_gen: 0,
            is_playing: false,
            is_loaded: false,
            position_secs: 0.0,
            duration_secs: 0.0,
            sample_rate: 48_000,
            rms: 0.0,
            clipped: false,
            bands_db: [-120.0; BAND_N],
            chain_label: "SHARED · DEFAULT".to_string(),
            signal_path: None,
            is_bit_perfect: false,
            norm_gain_db: 0.0,
            norm_source: NormSource::Off,
            error: None,
            device_lost: false,
            track_ended_gen: 0,
            gapless_advanced_gen: 0,
            gapless_seq: None,
            waveform: Arc::new(WaveformData::empty()),
            waveform_version: 0,
            wave_scanning: false,
        }
    }
}

enum Cmd {
    Load {
        seq: u64,
        path: PathBuf,
        auto_play: bool,
        rg_gain_db: Option<f32>,
        rg_peak: Option<f32>,
        norm_on: bool,
        start_secs: f64,
        end_secs: Option<f64>,
        initial_pos_secs: f64,
    },
    PreloadNext {
        track_seq: usize,
        path: PathBuf,
        rg_gain_db: Option<f32>,
        rg_peak: Option<f32>,
        start_secs: f64,
        end_secs: Option<f64>,
    },
    PreloadedReady(u64, Box<PreloadedTrack>),
    ClearPreload,
    Play(u64),
    Pause(u64),
    Stop(u64),
    Seek(u64, f64),
    SetVolume(f32),
    SetNorm {
        seq: u64,
        rg_gain_db: Option<f32>,
        rg_peak: Option<f32>,
        norm_on: bool,
    },
    SetNormTarget(u64, f64),
    SetAvSyncOffset(u64, i32),
    LoudnessReady {
        cache_key: PathBuf,
        lufs: f64,
        peak_db: f64,
    },
    SetExclusive(u64, bool),
    SetDsdMode(u64, DsdMode),
    SelectDevice(u64, Option<String>),
    RefreshDevices,
    Shutdown,
}

/// Converts 0..100 slider value to perceptual linear gain (0 -> silence, 100 -> 1.0).
pub fn slider_to_linear(pct: f32) -> f32 {
    let p = pct.clamp(0.0, 100.0);
    if p <= 0.5 {
        0.0
    } else {
        let db = -60.0 * (1.0 - (p / 100.0).powf(0.45));
        10.0_f32.powf(db / 20.0)
    }
}

pub fn slider_to_db(pct: f32) -> f32 {
    let p = pct.clamp(0.0, 100.0);
    if p <= 0.5 {
        f32::NEG_INFINITY
    } else {
        let db = -60.0 * (1.0 - (p / 100.0).powf(0.45));
        if db.abs() < 0.05 { 0.0 } else { db }
    }
}

pub struct AudioEngine {
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Mutex<AudioSnapshot>>,
    devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    fft_active: Arc<AtomicBool>,
    wave_scan_gen: Arc<AtomicU64>,
    cmd_gen: AtomicU64,
}

impl AudioEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        initial_volume_pct: f32,
        initial_exclusive: bool,
        initial_dsd_mode: DsdMode,
        initial_device_id: Option<String>,
        initial_norm_on: bool,
        initial_norm_target_lufs: f64,
        initial_av_sync_offset_ms: i32,
        no_save: bool,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let shared = Arc::new(Mutex::new(AudioSnapshot::default()));
        let devices = Arc::new(Mutex::new(Vec::new()));
        let fft_active = Arc::new(AtomicBool::new(true));
        let wave_scan_gen = Arc::new(AtomicU64::new(0));

        let tx_bg = tx.clone();
        let shared_bg = shared.clone();
        let devices_bg = devices.clone();
        let fft_bg = fft_active.clone();
        let scan_gen_bg = wave_scan_gen.clone();

        thread::Builder::new()
            .name("linverno-audio".into())
            .spawn(move || {
                audio_thread_main(
                    rx,
                    tx_bg,
                    shared_bg,
                    devices_bg,
                    fft_bg,
                    scan_gen_bg,
                    slider_to_linear(initial_volume_pct),
                    initial_exclusive,
                    initial_dsd_mode,
                    initial_device_id,
                    initial_norm_on,
                    initial_norm_target_lufs,
                    initial_av_sync_offset_ms,
                    no_save,
                );
            })
            .expect("spawn audio thread");

        Self {
            tx,
            shared,
            devices,
            fft_active,
            wave_scan_gen,
            cmd_gen: AtomicU64::new(0),
        }
    }

    pub fn pending_gen(&self) -> u64 {
        self.cmd_gen.load(Ordering::Relaxed)
    }

    fn next_gen(&self) -> u64 {
        self.cmd_gen.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        self.shared.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn devices(&self) -> Vec<AudioDeviceInfo> {
        self.devices.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn set_fft_active(&self, active: bool) {
        self.fft_active.store(active, Ordering::Relaxed);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load_file(
        &self,
        path: PathBuf,
        auto_play: bool,
        rg_gain_db: Option<f32>,
        rg_peak: Option<f32>,
        norm_on: bool,
        start_secs: f64,
        end_secs: Option<f64>,
        initial_pos_secs: f64,
    ) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::Load {
            seq,
            path,
            auto_play,
            rg_gain_db,
            rg_peak,
            norm_on,
            start_secs,
            end_secs,
            initial_pos_secs,
        });
    }

    pub fn preload_next(
        &self,
        track_seq: usize,
        path: PathBuf,
        rg_gain_db: Option<f32>,
        rg_peak: Option<f32>,
        start_secs: f64,
        end_secs: Option<f64>,
    ) {
        let _ = self.tx.send(Cmd::PreloadNext {
            track_seq,
            path,
            rg_gain_db,
            rg_peak,
            start_secs,
            end_secs,
        });
    }

    pub fn clear_preload(&self) {
        let _ = self.tx.send(Cmd::ClearPreload);
    }

    pub fn play(&self) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::Play(seq));
    }

    pub fn pause(&self) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::Pause(seq));
    }

    pub fn stop(&self) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::Stop(seq));
    }

    pub fn seek(&self, secs: f64) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::Seek(seq, secs));
    }

    pub fn set_volume_pct(&self, pct: f32) {
        let _ = self.tx.send(Cmd::SetVolume(slider_to_linear(pct)));
    }

    pub fn set_norm_gain(&self, rg_gain_db: Option<f32>, rg_peak: Option<f32>, norm_on: bool) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SetNorm {
            seq,
            rg_gain_db,
            rg_peak,
            norm_on,
        });
    }

    pub fn set_norm_target_lufs(&self, target_lufs: f64) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SetNormTarget(seq, target_lufs));
    }

    pub fn set_av_sync_offset_ms(&self, offset_ms: i32) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SetAvSyncOffset(seq, offset_ms.clamp(-50, 200)));
    }

    pub fn set_exclusive(&self, exclusive: bool) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SetExclusive(seq, exclusive));
    }

    pub fn set_dsd_mode(&self, mode: DsdMode) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SetDsdMode(seq, mode));
    }

    pub fn select_device(&self, id: Option<String>) {
        let seq = self.next_gen();
        let _ = self.tx.send(Cmd::SelectDevice(seq, id));
    }

    pub fn refresh_devices(&self) {
        let _ = self.tx.send(Cmd::RefreshDevices);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.wave_scan_gen.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

struct PreloadedTrack {
    track_seq: usize,
    path: PathBuf,
    source: AudioSource,
    rg_gain_db: Option<f32>,
    rg_peak: Option<f32>,
    start_secs: f64,
    end_secs: Option<f64>,
}

struct PendingGapless {
    /// Frames remaining in `pcm_lookahead` belonging to the previous track before Track B starts.
    boundary_frames: usize,
    prev_dur_secs: f64,
    track_seq: usize,
    path: PathBuf,
    rg_gain_db: Option<f32>,
    rg_peak: Option<f32>,
    start_secs: f64,
    end_secs: Option<f64>,
}

struct ActiveStream {
    audio_client: AudioClient,
    render_client: AudioRenderClient,
    event: Option<Handle>,
    is_exclusive_events: bool,
    buffer_frames: usize,
    last_write_t: Option<Instant>,
    needs_prefill: bool,
    out_rate: u32,
    fft_rate: u32,
    out_channels: usize,
    out_bits: u16,
    out_valid_bits: u16,
    out_float: bool,
    block_align: usize,
    chain_label: String,
    device_name: String,
    wasapi_mode: &'static str,
    // Bit-perfect DSD passthrough state (`None` for PCM output)
    dsd_wire: Option<DsdWire>,
    dop_marker_phase: bool,
    preamble_frames: usize,
    // Lookahead queues for zero-phase audio-visual FFT sync (pre-decoded future samples)
    pcm_lookahead: VecDeque<f32>,
    dsd_lookahead: VecDeque<u8>,
    source_eof: bool,
    // Polyphase Kaiser-windowed Sinc resampler + reusable zero-alloc scratch buffers
    resampler: Option<SincResampler>,
    raw_scratch: Vec<f32>,
    tmp_wire: Vec<u8>,
}

impl ActiveStream {
    #[allow(clippy::too_many_arguments)]
    fn make_base(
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
            out_rate,
            fft_rate,
            out_channels,
            out_bits,
            out_valid_bits,
            out_float,
            block_align,
            chain_label,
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
            resampler: None,
            raw_scratch: Vec::with_capacity(8192 * out_channels.max(2)),
            tmp_wire: Vec::with_capacity(if dsd_wire.is_some() {
                4096 * block_align
            } else {
                0
            }),
        }
    }

    fn open(
        device_id: Option<&str>,
        exclusive: bool,
        dsd_mode: DsdMode,
        src_rate: u32,
        src_channels: usize,
        dsd_info: Option<(u32, &'static str)>,
    ) -> Result<(Self, Option<String>), String> {
        let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI enumerator: {e}"))?;
        let device = pick_device(&enumerator, device_id)?;
        let dev_name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "Default Device".to_string());

        let mut fallback_err: Option<String> = None;

        // ── DSD Track Routing: ① Native DSD → ② DoP 1.1 → ③ PCM Software Decode ──
        if let Some((dsd_rate, tier)) = dsd_info {
            match dsd_mode {
                DsdMode::Native => {
                    if !exclusive {
                        fallback_err = Some("Native DSD requires Exclusive · PCM".to_string());
                    } else {
                        match Self::try_open_dsd_native(
                            &device,
                            &dev_name,
                            dsd_rate,
                            tier,
                            src_rate,
                            src_channels,
                        ) {
                            Ok(s) => return Ok((s, None)),
                            Err(native_err) => {
                                match Self::try_open_dsd_dop(
                                    &device,
                                    &dev_name,
                                    dsd_rate,
                                    tier,
                                    src_rate,
                                    src_channels,
                                ) {
                                    Ok(s) => {
                                        return Ok((
                                            s,
                                            Some("Native DSD unsupported · DoP fallback".to_string()),
                                        ));
                                    }
                                    Err(_) => {
                                        fallback_err = Some(format!(
                                            "Native DSD unsupported ({native_err}) · PCM fallback"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                DsdMode::Dop => {
                    if !exclusive {
                        fallback_err = Some("DoP requires Exclusive · PCM".to_string());
                    } else {
                        match Self::try_open_dsd_dop(
                            &device,
                            &dev_name,
                            dsd_rate,
                            tier,
                            src_rate,
                            src_channels,
                        ) {
                            Ok(s) => return Ok((s, None)),
                            Err(dop_err) => {
                                fallback_err = Some(format!("DoP unsupported ({dop_err}) · PCM"));
                            }
                        }
                    }
                }
                DsdMode::Pcm => {}
            }
        }

        // ── PCM Path (native PCM tracks OR DSD→PCM software decode / fallback) ──
        let is_dsd_pcm = dsd_info.is_some();
        if exclusive {
            match Self::try_open_exclusive(&device, &dev_name, src_rate, src_channels, is_dsd_pcm) {
                Ok(s) => return Ok((s, fallback_err)),
                Err(e) => {
                    if fallback_err.is_none() {
                        fallback_err = Some(format!("Exclusive fallback: {e}"));
                    }
                }
            }
        }

        let s = Self::try_open_shared(&device, &dev_name, src_rate, src_channels, is_dsd_pcm)?;
        Ok((s, fallback_err))
    }

    /// Initializes a WASAPI Exclusive client with MSDN `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`
    /// recovery, native integer-ms default period preference (optimal for `usbaudio2.sys` USB DACs),
    /// 128-byte aligned HDA fallback, and `PollingExclusive` fallback for non-event-capable drivers.
    ///
    /// Returns `(client, render_client, event_opt, is_exclusive_events, block_align)`.
    fn init_exclusive_client(
        device: &Device,
        wf: &WaveFormat,
    ) -> Result<(AudioClient, AudioRenderClient, Option<Handle>, bool, usize), String> {
        let probe = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;
        let (def_period, min_period) = probe
            .get_device_period()
            .map_err(|e| format!("get_device_period: {e}"))?;

        let primary_hns = def_period.max(min_period).max(100_000);
        let hda_target = (min_period * 2).max(def_period).max(100_000);
        let aligned_hns = probe
            .calculate_aligned_period_near(hda_target, Some(128), wf)
            .ok();
        drop(probe);

        let mut period_candidates = Vec::with_capacity(3);
        period_candidates.push(primary_hns);
        if let Some(a) = aligned_hns {
            if a != primary_hns {
                period_candidates.push(a);
            }
        }
        if def_period > 0 && !period_candidates.contains(&def_period) {
            period_candidates.push(def_period);
        }

        let block_align = wf.get_blockalign() as usize;
        let sample_rate = wf.get_samplespersec().max(1) as f64;
        let mut last_err = String::from("initialize exclusive failed");

        // 1. Try Event-Driven Exclusive mode with MSDN `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` recovery
        for &period_hns in &period_candidates {
            let mut client = device
                .get_iaudioclient()
                .map_err(|e| format!("get_iaudioclient: {e}"))?;
            match client.initialize_client(
                wf,
                Direction::Render,
                StreamMode::EventsExclusive { period_hns },
                None,
            ) {
                Ok(()) => {
                    if let (Ok(event), Ok(render_client)) = (
                        client.set_get_eventhandle(),
                        client.get_audiorenderclient(),
                    ) {
                        return Ok((client, render_client, Some(event), true, block_align));
                    }
                }
                Err(e) if is_buffer_not_aligned(&e) => {
                    // MSDN official alignment recovery: query driver's aligned frame count & re-init
                    if let Ok(aligned_frames) = client.get_buffer_size() {
                        let fixed_hns =
                            ((10_000_000.0 * aligned_frames as f64) / sample_rate + 0.5) as i64;
                        drop(client);
                        if fixed_hns > 0 {
                            if let Ok(mut client2) = device.get_iaudioclient() {
                                match client2.initialize_client(
                                    wf,
                                    Direction::Render,
                                    StreamMode::EventsExclusive {
                                        period_hns: fixed_hns,
                                    },
                                    None,
                                ) {
                                    Ok(()) => {
                                        if let (Ok(event), Ok(render_client)) = (
                                            client2.set_get_eventhandle(),
                                            client2.get_audiorenderclient(),
                                        ) {
                                            return Ok((
                                                client2,
                                                render_client,
                                                Some(event),
                                                true,
                                                block_align,
                                            ));
                                        }
                                    }
                                    Err(e2) => {
                                        last_err = format!("initialize exclusive (aligned): {e2}");
                                    }
                                }
                            }
                        }
                    } else {
                        last_err = format!("initialize exclusive: {e}");
                    }
                }
                Err(e) => {
                    last_err = format!("initialize exclusive: {e}");
                }
            }
        }

        // 2. Fallback to Polling Exclusive mode for endpoints that reject EVENTCALLBACK in Exclusive
        let poll_period = def_period.max(min_period).max(100_000);
        let poll_buf = (poll_period * 4).max(400_000);
        if let Ok(mut client_p) = device.get_iaudioclient() {
            match client_p.initialize_client(
                wf,
                Direction::Render,
                StreamMode::PollingExclusive {
                    period_hns: poll_period,
                    buffer_duration_hns: poll_buf,
                },
                None,
            ) {
                Ok(()) => {
                    if let Ok(render_client) = client_p.get_audiorenderclient() {
                        return Ok((client_p, render_client, None, false, block_align));
                    }
                }
                Err(e) if is_buffer_not_aligned(&e) => {
                    if let Ok(aligned_frames) = client_p.get_buffer_size() {
                        let fixed_buf =
                            ((10_000_000.0 * aligned_frames as f64) / sample_rate + 0.5) as i64;
                        drop(client_p);
                        if fixed_buf > 0 {
                            if let Ok(mut client_p2) = device.get_iaudioclient() {
                                if client_p2
                                    .initialize_client(
                                        wf,
                                        Direction::Render,
                                        StreamMode::PollingExclusive {
                                            period_hns: 0,
                                            buffer_duration_hns: fixed_buf,
                                        },
                                        None,
                                    )
                                    .is_ok()
                                {
                                    if let Ok(render_client) = client_p2.get_audiorenderclient() {
                                        return Ok((
                                            client_p2,
                                            render_client,
                                            None,
                                            false,
                                            block_align,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => {}
            }
        }

        Err(last_err)
    }

    fn try_open_dsd_native(
        device: &Device,
        dev_name: &str,
        dsd_rate: u32,
        tier: &'static str,
        fft_pcm_rate: u32,
        src_channels: usize,
    ) -> Result<Self, String> {
        let probe_client = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;
        let ch = src_channels.clamp(1, 2);
        let masks: [u32; 2] = [if ch >= 2 { 0x3 } else { 0x1 }, 0x0];

        let candidates: [(DsdWire, u16, [u8; 16], &'static str); 2] = [
            (DsdWire::Native32, 32, GUID_DSD_U32_LE, "U32"),
            (DsdWire::Native16, 16, GUID_DSD_U16_LE, "U16"),
        ];

        let mut chosen: Option<(WaveFormat, DsdWire, u32, u16, &'static str)> = None;
        'probe: for &(wire, bits, guid, tag) in &candidates {
            let carrier = wire.carrier_rate(dsd_rate);
            for &mask in &masks {
                if let Ok(wf) =
                    build_native_dsd_waveformat(carrier, bits, ch as u16, mask, guid)
                {
                    if matches!(probe_client.is_supported(&wf, ShareMode::Exclusive), Ok(None)) {
                        chosen = Some((wf, wire, carrier, bits, tag));
                        break 'probe;
                    }
                }
            }
        }

        let (wf, wire, carrier_rate, out_bits, u_tag) =
            chosen.ok_or_else(|| "driver has no Native DSD endpoint".to_string())?;
        let (audio_client, render_client, event, is_excl_events, block_align) =
            Self::init_exclusive_client(device, &wf)?;
        let preamble_frames = ((carrier_rate as f64) * 0.025).round() as usize;

        let wasapi_mode = if is_excl_events {
            "WASAPI Exclusive (Event)"
        } else {
            "WASAPI Exclusive (Polling)"
        };
        Ok(Self::make_base(
            audio_client,
            render_client,
            event,
            is_excl_events,
            carrier_rate,
            fft_pcm_rate.max(44_100),
            ch,
            out_bits,
            out_bits,
            false,
            block_align,
            format!("EXCL · NATIVE {tier} ({u_tag}) · BIT-PERFECT · {dev_name}"),
            dev_name.to_string(),
            wasapi_mode,
            Some(wire),
            preamble_frames,
        ))
    }

    fn try_open_dsd_dop(
        device: &Device,
        dev_name: &str,
        dsd_rate: u32,
        tier: &'static str,
        fft_pcm_rate: u32,
        src_channels: usize,
    ) -> Result<Self, String> {
        let probe_client = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;
        let ch = src_channels.clamp(1, 2);
        let carrier = DsdWire::Dop24.carrier_rate(dsd_rate);

        let candidates: [(DsdWire, usize, usize); 3] = [
            (DsdWire::Dop24In32, 24, 32),
            (DsdWire::Dop24, 24, 24),
            (DsdWire::Dop24In32, 32, 32),
        ];

        let mut chosen: Option<(WaveFormat, DsdWire)> = None;
        for &(wire, valid_bits, store_bits) in &candidates {
            let wf = WaveFormat::new(store_bits, valid_bits, SampleType::Int, carrier as usize, ch, None);
            if let Ok(supported) = probe_client.is_supported_exclusive_with_quirks(&wf) {
                chosen = Some((supported, wire));
                break;
            }
        }

        let (wf, wire) = chosen.ok_or_else(|| {
            format!("{:.1} kHz 24-bit carrier rejected", carrier as f64 / 1000.0)
        })?;
        let out_rate = wf.get_samplespersec();
        let out_bits = wf.get_bitspersample();
        let out_valid_bits = wf.get_validbitspersample();
        let out_channels = wf.get_nchannels() as usize;
        let (audio_client, render_client, event, is_excl_events, block_align) =
            Self::init_exclusive_client(device, &wf)?;
        let preamble_frames = ((out_rate as f64) * 0.025).round() as usize;

        let wasapi_mode = if is_excl_events {
            "WASAPI Exclusive (Event)"
        } else {
            "WASAPI Exclusive (Polling)"
        };
        Ok(Self::make_base(
            audio_client,
            render_client,
            event,
            is_excl_events,
            out_rate,
            fft_pcm_rate.max(44_100),
            out_channels,
            out_bits,
            out_valid_bits,
            false,
            block_align,
            format!(
                "EXCL · DoP {tier} · {:.1} kHz · BIT-PERFECT · {dev_name}",
                out_rate as f64 / 1000.0
            ),
            dev_name.to_string(),
            wasapi_mode,
            Some(wire),
            preamble_frames,
        ))
    }

    fn try_open_exclusive(
        device: &Device,
        dev_name: &str,
        src_rate: u32,
        src_channels: usize,
        is_dsd_pcm: bool,
    ) -> Result<Self, String> {
        let probe_client = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;
        let ch = src_channels.clamp(1, 2);

        let candidate_rates = exclusive_rate_candidates(src_rate);
        let candidate_fmts = [
            (24_usize, 32_usize, SampleType::Int),
            (32, 32, SampleType::Int),
            (24, 24, SampleType::Int),
            (32, 32, SampleType::Float),
            (16, 16, SampleType::Int),
        ];

        let mut chosen: Option<(WaveFormat, bool)> = None;
        'outer: for &r in &candidate_rates {
            for &(valid_bits, store_bits, st) in &candidate_fmts {
                let wf = WaveFormat::new(store_bits, valid_bits, st, r as usize, ch, None);
                if let Ok(supported) = probe_client.is_supported_exclusive_with_quirks(&wf) {
                    let is_float = matches!(supported.get_subformat(), Ok(SampleType::Float));
                    chosen = Some((supported, is_float));
                    break 'outer;
                }
            }
        }

        let (wf, out_float) =
            chosen.ok_or_else(|| "no supported exclusive format".to_string())?;
        let out_rate = wf.get_samplespersec();
        let out_bits = wf.get_bitspersample();
        let out_valid_bits = wf.get_validbitspersample();
        let out_channels = wf.get_nchannels() as usize;
        let (client, render_client, event, is_excl_events, block_align) =
            Self::init_exclusive_client(device, &wf)?;

        let rate_str = if out_rate % 1000 == 0 {
            format!("{} kHz", out_rate / 1000)
        } else {
            format!("{:.1} kHz", out_rate as f64 / 1000.0)
        };
        let tag = if is_dsd_pcm {
            format!("EXCL · DSD→PCM · {rate_str} · {dev_name}")
        } else if out_rate == src_rate {
            format!("EXCL · NATIVE · {rate_str} · {dev_name}")
        } else {
            format!("EXCL · SINC {rate_str} · {dev_name}")
        };

        let wasapi_mode = if is_excl_events {
            "WASAPI Exclusive (Event)"
        } else {
            "WASAPI Exclusive (Polling)"
        };
        Ok(Self::make_base(
            client,
            render_client,
            event,
            is_excl_events,
            out_rate,
            out_rate,
            out_channels,
            out_bits,
            out_valid_bits,
            out_float,
            block_align,
            tag,
            dev_name.to_string(),
            wasapi_mode,
            None,
            0,
        ))
    }

    fn try_open_shared(
        device: &Device,
        dev_name: &str,
        src_rate: u32,
        src_channels: usize,
        is_dsd_pcm: bool,
    ) -> Result<Self, String> {
        let mut client = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;

        let mix = client.get_mixformat().ok();
        let mix_rate = mix
            .as_ref()
            .map(|m| m.get_samplespersec())
            .filter(|&r| (8_000..=384_000).contains(&r))
            .unwrap_or_else(|| src_rate.clamp(8_000, 384_000));
        let ch = src_channels.clamp(1, 2);
        // Open Shared directly at the Windows Audio Engine mix rate so cross-rate audio uses
        // our 64-tap Kaiser SincResampler rather than Windows' default SRC.
        let out_rate = mix_rate;
        let wf = WaveFormat::new(32, 32, SampleType::Float, out_rate as usize, ch, None);

        let needs_convert = !matches!(client.is_supported(&wf, ShareMode::Shared), Ok(None));
        let (def_time, _) = client.get_device_period().unwrap_or((100_000, 30_000));
        let buf_hns = (def_time * 3).max(300_000);

        let mode = StreamMode::EventsShared {
            autoconvert: needs_convert,
            buffer_duration_hns: buf_hns,
        };

        if let Err(_e) = client.initialize_client(&wf, Direction::Render, mode, None) {
            let mut client2 = device
                .get_iaudioclient()
                .map_err(|e| format!("get_iaudioclient fallback: {e}"))?;
            let fb_ch = mix
                .as_ref()
                .map(|m| (m.get_nchannels() as usize).clamp(1, 2))
                .unwrap_or(2);
            let wf2 = WaveFormat::new(32, 32, SampleType::Float, mix_rate as usize, fb_ch, None);
            client2
                .initialize_client(
                    &wf2,
                    Direction::Render,
                    StreamMode::EventsShared {
                        autoconvert: true,
                        buffer_duration_hns: buf_hns,
                    },
                    None,
                )
                .map_err(|e2| format!("initialize shared: {e2}"))?;

            let event = client2
                .set_get_eventhandle()
                .map_err(|e| format!("event handle: {e}"))?;
            let render_client = client2
                .get_audiorenderclient()
                .map_err(|e| format!("render client: {e}"))?;
            let block_align = wf2.get_blockalign() as usize;

            let rate_str = if mix_rate % 1000 == 0 {
                format!("{} kHz", mix_rate / 1000)
            } else {
                format!("{:.1} kHz", mix_rate as f64 / 1000.0)
            };
            let label = if is_dsd_pcm {
                format!("SHARED · DSD→PCM · {rate_str} · {dev_name}")
            } else if mix_rate == src_rate {
                format!("SHARED · FULL SPEC · {dev_name}")
            } else {
                format!("SHARED · SINC {rate_str} · {dev_name}")
            };

            return Ok(Self::make_base(
                client2,
                render_client,
                Some(event),
                false,
                mix_rate,
                mix_rate,
                fb_ch,
                32,
                32,
                true,
                block_align,
                label,
                dev_name.to_string(),
                "WASAPI Shared (Event)",
                None,
                0,
            ));
        }

        let event = client
            .set_get_eventhandle()
            .map_err(|e| format!("event handle: {e}"))?;
        let render_client = client
            .get_audiorenderclient()
            .map_err(|e| format!("render client: {e}"))?;
        let block_align = wf.get_blockalign() as usize;

        let rate_str = if out_rate % 1000 == 0 {
            format!("{} kHz", out_rate / 1000)
        } else {
            format!("{:.1} kHz", out_rate as f64 / 1000.0)
        };
        let chain_label = if is_dsd_pcm {
            format!("SHARED · DSD→PCM · {rate_str} · {dev_name}")
        } else if out_rate == src_rate {
            format!("SHARED · FULL SPEC · {dev_name}")
        } else {
            format!("SHARED · SINC {rate_str} · {dev_name}")
        };

        Ok(Self::make_base(
            client,
            render_client,
            Some(event),
            false,
            out_rate,
            out_rate,
            ch,
            32,
            32,
            true,
            block_align,
            chain_label,
            dev_name.to_string(),
            "WASAPI Shared (Event)",
            None,
            0,
        ))
    }

    fn signal_path_info(
        &self,
        src: &AudioSource,
        fallback_note: &Option<String>,
    ) -> SignalPathInfo {
        let output_format = match self.dsd_wire {
            Some(DsdWire::Dop24In32) => format!("DoP 1.1 ({}/{}-bit PCM)", self.out_valid_bits, self.out_bits),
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

    fn arm_preamble(&mut self) {
        if self.dsd_wire.is_some() {
            self.preamble_frames = ((self.out_rate as f64) * 0.025).round() as usize;
        }
    }

    fn reset_resampler(&mut self) {
        if let Some(ref mut rs) = self.resampler {
            rs.reset();
        }
        self.pcm_lookahead.clear();
        self.dsd_lookahead.clear();
        self.source_eof = false;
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
    fn queued_lookahead_secs(&self, src_rate: u32) -> f64 {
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
    /// In `EventsExclusive`, `IAudioClient::GetCurrentPadding()` does not reflect smooth sub-period
    /// progress on many drivers (`usbaudio2.sys`), so we interpolate linearly across the active
    /// period since the last hardware write event.
    fn estimated_hw_padding_frames(&self) -> usize {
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
            self.audio_client.get_current_padding().unwrap_or(0) as usize
        }
    }

    /// Total seconds between decoded source cursor and the audio currently emerging from the DAC.
    fn total_unplayed_secs(&self, src_rate: u32) -> f64 {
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
    fn fft_lag_samples(&self, av_sync_offset_ms: i32) -> isize {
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
            let need_new = self
                .resampler
                .as_ref()
                .map(|r| !r.matches(src_rate, self.out_rate, src_ch))
                .unwrap_or(true);
            if need_new {
                self.resampler = Some(SincResampler::new(src_rate, self.out_rate, src_ch));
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
                    rs.push_input(&self.raw_scratch, got_in);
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
            }
            if hit_eof {
                // Attempt sample-accurate gapless handoff into preloaded next track
                let can_chain = pending_gapless.is_none()
                    && preloaded.as_ref().is_some_and(|next| {
                        !next.source.is_dsd()
                            && next.source.channels() == source.channels()
                            && (!exclusive || next.source.sample_rate() == source.sample_rate())
                    });

                if can_chain {
                    if let Some(next) = preloaded.take() {
                        let boundary_frames = self.pcm_lookahead_frames();
                        let rate_changed = next.source.sample_rate() != source.sample_rate();
                        *source = next.source;
                        *cur_end_secs = next.end_secs;
                        if rate_changed {
                            self.resampler = None;
                        }
                        *pending_gapless = Some(PendingGapless {
                            boundary_frames,
                            prev_dur_secs: cur_dur_secs,
                            track_seq: next.track_seq,
                            path: next.path,
                            rg_gain_db: next.rg_gain_db,
                            rg_peak: next.rg_peak,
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

    /// Tops up the bit-perfect DSD wire lookahead queue and feeds its 44.1 kHz CIC3 monitor tap to FFT.
    /// Zero heap allocations (reuses `self.tmp_wire`).
    fn top_up_dsd(
        &mut self,
        dsd: &mut crate::audio::dsd::DsdDecoder,
        wire: DsdWire,
        min_frames: usize,
        tap_f32: &mut Vec<f32>,
        fft: &mut FftAnalyzer,
    ) {
        let out_ch = self.out_channels;
        let frame_bytes = self.block_align;
        let tap_ch = dsd.channels().clamp(1, 2);
        while !self.source_eof && self.dsd_lookahead_frames() < min_frames {
            let need = (min_frames - self.dsd_lookahead_frames()).max(512);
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
            if got > 0 {
                self.dsd_lookahead
                    .extend(self.tmp_wire[..got * frame_bytes].iter().copied());
                if !tap_f32.is_empty() {
                    fft.push_interleaved(tap_f32, tap_ch);
                }
            }
            if got < need {
                self.source_eof = true;
                break;
            }
        }
    }

    /// Pulls `n_out_frames` through the zero-phase lookahead queue and writes to WASAPI.
    /// Returns `Ok((eof, frames_written, gapless_crossed))` or `Err(...)` if the audio device disconnected.
    #[allow(clippy::too_many_arguments)]
    fn fill_and_write(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        exclusive: bool,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        n_out_frames: usize,
        volume: f32,
        norm_gain_cur: &mut f32,
        norm_gain_target: f32,
        fade_in_rem: &mut usize,
        out_f32: &mut Vec<f32>,
        out_bytes: &mut Vec<u8>,
        fft: &mut FftAnalyzer,
    ) -> Result<(bool, usize, bool), String> {
        if n_out_frames == 0 {
            return Ok((false, 0, false));
        }

        let lookahead_target = self.lookahead_target_frames();

        // ── Bit-Perfect DSD Bitstream Path (DoP 1.1 / Native DSD U32/U16) ──
        if let Some(wire) = self.dsd_wire {
            if let Some(dsd) = source.as_dsd_mut() {
                let out_ch = self.out_channels;
                let frame_bytes = self.block_align;
                out_bytes.resize(n_out_frames * frame_bytes, 0);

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

                let rem_frames = n_out_frames - off_frames;
                let mut eof = false;
                let mut written_data = 0_usize;
                if self.preamble_frames == 0 && rem_frames > 0 {
                    self.top_up_dsd(dsd, wire, rem_frames + lookahead_target, out_f32, fft);
                    let pop_frames = rem_frames.min(self.dsd_lookahead_frames());
                    let pop_bytes = pop_frames * frame_bytes;
                    let dst_off = off_frames * frame_bytes;
                    for b in &mut out_bytes[dst_off..dst_off + pop_bytes] {
                        *b = self.dsd_lookahead.pop_front().unwrap_or(0);
                    }
                    written_data = pop_frames;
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
                        eof = true;
                    }
                }

                self.render_client
                    .write_to_device(out_bytes, None)
                    .map_err(|e| format!("WASAPI write failed: {e}"))?;
                return Ok((eof, off_frames + written_data, false));
            }
        }

        // ── PCM Path (Shared & Exclusive, native & Sinc-resampled, gapless-capable) ──
        let out_ch = self.out_channels;
        self.top_up_pcm(
            source,
            cur_end_secs,
            cur_dur_secs,
            exclusive,
            preloaded,
            pending_gapless,
            n_out_frames + lookahead_target,
            out_f32,
            fft,
        );

        let pop_frames = n_out_frames.min(self.pcm_lookahead_frames());
        out_f32.resize(n_out_frames * out_ch, 0.0);
        for s in &mut out_f32[..pop_frames * out_ch] {
            *s = self.pcm_lookahead.pop_front().unwrap_or(0.0);
        }
        if pop_frames < n_out_frames {
            out_f32[pop_frames * out_ch..].fill(0.0);
        }

        let mut gapless_crossed = false;
        if let Some(pg) = pending_gapless.as_mut() {
            if pop_frames >= pg.boundary_frames {
                pg.boundary_frames = 0;
                gapless_crossed = true;
            } else {
                pg.boundary_frames -= pop_frames;
            }
        }

        let eof = self.source_eof && self.pcm_lookahead.is_empty();
        let written_frames = pop_frames;

        // Apply volume + smooth 5 ms slewed loudness normalization + anti-click short fade-in
        let slew_step = 1.0 / ((self.out_rate as f32 * 0.005).max(1.0));
        let mut out_clipped = false;
        for f in 0..n_out_frames {
            let diff = norm_gain_target - *norm_gain_cur;
            if diff.abs() <= slew_step {
                *norm_gain_cur = norm_gain_target;
            } else {
                *norm_gain_cur += diff.signum() * slew_step;
            }
            let fade = if *fade_in_rem > 0 {
                let g = 1.0 - (*fade_in_rem as f32 / 512.0);
                *fade_in_rem -= 1;
                g.clamp(0.0, 1.0)
            } else {
                1.0
            };
            let g = volume * *norm_gain_cur * fade;
            for c in 0..out_ch {
                let scaled = out_f32[f * out_ch + c] * g;
                if scaled.abs() > 0.999 {
                    out_clipped = true;
                }
                out_f32[f * out_ch + c] = scaled.clamp(-1.0, 1.0);
            }
        }
        if out_clipped {
            fft.mark_output_clip();
        }

        // Pack into target WASAPI byte format (zero-padded LSB for 24-in-32, clamped integer ranges)
        out_bytes.resize(n_out_frames * self.block_align, 0);
        pack_pcm_samples(
            out_f32,
            out_bytes,
            self.out_bits,
            self.out_valid_bits,
            self.out_float,
        );

        self.render_client
            .write_to_device(out_bytes, None)
            .map_err(|e| format!("WASAPI write failed: {e}"))?;
        Ok((eof, written_frames, gapless_crossed))
    }

    /// Pre-fills the initial endpoint buffer if needed, drains any stale event signal, and starts
    /// the WASAPI stream. On resume from a non-reset pause (`needs_prefill == false`), starts the
    /// stream directly without calling `GetBuffer()` on an already-filled Exclusive buffer.
    #[allow(clippy::too_many_arguments)]
    fn prefill_and_start(
        &mut self,
        source: &mut AudioSource,
        cur_end_secs: &mut Option<f64>,
        cur_dur_secs: f64,
        exclusive: bool,
        preloaded: &mut Option<PreloadedTrack>,
        pending_gapless: &mut Option<PendingGapless>,
        volume: f32,
        norm_gain_cur: &mut f32,
        norm_gain_target: f32,
        fade_in_rem: &mut usize,
        out_f32: &mut Vec<f32>,
        out_bytes: &mut Vec<u8>,
        fft: &mut FftAnalyzer,
    ) -> Result<(), String> {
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
                self.fill_and_write(
                    source,
                    cur_end_secs,
                    cur_dur_secs,
                    exclusive,
                    preloaded,
                    pending_gapless,
                    avail,
                    volume,
                    norm_gain_cur,
                    norm_gain_target,
                    fade_in_rem,
                    out_f32,
                    out_bytes,
                    fft,
                )?;
            }
        }
        self.audio_client
            .start_stream()
            .map_err(|e| format!("WASAPI start_stream: {e}"))?;
        self.needs_prefill = false;
        self.last_write_t = Some(Instant::now());
        Ok(())
    }
}

fn enumerate_devices() -> Vec<AudioDeviceInfo> {
    let mut out = Vec::new();
    let Ok(enumerator) = DeviceEnumerator::new() else {
        return out;
    };
    if let Ok(col) = enumerator.get_device_collection(Direction::Render) {
        for item in &col {
            if let Ok(dev) = item {
                let id = dev.get_id().unwrap_or_default();
                let name = dev
                    .get_friendlyname()
                    .unwrap_or_else(|_| "Audio Device".to_string());
                out.push(AudioDeviceInfo { id, name });
            }
        }
    }
    out
}

fn pick_device(enumerator: &DeviceEnumerator, device_id: Option<&str>) -> Result<Device, String> {
    if let Some(id) = device_id {
        if !id.is_empty() {
            if let Ok(col) = enumerator.get_device_collection(Direction::Render) {
                for item in &col {
                    if let Ok(dev) = item {
                        if dev.get_id().ok().as_deref() == Some(id) {
                            return Ok(dev);
                        }
                    }
                }
            }
            return Err("selected audio device disconnected".to_string());
        }
    }
    enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| format!("no default audio device: {e}"))
}

fn loudness_cache_key(path: &PathBuf, start_secs: f64, end_secs: Option<f64>) -> PathBuf {
    if start_secs > 0.0 || end_secs.is_some() {
        PathBuf::from(format!(
            "{}#cue:{:.3}-{:.3}",
            path.to_string_lossy(),
            start_secs,
            end_secs.unwrap_or(-1.0)
        ))
    } else {
        path.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_waveform_scan(
    path: PathBuf,
    start_secs: f64,
    end_secs: Option<f64>,
    shared: Arc<Mutex<AudioSnapshot>>,
    scan_gen: Arc<AtomicU64>,
    tx: mpsc::Sender<Cmd>,
    no_save: bool,
    need_loudness_scan: bool,
) {
    let my_gen = scan_gen.fetch_add(1, Ordering::Relaxed) + 1;
    let cache_key = loudness_cache_key(&path, start_secs, end_secs);
    let cache_key_str = cache_key.to_string_lossy().to_string();
    let is_cue_slice = start_secs > 0.0 || end_secs.is_some();

    // Instant 0 ms hit from persisted `waveforms.bin` cache (saves ~10 s re-decode on DSD256!)
    let cached_wave = if !no_save {
        crate::waveform::cache_get(&path, &cache_key_str)
    } else {
        None
    };

    if let Some(wave) = cached_wave {
        if let Ok(mut g) = shared.lock() {
            g.waveform = Arc::new(wave);
            g.waveform_version = g.waveform_version.wrapping_add(1);
            g.wave_scanning = false;
        }
        if !need_loudness_scan {
            return;
        }
        // Still compute EBU R128 loudness silently in background without clearing the cached waveform
        thread::Builder::new()
            .name("linverno-lufs-scan".into())
            .spawn(move || {
                let Ok(mut src) = AudioSource::open(&path) else {
                    return;
                };
                if start_secs > 0.0 {
                    src.seek(start_secs);
                }
                let ch = src.channels().max(1);
                let sr_u32 = src.sample_rate().max(1);
                let max_frames = end_secs
                    .map(|e| ((e - start_secs).max(0.0) * sr_u32 as f64).ceil() as u64);
                let mut buf = vec![0.0_f32; 4096 * ch];
                let mut lufs_meter = LoudnessMeter::new(sr_u32, ch);
                let mut cursor = 0_u64;
                loop {
                    if scan_gen.load(Ordering::Relaxed) != my_gen {
                        return;
                    }
                    let mut limit = 4096_usize;
                    if let Some(mf) = max_frames {
                        if cursor >= mf {
                            break;
                        }
                        limit = limit.min((mf - cursor) as usize);
                    }
                    let got = src.read_frames(&mut buf[..limit * ch]);
                    if got == 0 {
                        break;
                    }
                    lufs_meter.process_interleaved(&buf, got);
                    cursor += got as u64;
                }
                lufs_meter.finish();
                let lufs = lufs_meter.integrated_lufs();
                let peak_db = lufs_meter.peak_db();
                if !no_save && !is_cue_slice && lufs > -69.5 {
                    loudness::cache_put(&path, lufs, peak_db);
                }
                let _ = tx.send(Cmd::LoudnessReady {
                    cache_key,
                    lufs,
                    peak_db,
                });
            })
            .ok();
        return;
    }

    if let Ok(mut g) = shared.lock() {
        g.waveform = Arc::new(WaveformData::empty());
        g.waveform_version = g.waveform_version.wrapping_add(1);
        g.wave_scanning = true;
    }

    thread::Builder::new()
        .name("linverno-wave-scan".into())
        .spawn(move || {
            let Ok(mut src) = AudioSource::open(&path) else {
                if scan_gen.load(Ordering::Relaxed) == my_gen {
                    if let Ok(mut g) = shared.lock() {
                        g.wave_scanning = false;
                    }
                }
                return;
            };
            if start_secs > 0.0 {
                src.seek(start_secs);
            }
            let ch = src.channels().max(1);
            let sr_u32 = src.sample_rate().max(1);
            let sr = sr_u32 as f64;
            let total_dur = src.duration_secs();
            let seg_dur = match end_secs {
                Some(end) => (end - start_secs).max(0.1),
                None => (total_dur - start_secs).max(0.0),
            };
            let est_frames = if seg_dur > 0.1 {
                (seg_dur * sr) as u64
            } else {
                (sr * 240.0) as u64
            };
            let max_frames = end_secs.map(|e| ((e - start_secs).max(0.0) * sr).ceil() as u64);
            let frames_per_bin = (est_frames / WAVE_BINS as u64).max(64);

            let mut peak = vec![0.0_f32; WAVE_BINS];
            let mut rms = vec![0.0_f32; WAVE_BINS];
            let mut buf = vec![0.0_f32; 4096 * ch];
            let mut lufs_meter = LoudnessMeter::new(sr_u32, ch);

            let mut frame_cursor = 0_u64;
            let mut bin_sq = 0.0_f64;
            let mut bin_cnt = 0_u64;
            let mut bin_pk = 0.0_f32;
            let mut cur_bin = 0_usize;
            let mut last_pub = Instant::now();

            loop {
                if scan_gen.load(Ordering::Relaxed) != my_gen {
                    return;
                }
                let mut read_limit = 4096_usize;
                if let Some(mf) = max_frames {
                    if frame_cursor >= mf {
                        break;
                    }
                    read_limit = read_limit.min((mf - frame_cursor) as usize);
                }
                let got = src.read_frames(&mut buf[..read_limit * ch]);
                if got == 0 {
                    break;
                }
                lufs_meter.process_interleaved(&buf, got);
                for f in 0..got {
                    let mut mono = 0.0_f32;
                    for c in 0..ch {
                        mono += buf[f * ch + c];
                    }
                    mono /= ch as f32;
                    let a = mono.abs();
                    if a > bin_pk {
                        bin_pk = a;
                    }
                    bin_sq += (mono as f64) * (mono as f64);
                    bin_cnt += 1;
                    frame_cursor += 1;

                    let next_bin = ((frame_cursor / frames_per_bin) as usize).min(WAVE_BINS);
                    if next_bin > cur_bin && cur_bin < WAVE_BINS {
                        let pk_val = bin_pk.clamp(0.0, 1.0);
                        let rm_val = (bin_sq / bin_cnt.max(1) as f64).sqrt().clamp(0.0, 1.0) as f32;
                        for b in cur_bin..next_bin.min(WAVE_BINS) {
                            peak[b] = pk_val;
                            rms[b] = rm_val;
                        }
                        cur_bin = next_bin;
                        bin_pk = 0.0;
                        bin_sq = 0.0;
                        bin_cnt = 0;
                    }
                }

                if last_pub.elapsed() >= Duration::from_millis(90) {
                    if let Ok(mut g) = shared.lock() {
                        g.waveform = Arc::new(WaveformData {
                            peak: peak.clone(),
                            rms: rms.clone(),
                            valid_bins: cur_bin,
                        });
                        g.waveform_version = g.waveform_version.wrapping_add(1);
                    }
                    last_pub = Instant::now();
                }
            }

            if cur_bin < WAVE_BINS && bin_cnt > 0 {
                peak[cur_bin] = bin_pk.clamp(0.0, 1.0);
                rms[cur_bin] = (bin_sq / bin_cnt as f64).sqrt().clamp(0.0, 1.0) as f32;
            }

            lufs_meter.finish();
            let lufs = lufs_meter.integrated_lufs();
            let peak_db = lufs_meter.peak_db();
            if !no_save && !is_cue_slice && lufs > -69.5 {
                loudness::cache_put(&path, lufs, peak_db);
            }
            let _ = tx.send(Cmd::LoudnessReady {
                cache_key,
                lufs,
                peak_db,
            });

            if scan_gen.load(Ordering::Relaxed) == my_gen {
                let valid = if cur_bin < WAVE_BINS && bin_cnt > 0 {
                    cur_bin + 1
                } else {
                    cur_bin
                };
                if valid > 4 && valid < WAVE_BINS {
                    let mut res_pk = vec![0.0_f32; WAVE_BINS];
                    let mut res_rm = vec![0.0_f32; WAVE_BINS];
                    for i in 0..WAVE_BINS {
                        let src_idx = (i * valid) / WAVE_BINS;
                        res_pk[i] = peak[src_idx];
                        res_rm[i] = rms[src_idx];
                    }
                    peak = res_pk;
                    rms = res_rm;
                }
                let final_wave = WaveformData {
                    peak,
                    rms,
                    valid_bins: WAVE_BINS,
                };
                if !no_save {
                    crate::waveform::cache_put(&path, &cache_key_str, &final_wave);
                }
                if let Ok(mut g) = shared.lock() {
                    g.waveform = Arc::new(final_wave);
                    g.waveform_version = g.waveform_version.wrapping_add(1);
                    g.wave_scanning = false;
                }
            }
        })
        .ok();
}

#[allow(clippy::too_many_arguments)]
fn audio_thread_main(
    rx: mpsc::Receiver<Cmd>,
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Mutex<AudioSnapshot>>,
    devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    fft_active: Arc<AtomicBool>,
    scan_gen: Arc<AtomicU64>,
    mut volume: f32,
    mut exclusive: bool,
    mut dsd_mode: DsdMode,
    mut device_id: Option<String>,
    mut norm_on: bool,
    mut norm_target_lufs: f64,
    mut av_sync_offset_ms: i32,
    no_save: bool,
) {
    let _ = initialize_mta();
    let _mmcss_guard = MmcssGuard::enter_pro_audio();

    if let Ok(mut d) = devices.lock() {
        *d = enumerate_devices();
    }

    let mut source: Option<AudioSource> = None;
    let mut current_path: Option<PathBuf> = None;
    let mut cur_start_secs: f64 = 0.0;
    let mut cur_end_secs: Option<f64> = None;
    let mut stream: Option<ActiveStream> = None;
    let mut preloaded: Option<PreloadedTrack> = None;
    let preload_gen = Arc::new(AtomicU64::new(0));
    let mut pending_gapless: Option<PendingGapless> = None;
    let mut playing = false;
    let mut device_lost = false;
    let mut was_playing_before_loss = false;
    let mut cur_rg_gain: Option<f32> = None;
    let mut cur_rg_peak: Option<f32> = None;
    let mut cur_scanned_lufs: Option<(f64, f64)> = None;
    let mut norm_gain_db: f32 = 0.0;
    let mut norm_source = NormSource::Off;
    let mut norm_gain_cur: f32 = 1.0;
    let mut norm_gain_target: f32 = 1.0;
    let mut fade_in_rem = 0_usize;
    let mut last_error: Option<String> = None;
    let mut last_chain = "SHARED · DEFAULT".to_string();
    let mut last_bit_perfect = false;

    let mut fft = FftAnalyzer::new();
    let mut last_fft_t = Instant::now();
    let mut out_f32 = Vec::with_capacity(8192);
    let mut out_bytes = Vec::with_capacity(32768);

    let mut applied_gen = 0_u64;

    if !norm_target_lufs.is_finite() {
        norm_target_lufs = DEFAULT_TARGET_LUFS;
    }

    let resolve_norm = |norm_on: bool,
                        target_lufs: f64,
                        has_source: bool,
                        bit_perfect: bool,
                        rg_gain: Option<f32>,
                        rg_peak: Option<f32>,
                        scanned: &mut Option<(f64, f64)>,
                        path: &Option<PathBuf>,
                        is_cue_slice: bool,
                        no_save: bool|
     -> (f32, NormSource, f32) {
        if !norm_on || !has_source {
            return (0.0, NormSource::Off, 1.0);
        }
        if bit_perfect {
            return (0.0, NormSource::BitstreamNa, 1.0);
        }
        if let Some(rg) = rg_gain {
            let db = normalize_gain_db_from_tag(rg, rg_peak, target_lufs);
            let lin = 10.0_f32.powf(db / 20.0).clamp(0.05, 4.0);
            return (db, NormSource::Tag, lin);
        }
        if let Some((lufs, pk)) = *scanned {
            let db = normalize_gain_db(lufs, Some(pk), target_lufs);
            let lin = 10.0_f32.powf(db / 20.0).clamp(0.05, 4.0);
            return (db, NormSource::Scan, lin);
        }
        if !no_save && !is_cue_slice {
            if let Some(p) = path.as_ref() {
                if let Some((lufs, pk)) = loudness::cache_get(p) {
                    *scanned = Some((lufs, pk));
                    let db = normalize_gain_db(lufs, Some(pk), target_lufs);
                    let lin = 10.0_f32.powf(db / 20.0).clamp(0.05, 4.0);
                    return (db, NormSource::Cache, lin);
                }
            }
        }
        (0.0, NormSource::Scanning, 1.0)
    };

    let current_dur_secs = |source: &Option<AudioSource>, start_s: f64, end_s: Option<f64>| -> f64 {
        match source {
            Some(src) => match end_s {
                Some(e) => (e - start_s).max(0.0),
                None => (src.duration_secs() - start_s).max(0.0),
            },
            None => 0.0,
        }
    };

    let publish = |shared: &Arc<Mutex<AudioSnapshot>>,
                   applied_gen: u64,
                   source: &Option<AudioSource>,
                   start_s: f64,
                   end_s: Option<f64>,
                   stream: &Option<ActiveStream>,
                   pending_gapless: &Option<PendingGapless>,
                   playing: bool,
                   device_lost: bool,
                   chain: &str,
                   bit_perfect: bool,
                   norm_gain_db: f32,
                   norm_source: NormSource,
                   err: &Option<String>,
                   fft: &FftAnalyzer,
                   inc_ended: bool,
                   gapless_seq_committed: Option<usize>| {
        if let Ok(mut g) = shared.lock() {
            g.applied_gen = applied_gen;
            g.is_playing = playing;
            g.is_loaded = source.is_some();
            g.device_lost = device_lost;
            if let Some(src) = source {
                if let (Some(pg), Some(s)) = (pending_gapless.as_ref(), stream.as_ref()) {
                    // During the 115 ms lookahead overlap at Track A's tail, keep progress smoothly on Track A
                    let pad = s.estimated_hw_padding_frames();
                    let rem = (pg.boundary_frames + pad) as f64 / s.out_rate.max(1) as f64;
                    g.position_secs = (pg.prev_dur_secs - rem).max(0.0) as f32;
                    if pg.prev_dur_secs > 0.0 {
                        g.duration_secs = pg.prev_dur_secs as f32;
                    }
                } else {
                    let unplayed = stream
                        .as_ref()
                        .map(|s| s.total_unplayed_secs(src.sample_rate()))
                        .unwrap_or(0.0);
                    let dur = match end_s {
                        Some(e) => (e - start_s).max(0.0),
                        None => (src.duration_secs() - start_s).max(0.0),
                    };
                    g.position_secs = (src.position_secs() - unplayed - start_s).max(0.0) as f32;
                    if dur > 0.0 {
                        g.duration_secs = dur as f32;
                    }
                }
                g.sample_rate = src.sample_rate();
            } else {
                g.position_secs = 0.0;
                g.duration_secs = 0.0;
            }
            g.rms = if playing { fft.rms } else { 0.0 };
            g.clipped = playing && fft.clipped;
            if playing {
                g.bands_db = fft.bands_db;
            } else {
                g.bands_db.fill(-120.0);
            }
            g.chain_label = chain.to_string();
            g.signal_path = match (stream.as_ref(), source.as_ref()) {
                (Some(s), Some(src)) => Some(s.signal_path_info(src, err)),
                _ => None,
            };
            g.is_bit_perfect = bit_perfect;
            g.norm_gain_db = norm_gain_db;
            g.norm_source = norm_source;
            g.error = err.clone();
            if inc_ended {
                g.track_ended_gen = g.track_ended_gen.wrapping_add(1);
            }
            if let Some(gseq) = gapless_seq_committed {
                g.gapless_advanced_gen = g.gapless_advanced_gen.wrapping_add(1);
                g.gapless_seq = Some(gseq);
            }
        }
    };

    let rewind_unplayed = |source: &mut Option<AudioSource>,
                           start_s: f64,
                           old_stream: &Option<ActiveStream>| {
        if let (Some(src), Some(s)) = (source.as_mut(), old_stream.as_ref()) {
            let unplayed = s.queued_lookahead_secs(src.sample_rate());
            if unplayed > 0.001 {
                src.seek((src.position_secs() - unplayed).max(start_s));
            }
        }
    };

    let open_stream_for = |source: &Option<AudioSource>,
                           device_id: &Option<String>,
                           exclusive: bool,
                           dsd_mode: DsdMode|
     -> (Option<ActiveStream>, String, bool, Option<String>) {
        let Some(src) = source else {
            return (
                None,
                if exclusive { "EXCL · IDLE" } else { "SHARED · IDLE" }.into(),
                false,
                None,
            );
        };
        match ActiveStream::open(
            device_id.as_deref(),
            exclusive,
            dsd_mode,
            src.sample_rate(),
            src.channels(),
            src.dsd_info(),
        ) {
            Ok((s, warn)) => {
                let chain = s.chain_label.clone();
                let bp = s.dsd_wire.is_some();
                (Some(s), chain, bp, warn)
            }
            Err(e) => (None, "OUTPUT ERROR".into(), false, Some(e)),
        }
    };

    loop {
        // - Active playback: non-blocking command poll (WASAPI event paces tick at ~6 ms)
        // - Disconnected device recovery: wake every 800 ms to probe device reconnection
        // - Normal idle/paused: block completely on channel (0.0% CPU!)
        let cmd_opt = if playing && stream.is_some() {
            rx.try_recv().ok()
        } else if device_lost && source.is_some() {
            match rx.recv_timeout(Duration::from_millis(800)) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Refresh devices & try reconnecting automatically
                    let fresh = enumerate_devices();
                    if let Ok(mut d) = devices.lock() {
                        *d = fresh;
                    }
                    let (s_opt, chain, bp, err) =
                        open_stream_for(&source, &device_id, exclusive, dsd_mode);
                    if let Some(mut s) = s_opt {
                        last_chain = chain;
                        last_bit_perfect = bp;
                        last_error = err;
                        device_lost = false;
                        if was_playing_before_loss {
                            fade_in_rem = 512;
                            s.arm_preamble();
                            if let Some(ref mut src_ref) = source {
                                let seg_dur = match cur_end_secs {
                                    Some(e) => (e - cur_start_secs).max(0.0),
                                    None => (src_ref.duration_secs() - cur_start_secs).max(0.0),
                                };
                                if s.prefill_and_start(
                                    src_ref,
                                    &mut cur_end_secs,
                                    seg_dur,
                                    exclusive,
                                    &mut preloaded,
                                    &mut pending_gapless,
                                    volume,
                                    &mut norm_gain_cur,
                                    norm_gain_target,
                                    &mut fade_in_rem,
                                    &mut out_f32,
                                    &mut out_bytes,
                                    &mut fft,
                                )
                                .is_ok()
                                {
                                    playing = true;
                                }
                            }
                        }
                        stream = Some(s);
                        publish(
                            &shared,
                            applied_gen,
                            &source,
                            cur_start_secs,
                            cur_end_secs,
                            &stream,
                            &pending_gapless,
                            playing,
                            device_lost,
                            &last_chain,
                            last_bit_perfect,
                            norm_gain_db,
                            norm_source,
                            &last_error,
                            &fft,
                            false,
                            None,
                        );
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };

        if let Some(cmd) = cmd_opt {
            match cmd {
                Cmd::Shutdown => {
                    if let Some(ref s) = stream {
                        let _ = s.audio_client.stop_stream();
                    }
                    break;
                }
                Cmd::RefreshDevices => {
                    if let Ok(mut d) = devices.lock() {
                        *d = enumerate_devices();
                    }
                }
                Cmd::SetVolume(v) => {
                    volume = v.clamp(0.0, 1.0);
                }
                Cmd::SetAvSyncOffset(seq, ms) => {
                    applied_gen = applied_gen.max(seq);
                    av_sync_offset_ms = ms.clamp(-50, 200);
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::SetNormTarget(seq, target_lufs) => {
                    applied_gen = applied_gen.max(seq);
                    if target_lufs.is_finite() {
                        norm_target_lufs = target_lufs.clamp(-24.0, -9.0);
                    }
                    let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                    let (db, src_tag, target_lin) = resolve_norm(
                        norm_on,
                        norm_target_lufs,
                        source.is_some(),
                        last_bit_perfect,
                        cur_rg_gain,
                        cur_rg_peak,
                        &mut cur_scanned_lufs,
                        &current_path,
                        is_cue,
                        no_save,
                    );
                    norm_gain_db = db;
                    norm_source = src_tag;
                    norm_gain_target = target_lin;
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::SetNorm {
                    seq,
                    rg_gain_db,
                    rg_peak,
                    norm_on: want,
                } => {
                    applied_gen = applied_gen.max(seq);
                    norm_on = want;
                    cur_rg_gain = rg_gain_db;
                    cur_rg_peak = rg_peak;
                    let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                    let (db, src_tag, target_lin) = resolve_norm(
                        norm_on,
                        norm_target_lufs,
                        source.is_some(),
                        last_bit_perfect,
                        cur_rg_gain,
                        cur_rg_peak,
                        &mut cur_scanned_lufs,
                        &current_path,
                        is_cue,
                        no_save,
                    );
                    norm_gain_db = db;
                    norm_source = src_tag;
                    norm_gain_target = target_lin;
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::LoudnessReady {
                    cache_key,
                    lufs,
                    peak_db,
                } => {
                    let cur_key = current_path
                        .as_ref()
                        .map(|p| loudness_cache_key(p, cur_start_secs, cur_end_secs));
                    if cur_key.as_ref() == Some(&cache_key) {
                        cur_scanned_lufs = Some((lufs, peak_db));
                        let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                        let (db, src_tag, target_lin) = resolve_norm(
                            norm_on,
                            norm_target_lufs,
                            source.is_some(),
                            last_bit_perfect,
                            cur_rg_gain,
                            cur_rg_peak,
                            &mut cur_scanned_lufs,
                            &current_path,
                            is_cue,
                            no_save,
                        );
                        norm_gain_db = db;
                        norm_source = src_tag;
                        norm_gain_target = target_lin;
                        publish(
                            &shared,
                            applied_gen,
                            &source,
                            cur_start_secs,
                            cur_end_secs,
                            &stream,
                            &pending_gapless,
                            playing,
                            device_lost,
                            &last_chain,
                            last_bit_perfect,
                            norm_gain_db,
                            norm_source,
                            &last_error,
                            &fft,
                            false,
                            None,
                        );
                    }
                }
                Cmd::PreloadNext {
                    track_seq,
                    path,
                    rg_gain_db,
                    rg_peak,
                    start_secs,
                    end_secs,
                } => {
                    let already = preloaded
                        .as_ref()
                        .is_some_and(|p| p.track_seq == track_seq && p.path == path);
                    if !already {
                        // Open & seek next track off the real-time audio thread to avoid
                        // stalling a 10 ms Exclusive hardware period on slow disks / large files.
                        let my_gen = preload_gen.fetch_add(1, Ordering::AcqRel) + 1;
                        let pg_flag = preload_gen.clone();
                        let tx_bg = tx.clone();
                        thread::Builder::new()
                            .name("linverno-preload".into())
                            .spawn(move || {
                                if pg_flag.load(Ordering::Acquire) != my_gen {
                                    return;
                                }
                                if let Ok(mut next_src) = AudioSource::open(&path) {
                                    if start_secs > 0.0 {
                                        next_src.seek(start_secs);
                                    }
                                    if pg_flag.load(Ordering::Acquire) == my_gen {
                                        let _ = tx_bg.send(Cmd::PreloadedReady(
                                            my_gen,
                                            Box::new(PreloadedTrack {
                                                track_seq,
                                                path,
                                                source: next_src,
                                                rg_gain_db,
                                                rg_peak,
                                                start_secs,
                                                end_secs,
                                            }),
                                        ));
                                    }
                                }
                            })
                            .ok();
                    }
                }
                Cmd::PreloadedReady(req_gen, track) => {
                    if preload_gen.load(Ordering::Acquire) == req_gen {
                        preloaded = Some(*track);
                    }
                }
                Cmd::ClearPreload => {
                    preload_gen.fetch_add(1, Ordering::AcqRel);
                    preloaded = None;
                }
                Cmd::Load {
                    seq,
                    path,
                    auto_play,
                    rg_gain_db,
                    rg_peak,
                    norm_on: want_norm,
                    start_secs,
                    end_secs,
                    initial_pos_secs,
                } => {
                    applied_gen = applied_gen.max(seq);
                    if let Some(ref s) = stream {
                        let _ = s.audio_client.stop_stream();
                    }
                    stream = None;
                    preload_gen.fetch_add(1, Ordering::AcqRel);
                    preloaded = None;
                    pending_gapless = None;
                    playing = false;
                    device_lost = false;
                    was_playing_before_loss = false;
                    fft.clear();
                    norm_on = want_norm;
                    cur_rg_gain = rg_gain_db;
                    cur_rg_peak = rg_peak;
                    cur_scanned_lufs = None;
                    cur_start_secs = start_secs.max(0.0);
                    cur_end_secs = end_secs;

                    match AudioSource::open(&path) {
                        Ok(mut src) => {
                            let seek_target = cur_start_secs + initial_pos_secs.max(0.0);
                            if seek_target > 0.0 {
                                src.seek(seek_target);
                            }
                            current_path = Some(path.clone());
                            source = Some(src);
                            let (s_opt, chain, bp, err) =
                                open_stream_for(&source, &device_id, exclusive, dsd_mode);
                            last_chain = chain;
                            last_bit_perfect = bp;
                            last_error = err;
                            stream = s_opt;
                            if stream.is_none() {
                                device_lost = true;
                                was_playing_before_loss = auto_play;
                            }

                            let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                            let (db, src_tag, target_lin) = resolve_norm(
                                norm_on,
                                norm_target_lufs,
                                true,
                                last_bit_perfect,
                                cur_rg_gain,
                                cur_rg_peak,
                                &mut cur_scanned_lufs,
                                &current_path,
                                is_cue,
                                no_save,
                            );
                            norm_gain_db = db;
                            norm_source = src_tag;
                            norm_gain_target = target_lin;
                            norm_gain_cur = target_lin;

                            let need_lufs = !last_bit_perfect
                                && cur_rg_gain.is_none()
                                && (is_cue || cur_scanned_lufs.is_none());
                            spawn_waveform_scan(
                                path,
                                cur_start_secs,
                                cur_end_secs,
                                shared.clone(),
                                scan_gen.clone(),
                                tx.clone(),
                                no_save,
                                need_lufs,
                            );

                            if auto_play {
                                let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);
                                if let (Some(s), Some(src_ref)) =
                                    (stream.as_mut(), source.as_mut())
                                {
                                    fade_in_rem = 512;
                                    s.arm_preamble();
                                    if s.prefill_and_start(
                                        src_ref,
                                        &mut cur_end_secs,
                                        seg_dur,
                                        exclusive,
                                        &mut preloaded,
                                        &mut pending_gapless,
                                        volume,
                                        &mut norm_gain_cur,
                                        norm_gain_target,
                                        &mut fade_in_rem,
                                        &mut out_f32,
                                        &mut out_bytes,
                                        &mut fft,
                                    )
                                    .is_ok()
                                    {
                                        playing = true;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            source = None;
                            current_path = None;
                            last_bit_perfect = false;
                            norm_gain_db = 0.0;
                            norm_source = NormSource::Off;
                            norm_gain_target = 1.0;
                            norm_gain_cur = 1.0;
                            last_error = Some(e);
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::Play(seq) => {
                    applied_gen = applied_gen.max(seq);
                    if source.is_some() && !playing {
                        if stream.is_none() {
                            let (s_opt, chain, bp, err) =
                                open_stream_for(&source, &device_id, exclusive, dsd_mode);
                            last_chain = chain;
                            last_bit_perfect = bp;
                            last_error = err;
                            stream = s_opt;
                            device_lost = stream.is_none();
                            was_playing_before_loss = device_lost;
                            let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                            let (db, src_tag, target_lin) = resolve_norm(
                                norm_on,
                                norm_target_lufs,
                                true,
                                last_bit_perfect,
                                cur_rg_gain,
                                cur_rg_peak,
                                &mut cur_scanned_lufs,
                                &current_path,
                                is_cue,
                                no_save,
                            );
                            norm_gain_db = db;
                            norm_source = src_tag;
                            norm_gain_target = target_lin;
                            norm_gain_cur = target_lin;
                        }
                        let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);
                        if let (Some(s), Some(src_ref)) = (stream.as_mut(), source.as_mut()) {
                            fade_in_rem = 512;
                            s.arm_preamble();
                            if s.prefill_and_start(
                                src_ref,
                                &mut cur_end_secs,
                                seg_dur,
                                exclusive,
                                &mut preloaded,
                                &mut pending_gapless,
                                volume,
                                &mut norm_gain_cur,
                                norm_gain_target,
                                &mut fade_in_rem,
                                &mut out_f32,
                                &mut out_bytes,
                                &mut fft,
                            )
                            .is_ok()
                            {
                                playing = true;
                                device_lost = false;
                            } else {
                                stream = None;
                                device_lost = true;
                                was_playing_before_loss = true;
                                last_error = Some("Audio device disconnected · reconnecting…".into());
                            }
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::Pause(seq) => {
                    applied_gen = applied_gen.max(seq);
                    was_playing_before_loss = false;
                    if playing {
                        playing = false;
                        if let Some(ref s) = stream {
                            let _ = s.audio_client.stop_stream();
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::Stop(seq) => {
                    applied_gen = applied_gen.max(seq);
                    playing = false;
                    device_lost = false;
                    was_playing_before_loss = false;
                    preload_gen.fetch_add(1, Ordering::AcqRel);
                    preloaded = None;
                    pending_gapless = None;
                    if let Some(ref s) = stream {
                        let _ = s.audio_client.stop_stream();
                    }
                    stream = None;
                    if let Some(ref mut src) = source {
                        src.seek(cur_start_secs);
                    }
                    fft.clear();
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        false,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::Seek(seq, secs) => {
                    applied_gen = applied_gen.max(seq);
                    pending_gapless = None;
                    if let Some(ref mut src) = source {
                        src.seek(cur_start_secs + secs.max(0.0));
                        if let Some(ref mut s) = stream {
                            s.reset_resampler();
                            s.arm_preamble();
                            if !playing {
                                let _ = s.audio_client.reset_stream();
                                s.needs_prefill = true;
                                s.last_write_t = None;
                            }
                        }
                        fade_in_rem = 256;
                        fft.clear();
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::SetExclusive(seq, want) => {
                    applied_gen = applied_gen.max(seq);
                    if exclusive != want {
                        exclusive = want;
                        let was_playing = playing || was_playing_before_loss;
                        if let Some(ref s) = stream {
                            let _ = s.audio_client.stop_stream();
                        }
                        rewind_unplayed(&mut source, cur_start_secs, &stream);
                        stream = None;
                        pending_gapless = None;
                        fft.clear();
                        playing = false;
                        device_lost = false;
                        if source.is_some() {
                            let (s_opt, chain, bp, err) =
                                open_stream_for(&source, &device_id, exclusive, dsd_mode);
                            last_chain = chain;
                            last_bit_perfect = bp;
                            last_error = err;
                            stream = s_opt;
                            let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                            let (db, src_tag, target_lin) = resolve_norm(
                                norm_on,
                                norm_target_lufs,
                                true,
                                last_bit_perfect,
                                cur_rg_gain,
                                cur_rg_peak,
                                &mut cur_scanned_lufs,
                                &current_path,
                                is_cue,
                                no_save,
                            );
                            norm_gain_db = db;
                            norm_source = src_tag;
                            norm_gain_target = target_lin;
                            norm_gain_cur = target_lin;
                            if was_playing {
                                let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);
                                if let (Some(s), Some(src_ref)) =
                                    (stream.as_mut(), source.as_mut())
                                {
                                    fade_in_rem = 512;
                                    s.arm_preamble();
                                    if s.prefill_and_start(
                                        src_ref,
                                        &mut cur_end_secs,
                                        seg_dur,
                                        exclusive,
                                        &mut preloaded,
                                        &mut pending_gapless,
                                        volume,
                                        &mut norm_gain_cur,
                                        norm_gain_target,
                                        &mut fade_in_rem,
                                        &mut out_f32,
                                        &mut out_bytes,
                                        &mut fft,
                                    )
                                    .is_ok()
                                    {
                                        playing = true;
                                    }
                                }
                            }
                        } else {
                            last_bit_perfect = false;
                            last_chain = if exclusive {
                                "EXCL · DEFAULT".into()
                            } else {
                                "SHARED · DEFAULT".into()
                            };
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::SetDsdMode(seq, want_mode) => {
                    applied_gen = applied_gen.max(seq);
                    if dsd_mode != want_mode {
                        dsd_mode = want_mode;
                        let is_dsd_loaded = source.as_ref().map(|s| s.is_dsd()).unwrap_or(false);
                        if is_dsd_loaded {
                            let was_playing = playing || was_playing_before_loss;
                            rewind_unplayed(&mut source, cur_start_secs, &stream);
                            if let Some(s) = stream.take() {
                                let _ = s.audio_client.stop_stream();
                            }
                            pending_gapless = None;
                            fft.clear();
                            playing = false;
                            device_lost = false;
                            let (s_opt, chain, bp, err) =
                                open_stream_for(&source, &device_id, exclusive, dsd_mode);
                            last_chain = chain;
                            last_bit_perfect = bp;
                            last_error = err;
                            stream = s_opt;
                            let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                            let (db, src_tag, target_lin) = resolve_norm(
                                norm_on,
                                norm_target_lufs,
                                true,
                                last_bit_perfect,
                                cur_rg_gain,
                                cur_rg_peak,
                                &mut cur_scanned_lufs,
                                &current_path,
                                is_cue,
                                no_save,
                            );
                            norm_gain_db = db;
                            norm_source = src_tag;
                            norm_gain_target = target_lin;
                            norm_gain_cur = target_lin;
                            if was_playing {
                                let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);
                                if let (Some(s), Some(src_ref)) =
                                    (stream.as_mut(), source.as_mut())
                                {
                                    fade_in_rem = 512;
                                    s.arm_preamble();
                                    if s.prefill_and_start(
                                        src_ref,
                                        &mut cur_end_secs,
                                        seg_dur,
                                        exclusive,
                                        &mut preloaded,
                                        &mut pending_gapless,
                                        volume,
                                        &mut norm_gain_cur,
                                        norm_gain_target,
                                        &mut fade_in_rem,
                                        &mut out_f32,
                                        &mut out_bytes,
                                        &mut fft,
                                    )
                                    .is_ok()
                                    {
                                        playing = true;
                                    }
                                }
                            }
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
                Cmd::SelectDevice(seq, id) => {
                    applied_gen = applied_gen.max(seq);
                    device_id = id;
                    let was_playing = playing || was_playing_before_loss;
                    if let Some(ref s) = stream {
                        let _ = s.audio_client.stop_stream();
                    }
                    rewind_unplayed(&mut source, cur_start_secs, &stream);
                    stream = None;
                    pending_gapless = None;
                    fft.clear();
                    playing = false;
                    device_lost = false;
                    was_playing_before_loss = false;
                    if current_path.is_some() && source.is_some() {
                        let (s_opt, chain, bp, err) =
                            open_stream_for(&source, &device_id, exclusive, dsd_mode);
                        last_chain = chain;
                        last_bit_perfect = bp;
                        last_error = err;
                        stream = s_opt;
                        if stream.is_none() {
                            device_lost = true;
                            was_playing_before_loss = was_playing;
                        }
                        let is_cue = cur_start_secs > 0.0 || cur_end_secs.is_some();
                        let (db, src_tag, target_lin) = resolve_norm(
                            norm_on,
                            norm_target_lufs,
                            true,
                            last_bit_perfect,
                            cur_rg_gain,
                            cur_rg_peak,
                            &mut cur_scanned_lufs,
                            &current_path,
                            is_cue,
                            no_save,
                        );
                        norm_gain_db = db;
                        norm_source = src_tag;
                        norm_gain_target = target_lin;
                        norm_gain_cur = target_lin;
                        if was_playing {
                            let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);
                            if let (Some(s), Some(src_ref)) =
                                (stream.as_mut(), source.as_mut())
                            {
                                fade_in_rem = 512;
                                s.arm_preamble();
                                if s.prefill_and_start(
                                    src_ref,
                                    &mut cur_end_secs,
                                    seg_dur,
                                    exclusive,
                                    &mut preloaded,
                                    &mut pending_gapless,
                                    volume,
                                    &mut norm_gain_cur,
                                    norm_gain_target,
                                    &mut fade_in_rem,
                                    &mut out_f32,
                                    &mut out_bytes,
                                    &mut fft,
                                )
                                .is_ok()
                                {
                                    playing = true;
                                }
                            }
                        }
                    }
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        None,
                    );
                }
            }
            continue;
        }

        // Active playback tick (~6 ms cadence for locked ~166 Hz zero-phase FFT)
        if playing {
            let mut ended = false;
            let mut lost = false;
            let mut gapless_committed: Option<usize> = None;
            let seg_dur = current_dur_secs(&source, cur_start_secs, cur_end_secs);

            if let (Some(s), Some(src)) = (stream.as_mut(), source.as_mut()) {
                let wait_ms = 6_u64
                    .saturating_sub(last_fft_t.elapsed().as_millis() as u64)
                    .clamp(1, 6) as u32;
                let should_write = if let Some(ref ev) = s.event {
                    let signaled = ev.wait_for_event(wait_ms).is_ok();
                    should_write_after_wait(s.is_exclusive_events, signaled)
                } else {
                    thread::sleep(Duration::from_millis(wait_ms.min(4) as u64));
                    true
                };

                if should_write {
                    match s.audio_client.get_available_space_in_frames() {
                        Ok(avail) => {
                            let avail = avail as usize;
                            if avail > 0 {
                                match s.fill_and_write(
                                    src,
                                    &mut cur_end_secs,
                                    seg_dur,
                                    exclusive,
                                    &mut preloaded,
                                    &mut pending_gapless,
                                    avail,
                                    volume,
                                    &mut norm_gain_cur,
                                    norm_gain_target,
                                    &mut fade_in_rem,
                                    &mut out_f32,
                                    &mut out_bytes,
                                    &mut fft,
                                ) {
                                    Ok((eof, _, crossed)) => {
                                        s.last_write_t = Some(Instant::now());
                                        if crossed {
                                            if let Some(pg) = pending_gapless.take() {
                                                current_path = Some(pg.path.clone());
                                                cur_start_secs = pg.start_secs;
                                                cur_end_secs = pg.end_secs;
                                                cur_rg_gain = pg.rg_gain_db;
                                                cur_rg_peak = pg.rg_peak;
                                                cur_scanned_lufs = None;
                                                let is_cue = cur_start_secs > 0.0
                                                    || cur_end_secs.is_some();
                                                let (db, src_tag, target_lin) = resolve_norm(
                                                    norm_on,
                                                    norm_target_lufs,
                                                    true,
                                                    last_bit_perfect,
                                                    cur_rg_gain,
                                                    cur_rg_peak,
                                                    &mut cur_scanned_lufs,
                                                    &current_path,
                                                    is_cue,
                                                    no_save,
                                                );
                                                norm_gain_db = db;
                                                norm_source = src_tag;
                                                // Slews smoothly over 5 ms (no jump click!)
                                                norm_gain_target = target_lin;
                                                let need_lufs = !last_bit_perfect
                                                    && cur_rg_gain.is_none()
                                                    && (is_cue || cur_scanned_lufs.is_none());
                                                spawn_waveform_scan(
                                                    pg.path,
                                                    cur_start_secs,
                                                    cur_end_secs,
                                                    shared.clone(),
                                                    scan_gen.clone(),
                                                    tx.clone(),
                                                    no_save,
                                                    need_lufs,
                                                );
                                                gapless_committed = Some(pg.track_seq);
                                            }
                                        }
                                        if eof {
                                            ended = true;
                                        }
                                    }
                                    Err(_) => {
                                        lost = true;
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            lost = true;
                        }
                    }
                } else if s.is_exclusive_events {
                    // Exclusive event watchdog: detect stalled/unplugged DAC even while waiting
                    if s.last_write_t
                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500))
                    {
                        if s.audio_client.get_current_padding().is_err()
                            || s.last_write_t
                                .is_some_and(|t| t.elapsed() >= Duration::from_millis(2000))
                        {
                            lost = true;
                        }
                    }
                }

                if !lost && (last_fft_t.elapsed() >= Duration::from_millis(6) || gapless_committed.is_some()) {
                    let full = fft_active.load(Ordering::Relaxed);
                    let lag = s.fft_lag_samples(av_sync_offset_ms);
                    fft.compute(s.fft_rate, lag, full);
                    last_fft_t = Instant::now();
                    publish(
                        &shared,
                        applied_gen,
                        &source,
                        cur_start_secs,
                        cur_end_secs,
                        &stream,
                        &pending_gapless,
                        playing,
                        device_lost,
                        &last_chain,
                        last_bit_perfect,
                        norm_gain_db,
                        norm_source,
                        &last_error,
                        &fft,
                        false,
                        gapless_committed,
                    );
                }
            }

            if lost {
                rewind_unplayed(&mut source, cur_start_secs, &stream);
                if let Some(s) = stream.take() {
                    let _ = s.audio_client.stop_stream();
                }
                playing = false;
                device_lost = true;
                was_playing_before_loss = true;
                pending_gapless = None;
                fft.clear();
                last_error = Some("Audio device disconnected · waiting for reconnect…".into());
                last_chain = "DEVICE DISCONNECTED".into();
                if let Ok(mut d) = devices.lock() {
                    *d = enumerate_devices();
                }
                publish(
                    &shared,
                    applied_gen,
                    &source,
                    cur_start_secs,
                    cur_end_secs,
                    &stream,
                    &pending_gapless,
                    false,
                    true,
                    &last_chain,
                    false,
                    norm_gain_db,
                    norm_source,
                    &last_error,
                    &fft,
                    false,
                    None,
                );
            } else if ended {
                playing = false;
                if let Some(ref s) = stream {
                    let _ = s.audio_client.stop_stream();
                }
                stream = None;
                pending_gapless = None;
                fft.clear();
                publish(
                    &shared,
                    applied_gen,
                    &source,
                    cur_start_secs,
                    cur_end_secs,
                    &stream,
                    &pending_gapless,
                    false,
                    device_lost,
                    &last_chain,
                    last_bit_perfect,
                    norm_gain_db,
                    norm_source,
                    &last_error,
                    &fft,
                    true,
                    None,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_dsd_waveformat_extensible_builds_valid_descriptors() {
        let wf32 = build_native_dsd_waveformat(88_200, 32, 2, 0x3, GUID_DSD_U32_LE).unwrap();
        assert_eq!(wf32.get_samplespersec(), 88_200);
        assert_eq!(wf32.get_nchannels(), 2);
        assert_eq!(wf32.get_bitspersample(), 32);
        assert_eq!(wf32.get_validbitspersample(), 32);
        assert_eq!(wf32.get_blockalign(), 8);
        assert_eq!(wf32.get_dwchannelmask(), 0x3);

        let wf16 = build_native_dsd_waveformat(176_400, 16, 2, 0x3, GUID_DSD_U16_LE).unwrap();
        assert_eq!(wf16.get_samplespersec(), 176_400);
        assert_eq!(wf16.get_bitspersample(), 16);
        assert_eq!(wf16.get_blockalign(), 4);
    }

    #[test]
    fn exclusive_events_never_writes_on_timeout() {
        // Exclusive Event-Driven MUST wait for hardware signal (never write on 6 ms FFT timeout)
        assert!(!should_write_after_wait(true, false));
        assert!(should_write_after_wait(true, true));
        // Shared / Polling modes compute `GetBufferSize() - GetCurrentPadding()`, so polling is safe
        assert!(should_write_after_wait(false, false));
        assert!(should_write_after_wait(false, true));
    }

    #[test]
    fn pack_pcm_24_in_32_zeroes_lsb_and_preserves_msb() {
        let samples = [0.0_f32, 1.0_f32, -1.0_f32, 0.5_f32];
        let mut out = [0xAA_u8; 16];
        pack_pcm_samples(&samples, &mut out, 32, 24, false);
        for i in 0..4 {
            // Least-significant padding byte MUST be strictly 0x00 per WAVEFORMATEXTENSIBLE 24/32
            assert_eq!(out[i * 4], 0x00, "LSB padding byte non-zero at sample {i}");
        }
        assert_eq!(i32::from_le_bytes(out[0..4].try_into().unwrap()), 0);
        assert_eq!(
            i32::from_le_bytes(out[4..8].try_into().unwrap()),
            8_388_607_i32 << 8
        );
        assert_eq!(
            i32::from_le_bytes(out[8..12].try_into().unwrap()),
            (-8_388_607_i32) << 8
        );
    }

    #[test]
    fn pack_pcm_32_int_and_24_packed_and_16_int_are_clamped() {
        let mut out32 = [0u8; 8];
        pack_pcm_samples(&[1.5_f32, -1.5_f32], &mut out32, 32, 32, false);
        assert_eq!(i32::from_le_bytes(out32[0..4].try_into().unwrap()), i32::MAX);
        assert_eq!(i32::from_le_bytes(out32[4..8].try_into().unwrap()), i32::MIN);

        let mut out24 = [0u8; 6];
        pack_pcm_samples(&[1.0_f32, -1.0_f32], &mut out24, 24, 24, false);
        assert_eq!(&out24[0..3], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&out24[3..6], &[0x01, 0x00, 0x80]);

        let mut out16 = [0u8; 4];
        pack_pcm_samples(&[1.0_f32, -1.0_f32], &mut out16, 16, 16, false);
        assert_eq!(i16::from_le_bytes(out16[0..2].try_into().unwrap()), 32_767);
        assert_eq!(i16::from_le_bytes(out16[2..4].try_into().unwrap()), -32_767);
    }

    #[test]
    fn exclusive_rate_candidates_always_prefer_source_rate_first() {
        let r44 = exclusive_rate_candidates(44_100);
        assert_eq!(r44[0], 44_100);
        assert_eq!(r44.iter().filter(|&&r| r == 44_100).count(), 1);

        let r96 = exclusive_rate_candidates(96_000);
        assert_eq!(r96[0], 96_000);
        assert_eq!(r96.iter().filter(|&&r| r == 96_000).count(), 1);
    }

    #[test]
    #[ignore = "live WASAPI hardware wall-clock playback rate test"]
    fn live_wasapi_exclusive_and_shared_playback_rate_is_1x() {
        use std::fs::File;
        use std::io::Write;

        fn write_silent_wav(path: &std::path::Path, sample_rate: u32, secs: u32) {
            let channels: u16 = 2;
            let bits: u16 = 16;
            let block_align = channels * (bits / 8);
            let byte_rate = sample_rate * block_align as u32;
            let num_frames = sample_rate * secs;
            let data_bytes = num_frames * block_align as u32;
            let riff_size = 36 + data_bytes;

            let mut f = File::create(path).expect("create temp wav");
            f.write_all(b"RIFF").unwrap();
            f.write_all(&riff_size.to_le_bytes()).unwrap();
            f.write_all(b"WAVE").unwrap();
            f.write_all(b"fmt ").unwrap();
            f.write_all(&16_u32.to_le_bytes()).unwrap();
            f.write_all(&1_u16.to_le_bytes()).unwrap(); // PCM
            f.write_all(&channels.to_le_bytes()).unwrap();
            f.write_all(&sample_rate.to_le_bytes()).unwrap();
            f.write_all(&byte_rate.to_le_bytes()).unwrap();
            f.write_all(&block_align.to_le_bytes()).unwrap();
            f.write_all(&bits.to_le_bytes()).unwrap();
            f.write_all(b"data").unwrap();
            f.write_all(&data_bytes.to_le_bytes()).unwrap();
            let zeros = vec![0u8; 65536];
            let mut rem = data_bytes as usize;
            while rem > 0 {
                let n = rem.min(zeros.len());
                f.write_all(&zeros[..n]).unwrap();
                rem -= n;
            }
        }

        fn wait_gen(eng: &AudioEngine, timeout_ms: u64) -> AudioSnapshot {
            let want = eng.pending_gen();
            let t0 = Instant::now();
            loop {
                let s = eng.snapshot();
                if s.applied_gen >= want || t0.elapsed() >= Duration::from_millis(timeout_ms) {
                    return s;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        let tmp = std::env::temp_dir();
        let wav44 = tmp.join("linverno_rate_test_44100.wav");
        let wav48 = tmp.join("linverno_rate_test_48000.wav");
        write_silent_wav(&wav44, 44_100, 12);
        write_silent_wav(&wav48, 48_000, 12);

        // Enumerate all active WASAPI Render devices and find one that accepts Exclusive mode
        let _ = initialize_mta();
        let mut exclusive_dev_id: Option<String> = None;
        if let Ok(en) = DeviceEnumerator::new() {
            if let Ok(col) = en.get_device_collection(Direction::Render) {
                for item in &col {
                    if let Ok(dev) = item {
                        let id = dev.get_id().unwrap_or_default();
                        let name = dev.get_friendlyname().unwrap_or_default();
                        let mix = dev
                            .get_iaudioclient()
                            .ok()
                            .and_then(|c| c.get_mixformat().ok())
                            .map(|m| m.to_string())
                            .unwrap_or_else(|| "none".into());
                        let excl_probe = ActiveStream::try_open_exclusive(&dev, &name, 48_000, 2, false);
                        match excl_probe {
                            Ok(s) => {
                                eprintln!(
                                    "[WASAPI DEV] id={id} name='{name}' mix='{mix}' -> EXCL OK: '{}' (events={}, buf_frames={}, rate={}Hz, {}/{}b, float={})",
                                    s.chain_label, s.is_exclusive_events, s.buffer_frames, s.out_rate, s.out_valid_bits, s.out_bits, s.out_float
                                );
                                if exclusive_dev_id.is_none() {
                                    exclusive_dev_id = Some(id);
                                }
                                drop(s);
                            }
                            Err(e) => {
                                eprintln!(
                                    "[WASAPI DEV] id={id} name='{name}' mix='{mix}' -> EXCL ERR: {e}"
                                );
                            }
                        }
                    }
                }
            }
        }

        let eng = AudioEngine::new(
            0.0,
            true,
            DsdMode::Dop,
            exclusive_dev_id.clone(),
            false,
            -18.0,
            0,
            true,
        );

        for (label, wav_path) in [("44.1kHz", &wav44), ("48kHz", &wav48)] {
            eng.load_file(wav_path.clone(), true, None, None, false, 0.0, None, 0.0);
            let s0 = wait_gen(&eng, 3000);
            assert!(
                s0.is_playing && !s0.device_lost,
                "{label} failed to start: chain={} err={:?}",
                s0.chain_label,
                s0.error
            );
            // Settle for 200 ms, then measure 1.5 s wall clock
            thread::sleep(Duration::from_millis(200));
            let snap_a = eng.snapshot();
            let t_a = Instant::now();
            thread::sleep(Duration::from_millis(1500));
            let snap_b = eng.snapshot();
            let dt = t_a.elapsed().as_secs_f64();
            let dpos = (snap_b.position_secs - snap_a.position_secs) as f64;
            let ratio = dpos / dt;
            eprintln!(
                "[LIVE {label} EXCL] chain='{}' dt={dt:.3}s dpos={dpos:.3}s ratio={ratio:.4}x err={:?}",
                snap_b.chain_label, snap_b.error
            );
            assert!(!snap_b.device_lost, "{label} lost device during playback");
            assert!(
                (0.92..=1.08).contains(&ratio),
                "{label} Exclusive playback rate out of bounds: {ratio:.4}x (chain={})",
                snap_b.chain_label
            );
        }

        // Test Pause -> Play in Exclusive mode (regression check for AUDCLNT_E_BUFFER_TOO_LARGE)
        eng.pause();
        let sp = wait_gen(&eng, 2000);
        assert!(!sp.is_playing);
        thread::sleep(Duration::from_millis(250));
        eng.play();
        let sr = wait_gen(&eng, 2000);
        assert!(
            sr.is_playing && !sr.device_lost,
            "Resume after Pause failed: err={:?}",
            sr.error
        );
        let t_r = Instant::now();
        let pos_r0 = sr.position_secs;
        thread::sleep(Duration::from_millis(800));
        let sr2 = eng.snapshot();
        let ratio_r = (sr2.position_secs - pos_r0) as f64 / t_r.elapsed().as_secs_f64();
        eprintln!(
            "[LIVE PAUSE->PLAY EXCL] chain='{}' ratio={ratio_r:.4}x err={:?}",
            sr2.chain_label, sr2.error
        );
        assert!(sr2.is_playing && !sr2.device_lost);
        assert!((0.88..=1.12).contains(&ratio_r), "Resume rate={ratio_r:.4}x");

        // Test Pause -> Seek(5.0) -> Play in Exclusive mode
        eng.pause();
        let _ = wait_gen(&eng, 2000);
        eng.seek(5.0);
        let _ = wait_gen(&eng, 2000);
        eng.play();
        let ss0 = wait_gen(&eng, 2000);
        assert!(ss0.is_playing && !ss0.device_lost);
        thread::sleep(Duration::from_millis(600));
        let ss1 = eng.snapshot();
        eprintln!(
            "[LIVE SEEK->PLAY EXCL] pos={:.3}s err={:?}",
            ss1.position_secs, ss1.error
        );
        assert!(
            (5.3..=6.0).contains(&ss1.position_secs),
            "Seek+Play position unexpected: {:.3}s",
            ss1.position_secs
        );

        // Test live Exclusive -> Shared -> Exclusive toggle
        eng.set_exclusive(false);
        let sh0 = wait_gen(&eng, 3000);
        assert!(sh0.is_playing && sh0.chain_label.starts_with("SHARED"));
        thread::sleep(Duration::from_millis(150));
        let sh_a = eng.snapshot();
        let t_sh = Instant::now();
        thread::sleep(Duration::from_millis(1000));
        let sh_b = eng.snapshot();
        let ratio_sh = (sh_b.position_secs - sh_a.position_secs) as f64 / t_sh.elapsed().as_secs_f64();
        eprintln!(
            "[LIVE SHARED] chain='{}' ratio={ratio_sh:.4}x",
            sh_b.chain_label
        );
        assert!((0.90..=1.10).contains(&ratio_sh), "Shared rate={ratio_sh:.4}x");

        eng.set_exclusive(true);
        let ex0 = wait_gen(&eng, 3000);
        assert!(ex0.is_playing && !ex0.device_lost);
        thread::sleep(Duration::from_millis(150));
        let ex_a = eng.snapshot();
        let t_ex = Instant::now();
        thread::sleep(Duration::from_millis(1000));
        let ex_b = eng.snapshot();
        let ratio_ex = (ex_b.position_secs - ex_a.position_secs) as f64 / t_ex.elapsed().as_secs_f64();
        eprintln!(
            "[LIVE BACK TO EXCL] chain='{}' ratio={ratio_ex:.4}x",
            ex_b.chain_label
        );
        assert!((0.90..=1.10).contains(&ratio_ex), "Back-to-Excl rate={ratio_ex:.4}x");

        eng.stop();
        let _ = wait_gen(&eng, 2000);
        drop(eng);
        let _ = std::fs::remove_file(&wav44);
        let _ = std::fs::remove_file(&wav48);
    }
}
