//! The headset behind an input, and how its hands-free link came up.

use super::Hardware;

/// How the hands-free link came up, from the output's sample rate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Quality {
    /// 48 kHz Stereo HFP.
    High,
    /// 24 kHz: output started between Hex's idle check and the switch.
    Low,
    /// 16 kHz mono, which some Bluetooth HID devices force.
    Mono,
    Unknown,
}

pub(crate) fn quality(rate: Option<f64>) -> Quality {
    match rate {
        Some(rate) if rate >= 44_100.0 => Quality::High,
        Some(rate) if rate > 16_000.0 => Quality::Low,
        Some(rate) if rate > 0.0 => Quality::Mono,
        _ => Quality::Unknown,
    }
}

pub(super) fn log_quality(output: u32, quality: Quality) {
    match quality {
        Quality::High => {
            tracing::info!(output, "stereo hfp: switched the headset to 48 kHz stereo")
        }
        Quality::Low => tracing::warn!(
            output,
            "stereo hfp: the headset reached only 24 kHz stereo (audio started during the switch)"
        ),
        Quality::Mono => tracing::warn!(
            output,
            "stereo hfp: the headset fell back to 16 kHz mono (another Bluetooth device may be limiting it)"
        ),
        Quality::Unknown => {
            tracing::info!(
                output,
                "stereo hfp: switched the headset to stereo hands-free audio"
            )
        }
    }
}

/// The headset's output device for the input `input_uid` names: a related
/// Bluetooth device with output streams, the `:output` twin of an `…:input`
/// UID, or the input device itself when it also has output streams.
pub(super) fn paired_output(hardware: &impl Hardware, input_uid: &str) -> Option<(u32, u32)> {
    let input = hardware.device_for_uid(input_uid)?;
    let related = hardware.related_devices(input).into_iter().find(|&device| {
        device != 0
            && device != input
            && hardware.is_bluetooth(device)
            && hardware.has_output(device)
    });
    let twin = || {
        input_uid
            .strip_suffix(":input")
            .and_then(|base| hardware.device_for_uid(&format!("{base}:output")))
            .filter(|&device| device != 0 && hardware.has_output(device))
    };
    let unified = || hardware.has_output(input).then_some(input);
    let output = related.or_else(twin).or_else(unified)?;
    Some((input, output))
}
