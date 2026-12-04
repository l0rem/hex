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
//! goes exactly as without the lab, with the reason logged. A switch back
//! the plug-in has not carried out stays pending and is retried until the
//! headset reports A2DP or disappears; a new open on the same headset takes
//! a pending switch back over instead of waiting for it.
//!
//! `bluetoothd` brings the hands-free link up at its own cached call volume,
//! so the A2DP volume is read first (no switch when it cannot be) and written
//! back as equal left and right levels before the microphone starts; a switch
//! whose volume cannot be restored is undone. Through the link's settle
//! window Hex then only lowers a louder level `bluetoothd` pushes again:
//! any decrease (the user, Lower audio, or Mute while dictating) is kept.
//!
//! Ported from Airband (<https://tangled.org/kaeden.codes/airband>, commit
//! 889e28c; `BluetoothAudioHardware.swift`, `HighStereoTransitionEngine.swift`,
//! `StereoHFPVolumeController.swift`, `SystemAudioVolume.swift`), MIT License,
//! Copyright (c) 2026 Kaeden Murphy. See `THIRD_PARTY_NOTICES.md`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

mod core_audio;
mod link;
mod volume;

use link::{log_quality, paired_output, quality};

use volume::{
    IdleRestore, Restore, balance_centred, channel_levels, rebalance, set_output_volume,
    stable_volume,
};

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
    fn nominal_rate(&self, device: u32) -> Option<f64>;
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
    /// After `btfo` 1, how long the open waits for `tsco` (its whole budget).
    pub(crate) sco_wait: Duration,
    /// After `tsco`, before the input stream starts.
    pub(crate) after_sco: Duration,
    /// How long a restored volume may take to read back.
    pub(crate) restore_wait: Duration,
    /// How much longer a slow `tsco` is watched for, to restore the volume.
    pub(crate) late_sco_wait: Duration,
    /// After Hex's stream stops, how long to wait for the input to go idle.
    pub(crate) input_idle_wait: Duration,
    pub(crate) after_input_idle: Duration,
    /// After `btfo` 0, how long to wait for `tacl`.
    pub(crate) a2dp_wait: Duration,
    /// How often, and for how long, a switch back that did not happen is
    /// tried again.
    pub(crate) retry_interval: Duration,
    pub(crate) retry_for: Duration,
    /// How long quitting waits for a switch in progress.
    pub(crate) close_wait: Duration,
    /// When, after `tsco`, the restored volume is checked again.
    pub(crate) reasserts: [Duration; 3],
    /// A louder level this soon after `tsco` is `bluetoothd`, never the user.
    pub(crate) spike_window: Duration,
}

impl Timing {
    pub(crate) const DEFAULT: Self = Self {
        poll: Duration::from_millis(20),
        sco_wait: Duration::from_millis(1500),
        after_sco: Duration::from_millis(60),
        restore_wait: Duration::from_millis(200),
        late_sco_wait: Duration::from_secs(3),
        input_idle_wait: Duration::from_millis(300),
        after_input_idle: Duration::from_millis(60),
        a2dp_wait: Duration::from_millis(1000),
        retry_interval: Duration::from_secs(1),
        retry_for: Duration::from_secs(30 * 60),
        close_wait: Duration::from_secs(2),
        reasserts: [
            Duration::from_millis(250),
            Duration::from_millis(600),
            Duration::from_millis(950),
        ],
        spike_window: Duration::from_millis(400),
    };
}

/// Where Hex's switch of a headset stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    /// At least one Hex stream holds it in Stereo HFP.
    Held,
    /// Hex's last stream closed; waiting to send `btfo` 0.
    Releasing,
    /// `btfo` 0 was sent; waiting for `tacl`.
    Sent,
    /// The switch back did not happen yet (the microphone was busy, or the
    /// plug-in ignored it); retried until `tacl` or the headset is gone.
    Pending,
}

/// The headset Hex switched to Stereo HFP and has not seen return to A2DP.
#[derive(Debug)]
struct Engaged {
    serial: u64,
    output: u32,
    input: u32,
    /// Hex streams open on it.
    holds: usize,
    phase: Phase,
    /// Bumped by each release attempt and by a reopen taking it back, so a
    /// superseded attempt stops.
    ticket: u64,
    /// Whether left and right were level before the switch.
    centred: bool,
}

#[derive(Debug, Default)]
struct State {
    engaged: Option<Engaged>,
    serial: u64,
    /// Quitting: no new switch is admitted.
    closed: bool,
}

/// How one release attempt ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Attempt {
    /// Back in A2DP, or the headset is gone.
    Done,
    /// Still to do; tried again later.
    Pending,
    /// A reopen or quit took the record over.
    Superseded,
}

/// What an open finds of an earlier switch.
enum Reuse {
    Hold(u64),
    Fallback,
    Fresh,
}

fn fallback(output: u32, reason: &'static str) {
    tracing::info!(
        output,
        reason,
        "stereo hfp: opening the microphone in call audio"
    );
}

pub(crate) struct Engine<H: Hardware> {
    hardware: H,
    timing: Timing,
    /// Releases, retries, and volume re-asserts run on their own threads
    /// (tests run them inline and drive retries by hand).
    background: bool,
    state: Mutex<State>,
}

/// Keeps a switched headset in Stereo HFP while one Hex stream uses it;
/// dropping it (after the stream stopped) lets the last one switch back.
pub(crate) struct EngineHold<H: Hardware> {
    engine: Option<Arc<Engine<H>>>,
    serial: u64,
}

impl<H: Hardware> EngineHold<H> {
    /// Switches back on this thread, before the caller opens anything.
    fn release_now(mut self) {
        if let Some(engine) = self.engine.take() {
            engine.release(self.serial);
        }
    }
}

impl<H: Hardware> Drop for EngineHold<H> {
    fn drop(&mut self) {
        let Some(engine) = self.engine.take() else {
            return;
        };
        let serial = self.serial;
        Arc::clone(&engine).run("hex-stereo-hfp-release", move || {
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

    fn hold(self: &Arc<Self>, serial: u64) -> EngineHold<H> {
        EngineHold {
            engine: Some(Arc::clone(self)),
            serial,
        }
    }

    /// Switches the headset whose input has `input_uid` to Stereo HFP when it
    /// can, before its input stream opens; `None` leaves the open as it was.
    /// Stops before switching once `cancelled`, and admits nothing once
    /// [`Self::close`] ran.
    pub(crate) fn engage(
        self: &Arc<Self>,
        input_uid: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<EngineHold<H>> {
        let hardware = &self.hardware;
        let (input, output) = paired_output(hardware, input_uid)?;
        if !hardware.supports_stereo_hfp(output) {
            fallback(output, "the headset does not offer Stereo HFP");
            return None;
        }
        let mut state = self.lock();
        if state.closed || cancelled() {
            return None;
        }
        match self.reuse(&mut state, output) {
            Reuse::Hold(serial) => return Some(self.hold(serial)),
            Reuse::Fallback => return None,
            Reuse::Fresh => {}
        }
        match hardware.profile(output) {
            Some(A2DP) => {}
            Some(SCO) => {
                fallback(
                    output,
                    "the headset is already in a call (another app's microphone)",
                );
                return None;
            }
            _ => {
                fallback(output, "the headset is not in A2DP");
                return None;
            }
        }
        if hardware.is_running_somewhere(output) {
            fallback(
                output,
                "audio is playing on the headset; switching now would only reach 24 kHz",
            );
            return None;
        }
        let Some(target) = stable_volume(hardware, output) else {
            fallback(output, "the headset's volume cannot be read to restore it");
            return None;
        };
        let centred = balance_centred(hardware, output);
        if !hardware.set_format(output, FORMAT_STEREO_HFP) {
            fallback(output, "the headset refused the switch");
            return None;
        }
        state.serial += 1;
        let serial = state.serial;
        state.engaged = Some(Engaged {
            serial,
            output,
            input,
            holds: 1,
            phase: Phase::Held,
            ticket: 0,
            centred,
        });
        let hold = self.hold(serial);
        let in_sco = || hardware.profile(output) == Some(SCO);
        poll(self.timing.poll, self.timing.sco_wait, || {
            cancelled() || in_sco()
        });
        if cancelled() {
            // Nothing opens the microphone, so the switch back is accepted.
            drop(state);
            drop(hold);
            return None;
        }
        if !in_sco() {
            tracing::info!(
                output,
                "stereo hfp: the headset has not reported stereo hands-free audio yet; its volume is restored when it does"
            );
            drop(state);
            self.spawn_settle(output, serial, target, None);
            return Some(hold);
        }
        let Some(restore) = self.first_restore(output, target) else {
            tracing::warn!(
                output,
                "stereo hfp: could not restore the headset's volume after the switch; switching back"
            );
            drop(state);
            hold.release_now();
            return None;
        };
        std::thread::sleep(self.timing.after_sco);
        log_quality(output, quality(hardware.nominal_rate(output)));
        drop(state);
        self.spawn_settle(output, serial, target, Some(restore));
        Some(hold)
    }

    /// An open on a headset Hex already switched: shares a held switch, takes
    /// back one waiting to switch back, and falls back while `btfo` 0 is in
    /// flight rather than waiting for it.
    fn reuse(&self, state: &mut State, output: u32) -> Reuse {
        let Some(engaged) = state.engaged.as_mut() else {
            return Reuse::Fresh;
        };
        if engaged.output != output {
            fallback(output, "Hex has another headset switched");
            return Reuse::Fallback;
        }
        let profile = self.hardware.profile(output);
        match (engaged.phase, profile) {
            (Phase::Sent, _) => {
                fallback(output, "the headset is still switching back to A2DP");
                Reuse::Fallback
            }
            (_, Some(SCO)) => {
                engaged.holds += 1;
                if engaged.phase != Phase::Held {
                    engaged.phase = Phase::Held;
                    engaged.ticket += 1;
                }
                Reuse::Hold(engaged.serial)
            }
            // It left Stereo HFP without Hex (it reconnected): earlier holds
            // no longer own it.
            _ => {
                state.engaged = None;
                Reuse::Fresh
            }
        }
    }

    /// At `tsco`: whatever the output shows is `bluetoothd`'s cached call
    /// volume, so the A2DP level goes back now. `None` when it cannot be
    /// read or written.
    fn first_restore(&self, output: u32, target: f32) -> Option<IdleRestore> {
        let hardware = &self.hardware;
        let levels = channel_levels(hardware, output);
        if levels.is_empty() {
            return None;
        }
        let restore = IdleRestore::new(target, &levels, Instant::now());
        if restore.stale.is_empty() {
            return Some(restore);
        }
        let written = set_output_volume(hardware, output, target, SCO)
            && poll(self.timing.poll, self.timing.restore_wait, || {
                restore.reached(&channel_levels(hardware, output))
            });
        written.then_some(restore)
    }

    fn spawn_settle(
        self: &Arc<Self>,
        output: u32,
        serial: u64,
        target: f32,
        restore: Option<IdleRestore>,
    ) {
        let engine = Arc::clone(self);
        Arc::clone(self).run("hex-stereo-hfp-volume", move || {
            engine.settle(output, serial, target, restore);
        });
    }

    fn held(&self, state: &State, serial: u64) -> bool {
        state
            .engaged
            .as_ref()
            .is_some_and(|engaged| engaged.serial == serial && engaged.phase == Phase::Held)
    }

    /// Restores the volume of a late `tsco`, then lowers any louder level
    /// `bluetoothd` pushes through its settle window, stopping once someone
    /// else changes it or the switch is released.
    fn settle(&self, output: u32, serial: u64, target: f32, restore: Option<IdleRestore>) {
        let hardware = &self.hardware;
        let mut restore = match restore {
            Some(restore) => restore,
            None => {
                poll(self.timing.poll, self.timing.late_sco_wait, || {
                    !self.held(&self.lock(), serial) || hardware.profile(output) == Some(SCO)
                });
                let state = self.lock();
                if !self.held(&state, serial) || hardware.profile(output) != Some(SCO) {
                    return;
                }
                match self.first_restore(output, target) {
                    Some(restore) => {
                        log_quality(output, quality(hardware.nominal_rate(output)));
                        restore
                    }
                    None => {
                        tracing::warn!(
                            output,
                            "stereo hfp: could not restore the headset's volume after a late switch"
                        );
                        return;
                    }
                }
            }
        };
        for delay in self.timing.reasserts {
            let due = restore.applied_at + delay;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let state = self.lock();
            if !self.held(&state, serial) || hardware.profile(output) != Some(SCO) {
                return;
            }
            let levels = channel_levels(hardware, output);
            match restore.observe(&levels, Instant::now(), self.timing.spike_window) {
                Restore::Write => {
                    set_output_volume(hardware, output, restore.target, SCO);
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
    fn release(self: &Arc<Self>, serial: u64) {
        let ticket = {
            let mut state = self.lock();
            let Some(engaged) = state
                .engaged
                .as_mut()
                .filter(|engaged| engaged.serial == serial && engaged.holds > 0)
            else {
                return;
            };
            engaged.holds -= 1;
            if engaged.holds > 0 {
                return;
            }
            engaged.phase = Phase::Releasing;
            engaged.ticket += 1;
            engaged.ticket
        };
        if self.attempt_release(serial, ticket) == Attempt::Pending {
            self.schedule_retry(serial, ticket);
        }
    }

    /// The headset of a release attempt that is still current.
    fn releasing(state: &State, serial: u64, ticket: u64) -> Option<(u32, u32)> {
        state
            .engaged
            .as_ref()
            .filter(|engaged| {
                engaged.serial == serial
                    && engaged.ticket == ticket
                    && engaged.holds == 0
                    && engaged.phase != Phase::Held
            })
            .map(|engaged| (engaged.output, engaged.input))
    }

    /// Sends `btfo` 0 once the input is idle and keeps the record until the
    /// headset reports A2DP or is gone. The lock is let go while waiting, so
    /// a reopen can take the switch back over.
    fn attempt_release(&self, serial: u64, ticket: u64) -> Attempt {
        let hardware = &self.hardware;
        let Some((output, input)) = Self::releasing(&self.lock(), serial, ticket) else {
            return Attempt::Superseded;
        };
        let idle = poll(self.timing.poll, self.timing.input_idle_wait, || {
            !hardware.is_running_somewhere(input)
        });
        if idle {
            std::thread::sleep(self.timing.after_input_idle);
        }
        let mut state = self.lock();
        if Self::releasing(&state, serial, ticket).is_none() {
            return Attempt::Superseded;
        }
        // `btfo` 0 goes out even when the headset reads A2DP: a switch to
        // Stereo HFP may still be on its way.
        if !hardware.is_alive(output) {
            self.finish(&mut state);
            return Attempt::Done;
        }
        let engaged = state.engaged.as_mut().expect("checked above");
        if !idle {
            engaged.phase = Phase::Pending;
            tracing::info!(
                output,
                "stereo hfp: the microphone is still in use (another app?); switching back once it is free"
            );
            return Attempt::Pending;
        }
        if !hardware.set_format(output, FORMAT_A2DP) {
            engaged.phase = Phase::Pending;
            tracing::warn!(
                output,
                "stereo hfp: the headset refused the switch back; retrying"
            );
            return Attempt::Pending;
        }
        engaged.phase = Phase::Sent;
        drop(state);
        let back = poll(self.timing.poll, self.timing.a2dp_wait, || {
            !hardware.is_alive(output) || hardware.profile(output) == Some(A2DP)
        });
        let mut state = self.lock();
        if Self::releasing(&state, serial, ticket).is_none() {
            return Attempt::Superseded;
        }
        if back {
            self.finish(&mut state);
            return Attempt::Done;
        }
        if let Some(engaged) = state.engaged.as_mut() {
            engaged.phase = Phase::Pending;
        }
        tracing::warn!(
            output,
            "stereo hfp: the headset did not return to A2DP in time; retrying"
        );
        Attempt::Pending
    }

    /// The headset is back in A2DP or gone: forget it, re-centring a balance
    /// the switch skewed.
    fn finish(&self, state: &mut State) {
        let Some(engaged) = state.engaged.take() else {
            return;
        };
        let hardware = &self.hardware;
        let output = engaged.output;
        if !hardware.is_alive(output) {
            return;
        }
        tracing::info!(output, "stereo hfp: the headset is back in A2DP");
        if engaged.centred && hardware.profile(output) == Some(A2DP) {
            rebalance(hardware, output, A2DP);
        }
    }

    fn schedule_retry(self: &Arc<Self>, serial: u64, ticket: u64) {
        if !self.background {
            return;
        }
        let engine = Arc::clone(self);
        Arc::clone(self).run("hex-stereo-hfp-retry", move || {
            let give_up = Instant::now() + engine.timing.retry_for;
            while Instant::now() < give_up {
                std::thread::sleep(engine.timing.retry_interval);
                if engine.attempt_release(serial, ticket) != Attempt::Pending {
                    return;
                }
            }
            let mut state = engine.lock();
            if let Some((output, _)) = Self::releasing(&state, serial, ticket) {
                tracing::warn!(output, "stereo hfp: gave up switching the headset back");
                state.engaged = None;
            }
        });
    }

    /// One more try at a pending switch back (the retry thread's step).
    #[cfg(test)]
    pub(crate) fn retry_pending(&self) -> Attempt {
        let current = self.lock().engaged.as_ref().map(|e| (e.serial, e.ticket));
        match current {
            Some((serial, ticket)) => self.attempt_release(serial, ticket),
            None => Attempt::Superseded,
        }
    }

    /// Quitting: admits no new switch, then switches back whatever Hex
    /// switched and waits for A2DP. Waits at most `close_wait` for a switch
    /// in progress.
    pub(crate) fn close(&self) {
        let give_up = Instant::now() + self.timing.close_wait;
        let mut state = loop {
            match self.state.try_lock() {
                Ok(state) => break state,
                Err(TryLockError::Poisoned(error)) => break error.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < give_up => {
                    std::thread::sleep(self.timing.poll);
                }
                Err(TryLockError::WouldBlock) => {
                    tracing::warn!("stereo hfp: a switch was still in progress at quit");
                    return;
                }
            }
        };
        state.closed = true;
        let Some(engaged) = state.engaged.as_mut() else {
            return;
        };
        engaged.holds = 0;
        engaged.phase = Phase::Releasing;
        engaged.ticket += 1;
        let (serial, ticket, output) = (engaged.serial, engaged.ticket, engaged.output);
        drop(state);
        if self.attempt_release(serial, ticket) == Attempt::Pending {
            tracing::warn!(
                output,
                "stereo hfp: the headset could not be switched back before quitting"
            );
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

/// The switch for the real headset.
pub(crate) type Hold = EngineHold<core_audio::CoreAudio>;

static ENGINE: OnceLock<Arc<Engine<core_audio::CoreAudio>>> = OnceLock::new();

fn engine() -> &'static Arc<Engine<core_audio::CoreAudio>> {
    ENGINE.get_or_init(|| Arc::new(Engine::new(core_audio::CoreAudio, Timing::DEFAULT, true)))
}

/// Labs › Keep AirPods in stereo: switches the headset behind the input
/// `input_uid` to Stereo HFP before Hex's stream on it opens, when the lab is
/// on, macOS is 26 or later, and the headset supports it. Blocks for up to
/// the plug-in's switch (about a second), so it runs on the opener thread;
/// stops before switching once `cancelled` is set.
pub(crate) fn engage(input_uid: &str, cancelled: Option<&AtomicBool>) -> Option<Hold> {
    if !crate::labs::airpods_stereo_hfp() {
        return None;
    }
    if !core_audio::system_supported() {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::info!("stereo hfp: needs macOS 26 or later; opening in call audio");
        }
        return None;
    }
    let cancelled = || cancelled.is_some_and(|flag| flag.load(Ordering::Acquire));
    engine().engage(input_uid, &cancelled)
}

/// On quit (both the drain and its deadline): admits no new switch and
/// switches a switched headset back before the process ends.
pub(crate) fn release_on_exit() {
    engine().close();
}

#[cfg(test)]
mod tests;
