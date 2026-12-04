//! The CoreAudio side of Labs › Keep AirPods in stereo: the HAL properties
//! Apple's `BTAudioHALPlugin` exposes on a Bluetooth headset's output device.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectHasProperty,
    AudioObjectID, AudioObjectIsPropertySettable, AudioObjectPropertyAddress,
    AudioObjectSetPropertyData, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyRelatedDevices, kAudioDevicePropertyStreams,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeBluetooth,
    kAudioDeviceTransportTypeBluetoothLE, kAudioHardwarePropertyTranslateUIDToDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFString};

use super::{
    CURRENT_PROFILE, Control, FORMAT, FORMAT_KEY, Hardware, STEREO_HFP_ENABLED,
    STEREO_HFP_SUPPORTED,
};

/// Stereo HFP's format property first shipped in macOS 26's Bluetooth
/// plug-in; earlier systems are left alone.
pub(super) fn system_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        objc2_foundation::NSProcessInfo::processInfo()
            .operatingSystemVersion()
            .majorVersion
            >= 26
    })
}

pub(crate) struct CoreAudio;

fn address(selector: u32, scope: u32, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: element,
    }
}

fn global(selector: u32) -> AudioObjectPropertyAddress {
    address(
        selector,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    )
}

fn volume_address(control: Control) -> AudioObjectPropertyAddress {
    let (selector, element) = match control {
        Control::Main => (*b"volm", 0),
        Control::Left => (*b"volm", 1),
        Control::Right => (*b"volm", 2),
        Control::VirtualMain => (*b"vmvc", 0),
    };
    address(
        u32::from_be_bytes(selector),
        kAudioObjectPropertyScopeOutput,
        element,
    )
}

/// Reads a plain value, with an optional qualifier.
fn read<T: Copy + Default>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    qualifier: Option<(NonNull<c_void>, u32)>,
) -> Option<T> {
    if object == 0 {
        return None;
    }
    let mut address = address;
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    let (qualifier, qualifier_size) = qualifier.map_or((std::ptr::null(), 0), |(data, size)| {
        (data.as_ptr().cast_const(), size)
    });
    // SAFETY: address, size, and value are initialized locals of the sizes
    // passed; the qualifier, when given, outlives the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            qualifier_size,
            qualifier,
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

fn settable(object: AudioObjectID, address: AudioObjectPropertyAddress) -> bool {
    let mut address = address;
    // SAFETY: The address is an initialized local.
    if object == 0 || !unsafe { AudioObjectHasProperty(object, NonNull::from(&mut address)) } {
        return false;
    }
    let mut settable = 0;
    // SAFETY: Both pointers refer to initialized locals.
    unsafe {
        AudioObjectIsPropertySettable(
            object,
            NonNull::from(&mut address),
            NonNull::from(&mut settable),
        ) == 0
            && settable != 0
    }
}

fn write<T>(object: AudioObjectID, address: AudioObjectPropertyAddress, value: &T) -> bool {
    let mut address = address;
    // SAFETY: The address is an initialized local and `value` is a live `T`
    // of the size passed; CoreAudio copies it before returning.
    object != 0
        && unsafe {
            AudioObjectSetPropertyData(
                object,
                NonNull::from(&mut address),
                0,
                std::ptr::null(),
                size_of::<T>() as u32,
                NonNull::from(value).cast(),
            ) == 0
        }
}

impl Hardware for CoreAudio {
    fn device_for_uid(&self, uid: &str) -> Option<u32> {
        let uid = CFString::from_str(uid);
        let uid_ref: *const CFString = &*uid;
        read::<u32>(
            kAudioObjectSystemObject as AudioObjectID,
            global(kAudioHardwarePropertyTranslateUIDToDevice),
            Some((
                NonNull::from(&uid_ref).cast(),
                size_of::<*const CFString>() as u32,
            )),
        )
        .filter(|&device| device != 0)
    }

    fn related_devices(&self, device: u32) -> Vec<u32> {
        let mut address = global(kAudioDevicePropertyRelatedDevices);
        let mut size = 0_u32;
        // SAFETY: The address and size are initialized locals.
        if device == 0
            || unsafe {
                AudioObjectGetPropertyDataSize(
                    device,
                    NonNull::from(&mut address),
                    0,
                    std::ptr::null(),
                    NonNull::from(&mut size),
                )
            } != 0
        {
            return Vec::new();
        }
        let count = (size as usize / size_of::<u32>()).min(64);
        if count == 0 {
            return Vec::new();
        }
        let mut devices = vec![0_u32; count];
        let mut size = (count * size_of::<u32>()) as u32;
        // SAFETY: `devices` holds `size` bytes.
        let status = unsafe {
            AudioObjectGetPropertyData(
                device,
                NonNull::from(&mut address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(devices.as_mut_ptr()).unwrap().cast(),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        devices.truncate(size as usize / size_of::<u32>());
        devices
    }

    fn is_bluetooth(&self, device: u32) -> bool {
        read::<u32>(device, global(kAudioDevicePropertyTransportType), None).is_some_and(|kind| {
            kind == kAudioDeviceTransportTypeBluetooth
                || kind == kAudioDeviceTransportTypeBluetoothLE
        })
    }

    fn has_output(&self, device: u32) -> bool {
        let mut address = address(
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyScopeOutput,
            kAudioObjectPropertyElementMain,
        );
        let mut size = 0_u32;
        // SAFETY: The address and size are initialized locals.
        device != 0
            && unsafe {
                AudioObjectGetPropertyDataSize(
                    device,
                    NonNull::from(&mut address),
                    0,
                    std::ptr::null(),
                    NonNull::from(&mut size),
                ) == 0
            }
            && size as usize >= size_of::<u32>()
    }

    fn is_alive(&self, device: u32) -> bool {
        read::<u32>(device, global(kAudioDevicePropertyDeviceIsAlive), None).is_some_and(|v| v != 0)
    }

    fn is_running_somewhere(&self, device: u32) -> bool {
        read::<u32>(
            device,
            global(kAudioDevicePropertyDeviceIsRunningSomewhere),
            None,
        )
        .is_some_and(|running| running != 0)
    }

    fn supports_stereo_hfp(&self, device: u32) -> bool {
        read::<u32>(device, global(STEREO_HFP_SUPPORTED), None) == Some(1)
            && read::<u32>(device, global(STEREO_HFP_ENABLED), None) == Some(1)
            && settable(device, global(FORMAT))
    }

    fn profile(&self, device: u32) -> Option<u32> {
        read::<u32>(device, global(CURRENT_PROFILE), None)
    }

    fn nominal_rate(&self, device: u32) -> Option<f64> {
        read::<f64>(device, global(kAudioDevicePropertyNominalSampleRate), None)
            .filter(|rate| rate.is_finite() && *rate > 0.0)
    }

    fn set_format(&self, device: u32, format: u32) -> bool {
        let key = CFString::from_str(FORMAT_KEY);
        let value = CFNumber::new_i32(format as i32);
        let dictionary = CFDictionary::<CFString, CFNumber>::from_slices(&[&*key], &[&*value]);
        let dictionary_ref: *const CFDictionary<CFString, CFNumber> = &*dictionary;
        write(device, global(FORMAT), &dictionary_ref)
    }

    fn volume(&self, device: u32, control: Control) -> Option<f32> {
        let address = volume_address(control);
        let mut probe = address;
        // SAFETY: The address is an initialized local.
        if device == 0 || !unsafe { AudioObjectHasProperty(device, NonNull::from(&mut probe)) } {
            return None;
        }
        read::<f32>(device, address, None).filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
    }

    fn volume_settable(&self, device: u32, control: Control) -> bool {
        settable(device, volume_address(control))
    }

    fn set_volume(&self, device: u32, control: Control, volume: f32) -> bool {
        write(device, volume_address(control), &volume.clamp(0.0, 1.0))
    }
}
