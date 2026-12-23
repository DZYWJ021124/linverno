use wasapi::{
    AudioClient, AudioRenderClient, Device, DeviceEnumerator, Direction, Handle, SampleType,
    ShareMode, StreamMode, WaveFormat,
};

use crate::audio::dsd::{DsdMode, DsdWire};

use super::stream::ActiveStream;
use super::wasapi_io::{
    GUID_DSD_U16_LE, GUID_DSD_U32_LE, build_native_dsd_waveformat, exclusive_rate_candidates,
    is_buffer_not_aligned, pick_device,
};

impl ActiveStream {
    pub(super) fn open(
        device_id: Option<&str>,
        exclusive: bool,
        dsd_mode: DsdMode,
        src_rate: u32,
        src_channels: usize,
        dsd_info: Option<(u32, &'static str)>,
    ) -> Result<(Self, Option<String>), String> {
        let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI enumerator: {e}"))?;
        let device = pick_device(&enumerator, device_id)?;
        let dev_id = device.get_id().unwrap_or_default();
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
                            &dev_id,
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
                                    &dev_id,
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
                            &dev_id,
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
            match Self::try_open_exclusive(
                &device,
                &dev_id,
                &dev_name,
                src_rate,
                src_channels,
                is_dsd_pcm,
            ) {
                Ok(s) => return Ok((s, fallback_err)),
                Err(e) => {
                    if fallback_err.is_none() {
                        fallback_err = Some(format!("Exclusive fallback: {e}"));
                    }
                }
            }
        }

        let s = Self::try_open_shared(&device, &dev_id, &dev_name, src_rate, src_channels, is_dsd_pcm)?;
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
        dev_id: &str,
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
            dev_id.to_string(),
            dev_name.to_string(),
            wasapi_mode,
            Some(wire),
            preamble_frames,
        ))
    }

    fn try_open_dsd_dop(
        device: &Device,
        dev_id: &str,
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
            dev_id.to_string(),
            dev_name.to_string(),
            wasapi_mode,
            Some(wire),
            preamble_frames,
        ))
    }

    pub(super) fn try_open_exclusive(
        device: &Device,
        dev_id: &str,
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
            dev_id.to_string(),
            dev_name.to_string(),
            wasapi_mode,
            None,
            0,
        ))
    }

    fn try_open_shared(
        device: &Device,
        dev_id: &str,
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
                dev_id.to_string(),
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
            dev_id.to_string(),
            dev_name.to_string(),
            "WASAPI Shared (Event)",
            None,
            0,
        ))
    }
}
