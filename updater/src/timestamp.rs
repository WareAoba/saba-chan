//! 데몬·업데이터·클라이언트가 주고받는 시각과 이 PC의 벽시계 변환.

use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

/// Windows에서는 실행 프로그램이 TZ를 넘겨도 PC의 시간대를 먼저 쓴다.
/// 별도 값이 없을 때는 Jiff의 시스템 시간대 캐시를 그대로 쓴다.
pub fn local_zone() -> TimeZone {
    #[cfg(windows)]
    if std::env::var_os("TZ").is_some() {
        return TimeZone::try_system_with_tz_env(None).unwrap_or_else(|_| TimeZone::system());
    }
    TimeZone::system()
}

pub fn local_now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(local_zone())
}

/// 기존 마커와 같은 `+00:00`과 초·밀리초·마이크로초·나노초 정밀도를 쓴다.
pub fn utc_rfc3339(at: Timestamp) -> String {
    let precision = match at.subsec_nanosecond().unsigned_abs() {
        0 => 0,
        n if n.is_multiple_of(1_000_000) => 3,
        n if n.is_multiple_of(1_000) => 6,
        _ => 9,
    };
    format!("{:.*}", precision, at.display_with_offset(Offset::UTC))
}

pub fn utc_now() -> String {
    utc_rfc3339(Timestamp::now())
}

/// Jiff가 추가로 읽는 축약 시각과 대괄호 시간대는 업데이트 기록으로 받지 않는다.
pub fn parse_rfc3339(value: &str) -> Option<Timestamp> {
    let (wall, rest) = value.split_at_checked(19)?;
    if wall.as_bytes()[4] != b'-' || wall.as_bytes()[13] != b':' || wall.as_bytes()[16] != b':' {
        return None;
    }
    let (fraction, zone) = match rest.strip_prefix('.') {
        Some(digits) => digits.split_at(digits.bytes().take_while(u8::is_ascii_digit).count()),
        None => ("", rest),
    };
    match zone.as_bytes() {
        [b'Z' | b'z'] => {}
        [b'+' | b'-', _, _, b':', _, _] if zone.get(1..3)?.parse::<u8>().ok()? < 24 => {}
        _ => return None,
    }
    // 예전 기록은 소수점 아래 9자리를 넘는 부분을 버렸다.
    if fraction.len() > 9 {
        return format!("{wall}.{}{zone}", &fraction[..9]).parse().ok();
    }
    value.parse().ok()
}

/// 건너뛴 시각은 없고, 두 번 오는 시각은 첫 번째다.
pub fn first_instant(zone: &TimeZone, wall: DateTime) -> Option<Timestamp> {
    let at = zone.to_ambiguous_timestamp(wall);
    if matches!(at.offset(), AmbiguousOffset::Gap { .. }) {
        return None;
    }
    at.earlier().ok()
}

pub fn local_time(seconds: i64, format: &str) -> String {
    Timestamp::from_second(seconds)
        .map(|at| at.to_zoned_datetime(local_zone()).strftime(format).to_string())
        .unwrap_or_default()
}
