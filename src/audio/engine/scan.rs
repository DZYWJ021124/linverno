use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio::decoder::AudioSource;
use crate::audio::loudness::{self, LoudnessMeter};
use crate::waveform::{WAVE_BINS, WaveformData};

use super::{AudioSnapshot, Cmd};

pub(super) fn loudness_cache_key(path: &Path, start_secs: f64, end_secs: Option<f64>) -> PathBuf {
    PathBuf::from(loudness::cache_key_for(path, start_secs, end_secs))
}

struct ScanResult {
    lufs: f64,
    peak_db: f64,
    waveform: Option<WaveformData>,
}

/// Unified streaming audio segment scanner for EBU R128 integrated loudness and optional 2000-bin
/// waveform envelope extraction (used by preload pre-scan, cached-waveform LUFS-only scan, and
/// full progressive waveform+LUFS scan). Returns `None` if opening fails or `cancel_gen` advances.
#[allow(clippy::too_many_arguments)]
fn scan_audio_segment(
    path: &Path,
    start_secs: f64,
    end_secs: Option<f64>,
    cancel_gen: &AtomicU64,
    my_gen: u64,
    collect_wave: bool,
    mut on_wave_progress: Option<&mut dyn FnMut(&[f32], &[f32], usize)>,
) -> Option<ScanResult> {
    if cancel_gen.load(Ordering::Acquire) != my_gen {
        return None;
    }
    let mut src = AudioSource::open(path).ok()?;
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

    let mut peak = if collect_wave {
        vec![0.0_f32; WAVE_BINS]
    } else {
        Vec::new()
    };
    let mut rms = if collect_wave {
        vec![0.0_f32; WAVE_BINS]
    } else {
        Vec::new()
    };
    let mut buf = vec![0.0_f32; 4096 * ch];
    let mut lufs_meter = LoudnessMeter::new(sr_u32, ch);

    let mut frame_cursor = 0_u64;
    let mut bin_sq = 0.0_f64;
    let mut bin_cnt = 0_u64;
    let mut bin_pk = 0.0_f32;
    let mut cur_bin = 0_usize;
    let mut last_pub = Instant::now();

    loop {
        if cancel_gen.load(Ordering::Acquire) != my_gen {
            return None;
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

        if collect_wave {
            let inv_ch = 1.0 / ch as f32;
            for f in 0..got {
                let mut mono = 0.0_f32;
                for c in 0..ch {
                    mono += buf[f * ch + c];
                }
                mono *= inv_ch;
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
            if let Some(cb) = on_wave_progress.as_deref_mut() {
                if last_pub.elapsed() >= Duration::from_millis(90) {
                    cb(&peak, &rms, cur_bin);
                    last_pub = Instant::now();
                }
            }
        } else {
            frame_cursor += got as u64;
        }
    }

    if cancel_gen.load(Ordering::Acquire) != my_gen {
        return None;
    }

    lufs_meter.finish();
    let lufs = lufs_meter.integrated_lufs();
    let peak_db = lufs_meter.peak_db();

    let waveform = if collect_wave {
        if cur_bin < WAVE_BINS && bin_cnt > 0 {
            peak[cur_bin] = bin_pk.clamp(0.0, 1.0);
            rms[cur_bin] = (bin_sq / bin_cnt as f64).sqrt().clamp(0.0, 1.0) as f32;
        }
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
        Some(WaveformData {
            peak,
            rms,
            valid_bins: WAVE_BINS,
        })
    } else {
        None
    };

    Some(ScanResult {
        lufs,
        peak_db,
        waveform,
    })
}

/// Synchronously pre-scans an upcoming track's EBU R128 loudness (and waveform if not yet cached)
/// on the background preload thread before gapless handoff, aborting immediately if `cancel_gen`
/// advances. Persists both `loudness.json` and `waveforms.bin` when `!no_save`.
pub(super) fn preload_scan_loudness(
    path: &Path,
    start_secs: f64,
    end_secs: Option<f64>,
    cancel_gen: &AtomicU64,
    my_gen: u64,
    no_save: bool,
) -> Option<(f64, f64)> {
    let cache_key_str = loudness::cache_key_for(path, start_secs, end_secs);
    let need_wave = !no_save && crate::waveform::cache_get(path, &cache_key_str).is_none();
    let res = scan_audio_segment(
        path,
        start_secs,
        end_secs,
        cancel_gen,
        my_gen,
        need_wave,
        None,
    )?;

    if !no_save && res.lufs > -69.5 {
        loudness::cache_put_key(path, &cache_key_str, res.lufs, res.peak_db);
    }
    if let Some(final_wave) = res.waveform {
        if !no_save {
            crate::waveform::cache_put(path, &cache_key_str, &final_wave);
        }
    }
    Some((res.lufs, res.peak_db))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_waveform_scan(
    path: PathBuf,
    start_secs: f64,
    end_secs: Option<f64>,
    shared: Arc<Mutex<AudioSnapshot>>,
    scan_gen: Arc<AtomicU64>,
    tx: mpsc::Sender<Cmd>,
    no_save: bool,
    need_loudness_scan: bool,
) {
    let my_gen = scan_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let cache_key = loudness_cache_key(&path, start_secs, end_secs);
    let cache_key_str = cache_key.to_string_lossy().to_string();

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
                let Some(res) = scan_audio_segment(
                    &path,
                    start_secs,
                    end_secs,
                    &scan_gen,
                    my_gen,
                    false,
                    None,
                ) else {
                    return;
                };
                if !no_save && res.lufs > -69.5 {
                    loudness::cache_put_key(&path, &cache_key_str, res.lufs, res.peak_db);
                }
                let _ = tx.send(Cmd::LoudnessReady {
                    cache_key,
                    lufs: res.lufs,
                    peak_db: res.peak_db,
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
            let mut publish_progress = |pk: &[f32], rm: &[f32], cur_bin: usize| {
                if let Ok(mut g) = shared.lock() {
                    g.waveform = Arc::new(WaveformData {
                        peak: pk.to_vec(),
                        rms: rm.to_vec(),
                        valid_bins: cur_bin,
                    });
                    g.waveform_version = g.waveform_version.wrapping_add(1);
                }
            };

            let Some(res) = scan_audio_segment(
                &path,
                start_secs,
                end_secs,
                &scan_gen,
                my_gen,
                true,
                Some(&mut publish_progress),
            ) else {
                if scan_gen.load(Ordering::Acquire) == my_gen {
                    if let Ok(mut g) = shared.lock() {
                        g.wave_scanning = false;
                    }
                }
                return;
            };

            if !no_save && res.lufs > -69.5 {
                loudness::cache_put_key(&path, &cache_key_str, res.lufs, res.peak_db);
            }
            let _ = tx.send(Cmd::LoudnessReady {
                cache_key,
                lufs: res.lufs,
                peak_db: res.peak_db,
            });

            if scan_gen.load(Ordering::Acquire) == my_gen {
                if let Some(final_wave) = res.waveform {
                    if !no_save {
                        crate::waveform::cache_put(&path, &cache_key_str, &final_wave);
                    }
                    if let Ok(mut g) = shared.lock() {
                        g.waveform = Arc::new(final_wave);
                        g.waveform_version = g.waveform_version.wrapping_add(1);
                        g.wave_scanning = false;
                    }
                }
            }
        })
        .ok();
}
