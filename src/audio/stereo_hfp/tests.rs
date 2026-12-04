//! A fake headset stands in for CoreAudio: no device is opened or played.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::link::Quality;
use super::volume::IdleRestore;
use super::*;

const INPUT: u32 = 10;
const OUTPUT: u32 = 11;
const INPUT_UID: &str = "00-11-22-33-44-55:input";

struct Headset {
    profile: u32,
    supported: bool,
    alive: bool,
    output_running: bool,
    /// Some app's input runs on the headset; like the plug-in, the fake
    /// acknowledges `btfo` 0 then and ignores it.
    input_running: bool,
    related: bool,
    refuse_format: bool,
    refuse_right: bool,
    /// `btfo` 0 requests acknowledged but ignored even with the input idle.
    ignore_a2dp: usize,
    /// Profile reads after `btfo` 1 before `tsco` arrives.
    sco_after_reads: usize,
    pending_sco: Option<usize>,
    /// Profile reads after `btfo` 0 before `tacl` arrives.
    a2dp_after_reads: usize,
    pending_a2dp: Option<usize>,
    rate: Option<f64>,
    /// The call volume `bluetoothd` pushes when `tsco` comes up.
    cached_call_volume: Option<f32>,
    /// Left and right after the switch back.
    skew_on_a2dp: Option<(f32, f32)>,
    volumes: HashMap<Control, f32>,
    settable: HashSet<Control>,
    formats: Vec<u32>,
    writes: Vec<(Control, f32)>,
}

impl Default for Headset {
    fn default() -> Self {
        Self {
            profile: A2DP,
            supported: true,
            alive: true,
            output_running: false,
            input_running: false,
            related: true,
            refuse_format: false,
            refuse_right: false,
            ignore_a2dp: 0,
            sco_after_reads: 2,
            pending_sco: None,
            a2dp_after_reads: 0,
            pending_a2dp: None,
            rate: Some(48_000.0),
            cached_call_volume: Some(0.9),
            skew_on_a2dp: None,
            volumes: HashMap::from([
                (Control::VirtualMain, 0.5),
                (Control::Left, 0.5),
                (Control::Right, 0.5),
            ]),
            settable: HashSet::from([Control::Left, Control::Right, Control::VirtualMain]),
            formats: Vec::new(),
            writes: Vec::new(),
        }
    }
}

impl Headset {
    fn set_all(&mut self, level: f32) {
        for value in self.volumes.values_mut() {
            *value = level;
        }
    }

    fn enter_a2dp(&mut self) {
        self.profile = A2DP;
        if let Some((left, right)) = self.skew_on_a2dp {
            self.volumes.insert(Control::Left, left);
            self.volumes.insert(Control::Right, right);
        }
    }
}

#[derive(Default)]
struct Fake(Mutex<Headset>);

impl Fake {
    fn with(edit: impl FnOnce(&mut Headset)) -> Self {
        let mut headset = Headset::default();
        edit(&mut headset);
        Self(Mutex::new(headset))
    }

    fn headset(&self) -> std::sync::MutexGuard<'_, Headset> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl Hardware for Fake {
    fn device_for_uid(&self, uid: &str) -> Option<u32> {
        match uid {
            INPUT_UID => Some(INPUT),
            "00-11-22-33-44-55:output" => Some(OUTPUT),
            _ => None,
        }
    }

    fn related_devices(&self, device: u32) -> Vec<u32> {
        if device == INPUT && self.headset().related {
            vec![INPUT, OUTPUT]
        } else {
            Vec::new()
        }
    }

    fn is_bluetooth(&self, _device: u32) -> bool {
        true
    }

    fn has_output(&self, device: u32) -> bool {
        device == OUTPUT
    }

    fn is_alive(&self, _device: u32) -> bool {
        self.headset().alive
    }

    fn is_running_somewhere(&self, device: u32) -> bool {
        let headset = self.headset();
        if device == OUTPUT {
            headset.output_running
        } else {
            headset.input_running
        }
    }

    fn supports_stereo_hfp(&self, device: u32) -> bool {
        device == OUTPUT && self.headset().supported
    }

    fn profile(&self, device: u32) -> Option<u32> {
        if device != OUTPUT {
            return None;
        }
        let mut headset = self.headset();
        match headset.pending_sco {
            Some(0) => {
                headset.pending_sco = None;
                headset.profile = SCO;
                if let Some(level) = headset.cached_call_volume {
                    headset.set_all(level);
                }
            }
            Some(reads) => headset.pending_sco = Some(reads - 1),
            None => {}
        }
        match headset.pending_a2dp {
            Some(0) => {
                headset.pending_a2dp = None;
                headset.enter_a2dp();
            }
            Some(reads) => headset.pending_a2dp = Some(reads - 1),
            None => {}
        }
        Some(headset.profile)
    }

    fn nominal_rate(&self, _device: u32) -> Option<f64> {
        self.headset().rate
    }

    fn set_format(&self, _device: u32, format: u32) -> bool {
        let mut headset = self.headset();
        headset.formats.push(format);
        if headset.refuse_format {
            return false;
        }
        if format == FORMAT_STEREO_HFP && headset.profile == A2DP {
            headset.pending_sco = Some(headset.sco_after_reads);
        } else if format == FORMAT_A2DP {
            if headset.input_running {
                return true;
            }
            if headset.ignore_a2dp > 0 {
                headset.ignore_a2dp -= 1;
                return true;
            }
            headset.pending_sco = None;
            if headset.a2dp_after_reads > 0 {
                headset.pending_a2dp = Some(headset.a2dp_after_reads);
            } else {
                headset.enter_a2dp();
            }
        }
        true
    }

    fn volume(&self, _device: u32, control: Control) -> Option<f32> {
        self.headset().volumes.get(&control).copied()
    }

    fn volume_settable(&self, _device: u32, control: Control) -> bool {
        self.headset().settable.contains(&control)
    }

    fn set_volume(&self, _device: u32, control: Control, volume: f32) -> bool {
        let mut headset = self.headset();
        headset.writes.push((control, volume));
        if !headset.settable.contains(&control)
            || (control == Control::Right && headset.refuse_right)
        {
            return false;
        }
        headset.volumes.insert(control, volume);
        // Like CoreAudio, the virtual main volume follows the channels and
        // setting it moves both.
        match control {
            Control::Left | Control::Right => {
                let left = headset.volumes.get(&Control::Left).copied();
                let right = headset.volumes.get(&Control::Right).copied();
                if let (Some(left), Some(right)) = (left, right)
                    && headset.volumes.contains_key(&Control::VirtualMain)
                {
                    headset
                        .volumes
                        .insert(Control::VirtualMain, (left + right) * 0.5);
                }
            }
            Control::VirtualMain => {
                for channel in [Control::Left, Control::Right] {
                    if headset.volumes.contains_key(&channel) {
                        headset.volumes.insert(channel, volume);
                    }
                }
            }
            Control::Main => {}
        }
        true
    }
}

const FAST: Timing = Timing {
    poll: Duration::from_millis(1),
    sco_wait: Duration::from_millis(200),
    after_sco: Duration::ZERO,
    restore_wait: Duration::from_millis(20),
    late_sco_wait: Duration::from_millis(500),
    input_idle_wait: Duration::from_millis(5),
    after_input_idle: Duration::ZERO,
    a2dp_wait: Duration::from_millis(50),
    retry_interval: Duration::from_millis(5),
    retry_for: Duration::from_secs(5),
    close_wait: Duration::from_secs(2),
    reasserts: [Duration::ZERO; 3],
    spike_window: Duration::from_secs(60),
};

const NEVER: &dyn Fn() -> bool = &|| false;

fn engine(fake: Fake) -> Arc<Engine<Fake>> {
    Arc::new(Engine::new(fake, FAST, false))
}

fn background(fake: Fake, timing: Timing) -> Arc<Engine<Fake>> {
    Arc::new(Engine::new(fake, timing, true))
}

fn formats(engine: &Engine<Fake>) -> Vec<u32> {
    engine.hardware.headset().formats.clone()
}

fn level(engine: &Engine<Fake>, control: Control) -> f32 {
    engine.hardware.headset().volumes[&control]
}

fn profile(engine: &Engine<Fake>) -> u32 {
    engine.hardware.headset().profile
}

fn phase(engine: &Engine<Fake>) -> Option<Phase> {
    engine.lock().engaged.as_ref().map(|engaged| engaged.phase)
}

/// Waits (bounded) for a background thread to get the fake to `done`.
fn eventually(engine: &Engine<Fake>, done: impl Fn(&Headset) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if done(&engine.hardware.headset()) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

#[test]
fn idle_supported_airpods_switch_to_stereo_hfp_and_back_on_release() {
    let engine = engine(Fake::default());
    let hold = engine
        .engage(INPUT_UID, NEVER)
        .expect("an idle supported headset switches");
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    assert_eq!(profile(&engine), SCO);

    drop(hold);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    assert_eq!(profile(&engine), A2DP);
    assert!(engine.lock().engaged.is_none());
}

#[test]
fn the_a2dp_volume_goes_back_over_bluetoothds_cached_call_volume_with_left_equal_to_right() {
    let engine = engine(Fake::default());
    let _hold = engine.engage(INPUT_UID, NEVER).unwrap();
    assert_eq!(level(&engine, Control::Left), 0.5);
    assert_eq!(level(&engine, Control::Right), 0.5);
    let writes = engine.hardware.headset().writes.clone();
    assert!(writes.contains(&(Control::Left, 0.5)) && writes.contains(&(Control::Right, 0.5)));
    assert!(writes.iter().all(|&(_, value)| value == 0.5), "{writes:?}");
}

#[test]
fn a_near_silent_headset_never_keeps_a_loud_cached_call_volume() {
    let engine = engine(Fake::with(|headset| headset.set_all(0.01)));
    let _hold = engine.engage(INPUT_UID, NEVER).unwrap();
    assert_eq!(profile(&engine), SCO);
    for control in [Control::VirtualMain, Control::Left, Control::Right] {
        assert_eq!(level(&engine, control), 0.01, "{control:?}");
    }
}

#[test]
fn a_headset_whose_volume_cannot_be_read_is_never_switched() {
    let engine = engine(Fake::with(|headset| headset.volumes.clear()));
    assert!(engine.engage(INPUT_UID, NEVER).is_none());
    assert!(formats(&engine).is_empty());
}

#[test]
fn a_switch_whose_volume_cannot_be_restored_is_undone_before_the_microphone_opens() {
    let engine = engine(Fake::with(|headset| headset.settable.clear()));
    assert!(engine.engage(INPUT_UID, NEVER).is_none());
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    assert_eq!(profile(&engine), A2DP);
    assert!(engine.lock().engaged.is_none());
}

#[test]
fn a_late_tsco_still_gets_its_volume_restored() {
    let engine = Arc::new(Engine::new(
        Fake::with(|headset| headset.sco_after_reads = 40),
        Timing {
            sco_wait: Duration::from_millis(2),
            ..FAST
        },
        false,
    ));
    let _hold = engine
        .engage(INPUT_UID, NEVER)
        .expect("btfo 1 was accepted");
    assert_eq!(profile(&engine), SCO);
    assert_eq!(level(&engine, Control::Left), 0.5);
    assert_eq!(level(&engine, Control::Right), 0.5);
}

#[test]
fn an_early_decrease_or_mute_is_kept_with_production_timing() {
    for lowered in [0.0, 0.3] {
        let engine = background(Fake::default(), Timing::DEFAULT);
        let _hold = engine.engage(INPUT_UID, NEVER).unwrap();
        // Inside the 400 ms window: Mute while dictating, or the user.
        std::thread::sleep(Duration::from_millis(100));
        let writes_before = {
            let mut headset = engine.hardware.headset();
            headset.set_all(lowered);
            headset.writes.len()
        };
        std::thread::sleep(Duration::from_millis(1200));
        let headset = engine.hardware.headset();
        assert_eq!(headset.writes.len(), writes_before, "{lowered}");
        assert_eq!(headset.volumes[&Control::Left], lowered);
    }
}

#[test]
fn a_louder_push_from_bluetoothd_is_still_lowered_with_production_timing() {
    let engine = background(Fake::default(), Timing::DEFAULT);
    let _hold = engine.engage(INPUT_UID, NEVER).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    engine.hardware.headset().set_all(0.9);
    assert!(eventually(&engine, |headset| {
        headset.volumes[&Control::Left] == 0.5 && headset.volumes[&Control::Right] == 0.5
    }));
}

#[test]
fn the_idle_restore_only_lowers_and_stops_once_someone_else_changes_it() {
    let window = Duration::from_millis(400);
    let start = Instant::now();
    let mut restore = IdleRestore::new(0.5, &[0.8, 0.8], start);
    assert_eq!(restore.stale, [0.8, 0.8]);

    assert_eq!(restore.observe(&[0.5, 0.5], start, window), Restore::Leave);
    // Any decrease, even to zero or inside the window, is kept.
    let early = start + Duration::from_millis(50);
    assert_eq!(
        restore.observe(&[0.0], early, window),
        Restore::UserTookOver
    );
    assert_eq!(
        restore.observe(&[0.3, 0.5], early, window),
        Restore::UserTookOver
    );
    // A louder level inside the window is bluetoothd, and remembered.
    let inside = start + Duration::from_millis(200);
    assert_eq!(restore.observe(&[0.7], inside, window), Restore::Write);
    let late = start + Duration::from_millis(900);
    assert_eq!(restore.observe(&[0.7], late, window), Restore::Write);
    assert_eq!(restore.observe(&[0.8, 0.8], late, window), Restore::Write);
    // A new louder level after the window is the user's.
    assert_eq!(restore.observe(&[0.6], late, window), Restore::UserTookOver);
}

#[test]
fn headsets_it_cannot_switch_cleanly_open_exactly_as_without_the_lab() {
    type Case = (&'static str, fn(&mut Headset));
    let cases: [Case; 5] = [
        ("unsupported", |h| h.supported = false),
        ("audio playing", |h| h.output_running = true),
        ("another app's call", |h| h.profile = SCO),
        ("LE audio", |h| h.profile = u32::from_be_bytes(*b"tlea")),
        ("refused", |h| h.refuse_format = true),
    ];
    for (name, edit) in cases {
        let engine = engine(Fake::with(edit));
        assert!(engine.engage(INPUT_UID, NEVER).is_none(), "{name}");
        assert!(formats(&engine).iter().all(|&f| f != FORMAT_A2DP), "{name}");
        assert!(engine.hardware.headset().writes.is_empty(), "{name}");
        assert!(engine.lock().engaged.is_none(), "{name}");
    }
    let engine = engine(Fake::default());
    assert!(engine.engage("built-in microphone", NEVER).is_none());
    assert!(formats(&engine).is_empty());
}

#[test]
fn the_last_of_several_streams_switches_back() {
    let engine = engine(Fake::default());
    let first = engine.engage(INPUT_UID, NEVER).unwrap();
    let second = engine.engage(INPUT_UID, NEVER).unwrap();
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    drop(first);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    drop(second);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
}

#[test]
fn a_headset_that_left_stereo_hfp_on_its_own_is_switched_afresh_and_old_holds_let_go() {
    let engine = engine(Fake::default());
    let stale = engine.engage(INPUT_UID, NEVER).unwrap();
    engine.hardware.headset().profile = A2DP; // reconnected
    let fresh = engine.engage(INPUT_UID, NEVER).unwrap();
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_STEREO_HFP]);
    drop(stale);
    assert_eq!(
        formats(&engine).len(),
        2,
        "a stale hold does not switch back"
    );
    drop(fresh);
    assert_eq!(formats(&engine).last(), Some(&FORMAT_A2DP));
}

#[test]
fn a_switch_back_ignored_while_the_microphone_is_busy_stays_pending_until_it_is_free() {
    let engine = engine(Fake::default());
    let hold = engine.engage(INPUT_UID, NEVER).unwrap();
    // A call app opened the microphone too.
    engine.hardware.headset().input_running = true;
    drop(hold);
    assert_eq!(profile(&engine), SCO);
    assert_eq!(phase(&engine), Some(Phase::Pending));
    assert_eq!(engine.retry_pending(), Attempt::Pending);
    assert_eq!(profile(&engine), SCO);

    engine.hardware.headset().input_running = false;
    assert_eq!(engine.retry_pending(), Attempt::Done);
    assert_eq!(profile(&engine), A2DP);
    assert!(engine.lock().engaged.is_none());
}

#[test]
fn an_acknowledged_but_ignored_switch_back_is_retried_until_a2dp() {
    let engine = engine(Fake::with(|headset| headset.ignore_a2dp = 1));
    drop(engine.engage(INPUT_UID, NEVER).unwrap());
    assert_eq!(profile(&engine), SCO);
    assert_eq!(phase(&engine), Some(Phase::Pending));
    assert_eq!(engine.retry_pending(), Attempt::Done);
    assert_eq!(profile(&engine), A2DP);
}

#[test]
fn a_pending_switch_back_is_retried_in_the_background() {
    let engine = background(Fake::default(), FAST);
    let hold = engine.engage(INPUT_UID, NEVER).unwrap();
    engine.hardware.headset().input_running = true;
    drop(hold);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(profile(&engine), SCO);
    engine.hardware.headset().input_running = false;
    assert!(eventually(&engine, |headset| headset.profile == A2DP));
}

#[test]
fn a_skewed_balance_is_recentred_on_the_quieter_channel_unless_the_user_set_it() {
    let engine = engine(Fake::with(|headset| {
        headset.skew_on_a2dp = Some((0.3, 0.5));
    }));
    drop(engine.engage(INPUT_UID, NEVER).unwrap());
    assert_eq!(level(&engine, Control::Left), 0.3);
    assert_eq!(level(&engine, Control::Right), 0.3);

    let engine = self::engine(Fake::with(|headset| {
        headset.volumes.insert(Control::Left, 0.2);
        headset.skew_on_a2dp = Some((0.2, 0.5));
        headset.cached_call_volume = None;
    }));
    drop(engine.engage(INPUT_UID, NEVER).unwrap());
    assert_eq!(level(&engine, Control::Left), 0.2);
    assert_eq!(level(&engine, Control::Right), 0.5);
}

#[test]
fn quitting_switches_back_and_admits_no_new_switch() {
    let engine = engine(Fake::default());
    let hold = engine.engage(INPUT_UID, NEVER).unwrap();
    engine.close();
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    assert_eq!(profile(&engine), A2DP);
    drop(hold);
    assert!(engine.engage(INPUT_UID, NEVER).is_none());
    assert_eq!(formats(&engine).len(), 2);
}

#[test]
fn quit_racing_an_open_leaves_the_headset_in_a2dp() {
    let engine = background(Fake::with(|headset| headset.sco_after_reads = 60), FAST);
    let opener = {
        let engine = Arc::clone(&engine);
        std::thread::spawn(move || engine.engage(INPUT_UID, NEVER).is_some())
    };
    std::thread::sleep(Duration::from_millis(5));
    engine.close();
    let _ = opener.join().unwrap();
    assert!(engine.engage(INPUT_UID, NEVER).is_none());
    assert!(eventually(&engine, |headset| headset.profile == A2DP));
}

#[test]
fn a_cancelled_open_never_switches_and_one_cancelled_mid_switch_switches_back() {
    let engine = engine(Fake::default());
    assert!(engine.engage(INPUT_UID, &|| true).is_none());
    assert!(formats(&engine).is_empty());

    let engine = self::engine(Fake::with(|headset| headset.sco_after_reads = 20));
    let checks = AtomicUsize::new(0);
    let cancel_mid_switch = || checks.fetch_add(1, Ordering::Relaxed) >= 3;
    assert!(engine.engage(INPUT_UID, &cancel_mid_switch).is_none());
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    assert!(engine.lock().engaged.is_none());
}

#[test]
fn a_quick_reopen_takes_back_a_pending_switch_back_without_waiting() {
    let engine = background(
        Fake::default(),
        Timing {
            input_idle_wait: Duration::from_millis(500),
            ..FAST
        },
    );
    let hold = engine.engage(INPUT_UID, NEVER).unwrap();
    // The closing stream's input has not stopped yet.
    engine.hardware.headset().input_running = true;
    drop(hold);
    std::thread::sleep(Duration::from_millis(20));
    let started = Instant::now();
    let reopened = engine.engage(INPUT_UID, NEVER).expect("taken back");
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    assert_eq!(phase(&engine), Some(Phase::Held));

    engine.hardware.headset().input_running = false;
    drop(reopened);
    assert!(eventually(&engine, |headset| headset.profile == A2DP));
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
}

#[test]
fn a_reopen_while_the_switch_back_is_in_flight_opens_in_call_audio_at_once() {
    let engine = background(
        Fake::with(|headset| headset.a2dp_after_reads = 5_000),
        Timing {
            a2dp_wait: Duration::from_secs(2),
            ..FAST
        },
    );
    drop(engine.engage(INPUT_UID, NEVER).unwrap());
    assert!(eventually(&engine, |headset| headset.formats.len() == 2));
    let started = Instant::now();
    assert!(engine.engage(INPUT_UID, NEVER).is_none());
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn the_link_quality_comes_from_the_output_rate() {
    assert_eq!(quality(Some(48_000.0)), Quality::High);
    assert_eq!(quality(Some(24_000.0)), Quality::Low);
    assert_eq!(quality(Some(16_000.0)), Quality::Mono);
    assert_eq!(quality(None), Quality::Unknown);
    // A 24 kHz link still opens; the switch is kept rather than retried.
    let engine = engine(Fake::with(|headset| headset.rate = Some(24_000.0)));
    assert!(engine.engage(INPUT_UID, NEVER).is_some());
}

#[test]
fn the_output_is_found_from_related_devices_then_the_uid_twin_then_the_input_itself() {
    let fake = Fake::default();
    assert_eq!(paired_output(&fake, INPUT_UID), Some((INPUT, OUTPUT)));
    let fake = Fake::with(|headset| headset.related = false);
    assert_eq!(paired_output(&fake, INPUT_UID), Some((INPUT, OUTPUT)));

    struct Unified;
    impl Hardware for Unified {
        fn device_for_uid(&self, uid: &str) -> Option<u32> {
            (uid == "unified").then_some(7)
        }
        fn related_devices(&self, _: u32) -> Vec<u32> {
            Vec::new()
        }
        fn is_bluetooth(&self, _: u32) -> bool {
            true
        }
        fn has_output(&self, device: u32) -> bool {
            device == 7
        }
        fn is_alive(&self, _: u32) -> bool {
            true
        }
        fn is_running_somewhere(&self, _: u32) -> bool {
            false
        }
        fn supports_stereo_hfp(&self, _: u32) -> bool {
            false
        }
        fn profile(&self, _: u32) -> Option<u32> {
            None
        }
        fn nominal_rate(&self, _: u32) -> Option<f64> {
            None
        }
        fn set_format(&self, _: u32, _: u32) -> bool {
            false
        }
        fn volume(&self, _: u32, _: Control) -> Option<f32> {
            None
        }
        fn volume_settable(&self, _: u32, _: Control) -> bool {
            false
        }
        fn set_volume(&self, _: u32, _: Control, _: f32) -> bool {
            false
        }
    }
    assert_eq!(paired_output(&Unified, "unified"), Some((7, 7)));
    assert_eq!(paired_output(&Unified, "missing"), None);
}

#[test]
fn volume_writes_prefer_main_then_both_channels_and_roll_back_a_half_write() {
    let fake = Fake::with(|headset| {
        headset.settable.insert(Control::Main);
        headset.volumes.insert(Control::Main, 0.4);
    });
    assert!(set_output_volume(&fake, OUTPUT, 0.7, A2DP));
    assert_eq!(fake.headset().writes, [(Control::Main, 0.7)]);

    let fake = Fake::default();
    assert!(set_output_volume(&fake, OUTPUT, 0.7, A2DP));
    assert_eq!(
        fake.headset().writes,
        [(Control::Left, 0.7), (Control::Right, 0.7)]
    );

    let fake = Fake::with(|headset| headset.refuse_right = true);
    assert!(!set_output_volume(&fake, OUTPUT, 0.7, A2DP));
    assert_eq!(
        fake.headset().volumes[&Control::Left],
        0.5,
        "left rolled back"
    );

    let fake = Fake::default();
    assert!(!set_output_volume(&fake, OUTPUT, 0.7, SCO), "wrong profile");
    assert!(fake.headset().writes.is_empty());

    let fake = Fake::with(|headset| {
        headset.settable = HashSet::from([Control::VirtualMain]);
    });
    assert!(set_output_volume(&fake, OUTPUT, 1.5, A2DP));
    assert_eq!(fake.headset().writes, [(Control::VirtualMain, 1.0)]);
}
