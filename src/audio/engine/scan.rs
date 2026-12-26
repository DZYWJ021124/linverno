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
    if cancel_gen.load(Ordering::Acquire) != my_gen {
        return None;
    }
    let cache_key_str = loudness::cache_key_for(path, start_secs, end_secs);
    let need_wave = !no_save && crate::waveform::cache_get(path, &cache_key_str).is_none();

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

    let mut peak = if need_wave {
        vec![0.0_f32; WAVE_BINS]
    } else {
        Vec::new()
    };
    let mut rms = if need_wave {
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
        if need_wave {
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
    if !no_save && lufs > -69.5 {
        loudness::cache_put_key(path, &cache_key_str, lufs, peak_db);
    }

    if need_wave {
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
        let final_wave = WaveformData {
            peak,
            rms,
            valid_bins: WAVE_BINS,
        };
        crate::waveform::cache_put(path, &cache_key_str, &final_wave);
    }

    Some((lufs, peak_db))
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
    let my_gen = scan_gen.fetch_add(1, Ordering::Relaxed) + 1;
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
                if !no_save && lufs > -69.5 {
                    loudness::cache_put_key(&path, &cache_key_str, lufs, peak_db);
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
            if !no_save && lufs > -69.5 {
                loudness::cache_put_key(&path, &cache_key_str, lufs, peak_db);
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
