//! Labs › Keep AirPods in stereo (`labs.airpods_stereo_hfp`, macOS 26 or
//! later): when Hex opens the microphone of AirPods that support Apple's
//! Stereo HFP (AirPods Pro 2 or later, AirPods 4), it asks Apple's Bluetooth
//! audio plug-in (`BTAudioHALPlugin`) for 48 kHz stereo hands-free audio
//! (`tsco` with its stereo upgrade) through the plug-in's undocumented `btfo`
//! format property, instead of the 16 or 24 kHz call audio macOS falls back
//! to, and asks for A2DP (`tacl`) again once Hex's last stream on the headset
//! has closed.
//!
//! The plug-in only upgrades to 48 kHz while the headset's output is idle,
//! ignores a format change while the headset is already in `tsco` (another
//! app's call), and ignores the switch back while an input stream still runs.
//! So Hex switches only from idle A2DP, and any other open (audio playing,
//! another app's call, unsupported headsets, macOS before 26, the lab off)
//! goes exactly as without the lab. `bluetoothd` brings the hands-free link up
//! at its own cached call volume, so the A2DP volume is read first and written
//! back as equal left and right levels through the link's settle window,
//! unless the user changes it in the meantime; the switch back re-centres a
//! balance the transition skewed. Every switch runs under one lock, so a
//! release finishes before the next switch starts.
//!
//! Ported from Airband (<https://tangled.org/kaeden.codes/airband>, commit
//! 889e28c; `BluetoothAudioHardware.swift`, `HighStereoTransitionEngine.swift`,
//! `StereoHFPVolumeController.swift`, `SystemAudioVolume.swift`), MIT License,
//! Copyright (c) 2026 Kaeden Murphy. See `THIRD_PARTY_NOTICES.md`.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

mod core_audio;

/// The plug-in's `kBluetoothAudioDevicePropertyStereoHFPSupported` (`u32` 0/1).
const STEREO_HFP_SUPPORTED: u32 = u32::from_be_bytes(*b"shsp");
/// `kBluetoothAudioDevicePropertyStereoHFPEnabled` (`u32` 0/1).
const STEREO_HFP_ENABLED: u32 = u32::from_be_bytes(*b"shen");
/// `kBluetoothAudioDevicePropertyFormat`: a `CFDictionary` holding
/// [`FORMAT_KEY`] → format number.
const FORMAT: u32 = u32::from_be_bytes(*b"btfo");
const FORMAT_KEY: &str = "kBluetoothAudioDevicePropertyFormat";
/// `kBluetoothAudioDevicePropertyCurrentAudioProfile` (a `u32` four-char code).
const CURRENT_PROFILE: u32 = u32::from_be_bytes(*b"avcp");

/// `btfo` 0 returns the headset to A2DP; 1 asks for Stereo HFP.
const FORMAT_A2DP: u32 = 0;
const FORMAT_STEREO_HFP: u32 = 1;

/// Output-only stereo media audio.
const A2DP: u32 = u32::from_be_bytes(*b"tacl");
/// Bidirectional hands-free audio (Stereo HFP once upgraded).
const SCO: u32 = u32::from_be_bytes(*b"tsco");

/// Never restore a level quieter than this: it is left over from a fade.
const MIN_RESTORABLE_VOLUME: f32 = 0.02;
/// Levels at or below this are `bluetoothd`'s stale cached call volume.
const STALE_CALL_VOLUME: f32 = 0.06;
/// A level within this of the target counts as the target.
const VOLUME_TOLERANCE: f32 = 0.01;
/// Left and right further apart than this count as skewed by a transition...
const BALANCE_DRIFT: f32 = 0.005;
/// ...unless they were already this far apart before it (the user's balance).
const BALANCE_CENTRED: f32 = 0.015;

/// One volume control on the headset's output.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Control {
    /// `volm` element 0.
    Main,
    /// `volm` element 1.
    Left,
    /// `volm` element 2.
    Right,
    /// `vmvc`, which macOS keeps balanced.
    VirtualMain,
}

/// The CoreAudio reads and writes a switch needs, so tests can stand in a
/// fake headset.
pub(crate) trait Hardware: Send + Sync + 'static {
    fn device_for_uid(&self, uid: &str) -> Option<u32>;
    fn related_devices(&self, device: u32) -> Vec<u32>;
    fn is_bluetooth(&self, device: u32) -> bool;
    fn has_output(&self, device: u32) -> bool;
    fn is_alive(&self, device: u32) -> bool;
    fn is_running_somewhere(&self, device: u32) -> bool;
    /// Stereo HFP is supported, turned on, and `btfo` can be set.
    fn supports_stereo_hfp(&self, device: u32) -> bool;
    fn profile(&self, device: u32) -> Option<u32>;
    fn set_format(&self, device: u32, format: u32) -> bool;
    fn volume(&self, device: u32, control: Control) -> Option<f32>;
    fn volume_settable(&self, device: u32, control: Control) -> bool;
    fn set_volume(&self, device: u32, control: Control, volume: f32) -> bool;
}

/// How long each step waits on the plug-in, which reconfigures the link
/// asynchronously (Airband's measured delays).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    pub(crate) poll: Duration,
    /// After `btfo` 1, how long to wait for `tsco` before opening anyway.
    pub(crate) sco_wait: Duration,
    /// After `tsco`, before the input stream starts.
    pub(crate) after_sco: Duration,
    /// After Hex's stream stops, how long to wait for the input to go idle.
    pub(crate) input_idle_wait: Duration,
    pub(crate) after_input_idle: Duration,
    /// After `btfo` 0, how long to wait for `tacl`.
    pub(crate) a2dp_wait: Duration,
    /// When, after `tsco`, the restored volume is checked again.
    pub(crate) reasserts: [Duration; 3],
    /// Any change this soon after `tsco` is `bluetoothd`, never the user.
    pub(crate) spike_window: Duration,
}

impl Timing {
    const DEFAULT: Self = Self {
        poll: Duration::from_millis(20),
        sco_wait: Duration::from_millis(1500),
        after_sco: Duration::from_millis(60),
        input_idle_wait: Duration::from_millis(300),
        after_input_idle: Duration::from_millis(60),
        a2dp_wait: Duration::from_millis(1000),
        reasserts: [
            Duration::from_millis(250),
            Duration::from_millis(600),
            Duration::from_millis(950),
        ],
        spike_window: Duration::from_millis(400),
    };
}

/// The headset Hex switched to Stereo HFP and has not switched back.
#[derive(Debug)]
struct Engaged {
    serial: u64,
    output: u32,
    input: u32,
    /// Hex streams open on it; the last one to close switches back.
    holds: usize,
    /// Its A2DP volume before the switch.
    saved: Option<f32>,
    /// Whether left and right were level before the switch.
    centred: bool,
}

#[derive(Debug, Default)]
struct State {
    engaged: Option<Engaged>,
    serial: u64,
}

pub(crate) struct Engine<H: Hardware> {
    hardware: H,
    timing: Timing,
    /// Releases and volume re-asserts run on their own threads (tests run
    /// them inline).
    background: bool,
    state: Mutex<State>,
}

/// Keeps a switched headset in Stereo HFP while one Hex stream uses it;
/// dropping it (after the stream stopped) lets the last one switch back.
pub(crate) struct EngineHold<H: Hardware> {
    engine: Arc<Engine<H>>,
    serial: u64,
}

impl<H: Hardware> Drop for EngineHold<H> {
    fn drop(&mut self) {
        let engine = Arc::clone(&self.engine);
        let serial = self.serial;
        engine.clone().run("hex-stereo-hfp-release", move || {
            engine.release(serial);
        });
    }
}

impl<H: Hardware> Engine<H> {
    pub(crate) fn new(hardware: H, timing: Timing, background: bool) -> Self {
        Self {
            hardware,
            timing,
            background,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn run(self: Arc<Self>, name: &str, work: impl FnOnce() + Send + 'static) {
        if !self.background {
            work();
            return;
        }
        let work = Arc::new(Mutex::new(Some(work)));
        let spawned = Arc::clone(&work);
        let started = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || take_and_run(&spawned));
        if started.is_err() {
            take_and_run(&work);
        }
    }

    /// Switches the headset whose input has `input_uid` to Stereo HFP when it
    /// can, before its input stream opens; `None` leaves the open as it was.
    pub(crate) fn engage(self: &Arc<Self>, input_uid: &str) -> Option<EngineHold<H>> {
        let hardware = &self.hardware;
        let (input, output) = paired_output(hardware, input_uid)?;
        if !hardware.supports_stereo_hfp(output) {
            return None;
        }
        let mut state = self.lock();
        if let Some(engaged) = state.engaged.as_mut() {
            if engaged.output != output {
                tracing::info!(
                    output,
                    "stereo hfp: another headset is switched; opening in call audio"
                );
                return None;
            }
            if hardware.profile(output) == Some(SCO) {
                engaged.holds += 1;
                return Some(self.hold(engaged.serial));
            }
            // The headset left Stereo HFP without Hex switching it back (it
            // reconnected): earlier holds no longer own it.
            state.engaged = None;
        }
        match hardware.profile(output) {
            Some(A2DP) => {}
            Some(SCO) => {
                tracing::info!(
                    output,
                    "stereo hfp: the headset is already in call audio (another app's microphone)"
                );
                return None;
            }
            _ => return None,
        }
        if hardware.is_running_somewhere(output) {
            tracing::info!(
                output,
                "stereo hfp: audio is playing on the headset, which would only reach 24 kHz; opening in call audio"
            );
            return None;
        }
        let saved = stable_volume(hardware, output).filter(|&level| level >= MIN_RESTORABLE_VOLUME);
        let centred = balance_centred(hardware, output);
        if !hardware.set_format(output, FORMAT_STEREO_HFP) {
            tracing::warn!(output, "stereo hfp: the headset refused the switch");
            return None;
        }
        state.serial += 1;
        let serial = state.serial;
        state.engaged = Some(Engaged {
            serial,
            output,
            input,
            holds: 1,
            saved,
            centred,
        });
        let reached = poll(self.timing.poll, self.timing.sco_wait, || {
            hardware.profile(output) == Some(SCO)
        });
        let restore = match (reached, saved) {
            (false, _) => {
                tracing::warn!(
                    output,
                    "stereo hfp: the headset did not report stereo hands-free audio in time"
                );
                None
            }
            (true, Some(target)) => Some(self.first_restore(output, target)),
            (true, None) => None,
        };
        if reached {
            tracing::info!(output, "stereo hfp: switched the headset to 48 kHz stereo");
            std::thread::sleep(self.timing.after_sco);
        }
        drop(state);
        if let Some(restore) = restore {
            let engine = Arc::clone(self);
            Arc::clone(self).run("hex-stereo-hfp-volume", move || {
                engine.reassert(output, serial, restore);
            });
        }
        Some(self.hold(serial))
    }

    fn hold(self: &Arc<Self>, serial: u64) -> EngineHold<H> {
        EngineHold {
            engine: Arc::clone(self),
            serial,
        }
    }

    /// At `tsco`: whatever the output shows is `bluetoothd`'s cached call
    /// volume, so the A2DP level goes back now.
    fn first_restore(&self, output: u32, target: f32) -> IdleRestore {
        let levels = channel_levels(&self.hardware, output);
        let restore = IdleRestore::new(target, &levels, Instant::now());
        if !restore.stale.is_empty() {
            set_output_volume(&self.hardware, output, target, SCO);
        }
        restore
    }

    /// Re-asserts the restored volume through `bluetoothd`'s settle window,
    /// stopping once the user changes it or the switch is released.
    fn reassert(&self, output: u32, serial: u64, mut restore: IdleRestore) {
        for delay in self.timing.reasserts {
            let due = restore.applied_at + delay;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let state = self.lock();
            if state.engaged.as_ref().map(|engaged| engaged.serial) != Some(serial)
                || self.hardware.profile(output) != Some(SCO)
            {
                return;
            }
            let levels = channel_levels(&self.hardware, output);
            match restore.observe(&levels, Instant::now(), self.timing.spike_window) {
                Restore::Write => {
                    set_output_volume(&self.hardware, output, restore.target, SCO);
                }
                Restore::Leave => {}
                Restore::UserTookOver => {
                    tracing::info!(output, "stereo hfp: the volume was changed; leaving it");
                    return;
                }
            }
        }
    }

    /// One hold closed: the last one switches the headset back.
    fn release(&self, serial: u64) {
        let mut state = self.lock();
        let Some(engaged) = state.engaged.as_mut().filter(|e| e.serial == serial) else {
            return;
        };
        engaged.holds = engaged.holds.saturating_sub(1);
        if engaged.holds > 0 {
            return;
        }
        if let Some(engaged) = state.engaged.take() {
            self.switch_back(&engaged, true);
        }
    }

    /// Switches back whatever is switched, without waiting for A2DP (quit).
    pub(crate) fn release_all(&self) {
        let mut state = self.lock();
        if let Some(engaged) = state.engaged.take() {
            self.switch_back(&engaged, false);
        }
    }

    fn switch_back(&self, engaged: &Engaged, wait_for_a2dp: bool) {
        let hardware = &self.hardware;
        let output = engaged.output;
        if !hardware.is_alive(output) {
            return;
        }
        // The plug-in ignores `btfo` 0 while the input still runs.
        let idle = poll(self.timing.poll, self.timing.input_idle_wait, || {
            !hardware.is_running_somewhere(engaged.input)
        });
        if !idle {
            tracing::info!(
                output,
                "stereo hfp: the microphone is still in use (another app?); the switch back may be ignored"
            );
        }
        std::thread::sleep(self.timing.after_input_idle);
        if !hardware.set_format(output, FORMAT_A2DP) {
            tracing::warn!(output, "stereo hfp: the headset refused the switch back");
        }
        if !wait_for_a2dp {
            return;
        }
        let back = poll(self.timing.poll, self.timing.a2dp_wait, || {
            !hardware.is_alive(output) || hardware.profile(output) == Some(A2DP)
        });
        if !back || !hardware.is_alive(output) {
            tracing::warn!(
                output,
                "stereo hfp: the headset did not return to A2DP in time"
            );
            return;
        }
        tracing::info!(output, "stereo hfp: switched the headset back to A2DP");
        if engaged.centred {
            rebalance(hardware, output, engaged.saved, A2DP);
        }
    }
}

fn take_and_run(work: &Mutex<Option<impl FnOnce()>>) {
    let work = work
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(work) = work {
        work();
    }
}

/// The headset's output device for the input `input_uid` names: a related
/// Bluetooth device with output streams, the `:output` twin of an `…:input`
/// UID, or the input device itself when it also has output streams.
fn paired_output(hardware: &impl Hardware, input_uid: &str) -> Option<(u32, u32)> {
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

fn poll(interval: Duration, timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(interval);
    }
}

/// The output's level: its virtual main volume, else the mean of left and
/// right.
fn stable_volume(hardware: &impl Hardware, output: u32) -> Option<f32> {
    hardware.volume(output, Control::VirtualMain).or_else(|| {
        let left = hardware.volume(output, Control::Left)?;
        let right = hardware.volume(output, Control::Right)?;
        Some((left + right) * 0.5)
    })
}

/// Every readable level, so a lopsided push is caught too.
fn channel_levels(hardware: &impl Hardware, output: u32) -> Vec<f32> {
    [Control::VirtualMain, Control::Left, Control::Right]
        .into_iter()
        .filter_map(|control| hardware.volume(output, control))
        .collect()
}

fn balance_centred(hardware: &impl Hardware, output: u32) -> bool {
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
fn set_output_volume(hardware: &impl Hardware, output: u32, volume: f32, profile: u32) -> bool {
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

/// Re-centres left and right when a transition skewed them.
fn rebalance(hardware: &impl Hardware, output: u32, preferred: Option<f32>, profile: u32) -> bool {
    let (Some(left), Some(right)) = (
        hardware.volume(output, Control::Left),
        hardware.volume(output, Control::Right),
    ) else {
        return false;
    };
    if (left - right).abs() <= BALANCE_DRIFT {
        return false;
    }
    let target = preferred.unwrap_or(left.max(right));
    tracing::info!(output, "stereo hfp: re-centring the headset's balance");
    set_output_volume(hardware, output, target, profile)
}

/// What a re-assert does with the levels it reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Restore {
    /// Off target from `bluetoothd`: write the target again.
    Write,
    /// On target.
    Leave,
    /// Off target from the user: stop re-asserting.
    UserTookOver,
}

/// Restoring the A2DP volume onto the hands-free link after an idle switch.
#[derive(Debug)]
struct IdleRestore {
    target: f32,
    /// When `tsco` was first seen and the target written.
    applied_at: Instant,
    /// Levels `bluetoothd` pushed; seeing one again is `bluetoothd`.
    stale: Vec<f32>,
}

impl IdleRestore {
    fn new(target: f32, levels: &[f32], now: Instant) -> Self {
        Self {
            target,
            applied_at: now,
            stale: off_target(levels, target),
        }
    }

    fn observe(&mut self, levels: &[f32], now: Instant, spike_window: Duration) -> Restore {
        let off = off_target(levels, self.target);
        if off.is_empty() {
            return Restore::Leave;
        }
        if now.saturating_duration_since(self.applied_at) <= spike_window {
            self.stale.extend(off);
            return Restore::Write;
        }
        let pushed = off.iter().all(|&level| {
            level <= STALE_CALL_VOLUME
                || self
                    .stale
                    .iter()
                    .any(|&stale| (stale - level).abs() <= VOLUME_TOLERANCE)
        });
        if pushed {
            Restore::Write
        } else {
            Restore::UserTookOver
        }
    }
}

fn off_target(levels: &[f32], target: f32) -> Vec<f32> {
    levels
        .iter()
        .copied()
        .filter(|level| (level - target).abs() > VOLUME_TOLERANCE)
        .collect()
}

/// The switch for the real headset.
pub(crate) type Hold = EngineHold<core_audio::CoreAudio>;

static ENGINE: OnceLock<Arc<Engine<core_audio::CoreAudio>>> = OnceLock::new();

/// Labs › Keep AirPods in stereo: switches the headset behind the input
/// `input_uid` to Stereo HFP before Hex's stream on it opens, when the lab is
/// on, macOS is 26 or later, and the headset supports it. Blocks for up to
/// the plug-in's switch (about a second), so it runs on the opener thread.
pub(crate) fn engage(input_uid: &str) -> Option<Hold> {
    if !crate::labs::airpods_stereo_hfp() || !core_audio::system_supported() {
        return None;
    }
    ENGINE
        .get_or_init(|| Arc::new(Engine::new(core_audio::CoreAudio, Timing::DEFAULT, true)))
        .engage(input_uid)
}

/// On quit: switches a switched headset back before the process ends.
pub(crate) fn release_on_exit() {
    if let Some(engine) = ENGINE.get() {
        engine.release_all();
    }
}

#[cfg(test)]
mod tests;
