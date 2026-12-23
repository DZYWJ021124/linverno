use wasapi::{Device, DeviceEnumerator, Direction, WaveFormat};

use super::AudioDeviceInfo;

/// HRESULT `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED` (`0x88890019`).
const AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_HR: i32 = 0x8889_0019_u32 as i32;

#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(task_name: *const u16, task_index: *mut u32) -> isize;
    fn AvRevertMmThreadCharacteristics(avrt_handle: isize) -> i32;
}

/// RAII guard registering the audio playback thread with Windows MMCSS ("Pro Audio")
/// so WASAPI Exclusive/Shared callbacks maintain deterministic low-jitter scheduling.
pub(super) struct MmcssGuard(isize);

impl MmcssGuard {
    pub(super) fn enter_pro_audio() -> Self {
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

pub(super) fn is_buffer_not_aligned(err: &wasapi::WasapiError) -> bool {
    matches!(err, wasapi::WasapiError::Windows(e) if e.code().0 == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_HR)
}

/// Fast zero-allocation TPDF (Triangular Probability Density Function) ±1 LSB dither PRNG.
/// Uses SplitMix/xorshift64* to generate two independent uniform `[-0.5, +0.5)` variates whose
/// sum lies strictly in `[-1.0, +1.0)` with zero DC bias, eliminating quantization harmonic
/// distortion when integer PCM output has active DSP gain/normalization/resampling.
pub(super) struct DitherRng {
    state: u64,
}

impl DitherRng {
    pub(super) fn new() -> Self {
        Self {
            state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    #[inline]
    fn next_u32(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }

    /// Returns a zero-mean TPDF variate strictly in `[-1.0, +1.0)` (unit = 1 LSB).
    #[inline]
    pub(super) fn next_tpdf(&mut self) -> f64 {
        const INV_U32: f64 = 1.0 / 4_294_967_296.0;
        let u1 = (self.next_u32() as f64) * INV_U32 - 0.5;
        let u2 = (self.next_u32() as f64) * INV_U32 - 0.5;
        u1 + u2
    }
}

/// ITU-R BS.775 standard multi-channel to stereo fold-down (`src_ch > 2 -> 2 ch`) with
/// headroom-preserving normalization so full-scale correlated center/surround content never clips.
///
/// Channel layouts follow standard WAVE / FLAC / SMPTE ordering:
/// - 3 ch: `FL, FR, FC`
/// - 4 ch: `FL, FR, RL, RR`
/// - 5 ch: `FL, FR, FC, RL, RR`
/// - 6 ch (5.1): `FL, FR, FC, LFE, RL, RR` (LFE omitted per ITU-R BS.775 stereo fold-down spec)
/// - 7/8 ch (7.1): `FL, FR, FC, LFE, BL, BR, SL, SR`
pub(super) fn downmix_to_stereo(src: &[f32], src_ch: usize, dst: &mut [f32], frames: usize) {
    const SQRT_HALF: f32 = std::f32::consts::FRAC_1_SQRT_2; // 0.70710678 (-3 dB)
    match src_ch {
        0 => {
            dst[..frames * 2].fill(0.0);
        }
        1 => {
            for f in 0..frames {
                let s = src[f];
                dst[f * 2] = s;
                dst[f * 2 + 1] = s;
            }
        }
        2 => {
            dst[..frames * 2].copy_from_slice(&src[..frames * 2]);
        }
        3 => {
            const NORM: f32 = 1.0 / (1.0 + SQRT_HALF);
            for f in 0..frames {
                let b = f * 3;
                let c = src[b + 2] * SQRT_HALF;
                dst[f * 2] = (src[b] + c) * NORM;
                dst[f * 2 + 1] = (src[b + 1] + c) * NORM;
            }
        }
        4 => {
            const NORM: f32 = 1.0 / (1.0 + SQRT_HALF);
            for f in 0..frames {
                let b = f * 4;
                dst[f * 2] = (src[b] + src[b + 2] * SQRT_HALF) * NORM;
                dst[f * 2 + 1] = (src[b + 1] + src[b + 3] * SQRT_HALF) * NORM;
            }
        }
        5 => {
            const NORM: f32 = 1.0 / (1.0 + SQRT_HALF + SQRT_HALF);
            for f in 0..frames {
                let b = f * 5;
                let c = src[b + 2] * SQRT_HALF;
                dst[f * 2] = (src[b] + c + src[b + 3] * SQRT_HALF) * NORM;
                dst[f * 2 + 1] = (src[b + 1] + c + src[b + 4] * SQRT_HALF) * NORM;
            }
        }
        6 => {
            // 5.1: FL=0, FR=1, FC=2, LFE=3 (omitted), RL=4, RR=5
            const NORM: f32 = 1.0 / (1.0 + SQRT_HALF + SQRT_HALF);
            for f in 0..frames {
                let b = f * 6;
                let c = src[b + 2] * SQRT_HALF;
                dst[f * 2] = (src[b] + c + src[b + 4] * SQRT_HALF) * NORM;
                dst[f * 2 + 1] = (src[b + 1] + c + src[b + 5] * SQRT_HALF) * NORM;
            }
        }
        _ => {
            // 7.1+ (FL=0, FR=1, FC=2, LFE=3, BL=4, BR=5, SL=6, SR=7)
            const NORM: f32 = 1.0 / (1.0 + SQRT_HALF + 0.5 + 0.5);
            for f in 0..frames {
                let b = f * src_ch;
                let c = src[b + 2] * SQRT_HALF;
                let bl = src[b + 4] * 0.5;
                let br = src[b + 5] * 0.5;
                let sl = if src_ch > 6 { src[b + 6] * 0.5 } else { 0.0 };
                let sr = if src_ch > 7 { src[b + 7] * 0.5 } else { 0.0 };
                dst[f * 2] = (src[b] + c + bl + sl) * NORM;
                dst[f * 2 + 1] = (src[b + 1] + c + br + sr) * NORM;
            }
        }
    }
}

/// Packs normalized `[-1.0, 1.0]` interleaved f32 samples into the negotiated WASAPI PCM byte layout.
/// When `dither` is `Some`, applies ±1 LSB TPDF dithering before integer quantization (bypassed
/// automatically for 32-bit float and bit-exact unity pass-through where `dither` is `None`).
pub(super) fn pack_pcm_samples(
    samples: &[f32],
    out_bytes: &mut [u8],
    out_bits: u16,
    out_valid_bits: u16,
    out_float: bool,
    mut dither: Option<&mut DitherRng>,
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
            let d = dither.as_deref_mut().map_or(0.0, DitherRng::next_tpdf);
            let v24 = (s as f64 * 8_388_607.0 + d)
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
            let d = dither.as_deref_mut().map_or(0.0, DitherRng::next_tpdf);
            let v = (s as f64 * 2_147_483_647.0 + d)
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
            let d = dither.as_deref_mut().map_or(0.0, DitherRng::next_tpdf);
            let v = (s as f64 * 8_388_607.0 + d)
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
            let d = dither.as_deref_mut().map_or(0.0, DitherRng::next_tpdf);
            let v = (s as f64 * 32_767.0 + d)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16;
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
pub(super) const fn should_write_after_wait(
    is_exclusive_events: bool,
    event_signaled: bool,
) -> bool {
    !is_exclusive_events || event_signaled
}

/// Builds deduplicated exclusive-mode sample rate candidates with `src_rate` strictly first.
pub(super) fn exclusive_rate_candidates(src_rate: u32) -> Vec<u32> {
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
pub(super) const GUID_DSD_U32_LE: [u8; 16] = [
    0x13, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
pub(super) const GUID_DSD_U16_LE: [u8; 16] = [
    0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Builds a 40-byte `WAVEFORMATEXTENSIBLE` descriptor for WASAPI Exclusive Native DSD.
pub(super) fn build_native_dsd_waveformat(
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

pub(super) fn enumerate_devices() -> Vec<AudioDeviceInfo> {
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

pub(super) fn pick_device(
    enumerator: &DeviceEnumerator,
    device_id: Option<&str>,
) -> Result<Device, String> {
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
