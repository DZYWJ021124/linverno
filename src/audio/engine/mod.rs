mod open;
mod scan;
mod stream;
mod wasapi_io;
mod worker;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use crate::audio::decoder::AudioSource;
use crate::audio::dsd::DsdMode;
use crate::audio::loudness::NormSource;
use crate::spectrum::BAND_N;
use crate::waveform::WaveformData;

use worker::audio_thread_main;

/// Lookahead decode buffer duration (115 ms) so the zero-phase symmetric 8192/16384 FFT window
/// has its entire future half-window available while playback starts instantaneously.
pub(super) const LOOKAHEAD_SECS: f64 = 0.115;
/// Small visual presentation lead (12 ms) to cancel ~4 ms FFT hop + ~8 ms D3D11 display frame lag.
pub(super) const VISUAL_LEAD_SECS: f64 = 0.012;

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
    pub rms_l: f32,
    pub rms_r: f32,
    pub clipped: bool,
    pub source_clip_events: u64,
    pub output_clip_events: u64,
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
            rms_l: 0.0,
            rms_r: 0.0,
            clipped: false,
            source_clip_events: 0,
            output_clip_events: 0,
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

pub(super) enum Cmd {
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
    DefaultDeviceChanged(Option<String>),
    Shutdown,
}

pub(super) struct PreloadedTrack {
    pub(super) track_seq: usize,
    pub(super) path: PathBuf,
    pub(super) source: AudioSource,
    pub(super) rg_gain_db: Option<f32>,
    pub(super) rg_peak: Option<f32>,
    pub(super) start_secs: f64,
    pub(super) end_secs: Option<f64>,
}

pub(super) struct PendingGapless {
    /// Frames remaining in `pcm_lookahead` belonging to the previous track before Track B starts.
    pub(super) boundary_frames: usize,
    pub(super) prev_dur_secs: f64,
    pub(super) track_seq: usize,
    pub(super) path: PathBuf,
    pub(super) rg_gain_db: Option<f32>,
    pub(super) rg_peak: Option<f32>,
    pub(super) start_secs: f64,
    pub(super) end_secs: Option<f64>,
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
    playing_flag: Arc<AtomicBool>,
    event_gen: Arc<AtomicU64>,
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
        let playing_flag = Arc::new(AtomicBool::new(false));
        let event_gen = Arc::new(AtomicU64::new(0));

        let tx_bg = tx.clone();
        let shared_bg = shared.clone();
        let devices_bg = devices.clone();
        let fft_bg = fft_active.clone();
        let scan_gen_bg = wave_scan_gen.clone();
        let playing_bg = playing_flag.clone();
        let event_gen_bg = event_gen.clone();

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
                    playing_bg,
                    event_gen_bg,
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
            playing_flag,
            event_gen,
            cmd_gen: AtomicU64::new(0),
        }
    }

    pub fn playing_flag(&self) -> Arc<AtomicBool> {
        self.playing_flag.clone()
    }

    pub fn event_gen(&self) -> Arc<AtomicU64> {
        self.event_gen.clone()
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use wasapi::{DeviceEnumerator, Direction, initialize_mta};

    use super::stream::ActiveStream;
    use super::wasapi_io::{
        DitherRng, GUID_DSD_U16_LE, GUID_DSD_U32_LE, build_native_dsd_waveformat,
        downmix_to_stereo, exclusive_rate_candidates, pack_pcm_samples, should_write_after_wait,
    };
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
        pack_pcm_samples(&samples, &mut out, 32, 24, false, None);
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
        pack_pcm_samples(&[1.5_f32, -1.5_f32], &mut out32, 32, 32, false, None);
        assert_eq!(i32::from_le_bytes(out32[0..4].try_into().unwrap()), i32::MAX);
        assert_eq!(i32::from_le_bytes(out32[4..8].try_into().unwrap()), i32::MIN);

        let mut out24 = [0u8; 6];
        pack_pcm_samples(&[1.0_f32, -1.0_f32], &mut out24, 24, 24, false, None);
        assert_eq!(&out24[0..3], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&out24[3..6], &[0x01, 0x00, 0x80]);

        let mut out16 = [0u8; 4];
        pack_pcm_samples(&[1.0_f32, -1.0_f32], &mut out16, 16, 16, false, None);
        assert_eq!(i16::from_le_bytes(out16[0..2].try_into().unwrap()), 32_767);
        assert_eq!(i16::from_le_bytes(out16[2..4].try_into().unwrap()), -32_767);
    }

    #[test]
    fn tpdf_dither_is_zero_mean_bounded_and_never_overflows_rails() {
        let mut rng = DitherRng::new();
        let n = 4096_usize;
        let zeros = vec![0.0_f32; n];
        let mut out16 = vec![0u8; n * 2];
        pack_pcm_samples(&zeros, &mut out16, 16, 16, false, Some(&mut rng));
        let mut sum = 0_i64;
        let mut max_abs = 0_i16;
        for i in 0..n {
            let v = i16::from_le_bytes([out16[i * 2], out16[i * 2 + 1]]);
            sum += v as i64;
            max_abs = max_abs.max(v.abs());
        }
        let mean = sum as f64 / n as f64;
        assert!(max_abs <= 1, "TPDF on 0.0 must stay within ±1 LSB, got {max_abs}");
        assert!(mean.abs() < 0.05, "TPDF mean should be ~0, got {mean:.4}");

        // Full-scale rails with dither must clamp cleanly without wraparound
        let mut rails = [0u8; 4];
        pack_pcm_samples(&[1.0_f32, -1.0_f32], &mut rails, 16, 16, false, Some(&mut rng));
        let hi = i16::from_le_bytes([rails[0], rails[1]]);
        let lo = i16::from_le_bytes([rails[2], rails[3]]);
        assert!(hi >= 32_766 && lo <= -32_766, "dithered rails unexpected: {hi}, {lo}");
    }

    #[test]
    fn itu_bs775_downmix_preserves_center_vocals_and_never_clips() {
        // 5.1 center-only signal (FC = 1.0): must fold equally into L and R (not silently dropped!)
        let src_51_center = [0.0_f32, 0.0, 1.0, 0.5, 0.0, 0.0];
        let mut dst = [0.0_f32; 2];
        downmix_to_stereo(&src_51_center, 6, &mut dst, 1);
        assert!(dst[0] > 0.25 && (dst[0] - dst[1]).abs() < 1e-6);

        // Full-scale correlated 5.1 (all channels 1.0): normalized so output stays <= 1.0
        let src_51_full = [1.0_f32; 6];
        downmix_to_stereo(&src_51_full, 6, &mut dst, 1);
        assert!(dst[0] <= 1.0001 && dst[1] <= 1.0001 && dst[0] > 0.99);

        // Full-scale 7.1 (all channels 1.0): normalized so output stays <= 1.0
        let src_71_full = [1.0_f32; 8];
        downmix_to_stereo(&src_71_full, 8, &mut dst, 1);
        assert!(dst[0] <= 1.0001 && dst[1] <= 1.0001 && dst[0] > 0.99);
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
                        let excl_probe =
                            ActiveStream::try_open_exclusive(&dev, &id, &name, 48_000, 2, false);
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
        let ratio_sh =
            (sh_b.position_secs - sh_a.position_secs) as f64 / t_sh.elapsed().as_secs_f64();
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
        let ratio_ex =
            (ex_b.position_secs - ex_a.position_secs) as f64 / t_ex.elapsed().as_secs_f64();
        eprintln!(
            "[LIVE BACK TO EXCL] chain='{}' ratio={ratio_ex:.4}x",
            ex_b.chain_label
        );
        assert!(
            (0.90..=1.10).contains(&ratio_ex),
            "Back-to-Excl rate={ratio_ex:.4}x"
        );

        eng.stop();
        let _ = wait_gen(&eng, 2000);
        drop(eng);
        let _ = std::fs::remove_file(&wav44);
        let _ = std::fs::remove_file(&wav48);
    }
}
