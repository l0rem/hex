//! Volume handling for Labs › Keep AirPods in stereo: reading the headset's
//! level, writing it as equal left and right levels, and deciding whether a
//! level seen while the hands-free link settles came from `bluetoothd` or from
//! the user. After the first restore Hex only ever lowers the volume: any
//! decrease (the user, Lower audio, or Mute while dictating) is kept.

use std::time::{Duration, Instant};

use super::{Control, Hardware};

/// A level within this of the target counts as the target.
const VOLUME_TOLERANCE: f32 = 0.01;
/// Left and right further apart than this count as skewed by a transition...
const BALANCE_DRIFT: f32 = 0.005;
/// ...unless they were already this far apart before it (the user's balance).
const BALANCE_CENTRED: f32 = 0.015;

/// The output's level: its virtual main volume, else the mean of left and
/// right.
pub(super) fn stable_volume(hardware: &impl Hardware, output: u32) -> Option<f32> {
    hardware.volume(output, Control::VirtualMain).or_else(|| {
        let left = hardware.volume(output, Control::Left)?;
        let right = hardware.volume(output, Control::Right)?;
        Some((left + right) * 0.5)
    })
}

/// Every readable level, so a lopsided push is caught too.
pub(super) fn channel_levels(hardware: &impl Hardware, output: u32) -> Vec<f32> {
    [Control::VirtualMain, Control::Left, Control::Right]
        .into_iter()
        .filter_map(|control| hardware.volume(output, control))
        .collect()
}

pub(super) fn balance_centred(hardware: &impl Hardware, output: u32) -> bool {
    match (
        hardware.volume(output, Control::Left),
        hardware.volume(output, Control::Right),
    ) {
        (Some(left), Some(right)) => (left - right).abs() <= BALANCE_CENTRED,
        _ => true,
    }
}

/// Writes `volume` while the headset is in `profile`: the main channel when it
/// can be set, else left and right explicitly (so they end up equal, rolling
/// left back if right fails), else the virtual main volume.
pub(super) fn set_output_volume(
    hardware: &impl Hardware,
    output: u32,
    volume: f32,
    profile: u32,
) -> bool {
    let volume = volume.clamp(0.0, 1.0);
    let in_profile = || hardware.profile(output) == Some(profile);
    if hardware.volume_settable(output, Control::Main) {
        return in_profile() && hardware.set_volume(output, Control::Main, volume);
    }
    if hardware.volume_settable(output, Control::Left)
        && hardware.volume_settable(output, Control::Right)
    {
        let (Some(prior_left), Some(_)) = (
            hardware.volume(output, Control::Left),
            hardware.volume(output, Control::Right),
        ) else {
            return false;
        };
        if !in_profile() || !hardware.set_volume(output, Control::Left, volume) {
            return false;
        }
        if in_profile() && hardware.set_volume(output, Control::Right, volume) {
            return true;
        }
        if in_profile() {
            hardware.set_volume(output, Control::Left, prior_left);
        }
        return false;
    }
    in_profile() && hardware.set_volume(output, Control::VirtualMain, volume)
}

/// Re-centres left and right when a transition skewed them, on the quieter
/// of the two, so re-centring never makes either ear louder.
pub(super) fn rebalance(hardware: &impl Hardware, output: u32, profile: u32) -> bool {
    let (Some(left), Some(right)) = (
        hardware.volume(output, Control::Left),
        hardware.volume(output, Control::Right),
    ) else {
        return false;
    };
    if (left - right).abs() <= BALANCE_DRIFT {
        return false;
    }
    tracing::info!(output, "stereo hfp: re-centring the headset's balance");
    set_output_volume(hardware, output, left.min(right), profile)
}

/// What a re-assert does with the levels it reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Restore {
    /// Louder than the target, from `bluetoothd`: lower it to the target.
    Write,
    /// On target.
    Leave,
    /// Changed by someone else (any decrease, or a new louder level after
    /// the settle window): stop re-asserting.
    UserTookOver,
}

/// Restoring the A2DP volume onto the hands-free link after a switch.
#[derive(Debug)]
pub(super) struct IdleRestore {
    pub(super) target: f32,
    /// When `tsco` was first seen and the target written.
    pub(super) applied_at: Instant,
    /// Louder levels `bluetoothd` pushed; seeing one again is `bluetoothd`.
    pub(super) stale: Vec<f32>,
}

impl IdleRestore {
    pub(super) fn new(target: f32, levels: &[f32], now: Instant) -> Self {
        Self {
            target,
            applied_at: now,
            stale: off_target(levels, target),
        }
    }

    pub(super) fn observe(
        &mut self,
        levels: &[f32],
        now: Instant,
        spike_window: Duration,
    ) -> Restore {
        let off = off_target(levels, self.target);
        if off.is_empty() {
            return Restore::Leave;
        }
        if off.iter().any(|&level| level < self.target) {
            return Restore::UserTookOver;
        }
        if now.saturating_duration_since(self.applied_at) <= spike_window {
            self.stale.extend(off);
            return Restore::Write;
        }
        let pushed = off.iter().all(|&level| {
            self.stale
                .iter()
                .any(|&stale| (stale - level).abs() <= VOLUME_TOLERANCE)
        });
        if pushed {
            Restore::Write
        } else {
            Restore::UserTookOver
        }
    }

    /// Whether `levels` are all at the target.
    pub(super) fn reached(&self, levels: &[f32]) -> bool {
        !levels.is_empty() && off_target(levels, self.target).is_empty()
    }
}

fn off_target(levels: &[f32], target: f32) -> Vec<f32> {
    levels
        .iter()
        .copied()
        .filter(|level| (level - target).abs() > VOLUME_TOLERANCE)
        .collect()
}
