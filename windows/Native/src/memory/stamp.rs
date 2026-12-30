//! .NET wrote DateTimeOffset.UtcNow with up to seven fractional digits.
//! FILETIME keeps the same granularity through migration.
use serde::{Deserialize, Deserializer, Serializer};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::{
        SystemInformation::GetSystemTimeAsFileTime,
        Time::{FileTimeToSystemTime, SystemTimeToFileTime},
    },
};

pub(super) const SECOND: u64 = 10_000_000;
fn ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}
pub(super) fn now() -> u64 {
    let mut value = FILETIME::default();
    // SAFETY: the output is initialized local storage.
    unsafe { GetSystemTimeAsFileTime(&mut value) };
    ticks(value)
}

pub(super) fn serialize<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
    let stamp = FILETIME {
        dwLowDateTime: *value as u32,
        dwHighDateTime: (*value >> 32) as u32,
    };
    let mut date = SYSTEMTIME::default();
    // SAFETY: both structures remain live throughout the conversion.
    if unsafe { FileTimeToSystemTime(&stamp, &mut date) } == 0 {
        return Err(serde::ser::Error::custom("Invalid activity time"));
    }
    s.serialize_str(&format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:07}+00:00",
        date.wYear,
        date.wMonth,
        date.wDay,
        date.wHour,
        date.wMinute,
        date.wSecond,
        *value % SECOND
    ))
}
pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let raw = String::deserialize(d)?;
    parse(&raw).ok_or_else(|| serde::de::Error::custom("Invalid activity time"))
}
fn parse(s: &str) -> Option<u64> {
    let utc = s.strip_suffix("+00:00").or_else(|| s.strip_suffix('Z'))?;
    let (stamp, fraction) = match utc.split_once('.') {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (utc, ""),
    };
    if stamp.len() != 19 || fraction.len() > 7 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    for (&pattern, ch) in b"0000-00-00T00:00:00".iter().zip(stamp.bytes()) {
        if (pattern == b'0' && !ch.is_ascii_digit()) || (pattern != b'0' && pattern != ch) {
            return None;
        }
    }
    let date = SYSTEMTIME {
        wYear: stamp[0..4].parse().ok()?,
        wMonth: stamp[5..7].parse().ok()?,
        wDay: stamp[8..10].parse().ok()?,
        wHour: stamp[11..13].parse().ok()?,
        wMinute: stamp[14..16].parse().ok()?,
        wSecond: stamp[17..19].parse().ok()?,
        ..Default::default()
    };
    let mut time = FILETIME::default();
    // SAFETY: Windows rejects invalid calendar dates before returning FILETIME.
    if unsafe { SystemTimeToFileTime(&date, &mut time) } == 0 {
        return None;
    }
    let sub = fraction
        .bytes()
        .fold(0u64, |a, b| a * 10 + u64::from(b - b'0'));
    Some(ticks(time) + sub * 10u64.pow(7 - fraction.len() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dotnet_utc_precision() {
        let base = parse("2024-02-29T01:02:03Z").unwrap();
        assert_eq!(
            parse("2024-02-29T01:02:03.0210041+00:00"),
            Some(base + 210041)
        );
        assert_eq!(parse("2024-02-29T01:02:03.2+00:00"), Some(base + 2_000_000));
        for s in ["2024-02-30T01:02:03Z", "2024-02-29T01:02:03", "bad"] {
            assert!(parse(s).is_none());
        }
    }
}
