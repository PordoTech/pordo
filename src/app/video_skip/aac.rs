use anyhow::{Context, Result, ensure};
use remdia::{Cancellation, FrameInfo, GraphEvent, Rational, Request, Task};
use std::sync::{Arc, atomic::AtomicBool};

const SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];
const FRAME_SAMPLES: u32 = 1024;
const FINAL_GAP_US: i64 = 250_000;

pub(super) fn read_clip(
    source: String,
    stop: Arc<AtomicBool>,
    start: f64,
    end: f64,
    at_end: bool,
) -> Result<Vec<u8>> {
    ensure!(
        start >= 0.0 && start < end && end.is_finite(),
        "Invalid analysis range"
    );
    let engine = crate::media_backend::engine()?;
    let mut request = Request::playback(source);
    request.task = Task::Probe;
    let cancel = Cancellation::from_flag(stop);
    let probe = unsafe { engine.open(request, cancel.clone()) }?;
    // A demux-only graph exposes complete compressed AAC frames without decoding.
    let plan = probe.plan().graph.clone();
    drop(probe);
    let mut graph = unsafe { engine.graph(&plan, cancel) }?;
    let media = graph
        .node_info("demux")
        .and_then(|info| info.media.as_ref())
        .context("Missing analysis media information")?;
    let track = media
        .tracks
        .iter()
        .find(|track| track.kind == "audio")
        .filter(|track| track.codec == "aac")
        .context("No compatible AAC audio track")?;
    let rate = SAMPLE_RATES
        .iter()
        .position(|rate| *rate == track.sample_rate)
        .context("Unsupported AAC sample rate")? as u8;
    let channels = u8::try_from(track.channels)
        .ok()
        .filter(|n| (1..=2).contains(n))
        .context("Expected mono or stereo AAC audio")?;
    ensure!(
        track.initialization["frames_per_packet"]
            .as_u64()
            .is_none_or(|frames| frames == u64::from(FRAME_SAMPLES)),
        "Unsupported AAC frame size"
    );
    if track.initialization["container"] == "isomp4" {
        let config = &track.initialization["extra_data"];
        let first = config[0].as_u64().context("Missing AAC configuration")?;
        let second = config[1].as_u64().context("Missing AAC configuration")?;
        ensure!(
            first >> 3 == 2
                && (((first & 7) << 1) | (second >> 7)) == u64::from(rate)
                && (second >> 3 & 0xf) == u64::from(channels)
                && second & 4 == 0,
            "Unsupported AAC configuration"
        );
    }
    let stream = u32::try_from(track.index)?;
    let origin = media.origin_us;
    let duration = i64::from((FRAME_SAMPLES * 1_000_000).div_ceil(track.sample_rate));
    let start = (start * 1e6).round() as i64;
    let end = (end * 1e6).round() as i64;
    let tolerance = duration * 2;
    if start > 0 {
        graph.reset(
            start
                .saturating_add(origin)
                .saturating_sub(tolerance)
                .max(0),
        )?;
    }

    let mut audio = Vec::new();
    let mut last_end = start;
    loop {
        let buffer = match graph.poll()? {
            GraphEvent::Output { buffer, .. } if buffer.header.stream_id == stream => buffer,
            GraphEvent::Output { .. } => continue,
            GraphEvent::Pending => {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            GraphEvent::End => break,
        };
        let FrameInfo::Packet { pts, time_base, .. } = &buffer.header.info else {
            continue;
        };
        let pts = time_base
            .rescale(*pts, Rational::MICROS)?
            .saturating_sub(origin);
        let packet_end = pts.saturating_add(duration);
        if packet_end > end {
            break;
        }
        if pts < start {
            continue;
        }
        ensure!(
            pts.abs_diff(last_end) <= tolerance as u64,
            "Incomplete analysis audio"
        );
        let bytes = buffer.bytes();
        ensure!(
            audio.len() + bytes.len() + 7 <= crate::subtitles::api::ANALYSIS_AAC_MAX_BYTES,
            "AI audio input exceeds its size limit"
        );
        audio.extend_from_slice(&adts_header(bytes.len(), rate, channels)?);
        audio.extend_from_slice(bytes);
        last_end = packet_end;
    }
    let allowed_gap = if at_end {
        FINAL_GAP_US + tolerance
    } else {
        tolerance
    };
    ensure!(
        !audio.is_empty() && end - last_end <= allowed_gap,
        "Incomplete analysis audio"
    );
    Ok(audio)
}

fn adts_header(payload: usize, rate: u8, channels: u8) -> Result<[u8; 7]> {
    let length = payload + 7;
    ensure!(payload > 0 && length <= 0x1fff, "Invalid AAC frame size");
    // MPEG-4 AAC-LC, no CRC, one raw data block and variable bitrate fullness.
    Ok([
        0xff,
        0xf1,
        (1 << 6) | (rate << 2) | (channels >> 2),
        ((channels & 3) << 6) | ((length >> 11) as u8),
        (length >> 3) as u8,
        ((length & 7) << 5) as u8 | 0x1f,
        0xfc,
    ])
}
