fn report(level: u64, capacity: u64, plugged: bool) -> Option<String> {
    if capacity == 0 || level > capacity {
        return None;
    }
    let state = if plugged { "plugged in" } else { "on battery" };
    Some(format!(
        "{:.0}% ({state})",
        100.0 * level as f64 / capacity as f64
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn status() -> Option<String> {
    use objc2_core_foundation::{CFNumber, CFString, CFType};
    use objc2_io_kit::{
        kIOPSACPowerValue, kIOPSBatteryPowerValue, kIOPSCurrentCapacityKey,
        kIOPSInternalBatteryType, kIOPSMaxCapacityKey, kIOPSPowerSourceStateKey, kIOPSTypeKey,
        IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription,
    };
    use std::ffi::CStr;
    let snapshot = IOPSCopyPowerSourcesInfo()?;
    let sources = unsafe { IOPSCopyPowerSourcesList(Some(&snapshot)) }?;
    let sources = unsafe { sources.cast_unchecked::<CFType>() };
    for source in sources.iter() {
        let Some(info) = (unsafe { IOPSGetPowerSourceDescription(Some(&snapshot), Some(&source)) })
        else {
            continue;
        };
        let info = unsafe { info.cast_unchecked::<CFString, CFType>() };
        let lookup = |key: &CStr| info.get(&CFString::from_str(key.to_str().ok()?));
        let number = |key| u64::try_from(lookup(key)?.downcast::<CFNumber>().ok()?.as_i64()?).ok();
        let string = |key| Some(lookup(key)?.downcast::<CFString>().ok()?.to_string());
        if string(kIOPSTypeKey).as_deref() != kIOPSInternalBatteryType.to_str().ok() {
            continue;
        }
        let source = string(kIOPSPowerSourceStateKey)?;
        let plugged = if source == kIOPSACPowerValue.to_str().ok()? {
            true
        } else if source == kIOPSBatteryPowerValue.to_str().ok()? {
            false
        } else {
            continue;
        };
        return report(
            number(kIOPSCurrentCapacityKey)?,
            number(kIOPSMaxCapacityKey)?,
            plugged,
        );
    }
    None
}

#[cfg(windows)]
pub(super) fn status() -> Option<String> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut data = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut data) } == 0
        || data.BatteryFlag & 128 != 0
        || data.ACLineStatus > 1
    {
        return None;
    }
    report(data.BatteryLifePercent.into(), 100, data.ACLineStatus == 1)
}

#[cfg(target_os = "linux")]
pub(super) fn status() -> Option<String> {
    use std::fs;
    for device in fs::read_dir("/sys/class/power_supply")
        .ok()?
        .take(64)
        .flatten()
    {
        let path = device.path();
        let read = |key| {
            fs::read_to_string(path.join(key))
                .ok()
                .map(|s| s.trim().to_owned())
        };
        if read("type").as_deref() != Some("Battery") || read("scope").as_deref() == Some("Device")
        {
            continue;
        }
        let plugged = match read("status").as_deref() {
            Some("Charging" | "Full" | "Not charging") => true,
            Some("Discharging") => false,
            _ => continue,
        };
        if let Some(level) = read("capacity").and_then(|v| v.parse().ok()) {
            return report(level, 100, plugged);
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn status() -> Option<String> {
    None
}

#[cfg(test)]
#[test]
fn battery_capacity_is_an_optional_percentage() {
    assert_eq!(report(3, 4, false).as_deref(), Some("75% (on battery)"));
    assert!(report(1, 0, true).is_none());
    assert!(report(101, 100, false).is_none());
}
