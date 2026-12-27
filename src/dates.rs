//! Small calendar helpers, with names in the language Windows is set to.
use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::SYSTEMTIME, Globalization::*, System::SystemInformation::GetLocalTime},
};

pub fn today() -> (i32, i32, i32) {
    let t = unsafe { GetLocalTime() };
    (t.wYear as i32, t.wMonth as i32, t.wDay as i32)
}

/// 0 = Monday ... 6 = Sunday.
pub fn weekday(y: i32, m: i32, d: i32) -> i32 {
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][(m - 1) as usize];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + t + d + 6).rem_euclid(7)
}

pub fn days_in(y: i32, m: i32) -> i32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// `n` months later (or earlier).
pub fn shift_month((y, m): (i32, i32), n: i32) -> (i32, i32) {
    let all = y * 12 + m - 1 + n;
    (all.div_euclid(12), all.rem_euclid(12) + 1)
}

fn format(y: i32, m: i32, d: i32, how: PCWSTR) -> String {
    let t = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, ..Default::default() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(None, Default::default(), Some(&t), how, Some(&mut buf), None) };
    String::from_utf16_lossy(&buf[..(n - 1).max(0) as usize])
}

pub fn month_name(y: i32, m: i32) -> String {
    format(y, m, 1, w!("MMMM yyyy"))
}

/// Short name for 0 = Monday ... 6 = Sunday. (1 January 2024 was a Monday.)
pub fn day_name(weekday: i32) -> String {
    format(2024, 1, 1 + weekday, w!("ddd"))
}

/// Which day weeks start on here, 0 = Monday.
pub fn first_weekday() -> i32 {
    let mut buf = [0u16; 8];
    let n = unsafe { GetLocaleInfoEx(None, LOCALE_IFIRSTDAYOFWEEK, Some(&mut buf)) };
    if n > 1 { (buf[0] as i32 - 48).clamp(0, 6) } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn knows_its_dates() {
        assert_eq!(weekday(2026, 12, 27), 6);
        assert_eq!(weekday(2024, 2, 29), 3);
        assert_eq!(weekday(2024, 1, 1), 0);
        assert_eq!((days_in(2024, 2), days_in(2026, 2), days_in(1900, 2), days_in(2026, 12)), (29, 28, 28, 31));
        assert_eq!(shift_month((2026, 12), 1), (2027, 1));
        assert_eq!(shift_month((2026, 1), -1), (2025, 12));
    }
}
