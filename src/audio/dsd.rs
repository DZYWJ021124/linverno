use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// User-selected DSD output strategy for `.dsf` / `.dff` files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsdMode {
    /// DoP 1.1 (DSD over PCM) over WASAPI Exclusive — bit-perfect 1-bit stream wrapped in
    /// 24-bit PCM carrier frames with alternating 0x05 / 0xFA markers.
    Dop,
    /// Native DSD direct bitstream over WASAPI Exclusive (`WAVEFORMATEXTENSIBLE` vendor
    /// `DSD_U32_LE` / `DSD_U16_LE` subformat GUIDs, zero markers, bit-perfect).
    Native,
    /// Pure-Rust real-time CIC3 streaming DSD → PCM software decode (works in Shared & Exclusive).
    Pcm,
}

impl DsdMode {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "native" => Self::Native,
            "pcm" => Self::Pcm,
            _ => Self::Dop,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dop => "DoP",
            Self::Native => "Native",
            Self::Pcm => "PCM",
        }
    }
}

/// Wire framing for bit-perfect WASAPI Exclusive DSD passthrough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsdWire {
    /// DoP 1.1 packed 24-bit (3 bytes/sample LE): `[lo, hi, marker]`.
    Dop24,
    /// DoP 1.1 in 24-in-32 container (4 bytes/sample LE, MSB-aligned): `[0x00, lo, hi, marker]`.
    Dop24In32,
    /// Native DSD_U32_LE (4 bytes/sample LE, 32 DSD bits/frame, t0 at MSB bit 31).
    Native32,
    /// Native DSD_U16_LE (2 bytes/sample LE, 16 DSD bits/frame, t0 at MSB bit 15).
    Native16,
}

impl DsdWire {
    /// Raw DSD bytes per channel consumed per carrier frame.
    #[inline]
    pub(crate) const fn dsd_bytes_per_frame(self) -> usize {
        match self {
            Self::Dop24 | Self::Dop24In32 | Self::Native16 => 2,
            Self::Native32 => 4,
        }
    }

    /// Carrier PCM/container frame rate for a given DSD bit rate.
    #[inline]
    pub const fn carrier_rate(self, dsd_rate: u32) -> u32 {
        match self {
            Self::Dop24 | Self::Dop24In32 | Self::Native16 => dsd_rate / 16,
            Self::Native32 => dsd_rate / 32,
        }
    }

    /// Output bytes per channel per carrier frame on the WASAPI wire.
    #[inline]
    pub(crate) const fn wire_bytes_per_sample(self) -> usize {
        match self {
            Self::Dop24 => 3,
            Self::Dop24In32 | Self::Native32 => 4,
            Self::Native16 => 2,
        }
    }
}

/// Byte bit-reversal table (DSF stores 1-bit DSD LSB-first; DoP/Native require earliest bit `t0` at MSB).
const fn build_rev8() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0_usize;
    while i < 256 {
        t[i] = (i as u8).reverse_bits();
        i += 1;
    }
    t
}

pub(crate) const REV8: [u8; 256] = build_rev8();
pub(crate) const DOP_MARKER_A: u8 = 0x05;
pub(crate) const DOP_MARKER_B: u8 = 0xFA;

/// Packs `frames` of DSD silence into `dst` (for click-free DAC DSD lock preamble / tail padding).
/// - Both DoP and Native DSD use the balanced `0x69` 1-bit PDM silence pattern (50% ones / 50%
///   zeros -> 0 V DC; filling `0x00` in Native DSD is a -100% full-scale DC rail that causes loud pops).
/// - DoP additionally wraps `0x69` with strictly alternating `0x05`/`0xFA` markers.
pub fn pack_dsd_silence(
    wire: DsdWire,
    frames: usize,
    channels: usize,
    dst: &mut [u8],
    marker_phase: &mut bool,
) -> usize {
    let slot = wire.wire_bytes_per_sample();
    let needed = frames * channels * slot;
    if dst.len() < needed {
        return 0;
    }
    match wire {
        DsdWire::Dop24 => {
            let mut o = 0;
            for _ in 0..frames {
                let marker = if *marker_phase { DOP_MARKER_B } else { DOP_MARKER_A };
                for _ in 0..channels {
                    dst[o] = 0x69;
                    dst[o + 1] = 0x69;
                    dst[o + 2] = marker;
                    o += 3;
                }
                *marker_phase = !*marker_phase;
            }
            o
        }
        DsdWire::Dop24In32 => {
            let mut o = 0;
            for _ in 0..frames {
                let marker = if *marker_phase { DOP_MARKER_B } else { DOP_MARKER_A };
                for _ in 0..channels {
                    dst[o] = 0x00;
                    dst[o + 1] = 0x69;
                    dst[o + 2] = 0x69;
                    dst[o + 3] = marker;
                    o += 4;
                }
                *marker_phase = !*marker_phase;
            }
            o
        }
        DsdWire::Native32 | DsdWire::Native16 => {
            dst[..needed].fill(0x69);
            needed
        }
    }
}

/// Pure-Rust streaming DSF / DFF (DSD64 / DSD128 / DSD256 / DSD512) reader supporting:
/// - Bit-perfect raw bitstream extraction for WASAPI Exclusive DoP 1.1 & Native DSD (`U32_LE`/`U16_LE`)
/// - Simultaneous CIC3 + DC-blocker real-time PCM monitor tap (keeps spectrum live during bit-perfect DSD!)
/// - Full software DSD → PCM decoding for Shared / PCM mode & waveform scanning.
pub struct DsdDecoder {
    file: File,
    is_dsf: bool,
    lsb_first: bool,
    channels: usize,
    dsd_rate: u32,
    pcm_rate: u32,
    decim_bytes: usize, // DSD bytes consumed per 44.1k PCM frame (8=DSD64, 16=DSD128, 32=DSD256, 64=DSD512)
    data_start: u64,
    data_len: u64,
    block_size_per_ch: usize,
    total_dsd_bytes_per_ch: u64,
    cur_dsd_bytes_per_ch: u64,
    // CIC3 integrator/comb state per channel (exact two's-complement wrapping i64 per Hogenauer 1981:
    // immune to f64 cancellation / precision explosion even over hours of DSD256/DSD512!)
    int1: Vec<i64>,
    int2: Vec<i64>,
    int3: Vec<i64>,
    comb1: Vec<i64>,
    comb2: Vec<i64>,
    comb3: Vec<i64>,
    dc_x: Vec<f64>,
    dc_y: Vec<f64>,
    tap_byte_acc: usize,
    // Buffered raw DSD block (for DSF channel-interleaved blocks or DFF chunks)
    raw_block: Vec<u8>,
    block_byte_pos: usize,
    block_valid_bytes: usize,
    gain_scale: f64,
    // Reusable planar scratch buffer for bitstream packing
    planar_scratch: Vec<u8>,
}

impl DsdDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_dsf = ext == "dsf";
        let mut file = File::open(path).map_err(|e| format!("open DSD failed: {e}"))?;

        let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let (channels, dsd_rate, lsb_first, data_start, data_len, block_size_per_ch, sample_count) =
            if is_dsf {
                let mut hdr = [0u8; 92];
                file.read_exact(&mut hdr)
                    .map_err(|e| format!("DSF header read failed: {e}"))?;
                if &hdr[0..4] != b"DSD " || &hdr[28..32] != b"fmt " || &hdr[80..84] != b"data" {
                    return Err("invalid DSF header".into());
                }
                let ch = u32::from_le_bytes(hdr[52..56].try_into().unwrap()) as usize;
                let rate = u32::from_le_bytes(hdr[56..60].try_into().unwrap());
                if rate < 1_000_000 {
                    return Err(format!("invalid DSF sample rate: {rate}"));
                }
                let bits_per_sample = u32::from_le_bytes(hdr[60..64].try_into().unwrap());
                let sc = u64::from_le_bytes(hdr[64..72].try_into().unwrap());
                let blk = u32::from_le_bytes(hdr[72..76].try_into().unwrap()) as usize;
                if blk == 0 || blk > (4 << 20) {
                    return Err(format!("invalid DSF block size: {blk}"));
                }
                let data_chunk_sz = u64::from_le_bytes(hdr[84..92].try_into().unwrap());
                let dlen = data_chunk_sz
                    .saturating_sub(12)
                    .min(file_len.saturating_sub(92));
                (ch.clamp(1, 8), rate, bits_per_sample == 1, 92_u64, dlen, blk, sc)
            } else {
                // DSDIFF (DFF)
                let mut hdr = [0u8; 16];
                file.read_exact(&mut hdr)
                    .map_err(|e| format!("DFF header read failed: {e}"))?;
                if &hdr[0..4] != b"FRM8" || &hdr[12..16] != b"DSD " {
                    return Err("invalid DFF header".into());
                }
                let mut rate = 2_822_400_u32;
                let mut ch = 2_usize;
                let mut data_start = 0_u64;
                let mut data_len = 0_u64;
                while file
                    .stream_position()
                    .ok()
                    .and_then(|p| p.checked_add(12))
                    .is_some_and(|p| p <= file_len)
                {
                    let mut chdr = [0u8; 12];
                    if file.read_exact(&mut chdr).is_err() {
                        break;
                    }
                    let id = &chdr[0..4];
                    let sz = u64::from_be_bytes(chdr[4..12].try_into().unwrap());
                    let pos = file.stream_position().unwrap_or(file_len);
                    let next_top = pos
                        .checked_add(sz)
                        .and_then(|p| p.checked_add(sz & 1));
                    if id == b"PROP" && sz >= 4 {
                        let mut ptype = [0u8; 4];
                        if file.read_exact(&mut ptype).is_err() {
                            break;
                        }
                        let end = pos.saturating_add(sz).min(file_len);
                        while file
                            .stream_position()
                            .ok()
                            .and_then(|p| p.checked_add(12))
                            .is_some_and(|p| p <= end)
                        {
                            let mut sub = [0u8; 12];
                            if file.read_exact(&mut sub).is_err() {
                                break;
                            }
                            let sid = &sub[0..4];
                            let ssz = u64::from_be_bytes(sub[4..12].try_into().unwrap());
                            let spos = file.stream_position().unwrap_or(end);
                            if sid == b"FS  " && ssz >= 4 {
                                let mut b = [0u8; 4];
                                if file.read_exact(&mut b).is_ok() {
                                    let r = u32::from_be_bytes(b);
                                    if r >= 1_000_000 {
                                        rate = r;
                                    }
                                }
                            } else if sid == b"CHNL" && ssz >= 2 {
                                let mut b = [0u8; 2];
                                if file.read_exact(&mut b).is_ok() {
                                    ch = (u16::from_be_bytes(b) as usize).clamp(1, 8);
                                }
                            }
                            let Some(next_sub) = spos
                                .checked_add(ssz)
                                .and_then(|p| p.checked_add(ssz & 1))
                            else {
                                break;
                            };
                            if next_sub <= spos || next_sub > end {
                                break;
                            }
                            if file.seek(SeekFrom::Start(next_sub)).is_err() {
                                break;
                            }
                        }
                        let Some(nt) = next_top else {
                            break;
                        };
                        if nt <= pos || nt > file_len || file.seek(SeekFrom::Start(nt)).is_err() {
                            break;
                        }
                    } else if id == b"DSD " {
                        data_start = pos;
                        data_len = sz.min(file_len.saturating_sub(pos));
                        break;
                    } else if id == b"DST " {
                        return Err("DST compressed DSD is not supported".into());
                    } else {
                        let Some(nt) = next_top else {
                            break;
                        };
                        if nt <= pos || nt > file_len || file.seek(SeekFrom::Start(nt)).is_err() {
                            break;
                        }
                    }
                }
                if data_start == 0 || data_len == 0 {
                    return Err("missing DSD chunk in DFF".into());
                }
                let sc = (data_len / ch as u64) * 8;
                (ch, rate, false, data_start, data_len, 4096, sc)
            };

        // Decimate to 44.1 kHz (DSD64=64x, DSD128=128x, DSD256=256x, DSD512=512x)
        let decim_bits: usize = match dsd_rate {
            r if r >= 22_000_000 => 512,
            r if r >= 11_000_000 => 256,
            r if r >= 5_500_000 => 128,
            _ => 64,
        };
        let decim_bytes = decim_bits / 8;
        let pcm_rate = (dsd_rate / decim_bits as u32).max(44_100);
        let total_dsd_bytes_per_ch = (sample_count / 8).min(data_len / channels as u64);

        file.seek(SeekFrom::Start(data_start))
            .map_err(|e| format!("DSD seek failed: {e}"))?;

        let raw_cap = if is_dsf {
            block_size_per_ch * channels
        } else {
            decim_bytes * channels * 256
        };

        // CIC3 unity gain is R^3; DSD nominal 0 dBFS is 0.5 modulation index (+6 dB headroom compensation)
        let r = decim_bits as f64;
        let gain_scale = 1.6 / (r * r * r);

        Ok(Self {
            file,
            is_dsf,
            lsb_first,
            channels,
            dsd_rate,
            pcm_rate,
            decim_bytes,
            data_start,
            data_len,
            block_size_per_ch,
            total_dsd_bytes_per_ch,
            cur_dsd_bytes_per_ch: 0,
            int1: vec![0; channels],
            int2: vec![0; channels],
            int3: vec![0; channels],
            comb1: vec![0; channels],
            comb2: vec![0; channels],
            comb3: vec![0; channels],
            dc_x: vec![0.0; channels],
            dc_y: vec![0.0; channels],
            tap_byte_acc: 0,
            raw_block: vec![0u8; raw_cap],
            block_byte_pos: 0,
            block_valid_bytes: 0,
            gain_scale,
            planar_scratch: Vec::new(),
        })
    }

    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    pub fn dsd_tier_label(&self) -> &'static str {
        match self.dsd_rate {
            r if r >= 22_000_000 => "DSD512",
            r if r >= 11_000_000 => "DSD256",
            r if r >= 5_500_000 => "DSD128",
            _ => "DSD64",
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.pcm_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn duration_secs(&self) -> f64 {
        if self.dsd_rate == 0 {
            0.0
        } else {
            (self.total_dsd_bytes_per_ch as f64 * 8.0) / self.dsd_rate as f64
        }
    }

    pub fn position_secs(&self) -> f64 {
        if self.dsd_rate == 0 {
            0.0
        } else {
            (self.cur_dsd_bytes_per_ch as f64 * 8.0) / self.dsd_rate as f64
        }
    }

    fn reset_filters(&mut self) {
        self.int1.fill(0);
        self.int2.fill(0);
        self.int3.fill(0);
        self.comb1.fill(0);
        self.comb2.fill(0);
        self.comb3.fill(0);
        self.dc_x.fill(0.0);
        self.dc_y.fill(0.0);
        self.tap_byte_acc = 0;
        self.block_byte_pos = 0;
        self.block_valid_bytes = 0;
    }

    pub fn seek(&mut self, secs: f64) {
        let align = self.decim_bytes.max(4) as u64;
        let raw_target = ((secs.max(0.0) * self.dsd_rate as f64) / 8.0) as u64;
        let target_bytes = ((raw_target / align) * align).min(self.total_dsd_bytes_per_ch);

        if self.is_dsf {
            let blk = self.block_size_per_ch as u64;
            let blk_idx = target_bytes / blk;
            let file_off = self.data_start + blk_idx * blk * self.channels as u64;
            let _ = self
                .file
                .seek(SeekFrom::Start(file_off.min(self.data_start + self.data_len)));
            self.cur_dsd_bytes_per_ch = (blk_idx * blk).min(self.total_dsd_bytes_per_ch);
        } else {
            let file_off = self.data_start + target_bytes * self.channels as u64;
            let _ = self
                .file
                .seek(SeekFrom::Start(file_off.min(self.data_start + self.data_len)));
            self.cur_dsd_bytes_per_ch = target_bytes;
        }
        self.reset_filters();
    }

    fn refill_block(&mut self) -> bool {
        let pos = self
            .file
            .stream_position()
            .unwrap_or(self.data_start + self.data_len);
        let rem = (self.data_start + self.data_len).saturating_sub(pos) as usize;
        if rem == 0 {
            return false;
        }
        let want = self.raw_block.len().min(rem);
        let mut total = 0_usize;
        while total < want {
            match self.file.read(&mut self.raw_block[total..want]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if total == 0 {
            return false;
        }
        if self.is_dsf && total < self.raw_block.len() {
            // Pad any trailing short DSF block with DSD silence (0x69) so channel offsets stay aligned.
            self.raw_block[total..].fill(0x69);
        }
        self.block_byte_pos = 0;
        self.block_valid_bytes = total / self.channels;
        self.block_valid_bytes > 0
    }

    /// Reads up to `want_bytes_per_ch` raw DSD bytes per channel into planar layout
    /// (`out_planar[c * want_bytes_per_ch + i]` for `i in 0..got`), returning `got`.
    fn read_raw_planar(&mut self, want_bytes_per_ch: usize) -> usize {
        let ch = self.channels;
        let rem_total = self
            .total_dsd_bytes_per_ch
            .saturating_sub(self.cur_dsd_bytes_per_ch) as usize;
        let target = want_bytes_per_ch.min(rem_total);
        if target == 0 {
            return 0;
        }
        self.planar_scratch.resize(ch * want_bytes_per_ch, 0);
        let mut got = 0;

        while got < target {
            if self.block_byte_pos >= self.block_valid_bytes && !self.refill_block() {
                break;
            }
            let avail = self.block_valid_bytes - self.block_byte_pos;
            let take = avail.min(target - got);
            let base_pos = self.block_byte_pos;

            if self.is_dsf {
                for c in 0..ch {
                    let src_off = c * self.block_size_per_ch + base_pos;
                    let dst_off = c * want_bytes_per_ch + got;
                    self.planar_scratch[dst_off..dst_off + take]
                        .copy_from_slice(&self.raw_block[src_off..src_off + take]);
                }
            } else {
                for i in 0..take {
                    let s_base = (base_pos + i) * ch;
                    for c in 0..ch {
                        self.planar_scratch[c * want_bytes_per_ch + got + i] =
                            self.raw_block[s_base + c];
                    }
                }
            }

            self.block_byte_pos += take;
            got += take;
        }

        self.cur_dsd_bytes_per_ch += got as u64;
        got
    }

    /// Feeds one raw DSD byte per channel into the exact wrapping `i64` CIC3 integrator.
    #[inline]
    fn push_cic3_byte(&mut self, c: usize, byte: u8) {
        let mut i1 = self.int1[c];
        let mut i2 = self.int2[c];
        let mut i3 = self.int3[c];
        if self.lsb_first {
            for bit in 0..8 {
                let v: i64 = if (byte >> bit) & 1 != 0 { 1 } else { -1 };
                i1 = i1.wrapping_add(v);
                i2 = i2.wrapping_add(i1);
                i3 = i3.wrapping_add(i2);
            }
        } else {
            for bit in 0..8 {
                let v: i64 = if (byte >> (7 - bit)) & 1 != 0 { 1 } else { -1 };
                i1 = i1.wrapping_add(v);
                i2 = i2.wrapping_add(i1);
                i3 = i3.wrapping_add(i2);
            }
        }
        self.int1[c] = i1;
        self.int2[c] = i2;
        self.int3[c] = i3;
    }

    #[inline]
    fn finish_cic3_frame(&mut self, c: usize) -> f32 {
        let i3 = self.int3[c];
        let d1 = i3.wrapping_sub(self.comb1[c]);
        self.comb1[c] = i3;
        let d2 = d1.wrapping_sub(self.comb2[c]);
        self.comb2[c] = d1;
        let d3 = d2.wrapping_sub(self.comb3[c]);
        self.comb3[c] = d2;

        let raw = (d3 as f64) * self.gain_scale;
        let y = raw - self.dc_x[c] + 0.9994 * self.dc_y[c];
        self.dc_x[c] = raw;
        self.dc_y[c] = y;
        (y as f32).clamp(-1.0, 1.0)
    }

    /// Reads up to `frames` bit-perfect DoP or Native DSD frames into `out_bytes` (for `out_ch`
    /// channels) AND simultaneously feeds the parallel 44.1 kHz CIC3 monitor tap into `fft_pcm_out`
    /// so the real-time spectrum analyzer stays live with zero modification to the DSD bitstream.
    /// Returns the number of carrier frames written.
    pub fn read_bitstream_and_tap(
        &mut self,
        wire: DsdWire,
        frames: usize,
        out_ch: usize,
        out_bytes: &mut [u8],
        marker_phase: &mut bool,
        fft_pcm_out: &mut Vec<f32>,
    ) -> usize {
        fft_pcm_out.clear();
        if frames == 0 || out_ch == 0 {
            return 0;
        }
        let bpf = wire.dsd_bytes_per_frame();
        let want_bytes = frames * bpf;
        let got_bytes = self.read_raw_planar(want_bytes);
        let got_frames = got_bytes / bpf;
        if got_frames == 0 {
            return 0;
        }

        let src_ch = self.channels;
        let lsb = self.lsb_first;
        let stride = want_bytes;

        // 1. Bit-perfect wire packing (zero gain/DSP/resampling)
        match wire {
            DsdWire::Dop24 => {
                let mut o = 0;
                for f in 0..got_frames {
                    let marker = if *marker_phase { DOP_MARKER_B } else { DOP_MARKER_A };
                    for c in 0..out_ch {
                        let sc = c.min(src_ch - 1);
                        let p = sc * stride + f * 2;
                        let b0 = self.planar_scratch[p];
                        let b1 = self.planar_scratch[p + 1];
                        let (hi, lo) = if lsb {
                            (REV8[b0 as usize], REV8[b1 as usize])
                        } else {
                            (b0, b1)
                        };
                        out_bytes[o] = lo;
                        out_bytes[o + 1] = hi;
                        out_bytes[o + 2] = marker;
                        o += 3;
                    }
                    *marker_phase = !*marker_phase;
                }
            }
            DsdWire::Dop24In32 => {
                let mut o = 0;
                for f in 0..got_frames {
                    let marker = if *marker_phase { DOP_MARKER_B } else { DOP_MARKER_A };
                    for c in 0..out_ch {
                        let sc = c.min(src_ch - 1);
                        let p = sc * stride + f * 2;
                        let b0 = self.planar_scratch[p];
                        let b1 = self.planar_scratch[p + 1];
                        let (hi, lo) = if lsb {
                            (REV8[b0 as usize], REV8[b1 as usize])
                        } else {
                            (b0, b1)
                        };
                        out_bytes[o] = 0x00;
                        out_bytes[o + 1] = lo;
                        out_bytes[o + 2] = hi;
                        out_bytes[o + 3] = marker;
                        o += 4;
                    }
                    *marker_phase = !*marker_phase;
                }
            }
            DsdWire::Native32 => {
                let mut o = 0;
                for f in 0..got_frames {
                    for c in 0..out_ch {
                        let sc = c.min(src_ch - 1);
                        let p = sc * stride + f * 4;
                        let b0 = self.planar_scratch[p];
                        let b1 = self.planar_scratch[p + 1];
                        let b2 = self.planar_scratch[p + 2];
                        let b3 = self.planar_scratch[p + 3];
                        let (o0, o1, o2, o3) = if lsb {
                            (
                                REV8[b0 as usize],
                                REV8[b1 as usize],
                                REV8[b2 as usize],
                                REV8[b3 as usize],
                            )
                        } else {
                            (b0, b1, b2, b3)
                        };
                        // t0 at MSB bit 31 -> little-endian wire order [o3, o2, o1, o0]
                        out_bytes[o] = o3;
                        out_bytes[o + 1] = o2;
                        out_bytes[o + 2] = o1;
                        out_bytes[o + 3] = o0;
                        o += 4;
                    }
                }
            }
            DsdWire::Native16 => {
                let mut o = 0;
                for f in 0..got_frames {
                    for c in 0..out_ch {
                        let sc = c.min(src_ch - 1);
                        let p = sc * stride + f * 2;
                        let b0 = self.planar_scratch[p];
                        let b1 = self.planar_scratch[p + 1];
                        let (hi, lo) = if lsb {
                            (REV8[b0 as usize], REV8[b1 as usize])
                        } else {
                            (b0, b1)
                        };
                        // t0 at MSB bit 15 -> little-endian wire order [lo, hi]
                        out_bytes[o] = lo;
                        out_bytes[o + 1] = hi;
                        o += 2;
                    }
                }
            }
        }

        // 2. Parallel 44.1 kHz CIC3 monitor tap for live FFT spectrum & level meter
        let used_bytes = got_frames * bpf;
        let tap_ch = src_ch.min(2);
        let decim = self.decim_bytes;
        for b in 0..used_bytes {
            for c in 0..tap_ch {
                let byte = self.planar_scratch[c * stride + b];
                self.push_cic3_byte(c, byte);
            }
            self.tap_byte_acc += 1;
            if self.tap_byte_acc >= decim {
                self.tap_byte_acc = 0;
                for c in 0..tap_ch {
                    let s = self.finish_cic3_frame(c);
                    fft_pcm_out.push(s);
                }
            }
        }

        got_frames
    }

    /// Reads up to `out_interleaved.len() / channels` software-decoded PCM frames (44.1 kHz).
    pub fn read_frames(&mut self, out_interleaved: &mut [f32]) -> usize {
        let ch = self.channels;
        let max_frames = out_interleaved.len() / ch;
        let mut produced = 0;
        let decim = self.decim_bytes;

        while produced < max_frames
            && self.cur_dsd_bytes_per_ch + decim as u64 <= self.total_dsd_bytes_per_ch
        {
            if self.block_byte_pos + decim > self.block_valid_bytes {
                if !self.refill_block() {
                    break;
                }
                if self.block_byte_pos + decim > self.block_valid_bytes {
                    break;
                }
            }

            let base_pos = self.block_byte_pos;
            for c in 0..ch {
                for b in 0..decim {
                    let byte = if self.is_dsf {
                        self.raw_block[c * self.block_size_per_ch + base_pos + b]
                    } else {
                        self.raw_block[(base_pos + b) * ch + c]
                    };
                    self.push_cic3_byte(c, byte);
                }
                out_interleaved[produced * ch + c] = self.finish_cic3_frame(c);
            }

            self.block_byte_pos += decim;
            self.cur_dsd_bytes_per_ch += decim as u64;
            produced += 1;
        }

        produced
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dop_silence_alternates_markers_24_and_32() {
        let mut phase = false;
        let mut buf24 = [0u8; 2 * 2 * 3];
        assert_eq!(pack_dsd_silence(DsdWire::Dop24, 2, 2, &mut buf24, &mut phase), 12);
        assert_eq!(&buf24[0..6], &[0x69, 0x69, 0x05, 0x69, 0x69, 0x05]);
        assert_eq!(&buf24[6..12], &[0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
        assert!(!phase);

        let mut buf32 = [0u8; 2 * 2 * 4];
        assert_eq!(pack_dsd_silence(DsdWire::Dop24In32, 2, 2, &mut buf32, &mut phase), 16);
        assert_eq!(&buf32[0..4], &[0x00, 0x69, 0x69, 0x05]);
        assert_eq!(&buf32[8..12], &[0x00, 0x69, 0x69, 0xFA]);

        let mut nat32 = [0u8; 2 * 2 * 4];
        assert_eq!(pack_dsd_silence(DsdWire::Native32, 2, 2, &mut nat32, &mut phase), 16);
        assert!(nat32.iter().all(|&b| b == 0x69));
    }

    #[test]
    fn rev8_reverses_dsf_lsb_first_bits() {
        assert_eq!(REV8[0b1000_0000], 0b0000_0001);
        assert_eq!(REV8[0b1101_0010], 0b0100_1011);
        assert_eq!(REV8[0x69], 0x96);
    }

    #[test]
    fn carrier_rates_match_spec() {
        assert_eq!(DsdWire::Dop24.carrier_rate(2_822_400), 176_400);
        assert_eq!(DsdWire::Dop24In32.carrier_rate(5_644_800), 352_800);
        assert_eq!(DsdWire::Native32.carrier_rate(2_822_400), 88_200);
        assert_eq!(DsdWire::Native32.carrier_rate(11_289_600), 352_800);
        assert_eq!(DsdWire::Native16.carrier_rate(2_822_400), 176_400);
    }

    #[test]
    fn cic3_wrapping_i64_never_explodes_on_dsd256_or_wraparound() {
        // Simulate DSD256 (R = 256, 32 bytes/frame) with DC bias AND wrapping across i64::MAX.
        // With f64 integrators, this overflows 53-bit significand and explodes to +/-1.0 noise;
        // with Hogenauer two's-complement wrapping i64, the 3rd difference stays bit-exact forever.
        let r: i64 = 256;
        let r3 = r * r * r;
        let mut i1: i64 = i64::MAX - 10_000;
        let mut i2: i64 = i64::MAX - 50_000;
        let mut i3: i64 = i64::MAX - 100_000;
        let mut c1: i64 = 0;
        let mut c2: i64 = 0;
        let mut c3: i64 = 0;

        // Warm up 4 frames so comb history fills, then check 5000 frames of biased DSD256 bits
        // (1 bit bias every 32 bits -> average v = +2/32 = +1/16, exact d3 = R^3 / 16 = 1_048_576).
        let mut exact_hits = 0_usize;
        for frame in 0..5000_usize {
            for bit in 0..r {
                let v: i64 = if bit % 32 == 1 {
                    1
                } else if bit % 2 == 0 {
                    1
                } else {
                    -1
                };
                i1 = i1.wrapping_add(v);
                i2 = i2.wrapping_add(i1);
                i3 = i3.wrapping_add(i2);
            }
            let d1 = i3.wrapping_sub(c1);
            c1 = i3;
            let d2 = d1.wrapping_sub(c2);
            c2 = d1;
            let d3 = d2.wrapping_sub(c3);
            c3 = d2;
            if frame >= 4 {
                // True average of 17 ones and 15 minus-ones per 32 bits is +2/32 = +1/16 -> d3 = r3 / 16
                assert_eq!(d3, r3 / 16, "CIC3 wraparound error at frame {frame}: got {d3}");
                exact_hits += 1;
            }
        }
        assert_eq!(exact_hits, 4996);
    }
}
