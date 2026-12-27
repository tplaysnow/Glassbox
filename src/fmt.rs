//! Human-friendly number formatting.

const K: f64 = 1024.0;

/// Split into (number, unit), e.g. ("18.4", "GB").
///
/// The value is rounded before the unit and precision are chosen, so it never reads
/// "1024 KB" (that is "1.0 MB") or "100.0 MB" (that is "100 MB").
pub fn bytes_parts(b: u64) -> (String, &'static str) {
    if b < 1024 {
        return (b.to_string(), "B");
    }
    // `small` decimals below 100, whole numbers from 100 up (judged after rounding).
    let rounded = |v: f64, small: i32| {
        let at = |d: i32| (v * 10f64.powi(d)).round() / 10f64.powi(d);
        match at(small) {
            r if small > 0 && r >= 100.0 => (at(0), 0),
            r => (r, small as usize),
        }
    };
    let mut v = b as f64 / K;
    for (unit, small) in [("KB", 0), ("MB", 1), ("GB", 1)] {
        let (r, d) = rounded(v, small);
        if r < K {
            return (format!("{r:.d$}"), unit);
        }
        v /= K;
    }
    let (r, d) = rounded(v, 2);
    (format!("{r:.d$}"), "TB")
}

pub fn bytes(b: u64) -> String {
    let (n, u) = bytes_parts(b);
    format!("{n} {u}")
}

pub fn rate_parts(bps: f64) -> (String, &'static str) {
    if bps < 1.0 {
        return ("0".into(), "B/s");
    }
    let (n, u) = bytes_parts(bps as u64);
    let unit = match u {
        "B" => "B/s",
        "KB" => "KB/s",
        "MB" => "MB/s",
        "GB" => "GB/s",
        _ => "TB/s",
    };
    (n, unit)
}

pub fn rate(bps: f64) -> String {
    let (n, u) = rate_parts(bps);
    format!("{n} {u}")
}

pub fn duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60, secs % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn percent(p: f32) -> String {
    if p < 0.05 { "0%".into() } else { format!("{p:.1}%") }
}

/// Link speed in bits per second: "1 Gbps", "866.7 Mbps", "54 Mbps".
pub fn bits(bps: u64) -> String {
    let b = bps as f64;
    let (v, u) = if b >= 1e9 {
        (b / 1e9, "Gbps")
    } else if b >= 1e6 {
        (b / 1e6, "Mbps")
    } else if b >= 1e3 {
        (b / 1e3, "Kbps")
    } else {
        (b, "bps")
    };
    if (v - v.round()).abs() < 0.05 { format!("{:.0} {u}", v) } else { format!("{v:.1} {u}") }
}

/// Round-trip time: "0.4 ms", "12 ms", "—" for a timeout.
pub fn ms(v: Option<f32>) -> String {
    match v {
        Some(v) if v.is_finite() && v < 10.0 => format!("{v:.1} ms"),
        Some(v) if v.is_finite() => format!("{v:.0} ms"),
        _ => "\u{2014}".into(),
    }
}

/// "just now", "4 min ago", "3 h ago", "2 days ago" for a unix timestamp.
pub fn ago(unix: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let s = now.saturating_sub(unix);
    match s {
        0..=44 => "just now".into(),
        45..=3_599 => format!("{} min ago", (s / 60).max(1)),
        3_600..=86_399 => format!("{} h ago", s / 3_600),
        _ if s < 2 * 86_400 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// "13th Gen Intel(R) Core(TM) i9-13900K" -> "13th Gen Intel Core i9-13900K".
pub fn cpu_brand(raw: &str) -> String {
    let mut s = raw.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    if let Some(i) = s.find(" @ ") {
        s.truncate(i);
    }
    s = s.replace(" CPU", "").replace(" Processor", "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;
    const MB: u64 = KB * KB;
    const GB: u64 = MB * KB;
    const TB: u64 = GB * KB;

    #[test]
    fn plain_values() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(KB), "1 KB");
        assert_eq!(bytes(500 * KB), "500 KB");
        assert_eq!(bytes(MB), "1.0 MB");
        assert_eq!(bytes(MB * 37 / 2), "18.5 MB");
        assert_eq!(bytes(250 * MB), "250 MB");
        assert_eq!(bytes_parts(GB * 184 / 10), ("18.4".into(), "GB"));
        assert_eq!(bytes(512 * GB), "512 GB");
        assert_eq!(bytes(2 * TB), "2.00 TB");
        assert_eq!(bytes(150 * TB), "150 TB");
        assert_eq!(bytes(u64::MAX), "16777216 TB");
        assert_eq!(rate(1536.0), "2 KB/s");
        assert_eq!(rate(0.5), "0 B/s");
    }

    #[test]
    fn rounds_before_picking_the_unit() {
        // Just below a unit boundary: the next unit, never "1024".
        assert_eq!(bytes(MB - KB / 2 - 1), "1023 KB");
        assert_eq!(bytes(MB - KB / 2), "1.0 MB"); // 1023.5 KB
        assert_eq!(bytes(MB - 1), "1.0 MB");
        assert_eq!(bytes(1_073_000_000), "1023 MB");
        assert_eq!(bytes(1_073_700_000), "1.0 GB"); // 1023.96 MB
        assert_eq!(bytes(GB * 10239 / 10), "1.00 TB"); // 1023.9 GB
        assert_eq!(rate((GB - 1) as f64), "1.0 GB/s");
        // Just below 100: whole numbers, never "100.0" / "100.00".
        assert_eq!(bytes(MB * 9994 / 100), "99.9 MB");
        assert_eq!(bytes(MB * 9997 / 100), "100 MB"); // 99.97 MB
        assert_eq!(bytes(GB * 9996 / 100), "100 GB");
        assert_eq!(bytes(TB * 99_996 / 1000), "100 TB");
        assert_eq!(bytes(TB * 99_994 / 1000), "99.99 TB");
    }

    #[test]
    fn never_unnormalised_near_any_boundary() {
        let mut edges = Vec::new();
        for unit in [KB, MB, GB, TB] {
            for base in [unit * 100, unit * 1024] {
                edges.push(base);
            }
        }
        for edge in edges {
            let step = (edge / 4096).max(1);
            for k in 0..2048u64 {
                for n in [edge.saturating_sub(k * step), edge + k * step] {
                    let (num, unit) = bytes_parts(n);
                    let v: f64 = num.parse().unwrap();
                    assert!(unit == "B" || unit == "TB" || v < 1024.0, "{n} -> {num} {unit}");
                    assert!(v < 100.0 || !num.contains('.'), "{n} -> {num} {unit}");
                }
            }
        }
    }
}
