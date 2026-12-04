//! A fake headset stands in for CoreAudio: no device is opened or played.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;

const INPUT: u32 = 10;
const OUTPUT: u32 = 11;
const INPUT_UID: &str = "00-11-22-33-44-55:input";

struct Headset {
    profile: u32,
    supported: bool,
    alive: bool,
    output_running: bool,
    input_running: bool,
    related: bool,
    refuse_format: bool,
    refuse_right: bool,
    /// Profile reads after `btfo` 1 before `tsco` arrives.
    sco_after_reads: usize,
    pending_sco: Option<usize>,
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
            sco_after_reads: 2,
            pending_sco: None,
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

#[derive(Default)]
struct Fake(Mutex<Headset>);

impl Fake {
    fn with(edit: impl FnOnce(&mut Headset)) -> Self {
        let mut headset = Headset::default();
        edit(&mut headset);
        Self(Mutex::new(headset))
    }

    fn headset(&self) -> std::sync::MutexGuard<'_, Headset> {
        self.0.lock().unwrap()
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
                    for value in headset.volumes.values_mut() {
                        *value = level;
                    }
                }
            }
            Some(reads) => headset.pending_sco = Some(reads - 1),
            None => {}
        }
        Some(headset.profile)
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
            headset.pending_sco = None;
            headset.profile = A2DP;
            if let Some((left, right)) = headset.skew_on_a2dp {
                headset.volumes.insert(Control::Left, left);
                headset.volumes.insert(Control::Right, right);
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
        if control == Control::Right && headset.refuse_right {
            return false;
        }
        headset.volumes.insert(control, volume);
        true
    }
}

const FAST: Timing = Timing {
    poll: Duration::from_millis(1),
    sco_wait: Duration::from_millis(200),
    after_sco: Duration::ZERO,
    input_idle_wait: Duration::from_millis(5),
    after_input_idle: Duration::ZERO,
    a2dp_wait: Duration::from_millis(200),
    reasserts: [Duration::ZERO; 3],
    spike_window: Duration::from_secs(60),
};

fn engine(fake: Fake) -> Arc<Engine<Fake>> {
    Arc::new(Engine::new(fake, FAST, false))
}

fn formats(engine: &Engine<Fake>) -> Vec<u32> {
    engine.hardware.headset().formats.clone()
}

fn level(engine: &Engine<Fake>, control: Control) -> f32 {
    engine.hardware.headset().volumes[&control]
}

#[test]
fn idle_supported_airpods_switch_to_stereo_hfp_and_back_on_release() {
    let engine = engine(Fake::default());
    let hold = engine
        .engage(INPUT_UID)
        .expect("an idle supported headset switches");
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    assert_eq!(engine.hardware.profile(OUTPUT), Some(SCO));

    drop(hold);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    assert_eq!(engine.hardware.profile(OUTPUT), Some(A2DP));
    assert!(engine.lock().engaged.is_none());
}

#[test]
fn the_a2dp_volume_goes_back_over_bluetoothds_cached_call_volume_with_left_equal_to_right() {
    let engine = engine(Fake::default());
    let _hold = engine.engage(INPUT_UID).unwrap();
    assert_eq!(level(&engine, Control::Left), 0.5);
    assert_eq!(level(&engine, Control::Right), 0.5);
    let writes = engine.hardware.headset().writes.clone();
    assert!(writes.contains(&(Control::Left, 0.5)) && writes.contains(&(Control::Right, 0.5)));
    assert!(writes.iter().all(|&(_, value)| value == 0.5), "{writes:?}");
}

#[test]
fn a_near_silent_a2dp_level_is_never_restored() {
    let engine = engine(Fake::with(|headset| {
        headset.volumes.insert(Control::VirtualMain, 0.01);
    }));
    let _hold = engine.engage(INPUT_UID).unwrap();
    assert!(engine.hardware.headset().writes.is_empty());
}

type Case = (&'static str, fn(&mut Headset));

#[test]
fn headsets_it_cannot_switch_cleanly_open_exactly_as_without_the_lab() {
    let cases: [Case; 5] = [
        ("unsupported", |h| h.supported = false),
        ("audio playing", |h| h.output_running = true),
        ("another app's call", |h| h.profile = SCO),
        ("LE audio", |h| h.profile = u32::from_be_bytes(*b"tlea")),
        ("refused", |h| h.refuse_format = true),
    ];
    for (name, edit) in cases {
        let engine = engine(Fake::with(edit));
        assert!(engine.engage(INPUT_UID).is_none(), "{name}");
        assert!(formats(&engine).iter().all(|&f| f != FORMAT_A2DP), "{name}");
        assert!(engine.hardware.headset().writes.is_empty(), "{name}");
        assert!(engine.lock().engaged.is_none(), "{name}");
    }
    let engine = engine(Fake::default());
    assert!(engine.engage("built-in microphone").is_none());
    assert!(formats(&engine).is_empty());
}

#[test]
fn the_last_of_several_streams_switches_back() {
    let engine = engine(Fake::default());
    let first = engine.engage(INPUT_UID).unwrap();
    let second = engine.engage(INPUT_UID).unwrap();
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    drop(first);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP]);
    drop(second);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
}

#[test]
fn a_headset_that_left_stereo_hfp_on_its_own_is_switched_afresh_and_old_holds_let_go() {
    let engine = engine(Fake::default());
    let stale = engine.engage(INPUT_UID).unwrap();
    engine.hardware.headset().profile = A2DP; // reconnected
    let fresh = engine.engage(INPUT_UID).unwrap();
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
fn the_switch_back_still_happens_when_the_microphone_stays_busy_or_tsco_never_came() {
    let engine = engine(Fake::with(|headset| {
        headset.input_running = true;
        headset.sco_after_reads = usize::MAX;
    }));
    let hold = engine.engage(INPUT_UID).expect("btfo 1 was accepted");
    assert!(engine.hardware.headset().writes.is_empty());
    drop(hold);
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
}

#[test]
fn a_skewed_balance_is_recentred_after_the_switch_back_unless_the_user_set_it() {
    let engine = engine(Fake::with(|headset| {
        headset.skew_on_a2dp = Some((0.3, 0.5));
    }));
    drop(engine.engage(INPUT_UID).unwrap());
    assert_eq!(level(&engine, Control::Left), 0.5);
    assert_eq!(level(&engine, Control::Right), 0.5);

    let engine = self::engine(Fake::with(|headset| {
        headset.volumes.insert(Control::Left, 0.2);
        headset.skew_on_a2dp = Some((0.2, 0.5));
        headset.cached_call_volume = None;
    }));
    drop(engine.engage(INPUT_UID).unwrap());
    assert_eq!(level(&engine, Control::Left), 0.2);
}

#[test]
fn quitting_switches_back_without_waiting() {
    let engine = engine(Fake::default());
    let hold = engine.engage(INPUT_UID).unwrap();
    engine.release_all();
    assert_eq!(formats(&engine), [FORMAT_STEREO_HFP, FORMAT_A2DP]);
    drop(hold);
    assert_eq!(formats(&engine).len(), 2);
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
    assert_eq!(level_of(&fake, Control::Left), 0.5, "left rolled back");

    let fake = Fake::default();
    assert!(!set_output_volume(&fake, OUTPUT, 0.7, SCO), "wrong profile");
    assert!(fake.headset().writes.is_empty());

    let fake = Fake::with(|headset| {
        headset.settable = HashSet::from([Control::VirtualMain]);
    });
    assert!(set_output_volume(&fake, OUTPUT, 1.5, A2DP));
    assert_eq!(fake.headset().writes, [(Control::VirtualMain, 1.0)]);
}

fn level_of(fake: &Fake, control: Control) -> f32 {
    fake.headset().volumes[&control]
}

#[test]
fn the_idle_restore_rewrites_bluetoothd_pushes_and_stops_when_the_user_takes_over() {
    let window = Duration::from_millis(400);
    let start = Instant::now();
    let mut restore = IdleRestore::new(0.5, &[0.8, 0.8], start);
    assert_eq!(restore.stale, [0.8, 0.8]);

    assert_eq!(restore.observe(&[0.5, 0.5], start, window), Restore::Leave);
    // Anything inside the spike window is bluetoothd, and remembered.
    let early = start + Duration::from_millis(200);
    assert_eq!(restore.observe(&[0.7], early, window), Restore::Write);
    let late = start + Duration::from_millis(900);
    // A remembered push, or a stale near-silent level, is rewritten later too.
    assert_eq!(restore.observe(&[0.7], late, window), Restore::Write);
    assert_eq!(restore.observe(&[0.8, 0.05], late, window), Restore::Write);
    // A new level after the window is the user's.
    assert_eq!(restore.observe(&[0.3], late, window), Restore::UserTookOver);
}

#[test]
fn a_user_change_during_the_settle_window_is_left_alone() {
    let engine = Arc::new(Engine::new(
        Fake::default(),
        Timing {
            spike_window: Duration::ZERO,
            reasserts: [Duration::from_millis(5); 3],
            ..FAST
        },
        false,
    ));
    let _hold = engine.engage(INPUT_UID).unwrap();
    // Engage already restored 0.5 and ran its re-asserts inline; the user
    // turning it up now is not overwritten by a later pass.
    engine.hardware.headset().volumes.insert(Control::Left, 0.8);
    engine
        .hardware
        .headset()
        .volumes
        .insert(Control::Right, 0.8);
    engine
        .hardware
        .headset()
        .volumes
        .insert(Control::VirtualMain, 0.8);
    let serial = engine.lock().engaged.as_ref().unwrap().serial;
    let restore = IdleRestore::new(0.5, &[0.9], Instant::now());
    engine.reassert(OUTPUT, serial, restore);
    assert_eq!(level(&engine, Control::Left), 0.8);
}
